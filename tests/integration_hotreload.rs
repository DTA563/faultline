use std::fs;
use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode, Uri};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot};

use faultline::config::ValidatedConfig;
use faultline::proxy::{self, ProxyOptions};
use faultline::reload::{self, ProxyEvent};

struct MockUpstream {
    addr: SocketAddr,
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
    let (tx, mut rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(|_req: Request<Incoming>| async {
                            Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from_static(b"ok"))))
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    MockUpstream {
        addr,
        shutdown_tx: Some(tx),
    }
}

async fn recv_matching_event(
    rx: &mut broadcast::Receiver<ProxyEvent>,
    predicate: impl Fn(&ProxyEvent) -> bool,
) -> ProxyEvent {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(ev) if predicate(&ev) => return ev,
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(err) => panic!("event channel closed unexpectedly: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for expected config watcher event")
}

#[tokio::test]
async fn hot_reload_swaps_rules_live_and_preserves_on_broken_toml() {
    let upstream = spawn_mock_upstream().await;
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("faultline.toml");

    let initial_toml = format!(
        r#"
[proxy]
listen = "127.0.0.1:0"
upstream = "http://{}"
seed = 42
"#,
        upstream.addr
    );
    fs::write(&cfg_path, &initial_toml).unwrap();

    let (event_tx, mut event_rx) = broadcast::channel::<ProxyEvent>(64);
    let (proxy_stop_tx, proxy_stop_rx) = oneshot::channel::<()>();
    let (watch_stop_tx, watch_stop_rx) = oneshot::channel::<()>();

    let cfg = ValidatedConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: format!("http://{}", upstream.addr).parse::<Uri>().unwrap(),
        seed: Some(42),
        metrics_listen: None,
        control_listen: None,
        rules: vec![],
    };

    let handle = proxy::bind_and_serve_with_options(
        cfg,
        ProxyOptions {
            event_tx: Some(event_tx.clone()),
            quiet_logs: true,
        },
        async move {
            let _ = proxy_stop_rx.await;
        },
    )
    .await
    .unwrap();

    let watcher = reload::start_config_watcher(
        cfg_path.clone(),
        handle.live_state.clone(),
        Some(event_tx),
        async move {
            let _ = watch_stop_rx.await;
        },
    )
    .unwrap();

    // Give the OS watcher a brief moment to register directory notifications.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/api/test", handle.addr);

    // Baseline: no rules -> 200 OK from mock upstream.
    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.text().await.unwrap(), "ok");

    // (a) Edit config in place to inject HTTP 418 on /api/*.
    let v1_toml = format!(
        r#"
[proxy]
listen = "127.0.0.1:0"
upstream = "http://{}"
seed = 42

[[rules]]
name = "teapot"
match_path = "/api/*"
probability = 1.0
action = {{ type = "http_error", status = 418, body = "short and stout" }}
"#,
        upstream.addr
    );
    fs::write(&cfg_path, v1_toml).unwrap();

    let ev = recv_matching_event(&mut event_rx, |e| {
        matches!(e, ProxyEvent::ConfigReloaded { rule_count: 1 })
    })
    .await;
    assert!(matches!(ev, ProxyEvent::ConfigReloaded { rule_count: 1 }));

    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::IM_A_TEAPOT);
    assert_eq!(resp.text().await.unwrap(), "short and stout");

    // (b) Write broken TOML -> watcher emits ConfigReloadFailed and active 418 rule persists.
    fs::write(&cfg_path, "[[rules]\nname = broken").unwrap();

    let ev = recv_matching_event(&mut event_rx, |e| {
        matches!(e, ProxyEvent::ConfigReloadFailed { .. })
    })
    .await;
    assert!(matches!(ev, ProxyEvent::ConfigReloadFailed { .. }));

    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::IM_A_TEAPOT);
    assert_eq!(resp.text().await.unwrap(), "short and stout");

    // (c) Atomic save (write temp file + rename) updates rule to HTTP 429 live.
    let tmp_path = dir.path().join("faultline.toml.tmp");
    let v2_toml = format!(
        r#"
[proxy]
listen = "127.0.0.1:0"
upstream = "http://{}"
seed = 42

[[rules]]
name = "rate_limit"
match_path = "/api/*"
probability = 1.0
action = {{ type = "http_error", status = 429, body = "slow down" }}
"#,
        upstream.addr
    );
    fs::write(&tmp_path, v2_toml).unwrap();
    // On Windows, fs::rename fails if target exists in older std; std::fs::rename handles
    // replace via MoveFileExW(MOVEFILE_REPLACE_EXISTING) on Windows.
    fs::rename(&tmp_path, &cfg_path).unwrap();

    let ev = recv_matching_event(&mut event_rx, |e| {
        matches!(e, ProxyEvent::ConfigReloaded { rule_count: 1 })
    })
    .await;
    assert!(matches!(ev, ProxyEvent::ConfigReloaded { rule_count: 1 }));

    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(resp.text().await.unwrap(), "slow down");

    let _ = watch_stop_tx.send(());
    let _ = proxy_stop_tx.send(());
    let _ = watcher.await;
    handle.task.await.unwrap().unwrap();
}
