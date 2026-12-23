use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use http::header::HOST;
use http::{HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use owo_colors::{OwoColorize, Stream};
use thiserror::Error;
use time::macros::format_description;
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::config::ValidatedConfig;
use crate::matcher::RuleMatcher;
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
}

#[derive(Debug)]
pub struct ProxyHandle {
    pub addr: SocketAddr,
    pub seed: u64,
    pub task: JoinHandle<Result<(), ProxyError>>,
}

#[derive(Clone)]
struct ProxyState {
    upstream: Uri,
    host_header: HeaderValue,
    #[allow(dead_code)]
    matcher: Arc<RuleMatcher>,
    #[allow(dead_code)]
    rng: DeterministicRng,
    client: Client<HttpConnector, ProxyBody>,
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

pub fn print_banner(seed: u64, listen: SocketAddr, upstream: &Uri) {
    let header = format!(
        "⚡ Faultline v{} | Seed: {} | Proxy: {} -> {}",
        env!("CARGO_PKG_VERSION"),
        seed,
        listen,
        upstream
    );
    println!("{}", header.if_supports_color(Stream::Stdout, |s| s.bold()));
    println!(
        "{}",
        "───────────────────────────────────────────────────────────────────────────────"
            .if_supports_color(Stream::Stdout, |s| s.dimmed())
    );
}

fn log_pass(method: &http::Method, path: &str, status: StatusCode, elapsed_ms: u128) {
    let ts = format_timestamp();
    let tag = "[PASS]".if_supports_color(Stream::Stdout, |s| s.green());
    println!("{ts}  {method:<5} {path:<20} {tag:<9} {status:<11} ({elapsed_ms}ms)");
}

fn build_client() -> Client<HttpConnector, ProxyBody> {
    let mut connector = HttpConnector::new();
    connector.enforce_http(true);
    Client::builder(TokioExecutor::new()).build(connector)
}

pub async fn bind_and_serve(
    config: ValidatedConfig,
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

    let state = ProxyState {
        upstream: config.upstream,
        host_header,
        matcher: Arc::new(RuleMatcher::new(config.rules)),
        rng,
        client: build_client(),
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
                        if let Err(err) = http1::Builder::new()
                            .preserve_header_case(true)
                            .title_case_headers(true)
                            .serve_connection(io, service)
                            .await
                        {
                            debug!("connection from {peer} closed: {err}");
                        }
                    });
                }
            }
        }
        Ok(())
    });

    Ok(ProxyHandle {
        addr: local_addr,
        seed,
        task,
    })
}

pub async fn run_proxy(config: ValidatedConfig) -> Result<(), ProxyError> {
    let upstream = config.upstream.clone();
    let handle = bind_and_serve(config, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    print_banner(handle.seed, handle.addr, &upstream);
    handle
        .task
        .await
        .map_err(|err| ProxyError::Upstream(format!("proxy task panicked: {err}")))?
}

async fn handle_request(
    state: ProxyState,
    mut req: Request<Incoming>,
) -> Result<Response<ProxyBody>, ProxyError> {
    let started = Instant::now();
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    let upstream_uri = build_upstream_uri(&state.upstream, req.uri())?;
    *req.uri_mut() = upstream_uri;
    req.headers_mut().insert(HOST, state.host_header.clone());

    let outbound_req = req.map(|b| b.boxed());
    match state.client.request(outbound_req).await {
        Ok(resp) => {
            let status = resp.status();
            log_pass(&method, &path, status, started.elapsed().as_millis());
            Ok(resp.map(|b| b.boxed()))
        }
        Err(err) => {
            let status = StatusCode::BAD_GATEWAY;
            log_pass(&method, &path, status, started.elapsed().as_millis());
            let body = full_body(Bytes::from(format!(
                r#"{{"error":"upstream_error","detail":"{err}"}}"#
            )));
            let mut resp = Response::new(body);
            *resp.status_mut() = status;
            resp.headers_mut().insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            Ok(resp)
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
}
