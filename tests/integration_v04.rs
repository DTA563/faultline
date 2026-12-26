use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{CONTENT_TYPE, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, UPGRADE};
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body::{Body, Frame};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use faultline::config::{FaultActionConfig, LatencyDistribution, ValidatedConfig};
use faultline::matcher::CompiledRule;
use faultline::proxy;

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

fn simple_rule(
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

async fn spawn_proxy(
    upstream: SocketAddr,
    seed: Option<u64>,
    with_control: bool,
    rules: Vec<CompiledRule>,
) -> (proxy::ProxyHandle, oneshot::Sender<()>) {
    let cfg = ValidatedConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: format!("http://{upstream}").parse::<Uri>().unwrap(),
        seed,
        metrics_listen: None,
        control_listen: if with_control {
            Some("127.0.0.1:0".parse().unwrap())
        } else {
            None
        },
        rules,
    };
    let (tx, rx) = oneshot::channel();
    let handle = proxy::bind_and_serve(cfg, async move {
        let _ = rx.await;
    })
    .await
    .unwrap();
    (handle, tx)
}

struct TrailerBody {
    data: Option<Bytes>,
    trailers: Option<HeaderMap>,
}

impl Body for TrailerBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if let Some(chunk) = self.data.take() {
            Poll::Ready(Some(Ok(Frame::data(chunk))))
        } else if let Some(tr) = self.trailers.take() {
            Poll::Ready(Some(Ok(Frame::trailers(tr))))
        } else {
            Poll::Ready(None)
        }
    }
}

async fn spawn_h2_grpc_upstream() -> (SocketAddr, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(|req: Request<Incoming>| async move {
                            let path = req.uri().path().to_string();
                            let _ = req.into_body().collect().await;
                            let mut trailers = HeaderMap::new();
                            trailers.insert("grpc-status", HeaderValue::from_static("0"));
                            trailers.insert("grpc-message", HeaderValue::from_static("OK"));
                            let body = TrailerBody {
                                data: Some(Bytes::from(format!("grpc-reply:{path}"))),
                                trailers: Some(trailers),
                            };
                            let mut resp = Response::new(body);
                            resp.headers_mut().insert(
                                CONTENT_TYPE,
                                HeaderValue::from_static("application/grpc"),
                            );
                            Ok::<_, hyper::Error>(resp)
                        });
                        let _ = http2::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    (addr, tx)
}

