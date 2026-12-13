//! Runs the denoising engine on its own thread inside the tray app, and finds its files.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use engine::host::{EngineState, HostCtl, HostOpts, Policy, run};

pub struct Engine {
    ctl: Arc<HostCtl>,
    thread: Option<JoinHandle<()>>,
}

pub fn model_file(model: &str) -> &'static str {
    match model {
        "dpdfnet8" => "dpdfnet8_48khz_hr.onnx",
        _ => "dpdfnet2_48khz_hr.onnx",
    }
}

/// Folders to look in, in order: next to the exe, then the repository root for dev builds
/// (`target\release\..\..`).
fn search_dirs() -> Vec<PathBuf> {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut v = vec![dir.clone()];
    if let Some(root) = dir.parent().and_then(Path::parent) {
        v.push(root.to_path_buf());
    }
    v
}

pub fn find_model(model: &str) -> Option<PathBuf> {
    let f = model_file(model);
    search_dirs().into_iter().map(|d| d.join("models").join(f)).find(|p| p.exists())
}

pub fn find_ort() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("DPDF_ORT").map(PathBuf::from).filter(|p| p.exists()) {
        return Some(p);
    }
    search_dirs().into_iter().map(|d| d.join("onnxruntime.dll")).find(|p| p.exists())
}

impl Engine {
    pub fn stopped() -> Self {
        let ctl = Arc::new(HostCtl::default());
        *ctl.state.lock().unwrap() = EngineState::Stopped;
        Self { ctl, thread: None }
    }

    pub fn start(model: &str, mix: f32, policy: Policy) -> Self {
        let ctl = Arc::new(HostCtl::default());
        let paths = (|| -> Result<PathBuf, String> {
            let ort = find_ort().ok_or("onnxruntime.dll not found (put it next to the app or set DPDF_ORT)")?;
            engine::init_runtime(&ort)?;
            find_model(model).ok_or_else(|| format!("model {} not found in a models folder next to the app", model_file(model)))
        })();
        let model_path = match paths {
            Ok(p) => p,
            Err(e) => {
                *ctl.state.lock().unwrap() = EngineState::Failed(e);
                return Self { ctl, thread: None };
            }
        };
        let c = ctl.clone();
        let thread = std::thread::Builder::new()
            .name("denoiser-engine".into())
            .spawn(move || {
                let opts = HostOpts { model: model_path, mix, policy: Some(policy), duration: None, log_every: None };
                let _ = run(&opts, &c);
            })
            .ok();
        Self { ctl, thread }
    }

    pub fn state(&self) -> EngineState {
        self.ctl.state.lock().unwrap().clone()
    }

    pub fn stop(&mut self) {
        self.ctl.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}
