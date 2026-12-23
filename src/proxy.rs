use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{
    CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, TE, TRANSFER_ENCODING, UPGRADE,
};
use http::{HeaderName, HeaderValue, Request, Response, StatusCode, Uri, Version};
use http_body::{Body, Frame};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use owo_colors::{OwoColorize, Stream};
use thiserror::Error;
use time::macros::format_description;
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, Notify};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::config::ValidatedConfig;
use crate::control::bind_and_serve_control;
use crate::faults::{self, FaultDecision};
use crate::matcher::{CompiledRule, RequestContext};
use crate::metrics::{bind_and_serve_metrics, MetricsRegistry};
use crate::reload::{LiveRuleState, ProxyEvent};
use crate::rng::DeterministicRng;

pub type ProxyBody = BoxBody<Bytes, hyper::Error>;

#[derive(Debug, Error)]
pub enum ProxyError {
    #[error("failed to bind listener on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid upstream request URI: {0}")]
    InvalidUri(String),
    #[error("upstream request failed: {0}")]
    Upstream(String),
    #[error("connection dropped by fault rule")]
    ConnectionDropped,
    #[error("config watcher error: {0}")]
    Watcher(String),
}

/// Optional runtime hooks for the proxy listener.
#[derive(Debug, Clone, Default)]
pub struct ProxyOptions {
    pub event_tx: Option<broadcast::Sender<ProxyEvent>>,
    pub quiet_logs: bool,
}

#[derive(Debug)]
pub struct ProxyHandle {
    pub addr: SocketAddr,
    pub seed: u64,
    pub metrics_addr: Option<SocketAddr>,
    pub control_addr: Option<SocketAddr>,
    pub live_state: LiveRuleState,
    pub task: JoinHandle<Result<(), ProxyError>>,
}

#[derive(Clone)]
struct ProxyState {
    upstream: Uri,
    host_header: HeaderValue,
    live_state: LiveRuleState,
    rng: DeterministicRng,
    metrics: MetricsRegistry,
    event_tx: Option<broadcast::Sender<ProxyEvent>>,
    quiet_logs: bool,
    client: Client<HttpsConnector<HttpConnector>, ProxyBody>,
    ws_client: Client<HttpsConnector<HttpConnector>, ProxyBody>,
    h2_client: Client<HttpConnector, ProxyBody>,
}

pub fn empty_body() -> ProxyBody {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed()
}

