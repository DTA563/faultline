use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr;

use http::header::{HeaderName, HeaderValue};
use http::{Method, StatusCode, Uri};
use serde::Deserialize;
use thiserror::Error;

use crate::matcher::CompiledRule;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML config: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("invalid listen address '{value}': {source}")]
    InvalidListenAddr {
        value: String,
        #[source]
        source: std::net::AddrParseError,
    },
    #[error("invalid metrics_listen address '{value}': {source}")]
    InvalidMetricsAddr {
        value: String,
        #[source]
        source: std::net::AddrParseError,
    },
    #[error("invalid upstream URL '{value}': {reason}")]
    InvalidUpstream { value: String, reason: String },
    #[error("rule #{index} has an empty name")]
    EmptyRuleName { index: usize },
    #[error("rule '{rule}' has invalid HTTP method '{value}'")]
    InvalidMethod { rule: String, value: String },
    #[error("rule '{rule}' has invalid path glob '{pattern}': {source}")]
    InvalidGlob {
        rule: String,
        pattern: String,
        #[source]
        source: globset::Error,
    },
    #[error("rule '{rule}' has invalid probability {value}; expected 0.0 <= p <= 1.0")]
    InvalidProbability { rule: String, value: f64 },
    #[error(
        "rule '{rule}' has invalid latency range {min_ms}ms..{max_ms}ms; min_ms must be <= max_ms"
    )]
    InvalidLatencyRange {
        rule: String,
        min_ms: u64,
        max_ms: u64,
    },
    #[error("rule '{rule}' has invalid HTTP status code {status}")]
    InvalidStatusCode { rule: String, status: u16 },
    #[error("rule '{rule}' has invalid header name '{name}'")]
    InvalidHeaderName { rule: String, name: String },
    #[error("rule '{rule}' has invalid header value for '{name}'")]
    InvalidHeaderValue { rule: String, name: String },
    #[error("rule '{rule}' has invalid keep_percent {value}; expected 0..=100")]
    InvalidKeepPercent { rule: String, value: u8 },
    #[error("rule '{rule}' has invalid bytes_per_sec {value}; must be > 0")]
    InvalidBandwidth { rule: String, value: u64 },
    #[error("rule '{rule}' has invalid corruption byte count {value}; must be > 0 for flip_bytes")]
    InvalidCorruptCount { rule: String, value: usize },
    #[error("invalid CLI arguments: {0}")]
    InvalidCli(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub proxy: ProxyConfig,
    #[serde(default)]
    pub rules: Vec<RuleConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyConfig {
    pub listen: String,
    pub upstream: String,
    pub seed: Option<u64>,
    pub metrics_listen: Option<String>,
}

fn default_match_path() -> String {
    "*".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleConfig {
    pub name: String,
    pub match_method: Option<String>,
    #[serde(default = "default_match_path")]
    pub match_path: String,
    pub probability: f64,
    pub action: FaultActionConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorruptMode {
    BrokenJson,
    InvalidUtf8,
    FlipBytes,
}

fn default_corrupt_mode() -> CorruptMode {
    CorruptMode::BrokenJson
}

fn default_flip_count() -> usize {
    4
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FaultActionConfig {
    Latency {
        min_ms: u64,
        max_ms: u64,
    },
    HttpError {
        status: u16,
        body: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    TruncateBody {
        keep_percent: u8,
    },
    BandwidthThrottle {
        bytes_per_sec: u64,
    },
    #[serde(alias = "corrupt_json")]
    CorruptBytes {
        #[serde(default = "default_corrupt_mode")]
        mode: CorruptMode,
        #[serde(default = "default_flip_count")]
        count: usize,
    },
    DropConnection,
}

#[derive(Debug, Clone)]
pub struct ValidatedConfig {
    pub listen: SocketAddr,
    pub upstream: Uri,
    pub seed: Option<u64>,
    pub metrics_listen: Option<SocketAddr>,
    pub rules: Vec<CompiledRule>,
}

impl FromStr for Config {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let cfg: Config = toml::from_str(s)?;
        Ok(cfg)
    }
}

impl Config {
    pub fn from_file(path: &Path) -> Result<ValidatedConfig, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.display().to_string(),
            source,
        })?;
        let cfg = Config::from_str(&raw)?;
        cfg.validate()
    }

    pub fn load_raw(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Config::from_str(&raw)
    }

    pub fn validate(self) -> Result<ValidatedConfig, ConfigError> {
        let listen = self.proxy.listen.parse::<SocketAddr>().map_err(|source| {
            ConfigError::InvalidListenAddr {
                value: self.proxy.listen.clone(),
                source,
            }
        })?;

        let upstream = validate_upstream(&self.proxy.upstream)?;

        let metrics_listen = match self.proxy.metrics_listen {
            Some(ref raw) => Some(raw.parse::<SocketAddr>().map_err(|source| {
                ConfigError::InvalidMetricsAddr {
                    value: raw.clone(),
                    source,
                }
            })?),
            None => None,
        };

        let mut rules = Vec::with_capacity(self.rules.len());
        for (index, rule) in self.rules.into_iter().enumerate() {
            rules.push(validate_rule(index, rule)?);
        }

        Ok(ValidatedConfig {
            listen,
            upstream,
            seed: self.proxy.seed,
            metrics_listen,
            rules,
        })
    }
}

fn validate_upstream(raw: &str) -> Result<Uri, ConfigError> {
    let uri = raw
        .parse::<Uri>()
        .map_err(|err| ConfigError::InvalidUpstream {
            value: raw.to_string(),
            reason: err.to_string(),
        })?;

    match uri.scheme_str() {
        Some("http") | Some("https") => {}
        Some(other) => {
            return Err(ConfigError::InvalidUpstream {
                value: raw.to_string(),
                reason: format!("unsupported scheme '{other}'; expected 'http' or 'https'"),
            });
        }
        None => {
            return Err(ConfigError::InvalidUpstream {
                value: raw.to_string(),
                reason: "missing URL scheme (expected 'http://host:port' or 'https://host')"
                    .to_string(),
            });
        }
    }

    if uri.authority().is_none() || uri.host().is_none() {
        return Err(ConfigError::InvalidUpstream {
            value: raw.to_string(),
            reason: "missing upstream host".to_string(),
        });
    }

    Ok(uri)
}

fn validate_rule(index: usize, rule: RuleConfig) -> Result<CompiledRule, ConfigError> {
    let name = rule.name.trim().to_string();
    if name.is_empty() {
        return Err(ConfigError::EmptyRuleName { index });
    }

    let method = match rule.match_method {
        Some(m) => {
            let upper = m.trim().to_ascii_uppercase();
            if upper.is_empty() {
                return Err(ConfigError::InvalidMethod {
                    rule: name,
                    value: m,
                });
            }
            Some(
                Method::from_bytes(upper.as_bytes()).map_err(|_| ConfigError::InvalidMethod {
                    rule: name.clone(),
                    value: m,
                })?,
            )
        }
        None => None,
    };

    if rule.probability.is_nan() || !(0.0..=1.0).contains(&rule.probability) {
        return Err(ConfigError::InvalidProbability {
            rule: name,
            value: rule.probability,
        });
    }

    match &rule.action {
        FaultActionConfig::Latency { min_ms, max_ms } => {
            if min_ms > max_ms {
                return Err(ConfigError::InvalidLatencyRange {
                    rule: name,
                    min_ms: *min_ms,
                    max_ms: *max_ms,
                });
            }
        }
        FaultActionConfig::HttpError {
            status, headers, ..
        } => {
            StatusCode::from_u16(*status).map_err(|_| ConfigError::InvalidStatusCode {
                rule: name.clone(),
                status: *status,
            })?;
            for (k, v) in headers {
                HeaderName::from_str(k).map_err(|_| ConfigError::InvalidHeaderName {
                    rule: name.clone(),
                    name: k.clone(),
                })?;
                HeaderValue::from_str(v).map_err(|_| ConfigError::InvalidHeaderValue {
                    rule: name.clone(),
                    name: k.clone(),
                })?;
            }
        }
        FaultActionConfig::TruncateBody { keep_percent } => {
            if *keep_percent > 100 {
                return Err(ConfigError::InvalidKeepPercent {
                    rule: name,
                    value: *keep_percent,
                });
            }
        }
        FaultActionConfig::BandwidthThrottle { bytes_per_sec } => {
            if *bytes_per_sec == 0 {
                return Err(ConfigError::InvalidBandwidth {
                    rule: name,
                    value: *bytes_per_sec,
                });
            }
        }
        FaultActionConfig::CorruptBytes { mode, count } => {
            if *mode == CorruptMode::FlipBytes && *count == 0 {
                return Err(ConfigError::InvalidCorruptCount {
                    rule: name,
                    value: *count,
                });
            }
        }
        FaultActionConfig::DropConnection => {}
    }

    CompiledRule::new(name, method, rule.match_path, rule.probability, rule.action)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC_TOML: &str = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"
seed = 42

[[rules]]
name = "slow_checkout"
match_method = "POST"
match_path = "/api/checkout/*"
probability = 0.25
action = { type = "latency", min_ms = 500, max_ms = 2500 }

[[rules]]
name = "rate_storm"
match_path = "/api/*"
probability = 0.10
action = { type = "http_error", status = 429, body = '{"error":"rate_limited"}', headers = { "Retry-After" = "2" } }

[[rules]]
name = "corrupt_json"
match_method = "GET"
match_path = "/api/orders"
probability = 0.05
action = { type = "truncate_body", keep_percent = 40 }

[[rules]]
name = "tcp_reset"
match_path = "/api/stream"
probability = 0.05
action = { type = "drop_connection" }
"#;

    #[test]
    fn parses_spec_example_toml() {
        let cfg = Config::from_str(SPEC_TOML).unwrap().validate().unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(
            cfg.upstream,
            "http://127.0.0.1:3000".parse::<Uri>().unwrap()
        );
        assert_eq!(cfg.seed, Some(42));
        assert_eq!(cfg.rules.len(), 4);
        assert_eq!(cfg.rules[0].name, "slow_checkout");
        assert_eq!(cfg.rules[1].name, "rate_storm");
        assert_eq!(cfg.rules[2].name, "corrupt_json");
        assert_eq!(cfg.rules[3].name, "tcp_reset");
    }

    #[test]
    fn rejects_invalid_probabilities() {
        for bad in ["-0.1", "1.5", "nan"] {
            let toml = format!(
                r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "bad_prob"
match_path = "/api/*"
probability = {bad}
action = {{ type = "drop_connection" }}
"#
            );
            let err = Config::from_str(&toml).unwrap().validate().unwrap_err();
            assert!(matches!(err, ConfigError::InvalidProbability { .. }));
        }
    }

    #[test]
    fn rejects_invalid_latency_range() {
        let toml = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "bad_latency"
probability = 0.5
action = { type = "latency", min_ms = 500, max_ms = 100 }
"#;
        let err = Config::from_str(toml).unwrap().validate().unwrap_err();
        assert!(matches!(err, ConfigError::InvalidLatencyRange { .. }));
    }

    #[test]
    fn rejects_invalid_status_code() {
        let toml = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "bad_status"
probability = 1.0
action = { type = "http_error", status = 1000 }
"#;
        let err = Config::from_str(toml).unwrap().validate().unwrap_err();
        assert!(matches!(err, ConfigError::InvalidStatusCode { .. }));
    }

    #[test]
    fn rejects_invalid_glob() {
        let toml = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "bad_glob"
match_path = "/api/[unclosed"
probability = 1.0
action = { type = "drop_connection" }
"#;
        let err = Config::from_str(toml).unwrap().validate().unwrap_err();
        assert!(matches!(err, ConfigError::InvalidGlob { .. }));
    }

    #[test]
    fn rejects_unknown_fields() {
        let toml = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"
bogus = true
"#;
        let err = Config::from_str(toml).unwrap_err();
        assert!(matches!(err, ConfigError::Toml(_)));
    }

    #[test]
    fn accepts_https_and_rejects_missing_host_or_bad_scheme() {
        let https = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "https://api.stripe.com"
"#;
        let cfg = Config::from_str(https).unwrap().validate().unwrap();
        assert_eq!(cfg.upstream.scheme_str(), Some("https"));

        let ftp = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "ftp://example.com"
"#;
        let err = Config::from_str(ftp).unwrap().validate().unwrap_err();
        assert!(matches!(err, ConfigError::InvalidUpstream { .. }));

        let no_host = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http:///missing-host"
"#;
        let err = Config::from_str(no_host).unwrap().validate().unwrap_err();
        assert!(matches!(err, ConfigError::InvalidUpstream { .. }));
    }

    #[test]
    fn rejects_invalid_keep_percent() {
        let toml = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "bad_trunc"
probability = 1.0
action = { type = "truncate_body", keep_percent = 101 }
"#;
        let err = Config::from_str(toml).unwrap().validate().unwrap_err();
        assert!(matches!(err, ConfigError::InvalidKeepPercent { .. }));
    }

    #[test]
    fn validates_throttle_and_corrupt_actions() {
        let zero_bw = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "zero_bw"
probability = 1.0
action = { type = "bandwidth_throttle", bytes_per_sec = 0 }
"#;
        assert!(matches!(
            Config::from_str(zero_bw).unwrap().validate().unwrap_err(),
            ConfigError::InvalidBandwidth { .. }
        ));

        let zero_flip = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "zero_flip"
probability = 1.0
action = { type = "corrupt_bytes", mode = "flip_bytes", count = 0 }
"#;
        assert!(matches!(
            Config::from_str(zero_flip).unwrap().validate().unwrap_err(),
            ConfigError::InvalidCorruptCount { .. }
        ));

        let alias = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "alias_json"
probability = 0.5
action = { type = "corrupt_json" }
"#;
        let cfg = Config::from_str(alias).unwrap().validate().unwrap();
        assert_eq!(
            cfg.rules[0].action,
            FaultActionConfig::CorruptBytes {
                mode: CorruptMode::BrokenJson,
                count: 4
            }
        );
    }
}
