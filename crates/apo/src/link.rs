//! APO side of the shared-memory link to the engine.
//!
//! Output for stream position `p` is `y[p - delay]` from the engine when it is there in time,
//! otherwise the APO's own copy of the input delayed by `delay + MODEL_LAG` (the same content time),
//! so dropping in and out of the engine never shifts the audio in time.

use core::sync::atomic::Ordering::*;

use ipc::os::{Event, Shared};
use ipc::{ENGINE_HOP_LAG, ENGINE_TIMEOUT_MS, HOP, MODEL_LAG, RING, SLOT_CLAIMED, SLOT_FREE, Slot, now_ms};

const HIST: usize = 8192;
/// Dry→wet fade when the engine output (re)appears, so the switch does not click.
const FADE_IN: f32 = 1.0 / 960.0;
const HIST_MASK: u64 = HIST as u64 - 1;

pub struct Link {
    shared: Shared,
    wake: Event,
    slot: usize,
    session: u32,
    pub delay: u64,
    pos: u64,
    hist: Vec<f32>,
    /// Wet share of the output, 0..1, ramps up by FADE_IN per wet sample, drops to 0 on a dry one.
    g: f32,
    mono_in: Vec<f32>,
    pub mono_out: Vec<f32>,
    pub wet: u64,
    pub dry: u64,
    pub underruns: u64,
}

impl Link {
    pub fn connect(channels: u32, max_frames: usize, margin: usize) -> Result<Link, String> {
        let shared = Shared::open().map_err(|e| format!("no engine section ({e})"))?;
        let h = shared.header();
        if !h.is_valid() {
            return Err("engine section has a different version".into());
        }
        let age = now_ms().saturating_sub(h.engine_heartbeat_ms.load(Acquire));
        if age > ENGINE_TIMEOUT_MS {
            return Err(format!("engine not running (heartbeat {age} ms old)"));
        }
        let wake = Event::open().map_err(|e| format!("no wake event ({e})"))?;
        if 2 * max_frames + 2 * HOP + margin + MODEL_LAG > HIST {
            return Err(format!("buffer too large for history ({max_frames} frames)"));
        }
        for (i, s) in h.slots.iter().enumerate() {
            if s.state.compare_exchange(SLOT_FREE, SLOT_CLAIMED, AcqRel, Relaxed).is_ok() {
                s.owner_pid.store(std::process::id(), Relaxed);
                s.channels.store(channels, Relaxed);
                s.in_write.store(0, Release);
                s.wet_samples.store(0, Relaxed);
                s.dry_samples.store(0, Relaxed);
                s.underrun_calls.store(0, Relaxed);
                s.apo_heartbeat_ms.store(now_ms(), Release);
                let session = s.session.fetch_add(1, AcqRel).wrapping_add(1);
                wake.set();
                return Ok(Link {
                    shared,
                    wake,
                    slot: i,
                    session,
                    // Data written in one call is processed by the engine before the next call, so
                    // a buffer of whole hops needs one buffer of delay; other sizes need up to one
                    // more hop for the partial hop the engine cannot process yet. `margin` absorbs
                    // engine scheduling jitter.
                    delay: (max_frames + if max_frames % HOP == 0 { 0 } else { HOP - 1 } + ENGINE_HOP_LAG + margin) as u64,
                    pos: 0,
                    hist: vec![0.0; HIST],
                    g: 0.0,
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
    /// Leaves the mono result in `mono_out[..n]`. No allocation, no locks, no blocking.
    pub unsafe fn process(&mut self, input: *const f32, ch: usize, n: usize) {
        let h = self.shared.header();
        let s: &Slot = &h.slots[self.slot];
        let n = n.min(self.mono_in.len());

        // input → mono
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
        self.wake.set();
        self.pos = p0 + n as u64;

        // output
        let alive = now.saturating_sub(h.engine_heartbeat_ms.load(Acquire)) <= ENGINE_TIMEOUT_MS
            && s.engine_session.load(Acquire) == self.session;
        let ow = if alive { s.out_write.load(Acquire) } else { 0 };
        let (mut wet, mut dry) = (0u64, 0u64);
        for k in 0..n {
            let j = p0 as i64 + k as i64 - self.delay as i64;
            let jd = j - MODEL_LAG as i64;
            let d = if jd >= 0 { self.hist[(jd as u64 & HIST_MASK) as usize] } else { 0.0 };
            self.mono_out[k] = if j < 0 {
                0.0
            } else if alive && (j as u64) < ow && ow - (j as u64) < RING as u64 {
                wet += 1;
                let w = unsafe { Slot::ring_get(&s.out_ring, j as u64) };
                if self.g < 1.0 {
                    self.g = (self.g + FADE_IN).min(1.0);
                    d + self.g * (w - d)
                } else {
                    w
                }
            } else {
                dry += 1;
                self.g = 0.0;
                d
            };
        }
        if alive && dry > 0 {
            self.underruns += 1;
            s.underrun_calls.fetch_add(1, Relaxed);
        }
        self.wet += wet;
        self.dry += dry;
        s.wet_samples.fetch_add(wet, Relaxed);
        s.dry_samples.fetch_add(dry, Relaxed);
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let s = &self.shared.header().slots[self.slot];
        s.owner_pid.store(0, Relaxed);
        s.state.store(SLOT_FREE, Release);
        self.wake.set();
    }
}