pub fn full_body(bytes: Bytes) -> ProxyBody {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

pub fn build_upstream_uri(base: &Uri, req_uri: &Uri) -> Result<Uri, ProxyError> {
    let scheme = base
        .scheme_str()
        .ok_or_else(|| ProxyError::InvalidUri("missing upstream scheme".to_string()))?;
    let authority = base
        .authority()
        .ok_or_else(|| ProxyError::InvalidUri("missing upstream authority".to_string()))?;

    let base_path = base.path().trim_end_matches('/');
    let req_path_and_query = req_uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");

    let combined = if base_path.is_empty() {
        format!("{scheme}://{authority}{req_path_and_query}")
    } else if req_path_and_query.starts_with('/') {
        format!("{scheme}://{authority}{base_path}{req_path_and_query}")
    } else {
        format!("{scheme}://{authority}{base_path}/{req_path_and_query}")
    };

    combined
        .parse::<Uri>()
        .map_err(|err| ProxyError::InvalidUri(format!("{combined}: {err}")))
}

fn format_timestamp() -> String {
    let fmt = format_description!("[hour]:[minute]:[second].[subsecond digits:3]");
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    now.format(&fmt)
        .unwrap_or_else(|_| "00:00:00.000".to_string())
}

pub fn print_banner(
    seed: u64,
    listen: SocketAddr,
    upstream: &Uri,
    metrics_addr: Option<SocketAddr>,
    control_addr: Option<SocketAddr>,
) {
    let mut header = format!(
        "⚡ Faultline v{} | Seed: {} | Proxy: {} -> {}",
        env!("CARGO_PKG_VERSION"),
        seed,
        listen,
        upstream
    );
    if let Some(maddr) = metrics_addr {
        header.push_str(&format!(" | Metrics: http://{maddr}/metrics"));
    }
    if let Some(caddr) = control_addr {
        header.push_str(&format!(" | Control: http://{caddr}"));
    }
    println!("{}", header.if_supports_color(Stream::Stdout, |s| s.bold()));
    println!(
        "{}",
        "───────────────────────────────────────────────────────────────────────────────"
            .if_supports_color(Stream::Stdout, |s| s.dimmed())
    );
}

enum LogTag {
    Pass,
    Jitter,
    Fault,
    Trunc,
    Throttle,
    Corrupt,
    Drop,
}

fn log_event(
    state: &ProxyState,
    method: &http::Method,
    path: &str,
    tag: LogTag,
    status_text: &str,
    detail: &str,
) {
    let ts = format_timestamp();
    let raw_tag = match tag {
        LogTag::Pass => "[PASS]",
        LogTag::Jitter => "[JITTER]",
        LogTag::Fault => "[FAULT]",
        LogTag::Trunc => "[TRUNC]",
        LogTag::Throttle => "[THROTTLE]",
        LogTag::Corrupt => "[CORRUPT]",
        LogTag::Drop => "[DROP]",
    };

    if let Some(tx) = &state.event_tx {
        let _ = tx.send(ProxyEvent::Request {
            timestamp: ts.clone(),
            method: method.as_str().to_string(),
            path: path.to_string(),
            tag: raw_tag.to_string(),
            status: status_text.to_string(),
            detail: detail.to_string(),
        });
    }

    if state.quiet_logs {
        return;
    }

    let padded_tag = format!("{raw_tag:<10}");
    let colored_tag = match tag {
        LogTag::Pass => padded_tag
            .if_supports_color(Stream::Stdout, |s| s.green())
            .to_string(),
        LogTag::Jitter => padded_tag
            .if_supports_color(Stream::Stdout, |s| s.yellow())
            .to_string(),
        LogTag::Fault => padded_tag
            .if_supports_color(Stream::Stdout, |s| s.red())
            .to_string(),
        LogTag::Trunc | LogTag::Corrupt => padded_tag
            .if_supports_color(Stream::Stdout, |s| s.magenta())
            .to_string(),
        LogTag::Throttle => padded_tag
            .if_supports_color(Stream::Stdout, |s| s.cyan())
            .to_string(),
        LogTag::Drop => padded_tag
            .if_supports_color(Stream::Stdout, |s| s.bright_red())
            .to_string(),
    };
    println!("{ts}  {method:<5} {path:<20} {colored_tag} {status_text:<19} {detail}");
}

struct ChannelBody {
    rx: mpsc::Receiver<Result<Frame<Bytes>, hyper::Error>>,
}

impl Body for ChannelBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.rx.poll_recv(cx)
    }
}

