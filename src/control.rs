//! Live Control HTTP API for toggling rules, updating configs, inspecting stats, and reseeding.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::config::{validate_rule, RuleConfig};
use crate::metrics::{MetricsRegistry, MetricsSnapshot};
use crate::proxy::ProxyError;
use crate::reload::{LiveRuleState, ProxyEvent, RuleSnapshot};
use crate::rng::DeterministicRng;

/// Maximum JSON request body accepted by the Control API (1 MiB).
const MAX_CONTROL_BODY_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
struct ControlState {
    live_state: LiveRuleState,
    rng: DeterministicRng,
    metrics: MetricsRegistry,
    current_seed: Arc<AtomicU64>,
    event_tx: Option<broadcast::Sender<ProxyEvent>>,
}

#[derive(Debug, Clone, Serialize)]
struct IndexedRule {
    index: usize,
    #[serde(flatten)]
    rule: RuleSnapshot,
}

#[derive(Debug, Serialize)]
struct HealthResponse<'a> {
    status: &'a str,
    version: &'a str,
    seed: u64,
    rule_count: usize,
}

#[derive(Debug, Serialize)]
struct StatsResponse {
    seed: u64,
    rule_count: usize,
    metrics: MetricsSnapshot,
}

#[derive(Debug, Deserialize)]
struct SeedRequest {
    seed: u64,
}