#[tokio::test]
async fn http2_h2c_and_grpc_trailers_passthrough_and_faults() {
    let (upstream_addr, _up_tx) = spawn_h2_grpc_upstream().await;
    let (handle, shutdown) = spawn_proxy(
        upstream_addr,
        Some(1),
        false,
        vec![
            simple_rule(
                "grpc_err",
                None,
                "/grpc.Service/Fail",
                1.0,
                FaultActionConfig::HttpError {
                    status: 503,
                    body: Some("unavailable".to_string()),
                    headers: BTreeMap::new(),
                },
            ),
            simple_rule(
                "grpc_slow",
                None,
                "/grpc.Service/Throttle",
                1.0,
                FaultActionConfig::BandwidthThrottle {
                    bytes_per_sec: 1024,
                },
            ),
        ],
    )
    .await;
    let proxy_addr = handle.addr;

    let h2_client: Client<HttpConnector, Full<Bytes>> = Client::builder(TokioExecutor::new())
        .http2_only(true)
        .build(HttpConnector::new());

    // 1. Clean passthrough preserves HTTP/2 gRPC body + trailers.
    let resp = h2_client
        .get(
            format!("http://{proxy_addr}/grpc.Service/Echo")
                .parse::<Uri>()
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.version(), http::Version::HTTP_2);
    assert_eq!(resp.status(), StatusCode::OK);
    let collected = resp.into_body().collect().await.unwrap();
    let trailers = collected
        .trailers()
        .cloned()
        .expect("expected grpc trailers");
    assert_eq!(trailers.get("grpc-status").unwrap(), "0");
    assert_eq!(
        collected.to_bytes(),
        Bytes::from_static(b"grpc-reply:/grpc.Service/Echo")
    );

    // 2. Throttled HTTP/2 response still delivers trailers intact.
    let resp = h2_client
        .get(
            format!("http://{proxy_addr}/grpc.Service/Throttle")
                .parse::<Uri>()
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let collected = resp.into_body().collect().await.unwrap();
    let trailers = collected
        .trailers()
        .cloned()
        .expect("expected grpc trailers after throttle");
    assert_eq!(trailers.get("grpc-status").unwrap(), "0");

    // 3. HttpError fault short-circuits HTTP/2 request cleanly.
    let resp = h2_client
        .get(
            format!("http://{proxy_addr}/grpc.Service/Fail")
                .parse::<Uri>()
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let _ = shutdown.send(());
}

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;
    let bit_len = (input.len() as u64) * 8;
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn ws_accept_key(key: &str) -> String {
    base64_encode(&sha1_digest(format!("{}{WS_GUID}", key.trim()).as_bytes()))
}

async fn read_ws_frame<R: AsyncReadExt + Unpin>(io: &mut R) -> Option<Vec<u8>> {
    let mut header = [0u8; 2];
    io.read_exact(&mut header).await.ok()?;
    let masked = (header[1] & 0x80) != 0;
    let len = (header[1] & 0x7F) as usize;
    let mut mask = [0u8; 4];
    if masked {
        io.read_exact(&mut mask).await.ok()?;
    }
    let mut payload = vec![0u8; len];
    io.read_exact(&mut payload).await.ok()?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Some(payload)
}

async fn spawn_ws_upstream() -> (SocketAddr, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(|mut req: Request<Incoming>| async move {
                            let key = req
                                .headers()
                                .get(SEC_WEBSOCKET_KEY)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_string();
                            let accept = ws_accept_key(&key);
                            let on_upgrade = hyper::upgrade::on(&mut req);
                            tokio::spawn(async move {
                                if let Ok(upgraded) = on_upgrade.await {
                                    let mut ws = TokioIo::new(upgraded);
                                    if let Some(msg) = read_ws_frame(&mut ws).await {
                                        let mut frame = vec![0x81, msg.len() as u8];
                                        frame.extend_from_slice(&msg);
                                        let _ = ws.write_all(&frame).await;
                                        let _ = ws.flush().await;
                                    }
                                }
                            });
                            let body: BoxBody<Bytes, hyper::Error> = Empty::<Bytes>::new()
                                .map_err(|never| match never {})
                                .boxed();
                            let mut resp = Response::new(body);
                            *resp.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                            resp.headers_mut()
                                .insert(UPGRADE, HeaderValue::from_static("websocket"));
                            resp.headers_mut()
                                .insert("connection", HeaderValue::from_static("Upgrade"));
                            resp.headers_mut()
                                .insert(SEC_WEBSOCKET_ACCEPT, HeaderValue::from_str(&accept).unwrap());
                            Ok::<_, hyper::Error>(resp)
                        });
                        let _ = auto::Builder::new(TokioExecutor::new())
                            .serve_connection_with_upgrades(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    (addr, tx)
}

async fn send_raw_ws_handshake(addr: SocketAddr, path: &str) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 512];
    loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    (stream, String::from_utf8_lossy(&buf).into_owned())
}

#[tokio::test]
async fn websocket_upgrade_echo_and_fault_injection() {
    let (ws_addr, _ws_tx) = spawn_ws_upstream().await;
    let (handle, shutdown) = spawn_proxy(
        ws_addr,
        Some(1),
        false,
        vec![
            simple_rule(
                "block_ws",
                None,
                "/ws/blocked",
                1.0,
                FaultActionConfig::HttpError {
                    status: 429,
                    body: Some("rate limited".to_string()),
                    headers: BTreeMap::new(),
                },
            ),
            simple_rule(
                "drop_ws",
                None,
                "/ws/drop",
                1.0,
                FaultActionConfig::DropConnection,
            ),
        ],
    )
    .await;
    let proxy_addr = handle.addr;

    // 1. Allowed WebSocket upgrades and echoes bidirectionally.
    let (mut stream, headers) = send_raw_ws_handshake(proxy_addr, "/ws/echo").await;
    assert!(
        headers.starts_with("HTTP/1.1 101"),
        "unexpected handshake: {headers}"
    );
    let expected_accept = ws_accept_key("dGhlIHNhbXBsZSBub25jZQ==");
    assert!(headers.contains(&expected_accept));

    let msg = b"hello-ws";
    let mask = [0x12, 0x34, 0x56, 0x78];
    let mut frame = vec![0x81, 0x80 | msg.len() as u8];
    frame.extend_from_slice(&mask);
    for (i, b) in msg.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame).await.unwrap();
    let echoed = read_ws_frame(&mut stream)
        .await
        .expect("expected ws echo frame");
    assert_eq!(echoed, msg);

    // 2. HttpError rejects WebSocket upgrade cleanly with 429.
    let (_stream, blocked_hdrs) = send_raw_ws_handshake(proxy_addr, "/ws/blocked").await;
    assert!(
        blocked_hdrs.starts_with("HTTP/1.1 429"),
        "expected 429, got: {blocked_hdrs}"
    );

    // 3. DropConnection closes TCP before sending headers.
    let (_stream, drop_hdrs) = send_raw_ws_handshake(proxy_addr, "/ws/drop").await;
    assert!(
        drop_hdrs.is_empty(),
        "expected dropped connection, got: {drop_hdrs}"
    );

    let _ = shutdown.send(());
}

