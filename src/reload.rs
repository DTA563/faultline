//! Live rule state, proxy event broadcasting, and config hot-reload watcher.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use http::{HeaderMap, Method};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::config::{Config, ConfigError, CorruptMode, FaultActionConfig, LatencyDistribution};
use crate::matcher::{CompiledRule, RequestContext};
use crate::proxy::ProxyError;

/// Debounce window for coalescing bursts of filesystem save events.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
struct LiveRuleEntry {
    rule: CompiledRule,
    enabled: bool,
}

#[derive(Debug, Clone)]
struct LiveRules {
    entries: Vec<LiveRuleEntry>,
}

/// Snapshot of a rule's metadata and enabled status for display/inspection.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuleSnapshot {
    pub name: String,
    pub method: Option<String>,
    pub path_pattern: String,
    pub probability: f64,
    pub action_summary: String,
    pub enabled: bool,
    pub has_header_match: bool,
    pub has_query_match: bool,
    pub has_json_match: bool,
}

/// Lock-free, atomically swappable container for active fault-injection rules.
#[derive(Debug, Clone)]
pub struct LiveRuleState {
    inner: Arc<ArcSwap<LiveRules>>,
}

impl LiveRuleState {
    /// Creates a new `LiveRuleState` with all supplied rules enabled.
    pub fn from_rules(rules: Vec<CompiledRule>) -> Self {
        let entries = rules
            .into_iter()
            .map(|rule| LiveRuleEntry {
                rule,
                enabled: true,
            })
            .collect();
        Self {
            inner: Arc::new(ArcSwap::from_pointee(LiveRules { entries })),
        }
    }

    /// Returns enabled rules matching `method` and `path`, preserving config order.
    pub fn matching_enabled_rules(&self, method: &Method, path: &str) -> Vec<CompiledRule> {
        let snapshot = self.inner.load();
        snapshot
            .entries
            .iter()
            .filter(|entry| entry.enabled && entry.rule.matches(method, path))
            .map(|entry| entry.rule.clone())
            .collect()
    }

    /// Returns true if any enabled rule whose metadata matches also requires JSON body inspection.
    pub fn needs_body_inspection(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
    ) -> bool {
        let snapshot = self.inner.load();
        snapshot.entries.iter().any(|entry| {
            entry.enabled
                && entry.rule.has_body_match()
                && entry.rule.matches_metadata(method, path, query, headers)
        })
    }

    /// Returns enabled rules matching `ctx`, preserving config order.
    pub fn matching_enabled_rules_for_context(&self, ctx: &RequestContext<'_>) -> Vec<CompiledRule> {
        let snapshot = self.inner.load();
        snapshot
            .entries
            .iter()
            .filter(|entry| entry.enabled && entry.rule.matches_context(ctx))
            .map(|entry| entry.rule.clone())
            .collect()
    }

    /// Returns display snapshots of all rules (enabled and disabled) in config order.
    pub fn snapshots(&self) -> Vec<RuleSnapshot> {
        let snapshot = self.inner.load();
        snapshot
            .entries
            .iter()
            .map(entry_to_snapshot)
            .collect()
    }

    /// Returns the number of loaded rules.
    pub fn rule_count(&self) -> usize {
        self.inner.load().entries.len()
    }

    /// Enables or disables the rule identified by name or 0-based numeric index.
    pub fn set_rule_enabled_by_id(&self, id: &str, enabled: bool) -> Option<RuleSnapshot> {
        let mut updated = None;
        self.inner.rcu(|current| {
            if let Some(idx) = find_rule_index(&current.entries, id) {
                let mut entries = current.entries.clone();
                entries[idx].enabled = enabled;
                updated = Some(entry_to_snapshot(&entries[idx]));
                Arc::new(LiveRules { entries })
            } else {
                updated = None;
                Arc::clone(current)
            }
        });
        updated
    }

