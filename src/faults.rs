//! Decoupled, transport-agnostic fault decision engine.
//!
//! This module intentionally avoids importing `hyper` or `tokio::net` so all
//! fault logic remains unit-testable in isolation.

use bytes::Bytes;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

use crate::config::{CorruptMode, FaultActionConfig, LatencyDistribution};
use crate::matcher::CompiledRule;
use crate::rng::DeterministicRng;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaultDecision {
    Pass,
    Delay {
        rule_name: String,
        delay_ms: u64,
    },
    ShortCircuit {
        rule_name: String,
        status: u16,
        body: Bytes,
        headers: Vec<(String, String)>,
    },
    TruncateResponse {
        rule_name: String,
        keep_percent: u8,
    },
    ThrottleResponse {
        rule_name: String,
        bytes_per_sec: u64,
    },
    CorruptResponse {
        rule_name: String,
        mode: CorruptMode,
        count: usize,
        seed: u64,
    },
    DropConnection {
        rule_name: String,
    },
}

/// Evaluates matched rules in config order using first-triggered-wins semantics.
///
/// Each matching rule draws from `rng` in order until one triggers; subsequent
/// rules are not evaluated once a fault decision is chosen.
pub fn evaluate_fault(matched_rules: &[&CompiledRule], rng: &DeterministicRng) -> FaultDecision {
    for rule in matched_rules {
        if !rng.roll(rule.probability) {
            continue;
        }

        return match &rule.action {
            FaultActionConfig::Latency {
                distribution,
                min_ms,
                max_ms,
                mean_ms,
                std_dev_ms,
                median_ms,
                sigma,
                base_ms,
                spike_ms,
                spike_rate,
                jitter_ms,
            } => {
                let delay_ms = match distribution {
                    LatencyDistribution::Uniform => {
                        rng.gen_range_u64(min_ms.unwrap_or(0), max_ms.unwrap_or(0))
                    }
                    LatencyDistribution::Normal => rng.gen_normal_ms(
                        mean_ms.unwrap_or(0.0),
                        std_dev_ms.unwrap_or(0.0),
                        *min_ms,
                        *max_ms,
                    ),
                    LatencyDistribution::LogNormal => rng.gen_log_normal_ms(
                        median_ms.unwrap_or(1.0),
                        sigma.unwrap_or(0.0),
                        *min_ms,
                        *max_ms,
                    ),
                    LatencyDistribution::P99Spike => rng.gen_p99_spike_ms(
                        base_ms.unwrap_or(0),
                        spike_ms.unwrap_or(0),
                        spike_rate.unwrap_or(0.01),
                        jitter_ms.unwrap_or(0),
                    ),
                };
                FaultDecision::Delay {
                    rule_name: rule.name.clone(),
                    delay_ms,
                }
            }
            FaultActionConfig::HttpError {
                status,
                body,
                headers,
            } => FaultDecision::ShortCircuit {
                rule_name: rule.name.clone(),
                status: *status,
                body: body
                    .as_deref()
                    .map(|b| Bytes::copy_from_slice(b.as_bytes()))
                    .unwrap_or_default(),
                headers: headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            },
            FaultActionConfig::TruncateBody { keep_percent } => FaultDecision::TruncateResponse {
                rule_name: rule.name.clone(),
                keep_percent: *keep_percent,
            },
            FaultActionConfig::BandwidthThrottle { bytes_per_sec } => {
                FaultDecision::ThrottleResponse {
                    rule_name: rule.name.clone(),
                    bytes_per_sec: *bytes_per_sec,
                }
            }
            FaultActionConfig::CorruptBytes { mode, count } => FaultDecision::CorruptResponse {
                rule_name: rule.name.clone(),
                mode: *mode,
                count: *count,
                seed: rng.gen_range_u64(0, u64::MAX),
            },
            FaultActionConfig::DropConnection => FaultDecision::DropConnection {
                rule_name: rule.name.clone(),
            },
        };
    }

    FaultDecision::Pass
}

