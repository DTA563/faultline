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
}