    /// Toggles the enabled flag of the rule identified by name or 0-based numeric index.
    pub fn toggle_rule_by_id(&self, id: &str) -> Option<RuleSnapshot> {
        let mut updated = None;
        self.inner.rcu(|current| {
            if let Some(idx) = find_rule_index(&current.entries, id) {
                let mut entries = current.entries.clone();
                entries[idx].enabled = !entries[idx].enabled;
                updated = Some(entry_to_snapshot(&entries[idx]));
                Arc::new(LiveRules { entries })
            } else {
                updated = None;
                Arc::clone(current)
            }
        });
        updated
    }

    /// Replaces the entire active rule set atomically, starting all supplied rules enabled.
    pub fn replace_rules(&self, rules: Vec<CompiledRule>) {
        let entries = rules
            .into_iter()
            .map(|rule| LiveRuleEntry {
                rule,
                enabled: true,
            })
            .collect();
        self.inner.store(Arc::new(LiveRules { entries }));
    }

    /// Appends a new enabled rule to the end of the active rule set.
    pub fn add_rule(&self, rule: CompiledRule) -> RuleSnapshot {
        let entry = LiveRuleEntry {
            rule,
            enabled: true,
        };
        let snap = entry_to_snapshot(&entry);
        self.inner.rcu(|current| {
            let mut entries = current.entries.clone();
            entries.push(entry.clone());
            Arc::new(LiveRules { entries })
        });
        snap
    }

    /// Removes the rule identified by name or 0-based numeric index.
    pub fn remove_rule_by_id(&self, id: &str) -> Option<RuleSnapshot> {
        let mut removed = None;
        self.inner.rcu(|current| {
            if let Some(idx) = find_rule_index(&current.entries, id) {
                let mut entries = current.entries.clone();
                let entry = entries.remove(idx);
                removed = Some(entry_to_snapshot(&entry));
                Arc::new(LiveRules { entries })
            } else {
                removed = None;
                Arc::clone(current)
            }
        });
        removed
    }

    /// Toggles the enabled flag of the rule at `index`.
    ///
    /// Returns `Some(new_enabled)` if `index` is in bounds, or `None` otherwise.
    pub fn toggle_rule(&self, index: usize) -> Option<bool> {
        let mut result = None;
        self.inner.rcu(|current| {
            if let Some(target) = current.entries.get(index) {
                let toggled = !target.enabled;
                let mut entries = current.entries.clone();
                entries[index].enabled = toggled;
                result = Some(toggled);
                Arc::new(LiveRules { entries })
            } else {
                result = None;
                Arc::clone(current)
            }
        });
        result
    }

    /// Enables or disables every rule currently loaded.
    pub fn set_all_enabled(&self, enabled: bool) {
        self.inner.rcu(|current| {
            let mut entries = current.entries.clone();
            for entry in &mut entries {
                entry.enabled = enabled;
            }
            Arc::new(LiveRules { entries })
        });
    }

    /// Parses and validates `path` and atomically swaps the rule set on success.
    ///
    /// Existing enabled/disabled toggle states are preserved by rule name for rules
    /// that still exist in the reloaded config; newly added rules start enabled.
    /// On any I/O, TOML syntax, or validation error, the previous valid rule set
    /// remains active and untouched.
    pub fn reload_from_file(&self, path: &Path) -> Result<usize, ConfigError> {
        let cfg = Config::from_file(path)?;
        let count = cfg.rules.len();
        let new_rules = cfg.rules;
        self.inner.rcu(|current| {
            let prev_enabled: HashMap<&str, bool> = current
                .entries
                .iter()
                .map(|entry| (entry.rule.name.as_str(), entry.enabled))
                .collect();
            let entries = new_rules
                .iter()
                .cloned()
                .map(|rule| {
                    let enabled = prev_enabled
                        .get(rule.name.as_str())
                        .copied()
                        .unwrap_or(true);
                    LiveRuleEntry { rule, enabled }
                })
                .collect();
            Arc::new(LiveRules { entries })
        });
        Ok(count)
    }
}

