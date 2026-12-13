//! APO side of the shared-memory link to the engine.
//!
//! Two output paths, crossfaded over 10 ms when switching:
//!  * passthrough: the input, undelayed. Used while no engine is running or the user disabled
//!    denoising, so an idle install costs no latency.
//!  * engine path: output for stream position `p` is `y[p - delay]` from the engine when it arrived
//!    in time, otherwise the input delayed by `delay + MODEL_LAG` (the same content time), so short
//!    engine hiccups never shift the audio.

use core::sync::atomic::{AtomicU32, Ordering::*};

use ipc::os::{Event, Shared};
use ipc::{APO_TIMEOUT_MS, ENGINE_GONE_MS, ENGINE_HOP_LAG, HOP, MODEL_LAG, RING, SLOT_CLAIMED, SLOT_CLAIMING, SLOT_FREE, Slot, now_ms};

const HIST: usize = 8192;
const HIST_MASK: u64 = HIST as u64 - 1;
/// Dry→wet fade inside the engine path when the engine output (re)appears.
const WET_FADE: f32 = 1.0 / 960.0;
/// Passthrough ↔ engine path crossfade.
const PATH_FADE: f32 = 1.0 / 480.0;

static NEXT_TOKEN: AtomicU32 = AtomicU32::new(1);

pub struct Link {
    shared: Shared,
    wake: Event,
    slot: usize,
    token: u64,
    session: u32,
    pub delay: u64,
    pos: u64,
    hist: Vec<f32>,
    /// Wet share inside the engine path.
    g: f32,
    /// Engine-path share of the output (0 = passthrough).
    a: f32,
    last_engine_ok: u64,
    lost: bool,
    mono_in: Vec<f32>,
    pub mono_out: Vec<f32>,
    pub wet: u64,
    pub dry: u64,
    pub underruns: u64,
    pub created_section: bool,
}

impl Link {
    pub fn connect(channels: u32, max_frames: usize, margin: usize, endpoint: &str, mode: u32) -> Result<Link, String> {
        if 2 * max_frames + 2 * HOP + margin + MODEL_LAG > HIST {
            return Err(format!("buffer too large for history ({max_frames} frames)"));
        }
        let shared = Shared::open_or_create().map_err(|e| format!("shared section {}: {e}", ipc::object_name("")))?;
        let h = shared.header();
        if !h.is_valid() {
            return Err("shared section has a different version".into());
        }
        let wake = Event::open_or_create().map_err(|e| format!("wake event: {e}"))?;
        let now = now_ms();
        let token = ((std::process::id() as u64) << 32) | NEXT_TOKEN.fetch_add(1, Relaxed) as u64;
        for (i, s) in h.slots.iter().enumerate() {
            let free = s.state.compare_exchange(SLOT_FREE, SLOT_CLAIMING, AcqRel, Relaxed).is_ok();
            // A slot whose APO stopped beating (audiodg crashed) can be taken over.
            let stale = !free
                && now.saturating_sub(s.apo_heartbeat_ms.load(Acquire)) > APO_TIMEOUT_MS
                && s.state.compare_exchange(SLOT_CLAIMED, SLOT_CLAIMING, AcqRel, Relaxed).is_ok();
            if free || stale {
                s.owner_token.store(token, Release);
                s.owner_pid.store(std::process::id(), Relaxed);
                s.channels.store(channels, Relaxed);
                s.mode.store(mode, Relaxed);
                s.apo_active.store(0, Relaxed);
                s.disabled.store(0, Relaxed);
                s.mix_bits.store(h.mix_bits.load(Relaxed), Relaxed);
                s.load_us.store(0, Relaxed);
                s.peak_us.store(0, Relaxed);
                unsafe {
                    let e = &mut *s.endpoint.get();
                    e.fill(0);
                    let b = endpoint.as_bytes();
                    let n = b.len().min(ipc::ENDPOINT_LEN - 1);
                    e[..n].copy_from_slice(&b[..n]);
                }
                s.in_write.store(0, Release);
                s.wet_samples.store(0, Relaxed);
                s.dry_samples.store(0, Relaxed);
                s.underrun_calls.store(0, Relaxed);
                s.apo_heartbeat_ms.store(now, Release);
                let session = s.session.fetch_add(1, AcqRel).wrapping_add(1);
                s.state.store(SLOT_CLAIMED, Release); // publish last
                wake.set();
                return Ok(Link {
                    created_section: shared.created,
                    shared,
                    wake,
                    slot: i,
                    token,
                    session,
                    // Data written in one call is processed by the engine before the next call, so
                    // a buffer of whole hops needs one buffer of delay; other sizes need up to one
                    // more hop for the partial hop the engine cannot process yet; the engine's own
                    // output trails by one hop; `margin` absorbs engine scheduling jitter.
                    delay: (max_frames + if max_frames % HOP == 0 { 0 } else { HOP - 1 } + ENGINE_HOP_LAG + margin) as u64,
                    pos: 0,
                    hist: vec![0.0; HIST],
                    g: 0.0,
                    a: 0.0,
                    last_engine_ok: 0,
                    lost: false,
                    mono_in: vec![0.0; max_frames],
                    mono_out: vec![0.0; max_frames],
                    wet: 0,
                    dry: 0,
                    underruns: 0,
                });
            }
        }
        Err("all engine slots are busy".into())
    }