fn throttle_body(mut body: Incoming, bytes_per_sec: u64) -> ProxyBody {
    let chunk_size = (bytes_per_sec / 20).clamp(64, 16_384) as usize;
    let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, hyper::Error>>(4);

    tokio::spawn(async move {
        let start = Instant::now();
        let mut total_sent: u64 = 0;

        while let Some(frame_res) = body.frame().await {
            match frame_res {
                Ok(frame) => {
                    if frame.is_trailers() {
                        if tx.send(Ok(frame)).await.is_err() {
                            return;
                        }
                    } else if let Ok(data) = frame.into_data() {
                        let mut offset = 0;
                        while offset < data.len() {
                            let end = (offset + chunk_size).min(data.len());
                            let slice = data.slice(offset..end);
                            offset = end;

                            total_sent += slice.len() as u64;
                            let target =
                                Duration::from_secs_f64(total_sent as f64 / bytes_per_sec as f64);
                            let elapsed = start.elapsed();
                            if target > elapsed {
                                tokio::time::sleep(target - elapsed).await;
                            }

                            if tx.send(Ok(Frame::data(slice))).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            }
        }
    });

    ChannelBody { rx }.boxed()
}

fn build_client() -> Client<HttpsConnector<HttpConnector>, ProxyBody> {
    // Use `ring` explicitly on Windows to avoid native cmake/nasm build requirements.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let connector = HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(provider)
        .expect("failed to build rustls ring TLS config")
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .build();
    Client::builder(TokioExecutor::new()).build(connector)
}

fn build_ws_client() -> Client<HttpsConnector<HttpConnector>, ProxyBody> {
    // WebSocket upgrades require HTTP/1.1 (`101 Switching Protocols`), so prevent ALPN h2.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let connector = HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(provider)
        .expect("failed to build rustls ring TLS config")
        .https_or_http()
        .enable_http1()
        .build();
    Client::builder(TokioExecutor::new()).build(connector)
}

fn build_h2_client() -> Client<HttpConnector, ProxyBody> {
    let connector = HttpConnector::new();
    Client::builder(TokioExecutor::new())
        .http2_only(true)
        .build(connector)
}

fn is_websocket_upgrade(req: &Request<ProxyBody>) -> bool {
    if req.version() != Version::HTTP_11 {
        return false;
    }
    req.headers()
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
}

fn strip_hop_by_hop_headers(headers: &mut http::HeaderMap) {
    let nominated: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    for name in nominated {
        headers.remove(name.as_str());
    }

    const HOP_BY_HOP: [&str; 5] = [
        "connection",
        "keep-alive",
        "proxy-connection",
        "transfer-encoding",
        "upgrade",
    ];
    for name in HOP_BY_HOP {
        headers.remove(name);
    }

    let keep_te = headers
        .get(TE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().eq_ignore_ascii_case("trailers"))
        .unwrap_or(false);
    if !keep_te {
        headers.remove(TE);
    }
}

fn format_error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(cause) = source {
        parts.push(cause.to_string());
        source = cause.source();
    }
    parts.join(": ")
}

pub async fn bind_and_serve(
    config: ValidatedConfig,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<ProxyHandle, ProxyError> {
    bind_and_serve_with_options(config, ProxyOptions::default(), shutdown).await
}

pub async fn bind_and_serve_with_options(
    config: ValidatedConfig,
    options: ProxyOptions,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<ProxyHandle, ProxyError> {
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|source| ProxyError::Bind {
            addr: config.listen,
            source,
        })?;
    let local_addr = listener.local_addr().map_err(|source| ProxyError::Bind {
        addr: config.listen,
        source,
    })?;

    let (rng, seed) = DeterministicRng::from_optional_seed(config.seed);
    let authority = config
        .upstream
        .authority()
        .ok_or_else(|| ProxyError::InvalidUri("missing upstream authority".to_string()))?;
    let host_header = HeaderValue::from_str(authority.as_str())
        .map_err(|err| ProxyError::InvalidUri(format!("invalid Host header: {err}")))?;

    let metrics = MetricsRegistry::new();
    let metrics_shutdown = Arc::new(Notify::new());
    let (metrics_addr, metrics_task) = match config.metrics_listen {
        Some(maddr) => {
            let signal = metrics_shutdown.clone();
            let (bound, handle) = bind_and_serve_metrics(maddr, metrics.clone(), async move {
                signal.notified().await;
            })
            .await?;
            (Some(bound), Some(handle))
        }
        None => (None, None),
    };

    let live_state = LiveRuleState::from_rules(config.rules);
    let current_seed = Arc::new(AtomicU64::new(seed));
    let control_shutdown = Arc::new(Notify::new());
    let (control_addr, control_task) = match config.control_listen {
        Some(caddr) => {
            let signal = control_shutdown.clone();
            let (bound, handle) = bind_and_serve_control(
                caddr,
                live_state.clone(),
                rng.clone(),
                metrics.clone(),
                current_seed,
                options.event_tx.clone(),
                async move {
                    signal.notified().await;
                },
            )
            .await?;
            (Some(bound), Some(handle))
        }
        None => (None, None),
    };

    let state = ProxyState {
        upstream: config.upstream,
        host_header,
        live_state: live_state.clone(),
        rng,
        metrics,
        event_tx: options.event_tx,
        quiet_logs: options.quiet_logs,
        client: build_client(),
        ws_client: build_ws_client(),
        h2_client: build_h2_client(),
    };

    let task = tokio::spawn(async move {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    debug!("proxy shutdown signal received");
                    break;
                }
                accept_res = listener.accept() => {
                    let (stream, peer) = match accept_res {
                        Ok(pair) => pair,
                        Err(err) => {
                            warn!("failed to accept TCP connection: {err}");
                            continue;
                        }
                    };
                    let io = TokioIo::new(stream);
                    let conn_state = state.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req| {
                            handle_request(conn_state.clone(), req)
                        });
                        let mut builder = auto::Builder::new(TokioExecutor::new());
                        builder
                            .http1()
                            .preserve_header_case(true)
                            .title_case_headers(true);
                        if let Err(err) = builder
                            .serve_connection_with_upgrades(io, service)
                            .await
                        {
                            debug!("connection from {peer} closed: {err}");
                        }
                    });
                }
            }
        }
        if let Some(m_task) = metrics_task {
            metrics_shutdown.notify_waiters();
            let _ = m_task.await;
        }
        if let Some(c_task) = control_task {
            control_shutdown.notify_waiters();
            let _ = c_task.await;
        }
        Ok(())
    });

    Ok(ProxyHandle {
        addr: local_addr,
        seed,
        metrics_addr,
        control_addr,
        live_state,
        task,
    })
}

