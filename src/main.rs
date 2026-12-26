use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use owo_colors::{OwoColorize, Stream};
use tokio::sync::{broadcast, mpsc, Notify};
use tracing_subscriber::EnvFilter;

use faultline::cli::{resolve_cli, Cli, CliAction, Command};
use faultline::config::ValidatedConfig;
use faultline::proxy::{self, ProxyError, ProxyOptions};
use faultline::reload::{self, ProxyEvent, RuleSnapshot};
use faultline::tui::{
    self, TuiCommand, TuiHeaderInfo, TuiLogEntry, TuiRuleRow, TuiState, TuiUpdate,
};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let (watch_path, tui_enabled, json_enabled) = match &cli.command {
        Some(Command::Up {
            config,
            watch,
            tui,
            json,
            ..
        }) => {
            let wp = if *watch { Some(config.clone()) } else { None };
            (wp, *tui, *json)
        }
        Some(Command::Check { json, .. }) => (None, false, *json),
        None => (None, cli.tui, cli.json),
    };

    if !tui_enabled && !json_enabled {
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }

    let action = match resolve_cli(cli) {
        Ok(action) => action,
        Err(err) => {
            if json_enabled {
                eprintln!(
                    "{}",
                    serde_json::json!({ "event": "error", "error": err.to_string() })
                );
            } else {
                eprintln!("error: {err}");
            }
            return ExitCode::FAILURE;
        }
    };

    match action {
        CliAction::Check { path, config } => {
            if json_enabled {
                let payload = serde_json::json!({
                    "valid": true,
                    "path": path.display().to_string(),
                    "listen": config.listen.to_string(),
                    "upstream": config.upstream.to_string(),
                    "rule_count": config.rules.len(),
                    "seed": config.seed,
                    "metrics_listen": config.metrics_listen.map(|a| a.to_string()),
                    "control_listen": config.control_listen.map(|a| a.to_string()),
                });
                println!("{payload}");
                let _ = io::stdout().flush();
            } else {
                let seed_display = config
                    .seed
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "random".to_string());
                println!(
                    "✓ {} is valid ({} -> {}, {} rules, seed: {})",
                    path.display(),
                    config.listen,
                    config.upstream,
                    config.rules.len(),
                    seed_display
                );
            }
            ExitCode::SUCCESS
        }
        CliAction::Run(config) => {
            let result = if tui_enabled {
                run_with_tui(config, watch_path).await
            } else if json_enabled {
                run_json_mode(config, watch_path).await
            } else {
                match watch_path {
                    None => proxy::run_proxy(config).await,
                    Some(path) => run_with_watcher(config, path).await,
                }
            };
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    if json_enabled {
                        eprintln!(
                            "{}",
                            serde_json::json!({ "event": "error", "error": err.to_string() })
                        );
                    } else {
                        eprintln!("error: {err}");
                    }
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn emit_json_line(value: &serde_json::Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

async fn run_json_mode(
    config: ValidatedConfig,
    watch_path: Option<PathBuf>,
) -> Result<(), ProxyError> {
    let upstream = config.upstream.clone();
    let shutdown = Arc::new(Notify::new());
    let (event_tx, mut event_rx) = broadcast::channel::<ProxyEvent>(1024);

    let proxy_shutdown = shutdown.clone();
    let options = ProxyOptions {
        event_tx: Some(event_tx.clone()),
        quiet_logs: true,
    };
    let handle = proxy::bind_and_serve_with_options(config, options, async move {
        proxy_shutdown.notified().await;
    })
    .await?;

    let watching = watch_path.is_some();
    let watcher_task = if let Some(path) = watch_path {
        let watcher_shutdown = shutdown.clone();
        match reload::start_config_watcher(
            path,
            handle.live_state.clone(),
            Some(event_tx.clone()),
            async move {
                watcher_shutdown.notified().await;
            },
        ) {
            Ok(task) => Some(task),
            Err(err) => {
                shutdown.notify_waiters();
                let _ = handle.task.await;
                return Err(err);
            }
        }
    } else {
        None
    };

    emit_json_line(&serde_json::json!({
        "event": "ready",
        "version": env!("CARGO_PKG_VERSION"),
        "seed": handle.seed,
        "listen": handle.addr.to_string(),
        "upstream": upstream.to_string(),
        "metrics_url": handle.metrics_addr.map(|a| format!("http://{a}/metrics")),
        "control_url": handle.control_addr.map(|a| format!("http://{a}")),
        "watching": watching,
        "rule_count": handle.live_state.rule_count(),
    }));

    let log_shutdown = shutdown.clone();
    let log_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = log_shutdown.notified() => break,
                event = event_rx.recv() => {
                    match event {
                        Ok(ProxyEvent::Request {
                            timestamp,
                            method,
                            path,
                            tag,
                            status,
                            detail,
                        }) => {
                            emit_json_line(&serde_json::json!({
                                "event": "request",
                                "timestamp": timestamp,
                                "method": method,
                                "path": path,
                                "tag": tag,
                                "status": status,
                                "detail": detail,
                            }));
                        }
                        Ok(ProxyEvent::ConfigReloaded { rule_count }) => {
                            emit_json_line(&serde_json::json!({
                                "event": "config_reloaded",
                                "rule_count": rule_count,
                            }));
                        }
                        Ok(ProxyEvent::ConfigReloadFailed { error }) => {
                            emit_json_line(&serde_json::json!({
                                "event": "config_reload_failed",
                                "error": error,
                            }));
                        }
                        Ok(ProxyEvent::RulesChanged { summary }) => {
                            emit_json_line(&serde_json::json!({
                                "event": "rules_changed",
                                "summary": summary,
                            }));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    drop(event_tx);
    let _ = tokio::signal::ctrl_c().await;
    shutdown.notify_waiters();

    let proxy_res = handle
        .task
        .await
        .map_err(|err| ProxyError::Upstream(format!("proxy task panicked: {err}")))?;
    if let Some(task) = watcher_task {
        let _ = task.await;
    }
    let _ = log_task.await;
    proxy_res
}

async fn run_with_watcher(config: ValidatedConfig, watch_path: PathBuf) -> Result<(), ProxyError> {
    let upstream = config.upstream.clone();
    let shutdown = Arc::new(Notify::new());

    let proxy_shutdown = shutdown.clone();
    let handle = proxy::bind_and_serve(config, async move {
        proxy_shutdown.notified().await;
    })
    .await?;

    let (event_tx, mut event_rx) = broadcast::channel::<ProxyEvent>(64);
    let watcher_shutdown = shutdown.clone();
    let watcher_task = match reload::start_config_watcher(
        watch_path.clone(),
        handle.live_state.clone(),
        Some(event_tx),
        async move {
            watcher_shutdown.notified().await;
        },
    ) {
        Ok(task) => task,
        Err(err) => {
            shutdown.notify_waiters();
            let _ = handle.task.await;
            return Err(err);
        }
    };

    let watch_log_shutdown = shutdown.clone();
    let watch_path_display = watch_path.display().to_string();
    let watch_log_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = watch_log_shutdown.notified() => break,
                event = event_rx.recv() => {
                    match event {
                        Ok(ProxyEvent::ConfigReloaded { rule_count }) => {
                            let tag = "[RELOAD]"
                                .if_supports_color(Stream::Stdout, |s| s.cyan());
                            println!("{tag} reloaded {watch_path_display} ({rule_count} rules)");
                        }
                        Ok(ProxyEvent::ConfigReloadFailed { error }) => {
                            let tag = "[RELOAD ERR]"
                                .if_supports_color(Stream::Stderr, |s| s.red());
                            eprintln!("{tag} reload failed (keeping previous rules): {error}");
                        }
                        Ok(ProxyEvent::RulesChanged { summary }) => {
                            let tag = "[CONTROL]"
                                .if_supports_color(Stream::Stdout, |s| s.cyan());
                            println!("{tag} {summary}");
                        }
                        Ok(ProxyEvent::Request { .. }) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    proxy::print_banner(
        handle.seed,
        handle.addr,
        &upstream,
        handle.metrics_addr,
        handle.control_addr,
    );
    println!("  Watching {} for live rule reloads", watch_path.display());

    let _ = tokio::signal::ctrl_c().await;
    shutdown.notify_waiters();

    let proxy_res = handle
        .task
        .await
        .map_err(|err| ProxyError::Upstream(format!("proxy task panicked: {err}")))?;
    let _ = watcher_task.await;
    let _ = watch_log_task.await;
    proxy_res
}

async fn run_with_tui(
    config: ValidatedConfig,
    watch_path: Option<PathBuf>,
) -> Result<(), ProxyError> {
    let upstream = config.upstream.clone();
    let shutdown = Arc::new(Notify::new());
    let (event_tx, mut event_rx) = broadcast::channel::<ProxyEvent>(1024);

    let proxy_shutdown = shutdown.clone();
    let options = ProxyOptions {
        event_tx: Some(event_tx.clone()),
        quiet_logs: true,
    };
    let handle = proxy::bind_and_serve_with_options(config, options, async move {
        proxy_shutdown.notified().await;
    })
    .await?;

    let watching = watch_path.is_some();
    let watcher_task = if let Some(path) = watch_path {
        let watcher_shutdown = shutdown.clone();
        match reload::start_config_watcher(
            path,
            handle.live_state.clone(),
            Some(event_tx.clone()),
            async move {
                watcher_shutdown.notified().await;
            },
        ) {
            Ok(task) => Some(task),
            Err(err) => {
                shutdown.notify_waiters();
                let _ = handle.task.await;
                return Err(err);
            }
        }
    } else {
        None
    };

    let header = TuiHeaderInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        seed: handle.seed,
        listen: handle.addr.to_string(),
        upstream: upstream.to_string(),
        metrics_url: handle
            .metrics_addr
            .map(|addr| format!("http://{addr}/metrics")),
        control_url: handle.control_addr.map(|addr| format!("http://{addr}")),
        watching,
    };
    let initial_rules = snapshots_to_tui_rows(handle.live_state.snapshots());
    let initial_state = TuiState::new(header, initial_rules);

    let (update_tx, update_rx) = mpsc::unbounded_channel::<TuiUpdate>();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<TuiCommand>();

    let bridge_shutdown = shutdown.clone();
    let bridge_live_state = handle.live_state.clone();
    let bridge_update_tx = update_tx.clone();
    let bridge_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = bridge_shutdown.notified() => break,
                event = event_rx.recv() => {
                    match event {
                        Ok(ProxyEvent::Request {
                            timestamp,
                            method,
                            path,
                            tag,
                            status,
                            detail,
                        }) => {
                            let _ = bridge_update_tx.send(TuiUpdate::Log(TuiLogEntry {
                                timestamp,
                                method,
                                path,
                                tag,
                                status,
                                detail,
                            }));
                        }
                        Ok(ProxyEvent::ConfigReloaded { rule_count }) => {
                            let rows = snapshots_to_tui_rows(bridge_live_state.snapshots());
                            let _ = bridge_update_tx.send(TuiUpdate::RulesRefreshed(rows));
                            let _ = bridge_update_tx.send(TuiUpdate::StatusBanner(format!(
                                "Reloaded config ({rule_count} rules)"
                            )));
                        }
                        Ok(ProxyEvent::ConfigReloadFailed { error }) => {
                            let _ = bridge_update_tx.send(TuiUpdate::StatusBanner(format!(
                                "Reload failed: {error}"
                            )));
                        }
                        Ok(ProxyEvent::RulesChanged { summary }) => {
                            let rows = snapshots_to_tui_rows(bridge_live_state.snapshots());
                            let _ = bridge_update_tx.send(TuiUpdate::RulesRefreshed(rows));
                            let _ = bridge_update_tx.send(TuiUpdate::StatusBanner(summary));
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            let _ = bridge_update_tx.send(TuiUpdate::StatusBanner(format!(
                                "Skipped {skipped} log events (high throughput)"
                            )));
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    let cmd_shutdown = shutdown.clone();
    let cmd_live_state = handle.live_state.clone();
    let cmd_update_tx = update_tx;
    let cmd_task = tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                TuiCommand::ToggleRule(idx) => {
                    if let Some(enabled) = cmd_live_state.toggle_rule(idx) {
                        let rows = snapshots_to_tui_rows(cmd_live_state.snapshots());
                        let _ = cmd_update_tx.send(TuiUpdate::RulesRefreshed(rows));
                        let state_label = if enabled { "enabled" } else { "disabled" };
                        let _ = cmd_update_tx.send(TuiUpdate::StatusBanner(format!(
                            "Rule #{} {state_label}",
                            idx + 1
                        )));
                    }
                }
                TuiCommand::EnableAll => {
                    cmd_live_state.set_all_enabled(true);
                    let rows = snapshots_to_tui_rows(cmd_live_state.snapshots());
                    let _ = cmd_update_tx.send(TuiUpdate::RulesRefreshed(rows));
                    let _ = cmd_update_tx
                        .send(TuiUpdate::StatusBanner("All rules enabled".to_string()));
                }
                TuiCommand::DisableAll => {
                    cmd_live_state.set_all_enabled(false);
                    let rows = snapshots_to_tui_rows(cmd_live_state.snapshots());
                    let _ = cmd_update_tx.send(TuiUpdate::RulesRefreshed(rows));
                    let _ = cmd_update_tx
                        .send(TuiUpdate::StatusBanner("All rules disabled".to_string()));
                }
                TuiCommand::Quit => {
                    cmd_shutdown.notify_waiters();
                    break;
                }
            }
        }
    });

    drop(event_tx);
    let tui_res = tui::run_tui_loop(initial_state, update_rx, cmd_tx).await;

    shutdown.notify_waiters();
    let proxy_res = handle
        .task
        .await
        .map_err(|err| ProxyError::Upstream(format!("proxy task panicked: {err}")))?;
    if let Some(task) = watcher_task {
        let _ = task.await;
    }
    let _ = bridge_task.await;
    let _ = cmd_task.await;

    tui_res.map_err(|err| ProxyError::Upstream(format!("TUI error: {err}")))?;
    proxy_res
}

fn snapshots_to_tui_rows(snapshots: Vec<RuleSnapshot>) -> Vec<TuiRuleRow> {
    snapshots
        .into_iter()
        .map(|s| TuiRuleRow {
            name: s.name,
            method: s.method,
            path_pattern: s.path_pattern,
            probability: s.probability,
            action_summary: s.action_summary,
            enabled: s.enabled,
        })
        .collect()
}
