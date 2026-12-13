//! Streaming DSP around a DPDFNet-style spectral model.
//!
//! Mirrors `dpdfnet.StreamEnhancer` (Ceva reference, 48 kHz path, no resampling):
//! causal STFT with a Vorbis window, 50 % overlap, one model call per hop,
//! `irfft · window` and overlap-add. The Vorbis window is power-complementary at 50 %
//! overlap (w[n]² + w[n+hop]² = 1), so no extra normalisation is needed.
//!
//! Everything is allocated up front; `Denoiser::process_hop` does not allocate.

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// Vorbis power-complementary window, computed in f64 like the numpy reference.
pub fn vorbis_window(len: usize) -> Vec<f32> {
    let half = len as f64 / 2.0;
    (0..len)
        .map(|i| {
            let s = (0.5 * std::f64::consts::PI * (i as f64 + 0.5) / half).sin();
            (0.5 * std::f64::consts::PI * s * s).sin() as f32
        })
        .collect()
}

/// The neural part: one spectral frame in, one out, with an opaque recurrent state.
pub trait SpectralModel {
    /// Number of frequency bins F; spectra are interleaved re/im, length 2·F.
    fn freq_bins(&self) -> usize;
    fn state_len(&self) -> usize;
    fn initial_state(&self) -> Vec<f32>;
    fn step(&mut self, spec_in: &[f32], state_in: &[f32], spec_out: &mut [f32], state_out: &mut [f32]) -> Result<(), String>;
}

pub struct Denoiser<M: SpectralModel> {
    model: M,
    win: usize,
    hop: usize,
    window: Vec<f32>,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    fwd_scratch: Vec<Complex32>,
    inv_scratch: Vec<Complex32>,

    in_buf: Vec<f32>, // last `win` input samples
    in_fill: usize,   // valid samples in in_buf (reference waits for a full first window)
    frame: Vec<f32>,
    spec: Vec<Complex32>,
    spec_ri: Vec<f32>,
    spec_ri_out: Vec<f32>,
    ola: Vec<f32>,

    state: Vec<f32>,
    state_next: Vec<f32>,
    /// 0 = bypass (dry), 1 = fully enhanced.
    mix: f32,
}

impl<M: SpectralModel> Denoiser<M> {
    pub fn new(model: M) -> Self {
        let f = model.freq_bins();
        let win = (f - 1) * 2;
        let hop = win / 2;
        let mut planner = RealFftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(win);
        let inv = planner.plan_fft_inverse(win);
        let state = model.initial_state();
        assert_eq!(state.len(), model.state_len(), "initial state length");
        Self {
            fwd_scratch: fwd.make_scratch_vec(),
            inv_scratch: inv.make_scratch_vec(),
            fwd,
            inv,
            win,
            hop,
            window: vorbis_window(win),
            in_buf: vec![0.0; win],
            in_fill: 0,
            frame: vec![0.0; win],
            spec: vec![Complex32::default(); f],
            spec_ri: vec![0.0; 2 * f],
            spec_ri_out: vec![0.0; 2 * f],
            ola: vec![0.0; win],
            state_next: vec![0.0; state.len()],
            state,
            mix: 1.0,
            model,
        }
    }

    pub fn hop(&self) -> usize {
        self.hop
    }
    pub fn win(&self) -> usize {
        self.win
    }
    pub fn set_mix(&mut self, mix: f32) {
        self.mix = mix.clamp(0.0, 1.0);
    }

    /// Clears the recurrent state and all buffers (new, unrelated stream).
    pub fn reset(&mut self) {
        self.state = self.model.initial_state();
        self.in_buf.fill(0.0);
        self.in_fill = 0;
        self.ola.fill(0.0);
    }