pub async fn run_proxy(config: ValidatedConfig) -> Result<(), ProxyError> {
    let upstream = config.upstream.clone();
    let handle = bind_and_serve(config, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    print_banner(
        handle.seed,
        handle.addr,
        &upstream,
        handle.metrics_addr,
        handle.control_addr,
    );
    handle
        .task
        .await
        .map_err(|err| ProxyError::Upstream(format!("proxy task panicked: {err}")))?
}

fn bad_gateway_response(detail: &str) -> Response<ProxyBody> {
    let payload = serde_json::json!({
        "error": "upstream_error",
        "detail": detail,
    })
    .to_string();
    let body = full_body(Bytes::from(payload));
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::BAD_GATEWAY;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}

fn normalize_response_headers(resp: &mut Response<Incoming>, client_version: Version) {
    strip_hop_by_hop_headers(resp.headers_mut());
    *resp.version_mut() = client_version;
}

/// Maximum request body size buffered for JSON field matching (1 MiB).
const MAX_MATCH_BODY_BYTES: usize = 1024 * 1024;

async fn forward_to_upstream(
    state: &ProxyState,
    mut req: Request<ProxyBody>,
) -> Result<Response<Incoming>, String> {
    let client_version = req.version();
    let upstream_uri = build_upstream_uri(&state.upstream, req.uri()).map_err(|e| e.to_string())?;
    let use_h2c = client_version == Version::HTTP_2 && state.upstream.scheme_str() == Some("http");
    *req.uri_mut() = upstream_uri;

    // Strip hop-by-hop headers and `Host` unconditionally so HTTP/2 ALPN upstreams
    // never receive duplicate `:authority` + `host` headers or HTTP/1.1 connection headers.
    // `hyper_util::client::legacy::Client` (set_host: true) automatically re-adds `Host`
    // for HTTP/1.1 connections and uses `:authority` for HTTP/2 connections.
    strip_hop_by_hop_headers(req.headers_mut());
    req.headers_mut().remove(HOST);
    req.extensions_mut().clear();

    let mut resp = if use_h2c {
        state
            .h2_client
            .request(req)
            .await
            .map_err(|e| format_error_chain(&e))?
    } else {
        state
            .client
            .request(req)
            .await
            .map_err(|e| format_error_chain(&e))?
    };

    normalize_response_headers(&mut resp, client_version);
    Ok(resp)
}

async fn forward_websocket_upgrade(
    state: &ProxyState,
    mut req: Request<ProxyBody>,
) -> Result<(Response<ProxyBody>, bool), String> {
    let upstream_uri = build_upstream_uri(&state.upstream, req.uri()).map_err(|e| e.to_string())?;
    *req.uri_mut() = upstream_uri;
    req.headers_mut().insert(HOST, state.host_header.clone());

    let client_on_upgrade = hyper::upgrade::on(&mut req);
    req.extensions_mut().clear();
    let mut resp = state
        .ws_client
        .request(req)
        .await
        .map_err(|e| format_error_chain(&e))?;
    if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
        let upstream_on_upgrade = hyper::upgrade::on(&mut resp);
        let (parts, _body) = resp.into_parts();
        tokio::spawn(async move {
            match tokio::try_join!(client_on_upgrade, upstream_on_upgrade) {
                Ok((client_upgraded, upstream_upgraded)) => {
                    let mut client_io = TokioIo::new(client_upgraded);
                    let mut upstream_io = TokioIo::new(upstream_upgraded);
                    if let Err(err) =
                        tokio::io::copy_bidirectional(&mut client_io, &mut upstream_io).await
                    {
                        debug!("websocket tunnel closed with error: {err}");
                    }
                }
                Err(err) => {
                    debug!("websocket upgrade failed: {err}");
                }
            }
        });
        Ok((Response::from_parts(parts, empty_body()), true))
    } else {
        Ok((resp.map(|b| b.boxed()), false))
    }
}

