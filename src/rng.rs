use std::sync::{Arc, Mutex};

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

/// Thread-safe deterministic PRNG backed by `ChaCha8Rng`.
///
/// Cloning shares the same underlying generator state so concurrent requests
/// draw from one reproducible sequence.
#[derive(Clone, Debug)]
pub struct DeterministicRng(Arc<Mutex<ChaCha8Rng>>);

impl DeterministicRng {
    pub fn new(seed: u64) -> Self {
        Self(Arc::new(Mutex::new(ChaCha8Rng::seed_from_u64(seed))))
    }

    /// Creates an RNG from an optional seed, generating a random `u64` when `None`
    /// and returning the resolved seed so it can be logged for replay.
    pub fn from_optional_seed(seed: Option<u64>) -> (Self, u64) {
        let resolved = seed.unwrap_or_else(rand::random);
        (Self::new(resolved), resolved)
    }

    /// Draws whether a rule with the given probability triggers.
    ///
    /// Strictly returns `false` for `p <= 0.0` and `true` for `p >= 1.0` without
    /// consuming unnecessary entropy.
    pub fn roll(&self, probability: f64) -> bool {
        if probability <= 0.0 {
            return false;
        }
        if probability >= 1.0 {
            return true;
        }
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sample: f64 = guard.gen();
        sample < probability
    }

    /// Replaces the underlying generator state using `seed`.
    pub fn reseed(&self, seed: u64) {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = ChaCha8Rng::seed_from_u64(seed);
    }

    /// Generates an inclusive integer in `[min, max]`.
    pub fn gen_range_u64(&self, min: u64, max: u64) -> u64 {
        if min >= max {
            return min;
        }
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.gen_range(min..=max)
    }

