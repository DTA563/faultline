use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::proxy::ProxyError;

#[derive(Default)]
struct MetricsInner {
    pass: AtomicU64,
    jitter: AtomicU64,
    fault: AtomicU64,
    trunc: AtomicU64,
    drop: AtomicU64,
    throttle: AtomicU64,
    corrupt: AtomicU64,
    injected_latency_ms_sum: AtomicU64,
    injected_latency_ms_count: AtomicU64,
    by_rule: Mutex<BTreeMap<(String, String), u64>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleMetricCount {
    pub rule: String,
    pub action: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MetricsSnapshot {
    pub pass: u64,
    pub jitter: u64,
    pub fault: u64,
    pub trunc: u64,
    pub drop: u64,
    pub throttle: u64,
    pub corrupt: u64,
    pub injected_latency_ms_sum: u64,
    pub injected_latency_ms_count: u64,
    pub by_rule: Vec<RuleMetricCount>,
}

#[derive(Clone, Default)]
pub struct MetricsRegistry(Arc<MetricsInner>);

impl MetricsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        let by_rule = self
            .0
            .by_rule
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|((rule, action), count)| RuleMetricCount {
                rule: rule.clone(),
                action: action.clone(),
                count: *count,
            })
            .collect();
        MetricsSnapshot {
            pass: self.0.pass.load(Ordering::Relaxed),
            jitter: self.0.jitter.load(Ordering::Relaxed),
            fault: self.0.fault.load(Ordering::Relaxed),
            trunc: self.0.trunc.load(Ordering::Relaxed),
            drop: self.0.drop.load(Ordering::Relaxed),
            throttle: self.0.throttle.load(Ordering::Relaxed),
            corrupt: self.0.corrupt.load(Ordering::Relaxed),
            injected_latency_ms_sum: self.0.injected_latency_ms_sum.load(Ordering::Relaxed),
            injected_latency_ms_count: self.0.injected_latency_ms_count.load(Ordering::Relaxed),
            by_rule,
        }
    }

    pub fn record_pass(&self) {
        self.0.pass.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_fault(
        &self,
        outcome: &str,
        rule: &str,
        action: &str,
        injected_delay_ms: Option<u64>,
    ) {
        match outcome {
            "jitter" => {
                self.0.jitter.fetch_add(1, Ordering::Relaxed);
            }
            "fault" => {
                self.0.fault.fetch_add(1, Ordering::Relaxed);
            }
            "trunc" => {
                self.0.trunc.fetch_add(1, Ordering::Relaxed);
            }
            "drop" => {
                self.0.drop.fetch_add(1, Ordering::Relaxed);
            }
            "throttle" => {
                self.0.throttle.fetch_add(1, Ordering::Relaxed);
            }
            "corrupt" => {
                self.0.corrupt.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }

        if let Some(ms) = injected_delay_ms {
            self.0
                .injected_latency_ms_sum
                .fetch_add(ms, Ordering::Relaxed);
            self.0
                .injected_latency_ms_count
                .fetch_add(1, Ordering::Relaxed);
        }

        let mut map = self
            .0
            .by_rule
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *map.entry((rule.to_string(), action.to_string()))
            .or_insert(0) += 1;
    }

    pub fn render_prometheus(&self) -> String {
        let mut out = String::new();
        out.push_str("# HELP faultline_requests_total Total requests handled by outcome.\n");
        out.push_str("# TYPE faultline_requests_total counter\n");
        let outcomes = [
            ("pass", self.0.pass.load(Ordering::Relaxed)),
            ("jitter", self.0.jitter.load(Ordering::Relaxed)),
            ("fault", self.0.fault.load(Ordering::Relaxed)),
            ("trunc", self.0.trunc.load(Ordering::Relaxed)),
            ("drop", self.0.drop.load(Ordering::Relaxed)),
            ("throttle", self.0.throttle.load(Ordering::Relaxed)),
            ("corrupt", self.0.corrupt.load(Ordering::Relaxed)),
        ];
        for (name, count) in outcomes {
            out.push_str(&format!(
                "faultline_requests_total{{outcome=\"{name}\"}} {count}\n"
            ));
        }

        out.push_str("# HELP faultline_faults_injected_total Total faults injected per rule.\n");
        out.push_str("# TYPE faultline_faults_injected_total counter\n");
        let by_rule = self
            .0
            .by_rule
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for ((rule, action), count) in by_rule.iter() {
            out.push_str(&format!(
                "faultline_faults_injected_total{{rule=\"{}\",action=\"{}\"}} {count}\n",
                escape_label(rule),
                escape_label(action)
            ));
        }
        drop(by_rule);

        let sum = self.0.injected_latency_ms_sum.load(Ordering::Relaxed);
        let cnt = self.0.injected_latency_ms_count.load(Ordering::Relaxed);
        out.push_str("# HELP faultline_injected_latency_ms_sum Total injected latency in ms.\n");
        out.push_str("# TYPE faultline_injected_latency_ms_sum counter\n");
        out.push_str(&format!("faultline_injected_latency_ms_sum {sum}\n"));
        out.push_str(
            "# HELP faultline_injected_latency_ms_count Total requests with injected latency.\n",
        );
        out.push_str("# TYPE faultline_injected_latency_ms_count counter\n");
        out.push_str(&format!("faultline_injected_latency_ms_count {cnt}\n"));
        out
    }
}

fn escape_label(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

pub async fn bind_and_serve_metrics(
    addr: SocketAddr,
    registry: MetricsRegistry,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(SocketAddr, JoinHandle<()>), ProxyError> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| ProxyError::Bind { addr, source })?;
    let local_addr = listener
        .local_addr()
        .map_err(|source| ProxyError::Bind { addr, source })?;

    let task = tokio::spawn(async move {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    debug!("metrics server shutdown signal received");
                    break;
                }
                accept_res = listener.accept() => {
                    let (stream, _) = match accept_res {
                        Ok(pair) => pair,
                        Err(err) => {
                            warn!("failed to accept metrics connection: {err}");
                            continue;
                        }
                    };
                    let io = TokioIo::new(stream);
                    let reg = registry.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req: Request<Incoming>| {
                            let body_reg = reg.clone();
                            async move {
                                let resp = if req.method() == Method::GET && req.uri().path() == "/metrics" {
                                    let text = body_reg.render_prometheus();
                                    let mut r = Response::new(Full::new(Bytes::from(text)));
                                    r.headers_mut().insert(
                                        CONTENT_TYPE,
                                        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
                                    );
                                    r
                                } else {
                                    let mut r = Response::new(Full::new(Bytes::from_static(b"not found\n")));
                                    *r.status_mut() = StatusCode::NOT_FOUND;
                                    r
                                };
                                Ok::<_, hyper::Error>(resp)
                            }
                        });
                        if let Err(err) = http1::Builder::new().serve_connection(io, service).await {
                            debug!("metrics connection closed: {err}");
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

    #[test]
    fn renders_valid_prometheus_exposition() {
        let reg = MetricsRegistry::new();
        reg.record_pass();
        reg.record_pass();
        reg.record_fault("jitter", "slow\"api", "latency", Some(125));
        reg.record_fault("fault", "rate_storm", "http_error", None);

        let text = reg.render_prometheus();
        assert!(text.contains("faultline_requests_total{outcome=\"pass\"} 2"));
        assert!(text.contains("faultline_requests_total{outcome=\"jitter\"} 1"));
        assert!(text.contains("faultline_requests_total{outcome=\"fault\"} 1"));
        assert!(text.contains(
            "faultline_faults_injected_total{rule=\"slow\\\"api\",action=\"latency\"} 1"
        ));
        assert!(text.contains(
            "faultline_faults_injected_total{rule=\"rate_storm\",action=\"http_error\"} 1"
        ));
        assert!(text.contains("faultline_injected_latency_ms_sum 125"));
        assert!(text.contains("faultline_injected_latency_ms_count 1"));
    }
}
