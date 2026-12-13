//! Drives the APO DLL in this process against a running engine, at real-time pace, with a WAV file
//! as the microphone. Output is written as a WAV whose sample `p` is the APO output for input `p`.
//!
//!   apo-ctl linktest IN.wav OUT.wav [--frames 480] [--dll PATH] [--fast]

use core::ffi::c_void;
use core::ptr::null_mut;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_core::{GUID, HRESULT, HSTRING, Interface, s};

use crate::CLSID;
use crate::selftest::{MODE_DEFAULT, MockFormat};

type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

pub fn run(dll: &str, wav_in: &str, wav_out: &str, frames: u32, fast: bool) -> Result<(), String> {
    let mut rd = hound::WavReader::open(wav_in).map_err(|e| format!("{wav_in}: {e}"))?;
    let spec = rd.spec();
    if spec.sample_rate != 48_000 || spec.channels != 1 {
        return Err("need 48 kHz mono input".into());
    }
    let x: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => rd.samples::<f32>().map(|s| s.unwrap()).collect(),
        hound::SampleFormat::Int => {
            let k = 1.0 / (1u32 << (spec.bits_per_sample - 1)) as f32;
            rd.samples::<i32>().map(|s| s.unwrap() as f32 * k).collect()
        }
    };
    let n_bufs = x.len().div_ceil(frames as usize) + 20;
    let mut y = Vec::with_capacity(n_bufs * frames as usize);
    unsafe {
        let module: HMODULE = LoadLibraryW(&HSTRING::from(dll)).map_err(|e| format!("LoadLibrary {dll}: {e}"))?;
        let gco: GetClassObject = core::mem::transmute(GetProcAddress(module, s!("DllGetClassObject")).ok_or("no DllGetClassObject")?);
        let mut p = null_mut();
        gco(&CLSID, &IClassFactory::IID, &mut p).ok().map_err(|e| e.to_string())?;
        let cf = IClassFactory::from_raw(p);
        let apo: IAudioProcessingObject = cf.CreateInstance(None).map_err(|e| e.to_string())?;
        let rt: IAudioProcessingObjectRT = apo.cast().map_err(|e| e.to_string())?;
        let cfg: IAudioProcessingObjectConfiguration = apo.cast().map_err(|e| e.to_string())?;
        let mut init: APOInitSystemEffects2 = core::mem::zeroed();
        init.APOInit.cbSize = size_of::<APOInitSystemEffects2>() as u32;
        init.APOInit.clsid = CLSID;
        init.AudioProcessingMode = MODE_DEFAULT;
        apo.Initialize(core::slice::from_raw_parts(&init as *const _ as *const u8, size_of::<APOInitSystemEffects2>())).map_err(|e| e.to_string())?;

        let mono: IAudioMediaType = MockFormat { ch: 1, rate: 48000.0 }.into();
        let mut inbuf = vec![0f32; frames as usize];
        let mut outbuf = vec![0f32; frames as usize];
        let din = APO_CONNECTION_DESCRIPTOR { Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL, pBuffer: inbuf.as_mut_ptr() as usize, u32MaxFrameCount: frames, pFormat: core::mem::ManuallyDrop::new(Some(mono.clone())), u32Signature: 0 };
        let dout = APO_CONNECTION_DESCRIPTOR { Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL, pBuffer: outbuf.as_mut_ptr() as usize, u32MaxFrameCount: frames, pFormat: core::mem::ManuallyDrop::new(Some(mono.clone())), u32Signature: 0 };
        cfg.LockForProcess(&[&din as *const _], &[&dout as *const _]).map_err(|e| format!("LockForProcess: {e}"))?;

        let period = Duration::from_secs_f64(frames as f64 / 48_000.0);
        let t0 = Instant::now();
        let mut worst_call = Duration::ZERO;
        for b in 0..n_bufs {
            let off = b * frames as usize;
            for k in 0..frames as usize {
                inbuf[k] = x.get(off + k).copied().unwrap_or(0.0);
            }
            let cin = APO_CONNECTION_PROPERTY { pBuffer: inbuf.as_ptr() as usize, u32ValidFrameCount: frames, u32BufferFlags: BUFFER_VALID, u32Signature: 0 };
            let mut cout = APO_CONNECTION_PROPERTY { pBuffer: outbuf.as_mut_ptr() as usize, u32ValidFrameCount: 0, u32BufferFlags: BUFFER_INVALID, u32Signature: 0 };
            let t = Instant::now();
            rt.APOProcess(1, &(&cin as *const _), 1, &mut (&mut cout as *mut _));
            worst_call = worst_call.max(t.elapsed());
            y.extend_from_slice(&outbuf);
            if !fast {
                let due = t0 + period * (b as u32 + 1);
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
            }
        }
        cfg.UnlockForProcess().map_err(|e| e.to_string())?;
        let _ = core::mem::ManuallyDrop::into_inner(din.pFormat);
        let _ = core::mem::ManuallyDrop::into_inner(dout.pFormat);
        println!("linktest: {} buffers of {frames}, {:.1} s wall, worst APOProcess {} us", n_bufs, t0.elapsed().as_secs_f64(), worst_call.as_micros());
    }
    let mut w = hound::WavWriter::create(wav_out, hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float })
        .map_err(|e| e.to_string())?;
    for v in y {
        w.write_sample(v).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())?;
    println!("wrote {wav_out}; APO log has the link summary");
    Ok(())
}
