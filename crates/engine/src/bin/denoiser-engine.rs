//! denoiser-engine — serves APO instances over shared memory.
//!
//!   denoiser-engine --model models\dpdfnet2_48khz_hr.onnx --ort onnxruntime.dll [--mix 1.0] [--seconds N] [--log-every 5]
//!
//! Attaches to the `Global\` section the APO creates when a stream starts (no elevation needed);
//! elevated, it can also create the section first. `DPDF_IPC_NAMESPACE=Local` is for in-process tests.

use std::path::PathBuf;
use std::time::Duration;

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = (|| -> Result<(), String> {
        let ort = PathBuf::from(opt(&args, "--ort").ok_or("--ort path to onnxruntime.dll required")?);
        engine::init_runtime(&ort)?;
        let opts = engine::host::HostOpts {
            model: PathBuf::from(opt(&args, "--model").ok_or("--model required")?),
            mix: opt(&args, "--mix").and_then(|s| s.parse().ok()).unwrap_or(1.0),
            policy: None,
            duration: opt(&args, "--seconds").and_then(|s| s.parse().ok()).map(Duration::from_secs_f64),
            log_every: Some(Duration::from_secs(opt(&args, "--log-every").and_then(|s| s.parse().ok()).unwrap_or(5))),
        };
        engine::host::run(&opts, &engine::host::HostCtl::default())
    })();
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