fn entry_to_snapshot(entry: &LiveRuleEntry) -> RuleSnapshot {
    RuleSnapshot {
        name: entry.rule.name.clone(),
        method: entry.rule.method.as_ref().map(|m| m.as_str().to_string()),
        path_pattern: entry.rule.path_pattern.clone(),
        probability: entry.rule.probability,
        action_summary: summarize_action(&entry.rule.action),
        enabled: entry.enabled,
        has_header_match: entry.rule.has_header_match(),
        has_query_match: entry.rule.has_query_match(),
        has_json_match: entry.rule.has_body_match(),
    }
}

fn find_rule_index(entries: &[LiveRuleEntry], id: &str) -> Option<usize> {
    if let Some(pos) = entries.iter().position(|e| e.rule.name == id) {
        return Some(pos);
    }
    if let Ok(idx) = id.parse::<usize>() {
        if idx < entries.len() {
            return Some(idx);
        }
    }
    None
}

/// Human-readable summary of a fault action configuration.
pub fn summarize_action(action: &FaultActionConfig) -> String {
    match action {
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
            ..
        } => match distribution {
            LatencyDistribution::Uniform => {
                let min = min_ms.unwrap_or(0);
                let max = max_ms.unwrap_or(min);
                if min == max {
                    format!("latency {min}ms")
                } else {
                    format!("latency {min}..{max}ms")
                }
            }
            LatencyDistribution::Normal => {
                let mean = mean_ms.unwrap_or(0.0).round() as u64;
                let std_dev = std_dev_ms.unwrap_or(0.0).round() as u64;
                format!("normal {mean}+-{std_dev}ms")
            }
            LatencyDistribution::LogNormal => {
                let median = median_ms.unwrap_or(0.0).round() as u64;
                let sig = sigma.unwrap_or(0.0);
                format!("lognorm med={median}ms s={sig:.2}")
            }
            LatencyDistribution::P99Spike => {
                let base = base_ms.unwrap_or(0);
                let spike = spike_ms.unwrap_or(0);
                format!("p99 {base}/{spike}ms")
            }
        },
        FaultActionConfig::HttpError { status, .. } => format!("http {status}"),
        FaultActionConfig::TruncateBody { keep_percent } => {
            format!("truncate {keep_percent}%")
        }
        FaultActionConfig::BandwidthThrottle { bytes_per_sec } => {
            format!("throttle {bytes_per_sec} B/s")
        }
        FaultActionConfig::CorruptBytes { mode, count } => match mode {
            CorruptMode::BrokenJson => "corrupt json".to_string(),
            CorruptMode::InvalidUtf8 => "corrupt utf8".to_string(),
            CorruptMode::FlipBytes => format!("flip {count} bytes"),
        },
        FaultActionConfig::DropConnection => "drop conn".to_string(),
    }
}

/// Structured event emitted by the proxy and config watcher for live consumers (e.g. TUI).
#[derive(Debug, Clone)]
pub enum ProxyEvent {
    Request {
        timestamp: String,
        method: String,
        path: String,
        tag: String,
        status: String,
        detail: String,
    },
    ConfigReloaded {
        rule_count: usize,
    },
    ConfigReloadFailed {
        error: String,
    },
    RulesChanged {
        summary: String,
    },
}

