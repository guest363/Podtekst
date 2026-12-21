use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{RealFftPlanner, RealToComplex};

pub struct RealFft {
    forward: Arc<dyn RealToComplex<f32>>,
    spectrum: Vec<Complex32>,
    scratch: Vec<Complex32>,
    power: Vec<f32>,
}

impl RealFft {
    pub fn new(len: usize) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(len);
        let spectrum = forward.make_output_vec();
        let scratch = forward.make_scratch_vec();
        let power = vec![0.0; spectrum.len()];
        Self {
            forward,
            spectrum,
            scratch,
            power,
        }
    }

    pub fn power_spectrum(&mut self, input: &mut [f32]) -> &[f32] {
        self.forward
            .process_with_scratch(input, &mut self.spectrum, &mut self.scratch)
            .expect("realfft: длина входа и план совпадают");
        for (dst, bin) in self.power.iter_mut().zip(&self.spectrum) {
            *dst = bin.norm_sqr();
        }
        &self.power
    }
}

#[cfg(test)]
mod tests {
    use realfft::num_complex::Complex32;

    use super::RealFft;

    fn naive_dft(input: &[f32]) -> Vec<Complex32> {
        let n = input.len();
        (0..n)
            .map(|k| {
                let (mut re, mut im) = (0.0f32, 0.0f32);
                for (t, &x) in input.iter().enumerate() {
                    let ang = -std::f32::consts::TAU * k as f32 * t as f32 / n as f32;
                    re += x * ang.cos();
                    im += x * ang.sin();
                }
                Complex32::new(re, im)
            })
            .collect()
    }

    #[test]
    fn real_fft_matches_naive_dft() {
        let mut seed = 0x2545F4914F6CDD1Du64;
        let signal: Vec<f32> = (0..32)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 11) as f32 / (1u64 << 53) as f32 * 2.0 - 1.0
            })
            .collect();
        let expected = naive_dft(&signal);
        let mut input = signal;
        let mut fft = RealFft::new(input.len());
        let powers = fft.power_spectrum(&mut input);
        assert_eq!(powers.len(), expected.len() / 2 + 1);
        for (bin, want) in powers.iter().zip(&expected) {
            assert!((bin - want.norm_sqr()).abs() < 1e-3, "{bin} vs {want}");
        }
    }
}