#[tokio::test]
async fn matches_headers_query_and_json_body_fields() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = listener.local_addr().unwrap();
    let (up_tx, mut up_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut up_rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(|req: Request<Incoming>| async move {
                            let bytes = req.into_body().collect().await.unwrap().to_bytes();
                            let mut resp = Response::new(Full::new(bytes));
                            resp.headers_mut()
                                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                            Ok::<_, hyper::Error>(resp)
                        });
                        let _ = auto::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    let rich_rule = CompiledRule::new_with_matchers(
        "vip_delay".to_string(),
        Some(Method::POST),
        "/api/checkout/*".to_string(),
        BTreeMap::from([("X-Env".to_string(), "staging-*".to_string())]),
        BTreeMap::from([("region".to_string(), "eu-*".to_string())]),
        BTreeMap::from([
            ("user.tier".to_string(), "vip".to_string()),
            ("items.0.sku".to_string(), "PRO-*".to_string()),
        ]),
        1.0,
        FaultActionConfig::uniform_latency(80, 80),
    )
    .unwrap();

    let (handle, shutdown) = spawn_proxy(up_addr, Some(1), false, vec![rich_rule]).await;
    let client = http_client();

    let matched_body = r#"{"user":{"tier":"vip"},"items":[{"sku":"PRO-1"}]}"#;
    let t0 = Instant::now();
    let resp = client
        .post(format!(
            "http://{}/api/checkout/pay?region=eu-west",
            handle.addr
        ))
        .header("x-env", "staging-a")
        .header("content-type", "application/json")
        .body(matched_body)
        .send()
        .await
        .unwrap();
    let elapsed_match = t0.elapsed();
    assert_eq!(resp.status(), StatusCode::OK);
    // Exact unmodified JSON body still reaches upstream.
    assert_eq!(resp.text().await.unwrap(), matched_body);
    assert!(
        elapsed_match >= Duration::from_millis(65),
        "expected injected delay, got {elapsed_match:?}"
    );

    let unmatched_body = r#"{"user":{"tier":"free"},"items":[{"sku":"BASIC-1"}]}"#;
    let resp2 = client
        .post(format!(
            "http://{}/api/checkout/pay?region=eu-west",
            handle.addr
        ))
        .header("x-env", "staging-a")
        .header("content-type", "application/json")
        .body(unmatched_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(resp2.text().await.unwrap(), unmatched_body);

    let _ = shutdown.send(());
    let _ = up_tx.send(());
}

#[tokio::test]
async fn deterministic_normal_lognormal_and_p99_spike_distributions() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = listener.local_addr().unwrap();
    let (up_tx, mut up_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut up_rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(|_req: Request<Incoming>| async move {
                            Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from_static(b"ok"))))
                        });
                        let _ = auto::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    let rules = vec![
        simple_rule(
            "norm_rule",
            None,
            "/norm",
            1.0,
            FaultActionConfig::Latency {
                distribution: LatencyDistribution::Normal,
                min_ms: Some(10),
                max_ms: Some(30),
                mean_ms: Some(20.0),
                std_dev_ms: Some(5.0),
                median_ms: None,
                sigma: None,
                base_ms: None,
                spike_ms: None,
                spike_rate: None,
                jitter_ms: None,
            },
        ),
        simple_rule(
            "lognorm_rule",
            None,
            "/lognorm",
            1.0,
            FaultActionConfig::Latency {
                distribution: LatencyDistribution::LogNormal,
                min_ms: Some(5),
                max_ms: Some(35),
                mean_ms: None,
                std_dev_ms: None,
                median_ms: Some(15.0),
                sigma: Some(0.4),
                base_ms: None,
                spike_ms: None,
                spike_rate: None,
                jitter_ms: None,
            },
        ),
        simple_rule(
            "p99_rule",
            None,
            "/p99",
            1.0,
            FaultActionConfig::Latency {
                distribution: LatencyDistribution::P99Spike,
                min_ms: None,
                max_ms: None,
                mean_ms: None,
                std_dev_ms: None,
                median_ms: None,
                sigma: None,
                base_ms: Some(5),
                spike_ms: Some(40),
                spike_rate: Some(0.5),
                jitter_ms: Some(2),
            },
        ),
    ];

    let (handle, shutdown) = spawn_proxy(up_addr, Some(42), false, rules).await;
    let client = http_client();
    for path in ["/norm", "/lognorm", "/p99"] {
        let resp = client
            .get(format!("http://{}{path}", handle.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let _ = shutdown.send(());
    let _ = up_tx.send(());
}

#[tokio::test]
async fn control_api_toggles_crud_stats_and_reseed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = listener.local_addr().unwrap();
    let (up_tx, mut up_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut up_rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(|_req: Request<Incoming>| async move {
                            Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from_static(b"upstream-ok"))))
                        });
                        let _ = auto::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    let (handle, shutdown) = spawn_proxy(
        up_addr,
        Some(42),
        true,
        vec![simple_rule(
            "always_503",
            None,
            "/fail",
            1.0,
            FaultActionConfig::HttpError {
                status: 503,
                body: Some("boom".to_string()),
                headers: BTreeMap::new(),
            },
        )],
    )
    .await;
    let proxy_url = format!("http://{}", handle.addr);
    let ctrl_url = format!("http://{}", handle.control_addr.unwrap());
    let client = http_client();

    // Health + initial rules.
    let health: serde_json::Value = client
        .get(format!("{ctrl_url}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["seed"], 42);
    assert_eq!(health["rule_count"], 1);

    // Initially faulting.
    assert_eq!(
        client
            .get(format!("{proxy_url}/fail"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    // Disable rule 0 -> traffic passes through.
    let dis = client
        .post(format!("{ctrl_url}/rules/0/disable"))
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), StatusCode::OK);
    assert_eq!(
        client
            .get(format!("{proxy_url}/fail"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Enable rule by name -> faults resume.
    let en = client
        .post(format!("{ctrl_url}/rules/always_503/enable"))
        .send()
        .await
        .unwrap();
    assert_eq!(en.status(), StatusCode::OK);
    assert_eq!(
        client
            .get(format!("{proxy_url}/fail"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    // POST /rules adds a new dynamic rule.
    let added = client
        .post(format!("{ctrl_url}/rules"))
        .json(&serde_json::json!({
            "name": "dyn_418",
            "match_path": "/tea",
            "probability": 1.0,
            "action": { "type": "http_error", "status": 418 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), StatusCode::CREATED);
    assert_eq!(
        client
            .get(format!("{proxy_url}/tea"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::IM_A_TEAPOT
    );

    // PUT /rules rejects invalid payload without disturbing active rules.
    let bad_put = client
        .put(format!("{ctrl_url}/rules"))
        .json(&serde_json::json!([{
            "name": "broken",
            "probability": 2.0,
            "action": { "type": "drop_connection" }
        }]))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_put.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        client
            .get(format!("{proxy_url}/tea"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::IM_A_TEAPOT
    );

    // PUT /rules replaces rules atomically when valid.
    let good_put = client
        .put(format!("{ctrl_url}/rules"))
        .json(&serde_json::json!([{
            "name": "flaky_50",
            "match_path": "/coin",
            "probability": 0.5,
            "action": { "type": "http_error", "status": 500 }
        }]))
        .send()
        .await
        .unwrap();
    assert_eq!(good_put.status(), StatusCode::OK);

    // POST /seed replays identical sequence.
    client
        .post(format!("{ctrl_url}/seed"))
        .json(&serde_json::json!({ "seed": 777 }))
        .send()
        .await
        .unwrap();
    let mut seq_a = Vec::new();
    for _ in 0..8 {
        seq_a.push(
            client
                .get(format!("{proxy_url}/coin"))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
        );
    }

    client
        .post(format!("{ctrl_url}/seed"))
        .json(&serde_json::json!({ "seed": 777 }))
        .send()
        .await
        .unwrap();
    let mut seq_b = Vec::new();
    for _ in 0..8 {
        seq_b.push(
            client
                .get(format!("{proxy_url}/coin"))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
        );
    }
    assert_eq!(seq_a, seq_b);

    // DELETE /rules/{name} removes rule.
    let del = client
        .delete(format!("{ctrl_url}/rules/flaky_50"))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    assert_eq!(
        client
            .get(format!("{proxy_url}/coin"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // GET /stats returns seed + counters.
    let stats: serde_json::Value = client
        .get(format!("{ctrl_url}/stats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats["seed"], 777);
    assert_eq!(stats["rule_count"], 0);
    assert!(stats["metrics"]["pass"].as_u64().unwrap() >= 1);

    let _ = shutdown.send(());
    let _ = up_tx.send(());
}

#[tokio::test]
async fn http1_client_forwarding_strips_hop_by_hop_headers_and_rewrites_host() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = listener.local_addr().unwrap();
    let (up_tx, mut up_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut up_rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| async move {
                            let h = req.headers();
                            let body = serde_json::json!({
                                "host": h.get("host").and_then(|v| v.to_str().ok()),
                                "has_connection": h.contains_key("connection"),
                                "has_custom_hop": h.contains_key("x-custom-hop"),
                                "has_keep_alive": h.contains_key("keep-alive"),
                                "has_te": h.contains_key("te"),
                                "keep_me": h.get("x-keep-me").and_then(|v| v.to_str().ok()),
                            });
                            let mut resp = Response::new(Full::new(Bytes::from(body.to_string())));
                            resp.headers_mut()
                                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                            Ok::<_, hyper::Error>(resp)
                        });
                        let _ = auto::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    });
                }
            }
        }
    });

    let (handle, shutdown) = spawn_proxy(up_addr, Some(1), false, vec![]).await;
    let resp: serde_json::Value = http_client()
        .get(format!("http://{}/check", handle.addr))
        .header("connection", "keep-alive, x-custom-hop")
        .header("x-custom-hop", "drop-me")
        .header("keep-alive", "timeout=5")
        .header("te", "gzip")
        .header("x-keep-me", "present")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(resp["host"], up_addr.to_string());
    assert_eq!(resp["has_connection"], false);
    assert_eq!(resp["has_custom_hop"], false);
    assert_eq!(resp["has_keep_alive"], false);
    assert_eq!(resp["has_te"], false);
    assert_eq!(resp["keep_me"], "present");

    let _ = shutdown.send(());
    let _ = up_tx.send(());
}

#[test]
fn cli_json_check_and_startup_ready_event() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let bin = env!("CARGO_BIN_EXE_faultline");

    let ok_out = Command::new(bin)
        .args(["check", "examples/faultline.toml", "--json"])
        .output()
        .unwrap();
    assert!(ok_out.status.success());
    let ok_json: serde_json::Value = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert_eq!(ok_json["valid"], true);
    assert_eq!(ok_json["rule_count"], 4);
    assert_eq!(ok_json["seed"], 42);

    let err_out = Command::new(bin)
        .args(["check", "does-not-exist.toml", "--json"])
        .output()
        .unwrap();
    assert!(!err_out.status.success());
    let err_json: serde_json::Value = serde_json::from_slice(&err_out.stderr).unwrap();
    assert_eq!(err_json["event"], "error");
    assert!(err_json["error"]
        .as_str()
        .unwrap()
        .contains("does-not-exist.toml"));

    let mut child = Command::new(bin)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--upstream",
            "http://127.0.0.1:3000",
            "--control-listen",
            "127.0.0.1:0",
            "--seed",
            "42",
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let mut first_line = String::new();
    BufReader::new(stdout).read_line(&mut first_line).unwrap();
    let _ = child.kill();
    let _ = child.wait();

    let ready: serde_json::Value = serde_json::from_str(&first_line).unwrap();
    assert_eq!(ready["event"], "ready");
    assert_eq!(ready["seed"], 42);
    let listen_addr: SocketAddr = ready["listen"].as_str().unwrap().parse().unwrap();
    assert_ne!(listen_addr.port(), 0);
    assert!(ready["control_url"]
        .as_str()
        .unwrap()
        .starts_with("http://127.0.0.1:"));
}
