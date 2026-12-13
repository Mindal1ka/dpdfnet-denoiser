//! Opens a shared-mode WASAPI capture stream on an endpoint and reports levels, so the APO can be
//! exercised (and its gain marker measured) without any other app.

use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows_core::HSTRING;

pub struct Opts {
    pub secs: f32,
    pub raw: bool,
    pub comms: bool,
    /// Write the first channel as float32 WAV.
    pub out: Option<String>,
}

pub fn run(endpoint_guid: &str, o: &Opts) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let id = format!("{{0.0.1.00000000}}.{endpoint_guid}");
        let dev = en.GetDevice(&HSTRING::from(&id)).map_err(|e| format!("GetDevice {id}: {e}"))?;
        let client: IAudioClient2 = dev.Activate(CLSCTX_ALL, None).map_err(|e| format!("Activate: {e}"))?;

        if o.raw || o.comms {
            let props = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: if o.comms { AudioCategory_Communications } else { AudioCategory_Other },
                Options: if o.raw { AUDCLNT_STREAMOPTIONS_RAW } else { AUDCLNT_STREAMOPTIONS_NONE },
            };
            client.SetClientProperties(&props).map_err(|e| format!("SetClientProperties (raw={} comms={}): {e}", o.raw, o.comms))?;
        }

        let fmt = client.GetMixFormat().map_err(|e| e.to_string())?;
        let ch = (*fmt).nChannels as usize;
        let bits = (*fmt).wBitsPerSample;
        let rate = (*fmt).nSamplesPerSec;
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, fmt, None)
            .map_err(|e| format!("Initialize: {e}"))?;
        CoTaskMemFree(Some(fmt as *const _));
        let cap: IAudioCaptureClient = client.GetService().map_err(|e| e.to_string())?;

        client.Start().map_err(|e| e.to_string())?;
        let mut rec: Vec<f32> = Vec::new();
        let start = Instant::now();
        let (mut peak, mut sumsq, mut n, mut frames_total, mut silent_pkts, mut pkts) = (0f32, 0f64, 0u64, 0u64, 0u32, 0u32);
        while start.elapsed() < Duration::from_secs_f32(o.secs) {
            std::thread::sleep(Duration::from_millis(10));
            while cap.GetNextPacketSize().unwrap_or(0) > 0 {
                let mut data = core::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                if cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    break;
                }
                pkts += 1;
                if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
                    silent_pkts += 1;
                    if o.out.is_some() {
                        rec.extend(std::iter::repeat_n(0.0, frames as usize));
                    }
                } else if bits == 32 {
                    let s = core::slice::from_raw_parts(data as *const f32, frames as usize * ch);
                    if o.out.is_some() {
                        rec.extend(s.iter().step_by(ch));
                    }
                    for &x in s {
                        peak = peak.max(x.abs());
                        sumsq += (x as f64) * (x as f64);
                    }
                    n += s.len() as u64;
                } else if bits == 16 {
                    let s = core::slice::from_raw_parts(data as *const i16, frames as usize * ch);
                    for &x in s {
                        let x = x as f32 / 32768.0;
                        peak = peak.max(x.abs());
                        sumsq += (x as f64) * (x as f64);
                    }
                    n += s.len() as u64;
                }
                frames_total += frames as u64;
                let _ = cap.ReleaseBuffer(frames);
            }
        }
        let _ = client.Stop();
        let db = |v: f64| if v > 0.0 { 20.0 * v.log10() } else { f64::NEG_INFINITY };
        let rms = if n > 0 { (sumsq / n as f64).sqrt() } else { 0.0 };
        println!(
            "captured {:.1}s {ch}ch {bits}bit {rate}Hz raw={} comms={}: {frames_total} frames, {pkts} packets ({silent_pkts} silent), peak {:.1} dBFS, rms {:.1} dBFS",
            o.secs,
            o.raw,
            o.comms,
            db(peak as f64),
            db(rms)
        );
        if let Some(path) = &o.out {
            let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
            let mut w = hound::WavWriter::create(path, spec).map_err(|e| format!("{path}: {e}"))?;
            for v in rec {
                w.write_sample(v).map_err(|e| e.to_string())?;
            }
            w.finalize().map_err(|e| e.to_string())?;
            println!("wrote {path}");
        }
    }
    Ok(())
}