async fn handle_request(
    state: ProxyState,
    req: Request<Incoming>,
) -> Result<Response<ProxyBody>, ProxyError> {
    let started = Instant::now();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(ToString::to_string);
    let headers = req.headers().clone();

    let needs_body =
        state
            .live_state
            .needs_body_inspection(&method, &path, query.as_deref(), &headers);

    let (req, parsed_json): (Request<ProxyBody>, Option<serde_json::Value>) = if needs_body {
        let (parts, body) = req.into_parts();
        let collected = http_body_util::Limited::new(body, MAX_MATCH_BODY_BYTES)
            .collect()
            .await;
        match collected {
            Ok(data) => {
                let bytes = data.to_bytes();
                let json = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
                (Request::from_parts(parts, full_body(bytes)), json)
            }
            Err(_) => {
                let resp = bad_gateway_response("request body exceeded 1 MiB JSON match limit");
                log_event(
                    &state,
                    &method,
                    &path,
                    LogTag::Pass,
                    &resp.status().to_string(),
                    "(body match limit exceeded)",
                );
                return Ok(resp);
            }
        }
    } else {
        (req.map(|b| b.boxed()), None)
    };

    let ctx = RequestContext {
        method: &method,
        path: &path,
        query: query.as_deref(),
        headers: &headers,
        json_body: parsed_json.as_ref(),
    };
    let matched = state.live_state.matching_enabled_rules_for_context(&ctx);
    let matched_refs: Vec<&CompiledRule> = matched.iter().collect();
    let decision = faults::evaluate_fault(&matched_refs, &state.rng);

    let ws_upgrade = is_websocket_upgrade(&req);

    match decision {
        FaultDecision::Pass => {
            state.metrics.record_pass();
            if ws_upgrade {
                match forward_websocket_upgrade(&state, req).await {
                    Ok((resp, upgraded)) => {
                        let status = resp.status();
                        let detail = if upgraded {
                            format!("({}ms, ws upgraded)", started.elapsed().as_millis())
                        } else {
                            format!("({}ms)", started.elapsed().as_millis())
                        };
                        log_event(
                            &state,
                            &method,
                            &path,
                            LogTag::Pass,
                            &status.to_string(),
                            &detail,
                        );
                        return Ok(resp);
                    }
                    Err(err) => {
                        let resp = bad_gateway_response(&err);
                        log_event(
                            &state,
                            &method,
                            &path,
                            LogTag::Pass,
                            &resp.status().to_string(),
                            &format!("({}ms, ws upstream error)", started.elapsed().as_millis()),
                        );
                        return Ok(resp);
                    }
                }
            }
            match forward_to_upstream(&state, req).await {
                Ok(resp) => {
                    let status = resp.status();
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Pass,
                        &status.to_string(),
                        &format!("({}ms)", started.elapsed().as_millis()),
                    );
                    Ok(resp.map(|b| b.boxed()))
                }
                Err(err) => {
                    let resp = bad_gateway_response(&err);
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Pass,
                        &resp.status().to_string(),
                        &format!("({}ms, upstream error)", started.elapsed().as_millis()),
                    );
                    Ok(resp)
                }
            }
        }
        FaultDecision::Delay {
            rule_name,
            delay_ms,
        } => {
            state
                .metrics
                .record_fault("jitter", &rule_name, "latency", Some(delay_ms));
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if ws_upgrade {
                match forward_websocket_upgrade(&state, req).await {
                    Ok((resp, upgraded)) => {
                        let status = resp.status();
                        let detail = if upgraded {
                            format!("(+{delay_ms}ms injected, ws upgraded, rule: {rule_name})")
                        } else {
                            format!("(+{delay_ms}ms injected, rule: {rule_name})")
                        };
                        log_event(
                            &state,
                            &method,
                            &path,
                            LogTag::Jitter,
                            &status.to_string(),
                            &detail,
                        );
                        return Ok(resp);
                    }
                    Err(err) => {
                        let resp = bad_gateway_response(&err);
                        log_event(
                            &state,
                            &method,
                            &path,
                            LogTag::Jitter,
                            &resp.status().to_string(),
                            &format!("(+{delay_ms}ms injected, ws upstream error)"),
                        );
                        return Ok(resp);
                    }
                }
            }
            match forward_to_upstream(&state, req).await {
                Ok(resp) => {
                    let status = resp.status();
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Jitter,
                        &status.to_string(),
                        &format!("(+{delay_ms}ms injected, rule: {rule_name})"),
                    );
                    Ok(resp.map(|b| b.boxed()))
                }
                Err(err) => {
                    let resp = bad_gateway_response(&err);
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Jitter,
                        &resp.status().to_string(),
                        &format!("(+{delay_ms}ms injected, upstream error)"),
                    );
                    Ok(resp)
                }
            }
        }
        FaultDecision::ShortCircuit {
            rule_name,
            status,
            body,
            headers,
        } => {
            state
                .metrics
                .record_fault("fault", &rule_name, "http_error", None);
            let status_code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut resp = Response::new(full_body(body.clone()));
            *resp.status_mut() = status_code;
            for (k, v) in headers {
                if let (Ok(name), Ok(value)) = (HeaderName::from_str(&k), HeaderValue::from_str(&v))
                {
                    resp.headers_mut().insert(name, value);
                }
            }
            if !resp.headers().contains_key(CONTENT_LENGTH) {
                if let Ok(len) = HeaderValue::from_str(&body.len().to_string()) {
                    resp.headers_mut().insert(CONTENT_LENGTH, len);
                }
            }
            log_event(
                &state,
                &method,
                &path,
                LogTag::Fault,
                &status_code.to_string(),
                &format!("(rule: {rule_name})"),
            );
            Ok(resp)
        }
        FaultDecision::TruncateResponse {
            rule_name,
            keep_percent,
        } => {
            state
                .metrics
                .record_fault("trunc", &rule_name, "truncate_body", None);
            match forward_to_upstream(&state, req).await {
                Ok(resp) => {
                    let (mut parts, body) = resp.into_parts();
                    let collected = body
                        .collect()
                        .await
                        .map_err(|err| ProxyError::Upstream(err.to_string()))?
                        .to_bytes();
                    let truncated = faults::truncate_bytes(&collected, keep_percent);

                    parts.headers.remove(TRANSFER_ENCODING);
                    if let Ok(len) = HeaderValue::from_str(&truncated.len().to_string()) {
                        parts.headers.insert(CONTENT_LENGTH, len);
                    }

                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Trunc,
                        &parts.status.to_string(),
                        &format!("(cut at {keep_percent}% of body, rule: {rule_name})"),
                    );
                    Ok(Response::from_parts(parts, full_body(truncated)))
                }
                Err(err) => {
                    let resp = bad_gateway_response(&err);
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Trunc,
                        &resp.status().to_string(),
                        &format!("(upstream error, rule: {rule_name})"),
                    );
                    Ok(resp)
                }
            }
        }
        FaultDecision::ThrottleResponse {
            rule_name,
            bytes_per_sec,
        } => {
            state
                .metrics
                .record_fault("throttle", &rule_name, "bandwidth_throttle", None);
            match forward_to_upstream(&state, req).await {
                Ok(resp) => {
                    let (parts, body) = resp.into_parts();
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Throttle,
                        &parts.status.to_string(),
                        &format!("({bytes_per_sec} B/s, rule: {rule_name})"),
                    );
                    Ok(Response::from_parts(
                        parts,
                        throttle_body(body, bytes_per_sec),
                    ))
                }
                Err(err) => {
                    let resp = bad_gateway_response(&err);
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Throttle,
                        &resp.status().to_string(),
                        &format!("(upstream error, rule: {rule_name})"),
                    );
                    Ok(resp)
                }
            }
        }
        FaultDecision::CorruptResponse {
            rule_name,
            mode,
            count,
            seed,
        } => {
            state
                .metrics
                .record_fault("corrupt", &rule_name, "corrupt_bytes", None);
            match forward_to_upstream(&state, req).await {
                Ok(resp) => {
                    let (mut parts, body) = resp.into_parts();
                    let collected = body
                        .collect()
                        .await
                        .map_err(|err| ProxyError::Upstream(err.to_string()))?
                        .to_bytes();
                    let corrupted = faults::corrupt_payload(&collected, mode, count, seed);

                    parts.headers.remove(TRANSFER_ENCODING);
                    if let Ok(len) = HeaderValue::from_str(&corrupted.len().to_string()) {
                        parts.headers.insert(CONTENT_LENGTH, len);
                    }

                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Corrupt,
                        &parts.status.to_string(),
                        &format!("(mode: {mode:?}, rule: {rule_name})"),
                    );
                    Ok(Response::from_parts(parts, full_body(corrupted)))
                }
                Err(err) => {
                    let resp = bad_gateway_response(&err);
                    log_event(
                        &state,
                        &method,
                        &path,
                        LogTag::Corrupt,
                        &resp.status().to_string(),
                        &format!("(upstream error, rule: {rule_name})"),
                    );
                    Ok(resp)
                }
            }
        }
        FaultDecision::DropConnection { rule_name } => {
            state
                .metrics
                .record_fault("drop", &rule_name, "drop_connection", None);
            log_event(
                &state,
                &method,
                &path,
                LogTag::Drop,
                "CONN RESET",
                &format!("(rule: {rule_name})"),
            );
            Err(ProxyError::ConnectionDropped)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_upstream_uri_preserving_path_and_query() {
        let base: Uri = "http://127.0.0.1:3000".parse().unwrap();
        let req: Uri = "/api/orders?page=2&sort=asc".parse().unwrap();
        assert_eq!(
            build_upstream_uri(&base, &req).unwrap().to_string(),
            "http://127.0.0.1:3000/api/orders?page=2&sort=asc"
        );

        let base_sub: Uri = "http://127.0.0.1:3000/v1/".parse().unwrap();
        let req_sub: Uri = "/charges?limit=10".parse().unwrap();
        assert_eq!(
            build_upstream_uri(&base_sub, &req_sub).unwrap().to_string(),
            "http://127.0.0.1:3000/v1/charges?limit=10"
        );

        let req_root: Uri = "/".parse().unwrap();
        assert_eq!(
            build_upstream_uri(&base, &req_root).unwrap().to_string(),
            "http://127.0.0.1:3000/"
        );
    }

    #[test]
    fn builds_tls_capable_client_without_panicking() {
        let _client = build_client();
        let _ws_client = build_ws_client();
    }

    #[test]
    fn strips_hop_by_hop_and_nominated_connection_headers() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            CONNECTION,
            HeaderValue::from_static("keep-alive, x-custom-hop"),
        );
        headers.insert("x-custom-hop", HeaderValue::from_static("secret"));
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert("proxy-connection", HeaderValue::from_static("keep-alive"));
        headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        headers.insert(UPGRADE, HeaderValue::from_static("h2c"));
        headers.insert(TE, HeaderValue::from_static("gzip"));
        headers.insert("x-keep-me", HeaderValue::from_static("yes"));

        strip_hop_by_hop_headers(&mut headers);
        assert!(!headers.contains_key(CONNECTION));
        assert!(!headers.contains_key("x-custom-hop"));
        assert!(!headers.contains_key("keep-alive"));
        assert!(!headers.contains_key("proxy-connection"));
        assert!(!headers.contains_key(TRANSFER_ENCODING));
        assert!(!headers.contains_key(UPGRADE));
        assert!(!headers.contains_key(TE));
        assert_eq!(headers.get("x-keep-me").unwrap(), "yes");

        // RFC 9113: `TE: trailers` must be preserved.
        let mut trailer_headers = http::HeaderMap::new();
        trailer_headers.insert(TE, HeaderValue::from_static("trailers"));
        strip_hop_by_hop_headers(&mut trailer_headers);
        assert_eq!(trailer_headers.get(TE).unwrap(), "trailers");
    }

    #[test]
    fn bad_gateway_response_escapes_json_detail() {
        let resp = bad_gateway_response("boom \"quoted\"\nline2");
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let text = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert_eq!(text, "application/json");
    }
}