#[derive(Debug, Serialize)]
struct SeedResponse {
    seed: u64,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

fn json_response<T: Serialize>(status: StatusCode, payload: &T) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(payload)
        .unwrap_or_else(|e| format!(r#"{{"error":"serialization_error: {e}"}}"#).into_bytes());
    let mut resp = Response::new(Full::new(Bytes::from(body)));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(
        status,
        &ErrorBody {
            error: message.into(),
        },
    )
}

fn indexed_rules(live_state: &LiveRuleState) -> Vec<IndexedRule> {
    live_state
        .snapshots()
        .into_iter()
        .enumerate()
        .map(|(index, rule)| IndexedRule { index, rule })
        .collect()
}

fn notify_changed(state: &ControlState, summary: String) {
    if let Some(tx) = &state.event_tx {
        let _ = tx.send(ProxyEvent::RulesChanged { summary });
    }
}

async fn read_json_body<T: for<'de> Deserialize<'de>>(req: Request<Incoming>) -> Result<T, String> {
    let collected = Limited::new(req.into_body(), MAX_CONTROL_BODY_BYTES)
        .collect()
        .await
        .map_err(|_| "request body exceeded 1 MiB limit or failed to read".to_string())?;
    serde_json::from_slice::<T>(&collected.to_bytes())
        .map_err(|err| format!("invalid JSON payload: {err}"))
}

fn decode_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

async fn handle_control_request(
    state: ControlState,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    match (&method, segments.as_slice()) {
        (&Method::GET, ["health"]) => json_response(
            StatusCode::OK,
            &HealthResponse {
                status: "ok",
                version: env!("CARGO_PKG_VERSION"),
                seed: state.current_seed.load(Ordering::Relaxed),
                rule_count: state.live_state.rule_count(),
            },
        ),
        (&Method::GET, ["stats"]) => json_response(
            StatusCode::OK,
            &StatsResponse {
                seed: state.current_seed.load(Ordering::Relaxed),
                rule_count: state.live_state.rule_count(),
                metrics: state.metrics.snapshot(),
            },
        ),
        (&Method::GET, ["rules"]) => {
            json_response(StatusCode::OK, &indexed_rules(&state.live_state))
        }
        (&Method::POST, ["rules", "enable-all"]) => {
            state.live_state.set_all_enabled(true);
            notify_changed(&state, "Control API enabled all rules".to_string());
            json_response(StatusCode::OK, &indexed_rules(&state.live_state))
        }
        (&Method::POST, ["rules", "disable-all"]) => {
            state.live_state.set_all_enabled(false);
            notify_changed(&state, "Control API disabled all rules".to_string());
            json_response(StatusCode::OK, &indexed_rules(&state.live_state))
        }
        (&Method::POST, ["rules", raw_id, "enable"]) => {
            let id = decode_segment(raw_id);
            match state.live_state.set_rule_enabled_by_id(&id, true) {
                Some(snap) => {
                    notify_changed(&state, format!("Control API enabled rule '{}'", snap.name));
                    json_response(StatusCode::OK, &snap)
                }
                None => error_response(StatusCode::NOT_FOUND, format!("rule '{id}' not found")),
            }
        }
        (&Method::POST, ["rules", raw_id, "disable"]) => {
            let id = decode_segment(raw_id);
            match state.live_state.set_rule_enabled_by_id(&id, false) {
                Some(snap) => {
                    notify_changed(&state, format!("Control API disabled rule '{}'", snap.name));
                    json_response(StatusCode::OK, &snap)
                }
                None => error_response(StatusCode::NOT_FOUND, format!("rule '{id}' not found")),
            }
        }
        (&Method::POST, ["rules", raw_id, "toggle"]) => {
            let id = decode_segment(raw_id);
            match state.live_state.toggle_rule_by_id(&id) {
                Some(snap) => {
                    let label = if snap.enabled { "enabled" } else { "disabled" };
                    notify_changed(&state, format!("Control API {label} rule '{}'", snap.name));
                    json_response(StatusCode::OK, &snap)
                }
                None => error_response(StatusCode::NOT_FOUND, format!("rule '{id}' not found")),
            }
        }
        (&Method::POST, ["rules"]) => match read_json_body::<RuleConfig>(req).await {
            Ok(rule_cfg) => {
                let next_idx = state.live_state.rule_count();
                match validate_rule(next_idx, rule_cfg) {
                    Ok(compiled) => {
                        let snap = state.live_state.add_rule(compiled);
                        notify_changed(&state, format!("Control API added rule '{}'", snap.name));
                        json_response(StatusCode::CREATED, &snap)
                    }
                    Err(err) => error_response(StatusCode::BAD_REQUEST, err.to_string()),
                }
            }
            Err(err) => error_response(StatusCode::BAD_REQUEST, err),
        },
        (&Method::PUT, ["rules"]) => match read_json_body::<Vec<RuleConfig>>(req).await {
            Ok(rule_cfgs) => {
                let mut compiled = Vec::with_capacity(rule_cfgs.len());
                for (idx, cfg) in rule_cfgs.into_iter().enumerate() {
                    match validate_rule(idx, cfg) {
                        Ok(rule) => compiled.push(rule),
                        Err(err) => {
                            return error_response(StatusCode::BAD_REQUEST, err.to_string());
                        }
                    }
                }
                let count = compiled.len();
                state.live_state.replace_rules(compiled);
                notify_changed(
                    &state,
                    format!("Control API replaced rules ({count} total)"),
                );
                json_response(StatusCode::OK, &indexed_rules(&state.live_state))
            }
            Err(err) => error_response(StatusCode::BAD_REQUEST, err),
        },
        (&Method::DELETE, ["rules", raw_id]) => {
            let id = decode_segment(raw_id);
            match state.live_state.remove_rule_by_id(&id) {
                Some(snap) => {
                    notify_changed(&state, format!("Control API removed rule '{}'", snap.name));
                    json_response(StatusCode::OK, &snap)
                }
                None => error_response(StatusCode::NOT_FOUND, format!("rule '{id}' not found")),
            }
        }
        (&Method::POST, ["seed"]) => match read_json_body::<SeedRequest>(req).await {
            Ok(body) => {
                state.rng.reseed(body.seed);
                state.current_seed.store(body.seed, Ordering::Relaxed);
                notify_changed(
                    &state,
                    format!("Control API reseeded PRNG to {}", body.seed),
                );
                json_response(StatusCode::OK, &SeedResponse { seed: body.seed })
            }
            Err(err) => error_response(StatusCode::BAD_REQUEST, err),
        },
        _ => error_response(StatusCode::NOT_FOUND, "not_found"),
    }
}

pub async fn bind_and_serve_control(
    addr: SocketAddr,
    live_state: LiveRuleState,
    rng: DeterministicRng,
    metrics: MetricsRegistry,
    current_seed: Arc<AtomicU64>,
    event_tx: Option<broadcast::Sender<ProxyEvent>>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(SocketAddr, JoinHandle<()>), ProxyError> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| ProxyError::Bind { addr, source })?;
    let local_addr = listener
        .local_addr()
        .map_err(|source| ProxyError::Bind { addr, source })?;

    let state = ControlState {
        live_state,
        rng,
        metrics,
        current_seed,
        event_tx,
    };

    let task = tokio::spawn(async move {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    debug!("control server shutdown signal received");
                    break;
                }
                accept_res = listener.accept() => {
                    let (stream, _) = match accept_res {
                        Ok(pair) => pair,
                        Err(err) => {
                            warn!("failed to accept control connection: {err}");
                            continue;
                        }
                    };
                    let io = TokioIo::new(stream);
                    let conn_state = state.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req: Request<Incoming>| {
                            let req_state = conn_state.clone();
                            async move {
                                Ok::<_, hyper::Error>(handle_control_request(req_state, req).await)
                            }
                        });
                        if let Err(err) = http1::Builder::new().serve_connection(io, service).await {
                            debug!("control connection closed: {err}");
                        }
                    });
                }
            }
        }
    });

    Ok((local_addr, task))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FaultActionConfig;
    use crate::matcher::CompiledRule;

    #[test]
    fn decodes_percent_encoded_rule_ids() {
        assert_eq!(decode_segment("my%2Drule%201"), "my-rule 1");
        assert_eq!(decode_segment("simple_rule"), "simple_rule");
    }

    #[test]
    fn indexed_rules_preserves_order_and_indices() {
        let state = LiveRuleState::from_rules(vec![
            CompiledRule::new(
                "alpha".to_string(),
                None,
                "/a".to_string(),
                1.0,
                FaultActionConfig::DropConnection,
            )
            .unwrap(),
            CompiledRule::new(
                "beta".to_string(),
                None,
                "/b".to_string(),
                0.5,
                FaultActionConfig::DropConnection,
            )
            .unwrap(),
        ]);

        let list = indexed_rules(&state);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].index, 0);
        assert_eq!(list[0].rule.name, "alpha");
        assert_eq!(list[1].index, 1);
        assert_eq!(list[1].rule.name, "beta");

        let json = serde_json::to_value(&list).unwrap();
        assert_eq!(json[0]["index"], 0);
        assert_eq!(json[0]["name"], "alpha");
    }
}