/// Slices a response payload to `keep_percent` of its raw byte length.
///
/// Intentionally operates on bytes rather than UTF-8 char boundaries so tests
/// can exercise truncated JSON and partial multi-byte frames.
pub fn truncate_bytes(body: &[u8], keep_percent: u8) -> Bytes {
    let clamped = usize::from(keep_percent.min(100));
    let keep_len = (body.len() * clamped) / 100;
    Bytes::copy_from_slice(&body[..keep_len])
}

/// Deterministically corrupts a response payload according to `mode`.
pub fn corrupt_payload(body: &[u8], mode: CorruptMode, count: usize, seed: u64) -> Bytes {
    match mode {
        CorruptMode::BrokenJson => {
            let trimmed_end = body
                .iter()
                .rposition(|b| !b.is_ascii_whitespace())
                .map(|idx| idx + 1)
                .unwrap_or(0);
            if trimmed_end > 0 {
                let last = body[trimmed_end - 1];
                if last == b'}' || last == b']' {
                    let drop = if trimmed_end > 3 { 3 } else { 1 };
                    return Bytes::copy_from_slice(&body[..trimmed_end - drop]);
                }
            }
            let mut out = body.to_vec();
            out.extend_from_slice(br#"{"broken":"#);
            Bytes::from(out)
        }
        CorruptMode::InvalidUtf8 => {
            let mid = body.len() / 2;
            let mut out = Vec::with_capacity(body.len() + 3);
            out.extend_from_slice(&body[..mid]);
            out.extend_from_slice(&[0xFF, 0xFE, 0xFD]);
            out.extend_from_slice(&body[mid..]);
            Bytes::from(out)
        }
        CorruptMode::FlipBytes => {
            if body.is_empty() {
                return Bytes::new();
            }
            let mut out = body.to_vec();
            let mut rng = ChaCha8Rng::seed_from_u64(seed);
            for _ in 0..count {
                let idx = rng.gen_range(0..out.len());
                out[idx] ^= 0xFF;
            }
            Bytes::from(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn rule(name: &str, probability: f64, action: FaultActionConfig) -> CompiledRule {
        CompiledRule::new(name.to_string(), None, "*".to_string(), probability, action).unwrap()
    }

    #[test]
    fn empty_rules_always_pass() {
        let rng = DeterministicRng::new(42);
        assert_eq!(evaluate_fault(&[], &rng), FaultDecision::Pass);
    }

    #[test]
    fn first_triggered_rule_wins_in_config_order() {
        let first = rule(
            "always_429",
            1.0,
            FaultActionConfig::HttpError {
                status: 429,
                body: Some("limit".to_string()),
                headers: BTreeMap::from([
                    ("X-Zebra".to_string(), "1".to_string()),
                    ("Retry-After".to_string(), "2".to_string()),
                ]),
            },
        );
        let second = rule("never_reached", 1.0, FaultActionConfig::DropConnection);
        let rng = DeterministicRng::new(1);

        let decision = evaluate_fault(&[&first, &second], &rng);
        assert_eq!(
            decision,
            FaultDecision::ShortCircuit {
                rule_name: "always_429".to_string(),
                status: 429,
                body: Bytes::from_static(b"limit"),
                headers: vec![
                    ("Retry-After".to_string(), "2".to_string()),
                    ("X-Zebra".to_string(), "1".to_string()),
                ],
            }
        );
    }

    #[test]
    fn sequence_replays_identically_with_same_seed() {
        let r1 = rule("slow", 0.3, FaultActionConfig::uniform_latency(100, 500));
        let r2 = rule(
            "trunc",
            0.3,
            FaultActionConfig::TruncateBody { keep_percent: 40 },
        );
        let r3 = rule("drop", 0.2, FaultActionConfig::DropConnection);

        let rng_a = DeterministicRng::new(42);
        let rng_b = DeterministicRng::new(42);

        let seq_a: Vec<FaultDecision> = (0..40)
            .map(|_| evaluate_fault(&[&r1, &r2, &r3], &rng_a))
            .collect();
        let seq_b: Vec<FaultDecision> = (0..40)
            .map(|_| evaluate_fault(&[&r1, &r2, &r3], &rng_b))
            .collect();

        assert_eq!(seq_a, seq_b);
    }

    #[test]
    fn truncate_bytes_handles_edge_cases() {
        assert_eq!(truncate_bytes(b"0123456789", 0), Bytes::new());
        assert_eq!(
            truncate_bytes(b"0123456789", 40),
            Bytes::from_static(b"0123")
        );
        assert_eq!(
            truncate_bytes(b"0123456789", 100),
            Bytes::from_static(b"0123456789")
        );
        assert_eq!(
            truncate_bytes(b"0123456789", 150),
            Bytes::from_static(b"0123456789")
        );
        assert_eq!(truncate_bytes(b"", 40), Bytes::new());

        // Multi-byte UTF-8 ("é" is 2 bytes): 50% cuts mid-character as raw bytes.
        let utf8 = "é".as_bytes();
        assert_eq!(utf8.len(), 2);
        let half = truncate_bytes(utf8, 50);
        assert_eq!(half.len(), 1);
        assert!(std::str::from_utf8(&half).is_err());
    }

    #[test]
    fn corrupt_payload_modes_are_effective_and_deterministic() {
        let json = br#"{"ok":true,"count":42}  "#;
        let broken = corrupt_payload(json, CorruptMode::BrokenJson, 0, 1);
        assert!(!broken.ends_with(b"}"));
        assert!(broken.len() < json.len());

        let fallback = corrupt_payload(b"plain text", CorruptMode::BrokenJson, 0, 1);
        assert!(fallback.ends_with(br#"{"broken":"#));

        let bad_utf8 = corrupt_payload(b"hello world", CorruptMode::InvalidUtf8, 0, 1);
        assert!(std::str::from_utf8(&bad_utf8).is_err());

        let flip_a = corrupt_payload(b"abcdefghijklmnop", CorruptMode::FlipBytes, 4, 99);
        let flip_b = corrupt_payload(b"abcdefghijklmnop", CorruptMode::FlipBytes, 4, 99);
        assert_eq!(flip_a, flip_b);
        assert_eq!(flip_a.len(), 16);
        assert_ne!(flip_a.as_ref(), b"abcdefghijklmnop");

        assert_eq!(
            corrupt_payload(b"", CorruptMode::FlipBytes, 4, 99),
            Bytes::new()
        );
    }

    #[test]
    fn evaluates_all_latency_distributions_deterministically() {
        let normal = rule(
            "norm",
            1.0,
            FaultActionConfig::Latency {
                distribution: LatencyDistribution::Normal,
                min_ms: Some(10),
                max_ms: Some(500),
                mean_ms: Some(150.0),
                std_dev_ms: Some(30.0),
                median_ms: None,
                sigma: None,
                base_ms: None,
                spike_ms: None,
                spike_rate: None,
                jitter_ms: None,
            },
        );
        let log_normal = rule(
            "lognorm",
            1.0,
            FaultActionConfig::Latency {
                distribution: LatencyDistribution::LogNormal,
                min_ms: Some(5),
                max_ms: Some(2000),
                mean_ms: None,
                std_dev_ms: None,
                median_ms: Some(100.0),
                sigma: Some(0.5),
                base_ms: None,
                spike_ms: None,
                spike_rate: None,
                jitter_ms: None,
            },
        );
        let p99 = rule(
            "p99",
            1.0,
            FaultActionConfig::Latency {
                distribution: LatencyDistribution::P99Spike,
                min_ms: None,
                max_ms: None,
                mean_ms: None,
                std_dev_ms: None,
                median_ms: None,
                sigma: None,
                base_ms: Some(25),
                spike_ms: Some(1500),
                spike_rate: Some(0.1),
                jitter_ms: Some(5),
            },
        );

        let rng_a = DeterministicRng::new(42);
        let rng_b = DeterministicRng::new(42);
        for r in [&normal, &log_normal, &p99] {
            let da = evaluate_fault(&[r], &rng_a);
            let db = evaluate_fault(&[r], &rng_b);
            assert_eq!(da, db);
            assert!(matches!(da, FaultDecision::Delay { .. }));
        }
    }
}
