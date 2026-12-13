//! Engine host: attaches to the shared section, serves every claimed slot with its own denoiser.
//! Runs on the calling thread until `ctl.stop` is set (or the optional duration passes).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::{Duration, Instant};

use ipc::os::{Event, Shared};
use ipc::{HOP, RING, SLOT_FREE, SLOTS, Slot, now_ms};
use windows::Win32::System::Threading::{AvSetMmThreadCharacteristicsW, GetCurrentProcessId, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL, WaitForSingleObject};
use windows_core::w;

use crate::{Denoiser, OrtModel};

/// Per-microphone settings: endpoint id ("{guid}", lower case; "" if unknown) → (enabled, mix).
/// Called often from the engine thread: keep it cheap and non-blocking.
pub type Policy = Arc<dyn Fn(&str) -> (bool, f32) + Send + Sync>;

pub struct HostOpts {
    pub model: PathBuf,
    /// Default enhanced share for streams the policy does not cover.
    pub mix: f32,
    pub policy: Option<Policy>,
    pub duration: Option<Duration>,
    /// Print per-slot stats this often (None = quiet).
    pub log_every: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EngineState {
    Starting,
    /// No APO has created the section yet and we may not create it in `Global\` ourselves.
    WaitingForAudio,
    Running,
    Stopped,
    Failed(String),
}

pub struct HostCtl {
    pub stop: AtomicBool,
    pub state: Mutex<EngineState>,
}

impl Default for HostCtl {
    fn default() -> Self {
        Self { stop: AtomicBool::new(false), state: Mutex::new(EngineState::Starting) }
    }
}

impl HostCtl {
    fn set(&self, s: EngineState) {
        *self.state.lock().unwrap() = s;
    }
}

struct Chan {
    token: u64,
    endpoint: String,
    disabled: bool,
    /// skipped input while switched off; the model must restart before serving again
    stale: bool,
    acc_us: u64,
    acc_peak: u32,
    window: Instant,
    den: Denoiser<OrtModel>,
    session: u32,
    in_read: u64,
    out_pos: u64,
    hop_in: Vec<f32>,
    hop_out: Vec<f32>,
}

macro_rules! say {
    ($opts:expr, $($t:tt)*) => { if $opts.log_every.is_some() { println!($($t)*); } };
}

/// Runs until stopped. The outcome is also recorded in `ctl.state`.
pub fn run(opts: &HostOpts, ctl: &HostCtl) -> Result<(), String> {
    let r = run_inner(opts, ctl);
    ctl.set(match &r {
        Ok(()) => EngineState::Stopped,
        Err(e) => EngineState::Failed(e.clone()),
    });
    r
}

fn run_inner(opts: &HostOpts, ctl: &HostCtl) -> Result<(), String> {
    ctl.set(EngineState::Starting);
    // Load once up front so a bad model/runtime fails fast.
    let t = Instant::now();
    drop(OrtModel::load(&opts.model)?);
    say!(opts, "model {} loads in {:.0} ms", opts.model.display(), t.elapsed().as_secs_f64() * 1e3);
    let start = Instant::now();
    let done = |ctl: &HostCtl| ctl.stop.load(Relaxed) || opts.duration.is_some_and(|d| start.elapsed() >= d);

    let shared = loop {
        match Shared::open_or_create() {
            Ok(s) => break s,
            Err(_) => {
                ctl.set(EngineState::WaitingForAudio);
                if done(ctl) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    };
    let wake = Event::open_or_create().map_err(|e| format!("wake event: {e}"))?;
    let h = shared.header();
    if !h.is_valid() {
        return Err(format!("shared section {} has another protocol version", ipc::object_name("")));
    }
    h.engine_pid.store(unsafe { GetCurrentProcessId() }, Release);
    h.mix_bits.store(opts.mix.to_bits(), Relaxed);
    unsafe {
        let mut task = 0u32;
        if AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task).is_err() {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        }
    }
    say!(opts, "engine up: section {} ({}), {} slots", ipc::object_name(""), if shared.created { "created" } else { "opened" }, SLOTS);
    ctl.set(EngineState::Running);

    let mut chans: Vec<Option<Chan>> = (0..SLOTS).map(|_| None).collect();
    let mut next_log = opts.log_every.map(|d| Instant::now() + d);
    let mut period_max_us = [0u32; SLOTS];
    let mut period_hops = [0u64; SLOTS];

    while !done(ctl) {
        h.engine_heartbeat_ms.store(now_ms(), Release);
        let any = chans.iter().any(Option::is_some);
        unsafe {
            let _ = WaitForSingleObject(wake.0, if any { 2 } else { 20 });
        }
        let now = now_ms();
        h.engine_heartbeat_ms.store(now, Release);

        for (i, s) in h.slots.iter().enumerate() {
            let token = s.owner_token.load(Acquire);
            if !s.is_live(now) {
                if now.saturating_sub(s.apo_heartbeat_ms.load(Acquire)) > ipc::APO_TIMEOUT_MS
                    && s.state.compare_exchange(ipc::SLOT_CLAIMED, SLOT_FREE, AcqRel, Relaxed).is_ok()
                {
                    // audiodg died without unlocking: free the slot for the next stream
                    say!(opts, "slot {i}: APO heartbeat lost, reclaimed");
                }
                if chans[i].take().is_some() {
                    say!(opts, "slot {i}: released");
                }
                continue;
            }
            if chans[i].as_ref().is_some_and(|c| c.token != token) {
                chans[i] = None;
            }
            if chans[i].is_none() {
                let t = Instant::now();
                let den = Denoiser::new(OrtModel::load(&opts.model)?);
                say!(opts, "slot {i}: claimed by pid {}, {} ch; model loaded in {:.0} ms", s.owner_pid.load(Relaxed), s.channels.load(Relaxed), t.elapsed().as_secs_f64() * 1e3);
                chans[i] = Some(Chan {
                    token,
                    endpoint: s.endpoint(),
                    disabled: false,
                    stale: false,
                    acc_us: 0,
                    acc_peak: 0,
                    window: Instant::now(),
                    den,
                    session: 0,
                    in_read: 0,
                    out_pos: 0,
                    hop_in: vec![0.0; HOP],
                    hop_out: vec![0.0; HOP],
                });
            }
            let c = chans[i].as_mut().unwrap();
            if let Some(p) = &opts.policy {
                let (enabled, mix) = p(&c.endpoint);
                s.disabled.store(!enabled as u32, Relaxed);
                s.mix_bits.store(mix.clamp(0.0, 1.0).to_bits(), Relaxed);
            }
            c.disabled = s.disabled.load(Relaxed) != 0;
            if c.disabled {
                idle(s, c);
            } else {
                serve(i, s, c, &mut period_max_us[i], &mut period_hops[i], opts)?;
            }
            if c.window.elapsed() >= Duration::from_secs(1) {
                s.load_us.store(c.acc_us.min(u32::MAX as u64) as u32, Relaxed);
                s.peak_us.store(c.acc_peak, Relaxed);
                c.acc_us = 0;
                c.acc_peak = 0;
                c.window = Instant::now();
            }
        }

        if let (Some(at), Some(every)) = (next_log, opts.log_every) {
            if Instant::now() >= at {
                next_log = Some(at + every);
                for (i, s) in h.slots.iter().enumerate() {
                    if chans[i].is_some() {
                        let (wet, dry) = (s.wet_samples.load(Relaxed), s.dry_samples.load(Relaxed));
                        println!(
                            "slot {i}: {} hops/{}s, max {} us/hop | APO {}, wet {:.1}% ({} dry samples, {} underrun calls) | overruns {}",
                            period_hops[i],
                            every.as_secs(),
                            period_max_us[i],
                            if s.apo_active.load(Relaxed) != 0 { "engine path" } else { "passthrough" },
                            100.0 * wet as f64 / (wet + dry).max(1) as f64,
                            dry,
                            s.underrun_calls.load(Relaxed),
                            s.overruns.load(Relaxed)
                        );
                    }
                    period_max_us[i] = 0;
                    period_hops[i] = 0;
                }
            }
        }
    }
    // Tell APOs right away that the engine is gone (they bridge, then fade to passthrough).
    h.engine_heartbeat_ms.store(0, Release);
    say!(opts, "engine stopped after {:.0} s", start.elapsed().as_secs_f64());
    Ok(())
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

/// A stream switched off in the app: the APO passes it through. Keep its level meters alive and
/// follow the input, so switching back on starts cleanly at "now" instead of as an overrun.
fn idle(s: &Slot, c: &mut Chan) {
    let session = s.session.load(Acquire);
    let in_write = s.in_write.load(Acquire);
    if session != c.session {
        // a stream that starts switched off: adopt it at "now"
        c.session = session;
        c.in_read = in_write - in_write % HOP as u64;
        c.stale = true;
        s.out_valid_from.store(c.in_read, Release);
        s.out_write.store(c.in_read, Release);
        s.engine_session.store(session, Release);
        return;
    }
    if in_write < c.in_read + HOP as u64 {
        if in_write < c.in_read {
            c.in_read = in_write - in_write % HOP as u64;
        }
        return;
    }
    let at = in_write - in_write % HOP as u64;
    unsafe { Slot::ring_read(&s.in_ring, at - HOP as u64, &mut c.hop_in) };
    let r = rms(&c.hop_in).to_bits();
    s.in_rms_bits.store(r, Relaxed);
    s.out_rms_bits.store(r, Relaxed);
    c.in_read = at;
    c.stale = true;
}

fn serve(i: usize, s: &Slot, c: &mut Chan, max_us: &mut u32, hops: &mut u64, opts: &HostOpts) -> Result<(), String> {
    let session = s.session.load(Acquire);
    if session != c.session {
        c.den.reset();
        c.session = session;
        c.in_read = 0;
        c.out_pos = 0;
        s.out_valid_from.store(0, Release);
        s.out_write.store(0, Release);
        s.engine_session.store(session, Release);
        say!(opts, "slot {i}: session {session} started");
    }
    let in_write = s.in_write.load(Acquire);
    if c.stale {
        // back from being switched off: fresh model state, output valid from here on
        c.stale = false;
        c.den.reset();
        c.in_read = c.in_read.min(in_write - in_write % HOP as u64);
        c.out_pos = c.in_read;
        s.out_valid_from.store(c.in_read, Release);
        s.out_write.store(c.in_read, Release);
    }
    if in_write < c.in_read || in_write - c.in_read > (RING - HOP) as u64 {
        // Fell behind, or joined a stream that was already running: resync to "now", hop-aligned.
        // Output index keeps meaning "same index as the input", see the ipc docs.
        if c.in_read != 0 {
            s.overruns.fetch_add(1, Relaxed);
        }
        c.den.reset();
        let at = in_write - in_write % HOP as u64;
        c.in_read = at;
        c.out_pos = at;
        s.out_valid_from.store(at, Release);
        s.out_write.store(at, Release);
    }
    c.den.set_mix(s.mix());
    while in_write - c.in_read >= HOP as u64 {
        unsafe { Slot::ring_read(&s.in_ring, c.in_read, &mut c.hop_in) };
        let t = Instant::now();
        let produced = c.den.process_hop(&c.hop_in, &mut c.hop_out)?;
        let us = t.elapsed().as_micros() as u32;
        *max_us = (*max_us).max(us);
        c.acc_us += us as u64;
        c.acc_peak = c.acc_peak.max(us);
        *hops += 1;
        s.hops.fetch_add(1, Relaxed);
        s.in_rms_bits.store(rms(&c.hop_in).to_bits(), Relaxed);
        if produced {
            s.out_rms_bits.store(rms(&c.hop_out).to_bits(), Relaxed);
            unsafe { Slot::ring_write(&s.out_ring, c.out_pos, &c.hop_out) };
            c.out_pos += HOP as u64;
            s.out_write.store(c.out_pos, Release);
        }
        c.in_read += HOP as u64;
    }
    Ok(())
}
