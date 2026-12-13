//! Engine host: owns the shared section, serves every claimed slot with its own denoiser.

use std::path::PathBuf;
use std::sync::atomic::Ordering::*;
use std::time::{Duration, Instant};

use ipc::os::{Event, Shared};
use ipc::{HOP, RING, SLOT_CLAIMED, SLOT_FREE, SLOTS, Slot, now_ms};
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, GetCurrentProcessId, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    WaitForSingleObject,
};
use windows_core::w;

use crate::{Denoiser, OrtModel};

pub struct HostOpts {
    pub model: PathBuf,
    pub mix: f32,
    pub duration: Option<Duration>,
    pub log_every: Duration,
}

struct Chan {
    den: Denoiser<OrtModel>,
    session: u32,
    in_read: u64,
    out_pos: u64,
    hop_in: Vec<f32>,
    hop_out: Vec<f32>,
}

pub fn run(opts: &HostOpts) -> Result<(), String> {
    let shared = Shared::create().map_err(|e| format!("create shared section {}: {e}", ipc::object_name("")))?;
    let wake = Event::create().map_err(|e| format!("create wake event: {e}"))?;
    let h = shared.header();
    h.engine_pid.store(unsafe { GetCurrentProcessId() }, Release);
    for s in &h.slots {
        s.mix_bits.store(opts.mix.to_bits(), Relaxed);
    }
    unsafe {
        let mut task = 0u32;
        if AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task).is_err() {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        }
    }
    println!("engine up: section {} ({} KiB), {} slots, model {}", ipc::object_name(""), size_of::<ipc::Header>() / 1024, SLOTS, opts.model.display());

    let mut chans: Vec<Option<Chan>> = (0..SLOTS).map(|_| None).collect();
    let start = Instant::now();
    let mut next_log = Instant::now() + opts.log_every;
    let mut period_max_us = [0u32; SLOTS];
    let mut period_hops = [0u64; SLOTS];

    loop {
        h.engine_heartbeat_ms.store(now_ms(), Release);
        unsafe {
            let _ = WaitForSingleObject(wake.0, 2) == WAIT_OBJECT_0;
        }
        h.engine_heartbeat_ms.store(now_ms(), Release);

        for (i, s) in h.slots.iter().enumerate() {
            if s.state.load(Acquire) != SLOT_CLAIMED {
                if chans[i].take().is_some() {
                    println!("slot {i}: released");
                }
                continue;
            }
            if now_ms().saturating_sub(s.apo_heartbeat_ms.load(Acquire)) > ipc::APO_TIMEOUT_MS {
                println!("slot {i}: APO heartbeat lost, reclaiming");
                s.state.store(SLOT_FREE, Release);
                chans[i] = None;
                continue;
            }
            if chans[i].is_none() {
                let t = Instant::now();
                let model = OrtModel::load(&opts.model)?;
                let den = Denoiser::new(model);
                println!("slot {i}: claimed by pid {}, {} ch; model loaded in {:.0} ms", s.owner_pid.load(Relaxed), s.channels.load(Relaxed), t.elapsed().as_secs_f64() * 1e3);
                chans[i] = Some(Chan { den, session: 0, in_read: 0, out_pos: 0, hop_in: vec![0.0; HOP], hop_out: vec![0.0; HOP] });
            }
            let c = chans[i].as_mut().unwrap();
            serve(i, s, c, &mut period_max_us[i], &mut period_hops[i])?;
        }

        if Instant::now() >= next_log {
            next_log += opts.log_every;
            for (i, s) in h.slots.iter().enumerate() {
                if chans[i].is_some() {
                    let (wet, dry) = (s.wet_samples.load(Relaxed), s.dry_samples.load(Relaxed));
                    println!(
                        "slot {i}: {} hops/{}s, max {} us/hop | APO wet {:.1}% ({} dry samples, {} underrun calls) | overruns {}",
                        period_hops[i],
                        opts.log_every.as_secs(),
                        period_max_us[i],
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
        if opts.duration.is_some_and(|d| start.elapsed() >= d) {
            break;
        }
    }
    // Tell APOs right away that wet output stops (they fall back to delayed dry).
    h.engine_heartbeat_ms.store(0, Release);
    println!("engine stopped after {:.0} s", start.elapsed().as_secs_f64());
    Ok(())
}

fn serve(i: usize, s: &Slot, c: &mut Chan, max_us: &mut u32, hops: &mut u64) -> Result<(), String> {
    let session = s.session.load(Acquire);
    if session != c.session {
        c.den.reset();
        c.session = session;
        c.in_read = 0;
        c.out_pos = 0;
        s.out_write.store(0, Release);
        s.engine_session.store(session, Release);
        println!("slot {i}: session {session} started");
    }
    let in_write = s.in_write.load(Acquire);
    if in_write < c.in_read || in_write - c.in_read > (RING - HOP) as u64 {
        // fell behind (or the APO restarted without a new session): resync to "now"
        s.overruns.fetch_add(1, Relaxed);
        c.den.reset();
        c.in_read = in_write;
        c.out_pos = in_write;
        s.out_write.store(in_write, Release);
    }
    c.den.set_mix(s.mix());
    while in_write - c.in_read >= HOP as u64 {
        unsafe { Slot::ring_read(&s.in_ring, c.in_read, &mut c.hop_in) };
        let t = Instant::now();
        let produced = c.den.process_hop(&c.hop_in, &mut c.hop_out)?;
        let us = t.elapsed().as_micros() as u32;
        *max_us = (*max_us).max(us);
        s.engine_max_us.fetch_max(us, Relaxed);
        *hops += 1;
        s.hops.fetch_add(1, Relaxed);
        if produced {
            unsafe { Slot::ring_write(&s.out_ring, c.out_pos, &c.hop_out) };
            c.out_pos += HOP as u64;
            s.out_write.store(c.out_pos, Release);
        }
        c.in_read += HOP as u64;
    }
    Ok(())
}