    /// Draws a standard normal sample N(0, 1) deterministically using Box-Muller.
    pub fn gen_standard_normal(&self) -> f64 {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let u1 = (1.0 - guard.gen::<f64>()).max(f64::MIN_POSITIVE);
        let u2: f64 = guard.gen();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// Samples a delay in milliseconds from a normal distribution clamped to `[min_ms, max_ms]`.
    pub fn gen_normal_ms(
        &self,
        mean_ms: f64,
        std_dev_ms: f64,
        min_ms: Option<u64>,
        max_ms: Option<u64>,
    ) -> u64 {
        let z = if std_dev_ms <= 0.0 {
            0.0
        } else {
            self.gen_standard_normal()
        };
        let raw = (mean_ms + std_dev_ms * z).max(0.0).round();
        clamp_delay_ms(raw, min_ms, max_ms)
    }

    /// Samples a delay in milliseconds from a log-normal distribution parameterized by `median_ms`
    /// and log-space standard deviation `sigma`, clamped to `[min_ms, max_ms]`.
    pub fn gen_log_normal_ms(
        &self,
        median_ms: f64,
        sigma: f64,
        min_ms: Option<u64>,
        max_ms: Option<u64>,
    ) -> u64 {
        let z = if sigma <= 0.0 {
            0.0
        } else {
            self.gen_standard_normal()
        };
        let mu = median_ms.max(f64::MIN_POSITIVE).ln();
        let raw = (mu + sigma * z).exp().round();
        clamp_delay_ms(raw, min_ms, max_ms)
    }

    /// Samples a bimodal P99 spike delay: `base_ms` most of the time, or `spike_ms` with
    /// probability `spike_rate`, plus symmetric uniform jitter up to `jitter_ms`.
    pub fn gen_p99_spike_ms(
        &self,
        base_ms: u64,
        spike_ms: u64,
        spike_rate: f64,
        jitter_ms: u64,
    ) -> u64 {
        let target = if self.roll(spike_rate) {
            spike_ms
        } else {
            base_ms
        };
        if jitter_ms == 0 {
            return target;
        }
        let offset = self.gen_range_u64(0, jitter_ms.saturating_mul(2));
        target.saturating_add(offset).saturating_sub(jitter_ms)
    }
}

fn clamp_delay_ms(raw: f64, min_ms: Option<u64>, max_ms: Option<u64>) -> u64 {
    let mut ms = if !raw.is_finite() || raw <= 0.0 {
        0
    } else if raw >= u64::MAX as f64 {
        u64::MAX
    } else {
        raw as u64
    };
    if let Some(min) = min_ms {
        ms = ms.max(min);
    }
    if let Some(max) = max_ms {
        ms = ms.min(max);
    }
    ms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_seeds_produce_identical_sequences() {
        let a = DeterministicRng::new(42);
        let b = DeterministicRng::new(42);

        let rolls_a: Vec<bool> = (0..50).map(|_| a.roll(0.35)).collect();
        let rolls_b: Vec<bool> = (0..50).map(|_| b.roll(0.35)).collect();
        assert_eq!(rolls_a, rolls_b);

        let delays_a: Vec<u64> = (0..50).map(|_| a.gen_range_u64(100, 1500)).collect();
        let delays_b: Vec<u64> = (0..50).map(|_| b.gen_range_u64(100, 1500)).collect();
        assert_eq!(delays_a, delays_b);
    }

    #[test]
    fn boundary_probabilities_are_strict() {
        let rng = DeterministicRng::new(7);
        for _ in 0..1_000 {
            assert!(!rng.roll(0.0));
            assert!(rng.roll(1.0));
        }
    }

    #[test]
    fn equal_range_returns_min() {
        let rng = DeterministicRng::new(99);
        assert_eq!(rng.gen_range_u64(250, 250), 250);
    }

    #[test]
    fn from_optional_seed_preserves_explicit_seed() {
        let (rng, seed) = DeterministicRng::from_optional_seed(Some(991_042));
        assert_eq!(seed, 991_042);
        let direct = DeterministicRng::new(991_042);
        assert_eq!(
            rng.gen_range_u64(0, 10_000),
            direct.gen_range_u64(0, 10_000)
        );
    }

    #[test]
    fn reseed_replays_identical_sequence() {
        let rng = DeterministicRng::new(123);
        let first: Vec<u64> = (0..20).map(|_| rng.gen_range_u64(10, 500)).collect();
        rng.reseed(123);
        let second: Vec<u64> = (0..20).map(|_| rng.gen_range_u64(10, 500)).collect();
        assert_eq!(first, second);
    }

    #[test]
    fn normal_lognormal_and_p99_spike_are_deterministic_and_bounded() {
        let a = DeterministicRng::new(42);
        let b = DeterministicRng::new(42);

        let norm_a: Vec<u64> = (0..100)
            .map(|_| a.gen_normal_ms(200.0, 50.0, Some(50), Some(400)))
            .collect();
        let norm_b: Vec<u64> = (0..100)
            .map(|_| b.gen_normal_ms(200.0, 50.0, Some(50), Some(400)))
            .collect();
        assert_eq!(norm_a, norm_b);
        assert!(norm_a.iter().all(|&ms| (50..=400).contains(&ms)));
        assert_eq!(a.gen_normal_ms(120.0, 0.0, None, None), 120);

        let log_a: Vec<u64> = (0..100)
            .map(|_| a.gen_log_normal_ms(150.0, 0.6, Some(20), Some(2000)))
            .collect();
        let log_b: Vec<u64> = (0..100)
            .map(|_| b.gen_log_normal_ms(150.0, 0.6, Some(20), Some(2000)))
            .collect();
        assert_eq!(log_a, log_b);
        assert!(log_a.iter().all(|&ms| (20..=2000).contains(&ms)));
        assert_eq!(a.gen_log_normal_ms(150.0, 0.0, None, None), 150);

        let spike_rng = DeterministicRng::new(7);
        let spike_samples: Vec<u64> = (0..500)
            .map(|_| spike_rng.gen_p99_spike_ms(40, 2000, 0.05, 5))
            .collect();
        let spikes = spike_samples.iter().filter(|&&ms| ms >= 1995).count();
        assert!(
            spikes > 5 && spikes < 60,
            "unexpected spike count: {spikes}"
        );
        assert!(spike_samples
            .iter()
            .all(|&ms| (35..=45).contains(&ms) || (1995..=2005).contains(&ms)));
    }
}
