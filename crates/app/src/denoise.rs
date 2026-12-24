//! Takes noise out of a voice, with a neural network (DPDFNet) that runs on this computer.
//! It hears 10 ms at a time, and what it gives back is 10 ms late.

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex, num_complex::Complex32};
use rten::{Model, NodeId, RunOptions, ThreadPool};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;
use std::f64::consts::{FRAC_PI_2, PI};
use std::sync::Arc;

pub const HOP: usize = 480;
const SIZE: usize = 2 * HOP;
const BINS: usize = HOP + 1;

pub struct Filter {
    model: Model,
    ids: [NodeId; 4],
    pool: Arc<ThreadPool>,
    start: Vec<f32>,
    memory: Option<NdTensor<f32, 1>>,
    window: Vec<f32>,
    heard: Vec<f32>,
    said: Vec<f32>,
    there: Arc<dyn RealToComplex<f32>>,
    back: Arc<dyn ComplexToReal<f32>>,
}

impl Filter {
    pub fn new() -> Result<Self, String> {
        #[derive(serde::Deserialize)]
        struct Start {
            state_size: usize,
            erb_norm_state_size: usize,
            erb_norm_init: Vec<f32>,
            spec_norm_init: Vec<f32>,
        }
        let s: Start = serde_json::from_str(include_str!("../dpdfnet/start.json")).map_err(|e| e.to_string())?;
        let mut start = vec![0.; s.state_size];
        start[..s.erb_norm_init.len()].copy_from_slice(&s.erb_norm_init);
        start[s.erb_norm_state_size..][..s.spec_norm_init.len()].copy_from_slice(&s.spec_norm_init);

        let model = Model::load_static_slice(include_bytes!("../dpdfnet/model.onnx")).map_err(|e| e.to_string())?;
        let (&[sound, memory], &[clean, after]) = (model.input_ids(), model.output_ids()) else {
            return Err("the model is not the expected one".into());
        };
        // One thread is enough, and it must not wait for a game that uses all the others
        let pool = Arc::new(ThreadPool::with_num_threads(1));
        pool.run(crate::sound::hurry);
        let mut plan = RealFftPlanner::new();
        let mut f = Self {
            ids: [sound, memory, clean, after],
            model,
            pool,
            start,
            memory: None,
            window: (0..SIZE)
                .map(|i| (FRAC_PI_2 * (PI * (i as f64 + 0.5) / SIZE as f64).sin().powi(2)).sin() as f32)
                .collect(),
            heard: vec![],
            said: vec![],
            there: plan.plan_fft_forward(SIZE),
            back: plan.plan_fft_inverse(SIZE),
        };
        f.reset();
        Ok(f)
    }

    pub fn reset(&mut self) {
        self.memory = Some(NdTensor::from_data([self.start.len()], self.start.clone()));
        self.heard = vec![0.; SIZE];
        self.said = vec![0.; SIZE];
    }

    /// Replaces 10 ms of sound with clean sound, from 10 ms earlier.
    pub fn clean(&mut self, sound: &mut [f32]) -> Result<(), String> {
        self.heard.copy_within(HOP.., 0);
        self.heard[HOP..].copy_from_slice(sound);
        let mut now: Vec<f32> = self.heard.iter().zip(&self.window).map(|(s, w)| s * w).collect();
        let mut tones = vec![Complex32::default(); BINS];
        self.there.process(&mut now, &mut tones).map_err(|e| e.to_string())?;

        let input = NdTensor::from_data(
            [1, 1, BINS, 2],
            tones.iter().flat_map(|c| [c.re, c.im]).collect::<Vec<_>>(),
        );
        let memory = self.memory.take().ok_or("the noise filter has stopped")?;
        let [a, b, c, d] = self.ids;
        let how = RunOptions::default().with_thread_pool(Some(self.pool.clone()));
        let out = self
            .model
            .run(vec![(a, input.into()), (b, memory.into())], &[c, d], Some(how))
            .map_err(|e| e.to_string())?;
        let mut out = out.into_iter();
        let (Some(clean), Some(memory)) = (out.next(), out.next()) else {
            return Err("the noise filter gave nothing".into());
        };
        let clean: NdTensor<f32, 4> = clean.try_into().map_err(|_| "the noise filter gave something else")?;
        self.memory = Some(memory.try_into().map_err(|_| "the noise filter gave something else")?);

        for (t, c) in tones.iter_mut().zip(clean.to_vec().chunks_exact(2)) {
            *t = Complex32::new(c[0], c[1]);
        }
        // These two have no phase, and the way back insists on it
        (tones[0].im, tones[BINS - 1].im) = (0., 0.);
        self.back.process(&mut tones, &mut now).map_err(|e| e.to_string())?;
        self.said.copy_within(HOP.., 0);
        self.said[HOP..].fill(0.);
        for ((s, n), w) in self.said.iter_mut().zip(&now).zip(&self.window) {
            *s += n * w / SIZE as f32;
        }
        if self.said.iter().any(|s| !s.is_finite()) {
            return Err("the noise filter gave a sound that is not one".into());
        }
        sound.copy_from_slice(&self.said[..HOP]);
        Ok(())
    }
}
