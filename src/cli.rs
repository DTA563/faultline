use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;

use clap::{Parser, Subcommand};

use crate::config::{
    Config, ConfigError, FaultActionConfig, ProxyConfig, RuleConfig, ValidatedConfig,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurationRange {
    pub min_ms: u64,
    pub max_ms: u64,
}

impl FromStr for DurationRange {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if let Some((min_s, max_s)) = trimmed.split_once("..") {
            let min_ms = parse_duration_ms(min_s)?;
            let max_ms = parse_duration_ms(max_s)?;
            if min_ms > max_ms {
                return Err(format!(
                    "invalid latency range '{trimmed}': min ({min_ms}ms) must be <= max ({max_ms}ms)"
                ));
            }
            Ok(Self { min_ms, max_ms })
        } else {
            let ms = parse_duration_ms(trimmed)?;
            Ok(Self {
                min_ms: ms,
                max_ms: ms,
            })
        }
    }
}

fn parse_duration_ms(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if let Some(num) = s.strip_suffix("ms") {
        num.trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid millisecond duration '{raw}'"))
    } else if let Some(num) = s.strip_suffix('s') {
        let secs = num
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid second duration '{raw}'"))?;
        secs.checked_mul(1_000)
            .ok_or_else(|| format!("duration '{raw}' overflows u64 milliseconds"))
    } else {
        Err(format!(
            "invalid duration '{raw}': expected suffix 'ms' or 's' (e.g. 200ms..1500ms)"
        ))
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "faultline",
    version,
    about = "A deterministic fault-injection reverse proxy for local development and CI."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Address to bind the proxy listener on (ad-hoc mode)
    #[arg(long)]
    pub listen: Option<String>,

    /// Upstream base URL to forward requests to (ad-hoc mode)
    #[arg(long)]
    pub upstream: Option<String>,

    /// Injected latency range, e.g. 200ms..1500ms or 500ms (ad-hoc mode)
    #[arg(long)]
    pub latency: Option<DurationRange>,

    /// Probability [0.0..=1.0] of injecting an HTTP error (ad-hoc mode)
    #[arg(long)]
    pub error_rate: Option<f64>,

    /// HTTP status code used for --error-rate responses (ad-hoc mode)
    #[arg(long, default_value_t = 503)]
    pub error_status: u16,

    /// Deterministic PRNG seed for reproducible fault sequences
    #[arg(long)]
    pub seed: Option<u64>,

    /// Optional address to expose Prometheus /metrics endpoint (ad-hoc mode)
    #[arg(long)]
    pub metrics_listen: Option<String>,

    /// Optional address to expose the live JSON Control HTTP API (ad-hoc mode)
    #[arg(long)]
    pub control_listen: Option<String>,

    /// Launch interactive terminal UI (ad-hoc mode)
    #[arg(long, default_value_t = false)]
    pub tui: bool,

    /// Emit machine-readable JSON / NDJSON output (for CI and AI agents)
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the proxy from a faultline.toml configuration file
    Up {
        /// Path to configuration file
        #[arg(short, long, default_value = "faultline.toml")]
        config: PathBuf,

        /// Override deterministic PRNG seed
        #[arg(long)]
        seed: Option<u64>,

        /// Override listen address
        #[arg(long)]
        listen: Option<String>,

        /// Override upstream URL
        #[arg(long)]
        upstream: Option<String>,

        /// Override Prometheus /metrics listen address
        #[arg(long)]
        metrics_listen: Option<String>,

        /// Override live JSON Control HTTP API listen address
        #[arg(long)]
        control_listen: Option<String>,

        /// Watch configuration file for changes and hot-reload rules live
        #[arg(long, default_value_t = false)]
        watch: bool,

        /// Launch interactive terminal UI
        #[arg(long, default_value_t = false)]
        tui: bool,

        /// Emit machine-readable NDJSON events on stdout (for CI and AI agents)
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Validate a faultline.toml configuration file without starting the proxy
    Check {
        /// Path to configuration file
        path: PathBuf,

        /// Emit machine-readable JSON output
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

#[derive(Debug)]
pub enum CliAction {
    Run(ValidatedConfig),
    Check {
        path: PathBuf,
        config: ValidatedConfig,
    },
}

pub fn resolve_cli(cli: Cli) -> Result<CliAction, ConfigError> {
    match cli.command {
        Some(Command::Check { path, json: _ }) => {
            let config = Config::from_file(&path)?;
            Ok(CliAction::Check { path, config })
        }
        Some(Command::Up {
            config: path,
            seed,
            listen,
            upstream,
            metrics_listen,
            control_listen,
            watch: _,
            tui: _,
            json: _,
        }) => {
            let mut cfg = Config::load_raw(&path)?;
            if let Some(s) = seed {
                cfg.proxy.seed = Some(s);
            }
            if let Some(l) = listen {
                cfg.proxy.listen = l;
            }
            if let Some(u) = upstream {
                cfg.proxy.upstream = u;
            }
            if let Some(m) = metrics_listen {
                cfg.proxy.metrics_listen = Some(m);
            }
            if let Some(c) = control_listen {
                cfg.proxy.control_listen = Some(c);
            }
            Ok(CliAction::Run(cfg.validate()?))
        }
        None => {
            let listen = cli.listen.ok_or_else(|| {
                ConfigError::InvalidCli(
                    "missing --listen <addr> (or use `faultline up --config <file>` / `faultline check <file>`)".to_string(),
                )
            })?;
            let upstream = cli.upstream.ok_or_else(|| {
                ConfigError::InvalidCli(
                    "missing --upstream <url> (or use `faultline up --config <file>` / `faultline check <file>`)".to_string(),
                )
            })?;

            let mut rules = Vec::new();
            if let Some(rate) = cli.error_rate {
                rules.push(RuleConfig {
                    name: "adhoc_http_error".to_string(),
                    match_method: None,
                    match_path: "*".to_string(),
                    match_headers: BTreeMap::new(),
                    match_query: BTreeMap::new(),
                    match_json: BTreeMap::new(),
                    probability: rate,
                    action: FaultActionConfig::HttpError {
                        status: cli.error_status,
                        body: Some(format!(
                            r#"{{"error":"injected_fault","status":{}}}"#,
                            cli.error_status
                        )),
                        headers: BTreeMap::new(),
                    },
                });
            }
            if let Some(range) = cli.latency {
                rules.push(RuleConfig {
                    name: "adhoc_latency".to_string(),
                    match_method: None,
                    match_path: "*".to_string(),
                    match_headers: BTreeMap::new(),
                    match_query: BTreeMap::new(),
                    match_json: BTreeMap::new(),
                    probability: 1.0,
                    action: FaultActionConfig::uniform_latency(range.min_ms, range.max_ms),
                });
            }

            let cfg = Config {
                proxy: ProxyConfig {
                    listen,
                    upstream,
                    seed: cli.seed,
                    metrics_listen: cli.metrics_listen,
                    control_listen: cli.control_listen,
                },
                rules,
            };
            Ok(CliAction::Run(cfg.validate()?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_duration_ranges() {
        assert_eq!(
            "200ms..1500ms".parse::<DurationRange>().unwrap(),
            DurationRange {
                min_ms: 200,
                max_ms: 1500
            }
        );
        assert_eq!(
            "1s..3s".parse::<DurationRange>().unwrap(),
            DurationRange {
                min_ms: 1000,
                max_ms: 3000
            }
        );
        assert_eq!(
            "200ms..2s".parse::<DurationRange>().unwrap(),
            DurationRange {
                min_ms: 200,
                max_ms: 2000
            }
        );
        assert_eq!(
            "500ms".parse::<DurationRange>().unwrap(),
            DurationRange {
                min_ms: 500,
                max_ms: 500
            }
        );
        assert!("2s..500ms".parse::<DurationRange>().is_err());
        assert!("200".parse::<DurationRange>().is_err());
    }

    #[test]
    fn parses_adhoc_cli_with_default_and_custom_error_status() {
        let cli = Cli::try_parse_from([
            "faultline",
            "--listen",
            "127.0.0.1:8080",
            "--upstream",
            "http://127.0.0.1:3000",
            "--latency",
            "200ms..1500ms",
            "--error-rate",
            "0.15",
            "--seed",
            "42",
        ])
        .unwrap();
        let CliAction::Run(cfg) = resolve_cli(cli).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(cfg.seed, Some(42));
        assert_eq!(cfg.rules.len(), 2);
        assert!(matches!(
            cfg.rules[0].action,
            FaultActionConfig::HttpError { status: 503, .. }
        ));
        assert!(matches!(
            cfg.rules[1].action,
            FaultActionConfig::Latency {
                min_ms: Some(200),
                max_ms: Some(1500),
                ..
            }
        ));

        let custom = Cli::try_parse_from([
            "faultline",
            "--listen",
            "127.0.0.1:8080",
            "--upstream",
            "http://127.0.0.1:3000",
            "--error-rate",
            "0.5",
            "--error-status",
            "429",
        ])
        .unwrap();
        let CliAction::Run(cfg) = resolve_cli(custom).unwrap() else {
            panic!("expected Run");
        };
        assert!(matches!(
            cfg.rules[0].action,
            FaultActionConfig::HttpError { status: 429, .. }
        ));
    }

    #[test]
    fn parses_up_and_check_subcommands() {
        let up = Cli::try_parse_from([
            "faultline",
            "up",
            "--config",
            "examples/faultline.toml",
            "--seed",
            "991042",
        ])
        .unwrap();
        assert!(matches!(
            up.command,
            Some(Command::Up {
                seed: Some(991_042),
                ..
            })
        ));

        let check = Cli::try_parse_from(["faultline", "check", "examples/faultline.toml"]).unwrap();
        let CliAction::Check { config, .. } = resolve_cli(check).unwrap() else {
            panic!("expected Check");
        };
        assert_eq!(config.rules.len(), 4);
    }

    #[test]
    fn parses_tui_flag_in_up_and_adhoc_modes() {
        let up = Cli::try_parse_from([
            "faultline",
            "up",
            "--config",
            "examples/faultline.toml",
            "--tui",
            "--watch",
        ])
        .unwrap();
        assert!(matches!(
            up.command,
            Some(Command::Up {
                tui: true,
                watch: true,
                ..
            })
        ));

        let adhoc = Cli::try_parse_from([
            "faultline",
            "--listen",
            "127.0.0.1:8080",
            "--upstream",
            "http://127.0.0.1:3000",
            "--tui",
        ])
        .unwrap();
        assert!(adhoc.tui);
        assert!(matches!(resolve_cli(adhoc), Ok(CliAction::Run(_))));
    }

    #[test]
    fn parses_json_flag_in_adhoc_up_and_check_modes() {
        let adhoc = Cli::try_parse_from([
            "faultline",
            "--listen",
            "127.0.0.1:0",
            "--upstream",
            "http://127.0.0.1:3000",
            "--json",
        ])
        .unwrap();
        assert!(adhoc.json);

        let up = Cli::try_parse_from([
            "faultline",
            "up",
            "--config",
            "examples/faultline.toml",
            "--json",
        ])
        .unwrap();
        assert!(matches!(up.command, Some(Command::Up { json: true, .. })));

        let check =
            Cli::try_parse_from(["faultline", "check", "examples/faultline.toml", "--json"])
                .unwrap();
        assert!(matches!(
            check.command,
            Some(Command::Check { json: true, .. })
        ));
    }
}
