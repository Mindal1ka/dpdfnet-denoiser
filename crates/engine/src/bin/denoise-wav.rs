//! Offline file denoiser using the exact streaming path (hop by hop).
//!
//!   denoise-wav IN.wav OUT.wav --model models/dpdfnet2_48khz_hr.onnx --ort path\to\onnxruntime.dll [--mix 1.0]
//!
//! Input must be 48 kHz (mono, or multichannel averaged to mono). Output is mono float32,
//! same length and alignment as `dpdfnet.StreamEnhancer` + `flush()`.

use std::path::PathBuf;
use std::time::Instant;

use engine::{Denoiser, OrtModel, init_runtime};

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return Err("usage: denoise-wav IN.wav OUT.wav --model MODEL.onnx --ort onnxruntime.dll [--mix 0..1]".into());
    }
    let model_path = PathBuf::from(opt(&args, "--model").ok_or("--model required")?);
    let ort_dll = PathBuf::from(opt(&args, "--ort").ok_or("--ort path to onnxruntime.dll required")?);
    let mix: f32 = opt(&args, "--mix").and_then(|s| s.parse().ok()).unwrap_or(1.0);

    let mut reader = hound::WavReader::open(&args[0]).map_err(|e| format!("{}: {e}", args[0]))?;
    let spec = reader.spec();
    let ch = spec.channels as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>().map_err(|e| e.to_string())?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|s| s.map(|v| v as f32 * scale)).collect::<Result<_, _>>().map_err(|e| e.to_string())?
        }
    };
    let mono: Vec<f32> = samples.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32).collect();

    init_runtime(&ort_dll)?;
    let t_load = Instant::now();
    let model = OrtModel::load(&model_path)?;
    let info = model.info();
    println!(
        "model {} ({}), {} Hz, {} bins, state {} floats, loaded in {:.0} ms",
        model_path.file_name().unwrap().to_string_lossy(),
        info.profile,
        info.sample_rate,
        info.freq_bins,
        info.state_size,
        t_load.elapsed().as_secs_f64() * 1e3
    );
    if spec.sample_rate != info.sample_rate {
        return Err(format!("input is {} Hz, model expects {} Hz (resampling comes later)", spec.sample_rate, info.sample_rate));
    }

    let mut d = Denoiser::new(model);
    d.set_mix(mix);
    let hop = d.hop();
    let n = mono.len();
    let mut padded = mono.clone();
    padded.resize(n.div_ceil(hop) * hop + hop, 0.0); // whole hops + one flush hop

    let mut out = Vec::with_capacity(padded.len());
    let mut buf = vec![0.0; hop];
    let mut times = Vec::with_capacity(padded.len() / hop);
    for chunk in padded.chunks(hop) {
        let t = Instant::now();
        let produced = d.process_hop(chunk, &mut buf)?;
        times.push(t.elapsed().as_secs_f64());
        if produced {
            out.extend_from_slice(&buf);
        }
    }
    out.truncate(n);

    let total: f64 = times.iter().sum();
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| times[((times.len() - 1) as f64 * p) as usize] * 1e3;
    let audio_s = n as f64 / spec.sample_rate as f64;
    println!(
        "{:.2} s audio, {} hops: RTF {:.3} (1 thread), per hop mean {:.3} ms, p50 {:.3}, p99 {:.3}, max {:.3} ms (budget {:.1} ms)",
        audio_s,
        times.len(),
        total / audio_s,
        total / times.len() as f64 * 1e3,
        pct(0.5),
        pct(0.99),
        pct(1.0),
        hop as f64 / spec.sample_rate as f64 * 1e3
    );

    let wspec = hound::WavSpec { channels: 1, sample_rate: spec.sample_rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(&args[1], wspec).map_err(|e| e.to_string())?;
    for s in &out {
        w.write_sample(*s).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())?;
    println!("wrote {}", args[1]);
    Ok(())
}