    /// Feeds exactly one hop of mono samples. Returns `Ok(true)` and fills `output` with one hop of
    /// enhanced audio once the first full window has been seen (like the reference, which emits
    /// nothing for the first hop); `Ok(false)` before that, with `output` zeroed.
    pub fn process_hop(&mut self, input: &[f32], output: &mut [f32]) -> Result<bool, String> {
        let (win, hop) = (self.win, self.hop);
        assert_eq!(input.len(), hop);
        assert_eq!(output.len(), hop);

        self.in_buf.copy_within(hop.., 0);
        self.in_buf[win - hop..].copy_from_slice(input);
        self.in_fill = (self.in_fill + hop).min(win);
        if self.in_fill < win {
            output.fill(0.0);
            return Ok(false);
        }

        // analysis
        for ((f, x), w) in self.frame.iter_mut().zip(&self.in_buf).zip(&self.window) {
            *f = x * w;
        }
        self.fwd
            .process_with_scratch(&mut self.frame, &mut self.spec, &mut self.fwd_scratch)
            .map_err(|e| e.to_string())?;
        for (k, c) in self.spec.iter().enumerate() {
            self.spec_ri[2 * k] = c.re;
            self.spec_ri[2 * k + 1] = c.im;
        }

        // model
        self.model.step(&self.spec_ri, &self.state, &mut self.spec_ri_out, &mut self.state_next)?;
        std::mem::swap(&mut self.state, &mut self.state_next);

        if self.mix < 1.0 {
            let m = self.mix;
            for (o, i) in self.spec_ri_out.iter_mut().zip(&self.spec_ri) {
                *o = m * *o + (1.0 - m) * i;
            }
        }

        // synthesis: irfft (numpy scales by 1/N), window, overlap-add
        let n = self.spec.len();
        for (k, c) in self.spec.iter_mut().enumerate() {
            *c = Complex32::new(self.spec_ri_out[2 * k], self.spec_ri_out[2 * k + 1]);
        }
        // a real signal has no imaginary DC / Nyquist part; numpy's irfft ignores them
        self.spec[0].im = 0.0;
        self.spec[n - 1].im = 0.0;
        self.inv
            .process_with_scratch(&mut self.spec, &mut self.frame, &mut self.inv_scratch)
            .map_err(|e| e.to_string())?;
        let scale = 1.0 / win as f32;
        for ((o, x), w) in self.ola.iter_mut().zip(&self.frame).zip(&self.window) {
            *o += x * scale * w;
        }
        output.copy_from_slice(&self.ola[..hop]);
        self.ola.copy_within(hop.., 0);
        self.ola[win - hop..].fill(0.0);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Identity model: output spectrum = input spectrum.
    struct Identity(usize);
    impl SpectralModel for Identity {
        fn freq_bins(&self) -> usize {
            self.0
        }
        fn state_len(&self) -> usize {
            1
        }
        fn initial_state(&self) -> Vec<f32> {
            vec![0.0]
        }
        fn step(&mut self, i: &[f32], _: &[f32], o: &mut [f32], _: &mut [f32]) -> Result<(), String> {
            o.copy_from_slice(i);
            Ok(())
        }
    }

    #[test]
    fn window_is_power_complementary() {
        let w = vorbis_window(960);
        for n in 0..480 {
            assert!((w[n] * w[n] + w[n + 480] * w[n + 480] - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn identity_model_reconstructs_input_with_one_window_latency() {
        let mut d = Denoiser::new(Identity(481));
        let hop = d.hop();
        let x: Vec<f32> = (0..hop * 50).map(|i| ((i as f32) * 0.013).sin() * 0.3 + ((i as f32) * 0.0021).cos() * 0.2).collect();
        let mut y = Vec::new();
        let mut out = vec![0.0; hop];
        for chunk in x.chunks(hop) {
            if d.process_hop(chunk, &mut out).unwrap() {
                y.extend_from_slice(&out);
            }
        }
        // First emitted hop is the half-window ramp-up; from then on y[k] == x[k].
        for k in hop..y.len() {
            assert!((y[k] - x[k]).abs() < 1e-5, "k={k} y={} x={}", y[k], x[k]);
        }
    }
}
