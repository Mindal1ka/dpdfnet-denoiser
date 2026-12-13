//! Inference engine: DPDFNet ONNX model behind `dsp_core::SpectralModel`, run with ONNX Runtime
//! (loaded dynamically from `onnxruntime.dll`).

use std::path::Path;

use dsp_core::SpectralModel;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;

pub use dsp_core::Denoiser;

pub mod host;

pub struct ModelInfo {
    pub profile: String,
    pub sample_rate: u32,
    pub freq_bins: usize,
    pub state_size: usize,
}

pub struct OrtModel {
    session: Session,
    names: [String; 4], // spec in, state in, spec out, state out
    info: ModelInfo,
    init_state: Vec<f32>,
}

static ENV: std::sync::OnceLock<Result<ort::environment::Environment, String>> = std::sync::OnceLock::new();

/// Loads ONNX Runtime from `dll` once per process.
pub fn init_runtime(dll: &Path) -> Result<(), String> {
    ENV.get_or_init(|| {
        ort::init_from(dll)
            .map_err(|e| format!("load {}: {e}", dll.display()))?
            .with_name("denoiser")
            .build()
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map(|_| ())
    .map_err(Clone::clone)
}

fn env() -> Result<&'static ort::environment::Environment, String> {
    ENV.get().ok_or("init_runtime was not called")?.as_ref().map_err(Clone::clone)
}

fn meta_list(v: &str) -> Result<Vec<f32>, String> {
    v.split(',').map(|s| s.trim().parse::<f32>().map_err(|e| format!("bad metadata number '{s}': {e}"))).collect()
}

impl OrtModel {
    pub fn load(path: &Path) -> Result<Self, String> {
        let e = |x: ort::Error| x.to_string();
        let session = Session::builder(env()?)
            .map_err(e)?
            .with_intra_threads(1)
            .map_err(|x| x.to_string())?
            .with_inter_threads(1)
            .map_err(|x| x.to_string())?
            .with_optimization_level(GraphOptimizationLevel::All)
            .map_err(|x| x.to_string())?
            .commit_from_file(path)
            .map_err(|x| format!("load model {}: {x}", path.display()))?;

        let meta = session.metadata().map_err(e)?;
        let get = |k: &str| meta.custom(k).ok_or(format!("model metadata is missing '{k}'"));
        let num = |k: &str| -> Result<usize, String> { get(k)?.trim().parse().map_err(|x| format!("{k}: {x}")) };

        let state_size = num("state_size")?;
        let erb_n = num("erb_norm_state_size")?;
        let spec_n = num("spec_norm_state_size")?;
        let erb_init = meta_list(&get("erb_norm_init")?)?;
        let spec_init = meta_list(&get("spec_norm_init")?)?;
        if erb_init.len() != erb_n || spec_init.len() != spec_n || erb_n + spec_n > state_size {
            return Err("inconsistent state metadata".into());
        }
        let mut init_state = vec![0.0f32; state_size];
        init_state[..erb_n].copy_from_slice(&erb_init);
        init_state[erb_n..erb_n + spec_n].copy_from_slice(&spec_init);

        let info = ModelInfo {
            profile: meta.custom("profile").unwrap_or_default(),
            sample_rate: num("sample_rate")? as u32,
            freq_bins: num("freq_bins")?,
            state_size,
        };
        drop(meta);
        if session.inputs().len() != 2 || session.outputs().len() != 2 {
            return Err("expected a streaming model with inputs (spec, state) and outputs (spec, state)".into());
        }
        let names = [
            session.inputs()[0].name().to_string(),
            session.inputs()[1].name().to_string(),
            session.outputs()[0].name().to_string(),
            session.outputs()[1].name().to_string(),
        ];
        Ok(Self { session, names, info, init_state })
    }

    pub fn info(&self) -> &ModelInfo {
        &self.info
    }
}

impl SpectralModel for OrtModel {
    fn freq_bins(&self) -> usize {
        self.info.freq_bins
    }
    fn state_len(&self) -> usize {
        self.info.state_size
    }
    fn initial_state(&self) -> Vec<f32> {
        self.init_state.clone()
    }

    fn step(&mut self, spec_in: &[f32], state_in: &[f32], spec_out: &mut [f32], state_out: &mut [f32]) -> Result<(), String> {
        let f = self.info.freq_bins;
        let spec = TensorRef::from_array_view(([1usize, 1, f, 2], spec_in)).map_err(|e| e.to_string())?;
        let state = TensorRef::from_array_view(([state_in.len()], state_in)).map_err(|e| e.to_string())?;
        let [n_spec, n_state, o_spec, o_state] = &self.names;
        let out = self
            .session
            .run(ort::inputs![n_spec.as_str() => spec, n_state.as_str() => state])
            .map_err(|e| e.to_string())?;
        let (_, s) = out[o_spec.as_str()].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        spec_out.copy_from_slice(s);
        let (_, st) = out[o_state.as_str()].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        state_out.copy_from_slice(st);
        Ok(())
    }
}