/// Watches `path` for changes (via its parent directory so atomic editor saves work)
/// and reloads rules into `state` after a ~100ms debounce window.
pub fn start_config_watcher(
    path: PathBuf,
    state: LiveRuleState,
    events: Option<broadcast::Sender<ProxyEvent>>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<JoinHandle<()>, ProxyError> {
    let abs_path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    };

    let target_name = abs_path
        .file_name()
        .map(|n| n.to_os_string())
        .ok_or_else(|| {
            ProxyError::Watcher(format!(
                "config path '{}' has no filename component",
                abs_path.display()
            ))
        })?;

    let parent_dir = match abs_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };

    let (tx, mut rx) = mpsc::channel::<()>(1);
    let callback_target = target_name.clone();

    let mut watcher: RecommendedWatcher =
        notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
            Ok(event) => {
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                let touches_target = event
                    .paths
                    .iter()
                    .any(|p| p.file_name() == Some(callback_target.as_os_str()));
                if touches_target {
                    let _ = tx.try_send(());
                }
            }
            Err(err) => {
                warn!("config watcher reported error: {err}");
            }
        })
        .map_err(|err| ProxyError::Watcher(format!("failed to create file watcher: {err}")))?;

    watcher
        .watch(&parent_dir, RecursiveMode::NonRecursive)
        .map_err(|err| {
            ProxyError::Watcher(format!(
                "failed to watch directory '{}': {err}",
                parent_dir.display()
            ))
        })?;

    debug!(
        "watching '{}' (dir '{}') for config changes",
        abs_path.display(),
        parent_dir.display()
    );

    let handle = tokio::spawn(async move {
        let _watcher = watcher;
        tokio::pin!(shutdown);

        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    debug!("config watcher shutdown signal received");
                    break;
                }
                msg = rx.recv() => {
                    if msg.is_none() {
                        break;
                    }

                    // Coalesce rapid bursts of editor write/rename events.
                    let mut deadline = tokio::time::Instant::now() + WATCH_DEBOUNCE;
                    loop {
                        tokio::select! {
                            _ = &mut shutdown => {
                                debug!("config watcher shutdown signal received during debounce");
                                return;
                            }
                            _ = tokio::time::sleep_until(deadline) => break,
                            more = rx.recv() => {
                                match more {
                                    Some(()) => {
                                        deadline = tokio::time::Instant::now() + WATCH_DEBOUNCE;
                                    }
                                    None => return,
                                }
                            }
                        }
                    }

                    match state.reload_from_file(&abs_path) {
                        Ok(rule_count) => {
                            info!(
                                "reloaded config from '{}' ({rule_count} rules)",
                                abs_path.display()
                            );
                            if let Some(ev_tx) = &events {
                                let _ = ev_tx.send(ProxyEvent::ConfigReloaded { rule_count });
                            }
                        }
                        Err(err) => {
                            let error = err.to_string();
                            warn!(
                                "config reload from '{}' failed (keeping previous rules): {error}",
                                abs_path.display()
                            );
                            if let Some(ev_tx) = &events {
                                let _ = ev_tx.send(ProxyEvent::ConfigReloadFailed { error });
                            }
                        }
                    }
                }
            }
        }
    });

    Ok(handle)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn make_rule(
        name: &str,
        method: Option<Method>,
        path: &str,
        action: FaultActionConfig,
    ) -> CompiledRule {
        CompiledRule::new(name.to_string(), method, path.to_string(), 1.0, action).unwrap()
    }

    #[test]
    fn toggle_and_set_all_enabled_control_matching() {
        let state = LiveRuleState::from_rules(vec![
            make_rule(
                "first",
                Some(Method::GET),
                "/api/*",
                FaultActionConfig::HttpError {
                    status: 503,
                    body: None,
                    headers: BTreeMap::new(),
                },
            ),
            make_rule(
                "second",
                None,
                "/api/orders",
                FaultActionConfig::DropConnection,
            ),
        ]);

        let hits: Vec<String> = state
            .matching_enabled_rules(&Method::GET, "/api/orders")
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(hits, vec!["first", "second"]);

        assert_eq!(state.toggle_rule(0), Some(false));
        let hits: Vec<String> = state
            .matching_enabled_rules(&Method::GET, "/api/orders")
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(hits, vec!["second"]);

        let snaps = state.snapshots();
        assert_eq!(snaps.len(), 2);
        assert!(!snaps[0].enabled);
        assert_eq!(snaps[0].method.as_deref(), Some("GET"));
        assert_eq!(snaps[0].action_summary, "http 503");
        assert!(snaps[1].enabled);
        assert_eq!(snaps[1].method, None);
        assert_eq!(snaps[1].action_summary, "drop conn");

        // Out-of-bounds toggle returns None and preserves state.
        assert_eq!(state.toggle_rule(99), None);

        state.set_all_enabled(false);
        assert!(state
            .matching_enabled_rules(&Method::GET, "/api/orders")
            .is_empty());

        state.set_all_enabled(true);
        assert_eq!(
            state
                .matching_enabled_rules(&Method::GET, "/api/orders")
                .len(),
            2
        );
    }

    #[test]
    fn reload_from_file_swaps_valid_and_preserves_on_error() {
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("faultline.toml");

        let initial_toml = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "rule_v1"
match_path = "/api/*"
probability = 1.0
action = { type = "http_error", status = 418 }
"#;
        fs::write(&cfg_path, initial_toml).unwrap();

        let state = LiveRuleState::from_rules(vec![]);
        assert!(state.snapshots().is_empty());

        let count = state.reload_from_file(&cfg_path).unwrap();
        assert_eq!(count, 1);
        assert_eq!(state.snapshots()[0].name, "rule_v1");

        // Broken TOML syntax must fail and keep rule_v1 intact.
        fs::write(&cfg_path, "this = [not valid toml").unwrap();
        assert!(state.reload_from_file(&cfg_path).is_err());
        assert_eq!(state.snapshots().len(), 1);
        assert_eq!(state.snapshots()[0].name, "rule_v1");

        // Valid TOML with invalid rule semantics must also fail and keep rule_v1.
        let bad_semantic = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "bad_prob"
match_path = "/api/*"
probability = 2.5
action = { type = "drop_connection" }
"#;
        fs::write(&cfg_path, bad_semantic).unwrap();
        assert!(state.reload_from_file(&cfg_path).is_err());
        assert_eq!(state.snapshots().len(), 1);
        assert_eq!(state.snapshots()[0].name, "rule_v1");

        // New valid config replaces rule_v1 cleanly.
        let updated_toml = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "rule_v2_a"
match_path = "/v2/*"
probability = 0.5
action = { type = "latency", min_ms = 10, max_ms = 20 }

[[rules]]
name = "rule_v2_b"
match_path = "/v2/*"
probability = 1.0
action = { type = "truncate_body", keep_percent = 50 }
"#;
        fs::write(&cfg_path, updated_toml).unwrap();
        let count = state.reload_from_file(&cfg_path).unwrap();
        assert_eq!(count, 2);
        let snaps = state.snapshots();
        assert_eq!(snaps[0].name, "rule_v2_a");
        assert_eq!(snaps[0].action_summary, "latency 10..20ms");
        assert_eq!(snaps[1].name, "rule_v2_b");
        assert_eq!(snaps[1].action_summary, "truncate 50%");
    }

    #[test]
    fn reload_from_file_preserves_enabled_toggles_by_name() {
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("faultline.toml");

        let v1 = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "rule_a"
match_path = "/a"
probability = 1.0
action = { type = "http_error", status = 418 }
"#;
        fs::write(&cfg_path, v1).unwrap();

        let state = LiveRuleState::from_rules(vec![]);
        state.reload_from_file(&cfg_path).unwrap();
        assert_eq!(state.toggle_rule(0), Some(false));
        assert!(!state.snapshots()[0].enabled);

        let v2 = r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "rule_a"
match_path = "/a"
probability = 1.0
action = { type = "http_error", status = 503 }

[[rules]]
name = "rule_b"
match_path = "/b"
probability = 1.0
action = { type = "drop_connection" }
"#;
        fs::write(&cfg_path, v2).unwrap();
        let count = state.reload_from_file(&cfg_path).unwrap();
        assert_eq!(count, 2);

        let snaps = state.snapshots();
        assert_eq!(snaps[0].name, "rule_a");
        assert_eq!(snaps[0].action_summary, "http 503");
        assert!(!snaps[0].enabled);
        assert_eq!(snaps[1].name, "rule_b");
        assert!(snaps[1].enabled);
    }
}
