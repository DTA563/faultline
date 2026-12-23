use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{HeaderValue, CONTENT_TYPE};
use http::{Method, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use faultline::config::{CorruptMode, FaultActionConfig, ValidatedConfig};
use faultline::matcher::CompiledRule;
use faultline::proxy;

struct MockUpstream {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for MockUpstream {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_mock_upstream() -> MockUpstream {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let (tx, mut rx) = oneshot::channel::<()>();

    let hits_clone = hits.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    let req_hits = hits_clone.clone();
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let h = req_hits.clone();
                            async move {
                                h.fetch_add(1, Ordering::SeqCst);
                                let path = req.uri().path().to_string();
                                let body_bytes = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .unwrap()
                                    .to_bytes();

                                let resp = match path.as_str() {
                                    "/echo" => {
                                        let mut r = Response::new(Full::new(body_bytes));
                                        *r.status_mut() = StatusCode::CREATED;
                                        r.headers_mut().insert(
                                            "x-custom",
                                            HeaderValue::from_static("alpha"),
                                        );
                                        r.headers_mut().append(
                                            "x-multi",
                                            HeaderValue::from_static("one"),
                                        );
                                        r.headers_mut().append(
                                            "x-multi",
                                            HeaderValue::from_static("two"),
                                        );
                                        r
                                    }
                                    "/binary" => {
                                        let payload: Vec<u8> = (0u8..=255u8).collect();
                                        let mut r = Response::new(Full::new(Bytes::from(payload)));
                                        r.headers_mut().insert(
                                            CONTENT_TYPE,
                                            HeaderValue::from_static("application/octet-stream"),
                                        );
                                        r
                                    }
                                    "/not-found" => {
                                        let mut r = Response::new(Full::new(Bytes::from_static(
                                            b"missing resource",
                                        )));
                                        *r.status_mut() = StatusCode::NOT_FOUND;
                                        r
                                    }
                                    "/payload2k" => {
                                        let payload = vec![b'A'; 2048];
                                        let mut r = Response::new(Full::new(Bytes::from(payload)));
                                        r.headers_mut().insert(
                                            CONTENT_TYPE,
                                            HeaderValue::from_static("application/octet-stream"),
                                        );
                                        r
                                    }
                                    "/json100" => {
                                        // Exactly 100 bytes of valid JSON.
                                        let payload = r#"{"id":1,"status":"ok","items":[1,2,3,4,5],"message":"abcdefghijklmnopqrstuvwxyz0123456789012345678"}"#;
                                        assert_eq!(payload.len(), 100);
                                        let mut r = Response::new(Full::new(Bytes::from_static(
                                            payload.as_bytes(),
                                        )));
                                        r.headers_mut().insert(
                                            CONTENT_TYPE,
                                            HeaderValue::from_static("application/json"),
                                        );
                                        r
                                    }
                                    _ => {
                                        let mut r = Response::new(Full::new(Bytes::from_static(
                                            b"{\"ok\":true}",
                                        )));
                                        r.headers_mut().insert(
                                            CONTENT_TYPE,
                                            HeaderValue::from_static("application/json"),
                                        );
                                        r
                                    }
                                };
                                Ok::<_, hyper::Error>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    MockUpstream {
        addr,
        hits,
        shutdown_tx: Some(tx),
    }
}

async fn spawn_proxy(
    upstream_addr: SocketAddr,
    seed: Option<u64>,
    rules: Vec<CompiledRule>,
) -> (SocketAddr, oneshot::Sender<()>) {
    let config = ValidatedConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: format!("http://{upstream_addr}").parse::<Uri>().unwrap(),
        seed,
        metrics_listen: None,
        rules,
    };
    let (tx, rx) = oneshot::channel::<()>();
    let handle = proxy::bind_and_serve(config, async move {
        let _ = rx.await;
    })
    .await
    .unwrap();
    (handle.addr, tx)
}

fn rule(
    name: &str,
    method: Option<Method>,
    path: &str,
    probability: f64,
    action: FaultActionConfig,
) -> CompiledRule {
    CompiledRule::new(
        name.to_string(),
        method,
        path.to_string(),
        probability,
        action,
    )
    .unwrap()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[tokio::test]
async fn passthrough_is_byte_for_byte_identical() {
    let upstream = spawn_mock_upstream().await;
    let zero_prob_rule = rule(
        "disabled",
        None,
        "*",
        0.0,
        FaultActionConfig::HttpError {
            status: 500,
            body: Some("boom".to_string()),
            headers: BTreeMap::new(),
        },
    );
    let (proxy_addr, shutdown) = spawn_proxy(upstream.addr, Some(1), vec![zero_prob_rule]).await;
    let client = client();

    // 1. Echo POST with custom headers and multi-value header
    let body = b"hello exact bytes \x00\x01\x02";
    let resp = client
        .post(format!("http://{proxy_addr}/echo"))
        .body(body.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(resp.headers().get("x-custom").unwrap(), "alpha");
    let multi: Vec<&str> = resp
        .headers()
        .get_all("x-multi")
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert_eq!(multi, vec!["one", "two"]);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), body);

    // 2. Binary 0x00..=0xFF payload
    let bin = client
        .get(format!("http://{proxy_addr}/binary"))
        .send()
        .await
        .unwrap();
    assert_eq!(bin.status(), StatusCode::OK);
    let expected: Vec<u8> = (0u8..=255u8).collect();
    assert_eq!(bin.bytes().await.unwrap().as_ref(), expected.as_slice());

    // 3. 404 passthrough
    let nf = client
        .get(format!("http://{proxy_addr}/not-found"))
        .send()
        .await
        .unwrap();
    assert_eq!(nf.status(), StatusCode::NOT_FOUND);
    assert_eq!(nf.bytes().await.unwrap().as_ref(), b"missing resource");

    assert_eq!(upstream.hits.load(Ordering::SeqCst), 3);
    let _ = shutdown.send(());
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Response { status: u16, body: Vec<u8> },
    Dropped,
}

#[tokio::test]
async fn deterministic_seed_replay_is_identical() {
    let upstream = spawn_mock_upstream().await;
    let rules = vec![
        rule(
            "err",
            None,
            "/json100",
            0.25,
            FaultActionConfig::HttpError {
                status: 429,
                body: Some(r#"{"error":"rate_limited"}"#.to_string()),
                headers: BTreeMap::from([("Retry-After".to_string(), "2".to_string())]),
            },
        ),
        rule(
            "trunc",
            None,
            "/json100",
            0.30,
            FaultActionConfig::TruncateBody { keep_percent: 40 },
        ),
        rule(
            "drop",
            None,
            "/json100",
            0.20,
            FaultActionConfig::DropConnection,
        ),
        rule(
            "jitter",
            None,
            "/json100",
            0.50,
            FaultActionConfig::Latency {
                min_ms: 5,
                max_ms: 15,
            },
        ),
    ];

    let run_sequence = |rules: Vec<CompiledRule>| async {
        let (proxy_addr, shutdown) = spawn_proxy(upstream.addr, Some(42), rules).await;
        let client = client();
        let mut outcomes = Vec::with_capacity(20);
        for _ in 0..20 {
            let res = client
                .get(format!("http://{proxy_addr}/json100"))
                .send()
                .await;
            match res {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let body = resp.bytes().await.unwrap().to_vec();
                    outcomes.push(Outcome::Response { status, body });
                }
                Err(_) => outcomes.push(Outcome::Dropped),
            }
        }
        let _ = shutdown.send(());
        outcomes
    };

    let run_a = run_sequence(rules.clone()).await;
    let run_b = run_sequence(rules).await;
    assert_eq!(run_a, run_b);
}

#[tokio::test]
async fn latency_fault_injects_expected_delay() {
    let upstream = spawn_mock_upstream().await;
    let (proxy_addr, shutdown) = spawn_proxy(
        upstream.addr,
        Some(1),
        vec![rule(
            "slow",
            None,
            "*",
            1.0,
            FaultActionConfig::Latency {
                min_ms: 120,
                max_ms: 200,
            },
        )],
    )
    .await;

    let started = Instant::now();
    let resp = client()
        .get(format!("http://{proxy_addr}/ok"))
        .send()
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"{\"ok\":true}");
    assert!(
        elapsed >= Duration::from_millis(120),
        "expected >= 120ms latency, got {elapsed:?}"
    );
    let _ = shutdown.send(());
}

#[tokio::test]
async fn http_error_short_circuits_upstream() {
    let upstream = spawn_mock_upstream().await;
    let (proxy_addr, shutdown) = spawn_proxy(
        upstream.addr,
        Some(1),
        vec![rule(
            "rate_storm",
            Some(Method::POST),
            "/api/*",
            1.0,
            FaultActionConfig::HttpError {
                status: 429,
                body: Some(r#"{"error":"rate_limited"}"#.to_string()),
                headers: BTreeMap::from([("Retry-After".to_string(), "2".to_string())]),
            },
        )],
    )
    .await;

    let resp = client()
        .post(format!("http://{proxy_addr}/api/webhooks"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(resp.headers().get("retry-after").unwrap(), "2");
    assert_eq!(resp.text().await.unwrap(), r#"{"error":"rate_limited"}"#);
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);
    let _ = shutdown.send(());
}

#[tokio::test]
async fn truncate_body_cuts_response_payload() {
    let upstream = spawn_mock_upstream().await;
    let (proxy_addr, shutdown) = spawn_proxy(
        upstream.addr,
        Some(1),
        vec![rule(
            "corrupt_json",
            Some(Method::GET),
            "/json100",
            1.0,
            FaultActionConfig::TruncateBody { keep_percent: 40 },
        )],
    )
    .await;

    let resp = client()
        .get(format!("http://{proxy_addr}/json100"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.bytes().await.unwrap();
    assert_eq!(body.len(), 40);
    let expected = br#"{"id":1,"status":"ok","items":[1,2,3,4,5"#;
    assert_eq!(body.as_ref(), expected);
    assert!(body.last() != Some(&b'}'));
    let _ = shutdown.send(());
}

#[tokio::test]
async fn drop_connection_aborts_client_request() {
    let upstream = spawn_mock_upstream().await;
    let (proxy_addr, shutdown) = spawn_proxy(
        upstream.addr,
        Some(1),
        vec![rule(
            "tcp_reset",
            None,
            "/api/stream",
            1.0,
            FaultActionConfig::DropConnection,
        )],
    )
    .await;

    let err = client()
        .get(format!("http://{proxy_addr}/api/stream"))
        .send()
        .await
        .unwrap_err();
    assert!(err.is_request() || err.is_body());
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);
    let _ = shutdown.send(());
}

#[tokio::test]
async fn bandwidth_throttle_limits_transfer_rate() {
    let upstream = spawn_mock_upstream().await;
    let (proxy_addr, shutdown) = spawn_proxy(
        upstream.addr,
        Some(1),
        vec![rule(
            "slow_pipe",
            None,
            "/payload2k",
            1.0,
            FaultActionConfig::BandwidthThrottle {
                bytes_per_sec: 8_192,
            },
        )],
    )
    .await;

    let started = Instant::now();
    let resp = client()
        .get(format!("http://{proxy_addr}/payload2k"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.bytes().await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(body.len(), 2048);
    assert!(body.iter().all(|&b| b == b'A'));
    assert!(
        elapsed >= Duration::from_millis(180),
        "expected >= 180ms throttled transfer, got {elapsed:?}"
    );
    let _ = shutdown.send(());
}

#[tokio::test]
async fn corrupt_bytes_breaks_json_utf8_and_flips_deterministically() {
    let upstream = spawn_mock_upstream().await;

    // BrokenJson
    let (proxy_json, shutdown_json) = spawn_proxy(
        upstream.addr,
        Some(1),
        vec![rule(
            "bad_json",
            None,
            "/json100",
            1.0,
            FaultActionConfig::CorruptBytes {
                mode: CorruptMode::BrokenJson,
                count: 4,
            },
        )],
    )
    .await;
    let resp = client()
        .get(format!("http://{proxy_json}/json100"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.bytes().await.unwrap();
    assert!(!body.ends_with(b"}"));
    let _ = shutdown_json.send(());

    // InvalidUtf8
    let (proxy_utf8, shutdown_utf8) = spawn_proxy(
        upstream.addr,
        Some(1),
        vec![rule(
            "bad_utf8",
            None,
            "/json100",
            1.0,
            FaultActionConfig::CorruptBytes {
                mode: CorruptMode::InvalidUtf8,
                count: 4,
            },
        )],
    )
    .await;
    let resp = client()
        .get(format!("http://{proxy_utf8}/json100"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.bytes().await.unwrap();
    assert!(std::str::from_utf8(&body).is_err());
    let _ = shutdown_utf8.send(());

    // FlipBytes deterministic across two proxies with same seed
    let flip_once = || async {
        let (addr, tx) = spawn_proxy(
            upstream.addr,
            Some(77),
            vec![rule(
                "flip",
                None,
                "/json100",
                1.0,
                FaultActionConfig::CorruptBytes {
                    mode: CorruptMode::FlipBytes,
                    count: 6,
                },
            )],
        )
        .await;
        let bytes = client()
            .get(format!("http://{addr}/json100"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let _ = tx.send(());
        bytes
    };
    let a = flip_once().await;
    let b = flip_once().await;
    assert_eq!(a.len(), 100);
    assert_eq!(a, b);
}

#[tokio::test]
async fn metrics_endpoint_exposes_prometheus_counters() {
    let upstream = spawn_mock_upstream().await;
    let config = ValidatedConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: format!("http://{}", upstream.addr).parse::<Uri>().unwrap(),
        seed: Some(1),
        metrics_listen: Some("127.0.0.1:0".parse().unwrap()),
        rules: vec![
            rule(
                "slow",
                None,
                "/slow",
                1.0,
                FaultActionConfig::Latency {
                    min_ms: 10,
                    max_ms: 10,
                },
            ),
            rule(
                "err",
                None,
                "/err",
                1.0,
                FaultActionConfig::HttpError {
                    status: 503,
                    body: None,
                    headers: BTreeMap::new(),
                },
            ),
        ],
    };
    let (tx, rx) = oneshot::channel::<()>();
    let handle = proxy::bind_and_serve(config, async move {
        let _ = rx.await;
    })
    .await
    .unwrap();
    let metrics_addr = handle.metrics_addr.unwrap();
    let c = client();

    assert_eq!(
        c.get(format!("http://{}/ok", handle.addr))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        c.get(format!("http://{}/slow", handle.addr))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        c.get(format!("http://{}/err", handle.addr))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let metrics_resp = c
        .get(format!("http://{metrics_addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics_resp.status(), StatusCode::OK);
    assert!(metrics_resp
        .headers()
        .get(CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("text/plain"));
    let body = metrics_resp.text().await.unwrap();
    assert!(body.contains("faultline_requests_total{outcome=\"pass\"} 1"));
    assert!(body.contains("faultline_requests_total{outcome=\"jitter\"} 1"));
    assert!(body.contains("faultline_requests_total{outcome=\"fault\"} 1"));
    assert!(body.contains("faultline_faults_injected_total{rule=\"slow\",action=\"latency\"} 1"));
    assert!(body.contains("faultline_faults_injected_total{rule=\"err\",action=\"http_error\"} 1"));
    assert!(body.contains("faultline_injected_latency_ms_sum 10"));
    assert!(body.contains("faultline_injected_latency_ms_count 1"));

    let _ = tx.send(());
}

#[test]
fn cli_check_validates_configs() {
    let bin = env!("CARGO_BIN_EXE_faultline");

    let ok = Command::new(bin)
        .args(["check", "examples/faultline.toml"])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "expected exit 0, stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let tmp = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        tmp.path(),
        r#"
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"

[[rules]]
name = "invalid_prob"
probability = 2.5
action = { type = "drop_connection" }
"#,
    )
    .unwrap();

    let bad = Command::new(bin)
        .args(["check", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("probability"));
}