    pub fn slot(&self) -> usize {
        self.slot
    }
    pub fn session(&self) -> u32 {
        self.session
    }

    /// Real-time path. `input` is interleaved `ch` channels, `n` frames, or null for a silent buffer.
    /// Returns false when the caller should pass the input through untouched; otherwise the mono
    /// result is in `mono_out[..n]`. No allocation, no locks, no blocking.
    pub unsafe fn process(&mut self, input: *const f32, ch: usize, n: usize) -> bool {
        let h = self.shared.header();
        let s: &Slot = &h.slots[self.slot];
        let n = n.min(self.mono_in.len());
        if self.lost {
            return false;
        }
        if s.owner_token.load(Acquire) != self.token {
            // reclaimed while we were paused for too long: never touch the slot again
            self.lost = true;
            return false;
        }

        // input → mono, into the engine ring and our own history
        if input.is_null() {
            self.mono_in[..n].fill(0.0);
        } else {
            let inv = 1.0 / ch as f32;
            for k in 0..n {
                let mut acc = 0.0;
                for c in 0..ch {
                    acc += unsafe { *input.add(k * ch + c) };
                }
                self.mono_in[k] = acc * inv;
            }
        }
        let p0 = self.pos;
        unsafe { Slot::ring_write(&s.in_ring, p0, &self.mono_in[..n]) };
        s.in_write.store(p0 + n as u64, Release);
        for k in 0..n {
            self.hist[((p0 + k as u64) & HIST_MASK) as usize] = self.mono_in[k];
        }
        let now = now_ms();
        s.apo_heartbeat_ms.store(now, Relaxed);
        self.pos = p0 + n as u64;

        let alive = h.engine_alive(now) && s.engine_session.load(Acquire) == self.session;
        if alive {
            self.last_engine_ok = now;
        }
        if h.engine_alive(now) {
            self.wake.set();
        }
        let disabled = h.disabled.load(Relaxed) != 0 || s.disabled.load(Relaxed) != 0;
        // Enter the engine path only with a live engine; once in, ride out hiccups with delayed dry.
        let want = !disabled && (alive || (self.a > 0.0 && now.saturating_sub(self.last_engine_ok) < ENGINE_GONE_MS));
        s.apo_active.store(want as u32, Relaxed);
        if !want && self.a == 0.0 {
            self.g = 0.0;
            return false;
        }

        let ow = if alive { s.out_write.load(Acquire) } else { 0 };
        let valid_from = s.out_valid_from.load(Acquire);
        let (mut wet, mut dry) = (0u64, 0u64);
        for k in 0..n {
            let j = p0 as i64 + k as i64 - self.delay as i64;
            let jd = j - MODEL_LAG as i64;
            let d = if jd >= 0 { self.hist[(jd as u64 & HIST_MASK) as usize] } else { 0.0 };
            let e = if j < 0 {
                0.0
            } else if alive && (j as u64) < ow && (j as u64) >= valid_from && ow - (j as u64) < RING as u64 {
                wet += 1;
                let w = unsafe { Slot::ring_get(&s.out_ring, j as u64) };
                if self.g < 1.0 {
                    self.g = (self.g + WET_FADE).min(1.0);
                    d + self.g * (w - d)
                } else {
                    w
                }
            } else {
                dry += 1;
                self.g = 0.0;
                d
            };
            self.a = if want { (self.a + PATH_FADE).min(1.0) } else { (self.a - PATH_FADE).max(0.0) };
            let x = self.mono_in[k];
            self.mono_out[k] = if self.a >= 1.0 { e } else { x + self.a * (e - x) };
        }
        if alive && dry > 0 {
            self.underruns += 1;
            s.underrun_calls.fetch_add(1, Relaxed);
        }
        self.wet += wet;
        self.dry += dry;
        s.wet_samples.fetch_add(wet, Relaxed);
        s.dry_samples.fetch_add(dry, Relaxed);
        true
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let s = &self.shared.header().slots[self.slot];
        if s.owner_token.load(Acquire) == self.token {
            s.apo_active.store(0, Relaxed);
            s.owner_pid.store(0, Relaxed);
            s.state.store(SLOT_FREE, Release);
            self.wake.set();
        }
    }
}
