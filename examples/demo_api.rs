//! Standalone local demo API supporting HTTP/1.1, HTTP/2 (h2c), and WebSocket echo.
//!
//! Run with:
//!   cargo run --example demo_api
//! Or specify a custom bind address:
//!   cargo run --example demo_api -- --listen 127.0.0.1:4000

use std::env;
use std::net::SocketAddr;

use bytes::Bytes;
use http::header::{CONTENT_TYPE, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, UPGRADE};
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

fn resolve_listen_addr() -> SocketAddr {
    let args: Vec<String> = env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--listen") {
        if let Some(val) = args.get(pos + 1) {
            return val.parse().expect("invalid --listen socket address");
        }
    }
    if let Ok(port) = env::var("PORT") {
        return format!("127.0.0.1:{port}")
            .parse()
            .expect("invalid PORT env value");
    }
    "127.0.0.1:3000".parse().unwrap()
}

fn json_resp(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(Bytes::from(body)));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}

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
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn ws_accept_key(key: &str) -> String {
    let mut combined = String::with_capacity(key.len() + WS_GUID.len());
    combined.push_str(key.trim());
    combined.push_str(WS_GUID);
    base64_encode(&sha1_digest(combined.as_bytes()))
}

async fn read_ws_text_frame<R: AsyncReadExt + Unpin>(io: &mut R) -> Option<Vec<u8>> {
    let mut header = [0u8; 2];
    io.read_exact(&mut header).await.ok()?;
    let opcode = header[0] & 0x0F;
    if opcode == 0x8 {
        return None;
    }
    let masked = (header[1] & 0x80) != 0;
    let mut len = (header[1] & 0x7F) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        io.read_exact(&mut ext).await.ok()?;
        len = u16::from_be_bytes(ext) as usize;
    }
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

async fn write_ws_text_frame<W: AsyncWriteExt + Unpin>(io: &mut W, payload: &[u8]) {
    let mut frame = Vec::with_capacity(payload.len() + 4);
    frame.push(0x81);
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    let _ = io.write_all(&frame).await;
    let _ = io.flush().await;
}

type BoxRespBody = http_body_util::combinators::BoxBody<Bytes, hyper::Error>;

async fn handle(mut req: Request<Incoming>) -> Result<Response<BoxRespBody>, hyper::Error> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    if method == Method::GET && path == "/ws" {
        let is_ws = req
            .headers()
            .get(UPGRADE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.eq_ignore_ascii_case("websocket"))
            .unwrap_or(false);
        let key = req
            .headers()
            .get(SEC_WEBSOCKET_KEY)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        if is_ws {
            if let Some(ws_key) = key {
                let accept = ws_accept_key(&ws_key);
                let on_upgrade = hyper::upgrade::on(&mut req);
                tokio::spawn(async move {
                    if let Ok(upgraded) = on_upgrade.await {
                        let mut io = TokioIo::new(upgraded);
                        while let Some(payload) = read_ws_text_frame(&mut io).await {
                            write_ws_text_frame(&mut io, &payload).await;
                        }
                    }
                });
                let mut resp = Response::new(
                    Empty::<Bytes>::new()
                        .map_err(|never| match never {})
                        .boxed(),
                );
                *resp.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                resp.headers_mut()
                    .insert(UPGRADE, HeaderValue::from_static("websocket"));
                resp.headers_mut()
                    .insert("connection", HeaderValue::from_static("Upgrade"));
                if let Ok(val) = HeaderValue::from_str(&accept) {
                    resp.headers_mut().insert(SEC_WEBSOCKET_ACCEPT, val);
                }
                return Ok(resp);
            }
        }
    }

    let resp = match (&method, path.as_str()) {
        (&Method::GET, "/health") => json_resp(StatusCode::OK, r#"{"status":"ok"}"#.to_string()),
        (&Method::GET, "/api/orders") => json_resp(
            StatusCode::OK,
            r#"{"orders":[{"id":"ord_1","total":4999,"status":"paid"},{"id":"ord_2","total":12900,"status":"pending"}]}"#.to_string(),
        ),
        (&Method::POST, "/api/checkout/pay") => {
            let body = req.into_body().collect().await?.to_bytes();
            let parsed = serde_json::from_slice::<serde_json::Value>(&body)
                .unwrap_or_else(|_| serde_json::json!({}));
            let payload = serde_json::json!({
                "status": "charged",
                "received": parsed,
            });
            json_resp(StatusCode::OK, payload.to_string())
        }
        (&Method::GET, "/api/export/report") => {
            let mut rows = String::from("id,region,amount\n");
            for i in 1..=200 {
                rows.push_str(&format!("ord_{i},eu-west,{}\n", i * 100));
            }
            let mut r = Response::new(Full::new(Bytes::from(rows)));
            r.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("text/csv"));
            r
        }
        _ => json_resp(
            StatusCode::NOT_FOUND,
            format!(r#"{{"error":"not_found","path":"{path}"}}"#),
        ),
    };

    let (parts, body) = resp.into_parts();
    let headers: HeaderMap = parts.headers;
    let mut out = Response::new(body.map_err(|never| match never {}).boxed());
    *out.status_mut() = parts.status;
    *out.headers_mut() = headers;
    Ok(out)
}

#[tokio::main]
async fn main() {
    let addr = resolve_listen_addr();
    let listener = TcpListener::bind(addr)
        .await
        .expect("failed to bind demo API");
    println!("Faultline Demo API listening on http://{addr} (HTTP/1.1 + HTTP/2 h2c + WS /ws)");

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("Demo API shutting down");
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let io = TokioIo::new(stream);
                tokio::spawn(async move {
                    let builder = auto::Builder::new(TokioExecutor::new());
                    let _ = builder.serve_connection_with_upgrades(io, service_fn(handle)).await;
                });
            }
        }
    }
}
