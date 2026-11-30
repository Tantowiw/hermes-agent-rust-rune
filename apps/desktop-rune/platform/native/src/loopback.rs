//! [`Effect::LoopbackListen`](hermes_platform::Effect::LoopbackListen): the listener an OAuth
//! sign-in's redirect lands on (RFC 8252 §7.3, Electron `native-oauth-login.ts`).
//!
//! - Bound to `127.0.0.1` on an ephemeral port, never to another interface.
//! - Every request gets the same small page saying the app takes it from here: never a token,
//!   never the outcome (the app learns that, not the browser). It is not cached, and it sends no
//!   referrer onward.
//! - Each request's target (path and query) is reported; the core tells the redirect from browser
//!   noise such as `/favicon.ico`.
//! - Connections are served concurrently, because a browser may open speculative connections that
//!   never send anything; each gets [`READ_TIMEOUT`] and [`HEAD_LIMIT`] bytes for its request
//!   head. Closing the listener (or dropping the driver) ends every one of them.

use hermes_platform::{Input, OpId, Sensitive};
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

/// How long a connection may take to send its request head.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest request head read.
const HEAD_LIMIT: usize = 16 * 1024;

/// The page the browser lands on (Electron's `DONE_HTML`).
const DONE_HTML: &str = "<!doctype html><meta charset=\"utf-8\"><title>Signed in</title>\
<body style=\"font:15px system-ui;margin:3rem;text-align:center\">\
<h2>&#10003; Back to Hermes</h2>\
<p>You can close this window and return to the app.</p>\
<script>setTimeout(()=>window.close(),800)</script>";

/// Start listening for sign-in `op`; abort the handle to stop.
pub(crate) fn listen(op: OpId, inputs: mpsc::UnboundedSender<Input>) -> AbortHandle {
    tokio::spawn(async move {
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
            Ok(l) => l,
            Err(e) => {
                let _ = inputs.send(Input::LoopbackFailed { op, message: e.to_string() });
                return;
            }
        };
        let port = match listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(e) => {
                let _ = inputs.send(Input::LoopbackFailed { op, message: e.to_string() });
                return;
            }
        };
        let _ = inputs.send(Input::LoopbackListening { op, port });
        // Owned here: aborting the listener drops it, which aborts every connection.
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((tcp, _)) => {
                        let inputs = inputs.clone();
                        connections.spawn(async move {
                            if let Some(target) = answer(tcp).await {
                                let _ = inputs.send(Input::LoopbackRequest { op, target: Sensitive(target) });
                            }
                        });
                    }
                    Err(e) => {
                        let _ = inputs.send(Input::LoopbackFailed { op, message: e.to_string() });
                        return;
                    }
                },
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        }
    })
    .abort_handle()
}

/// Read one request head, answer with the page, and return the request target.
async fn answer(mut tcp: TcpStream) -> Option<String> {
    let head = tokio::time::timeout(READ_TIMEOUT, read_head(&mut tcp)).await.ok()??;
    let target = head.lines().next()?.split(' ').nth(1).filter(|t| t.starts_with('/'))?.to_owned();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{DONE_HTML}",
        DONE_HTML.len()
    );
    let _ = tcp.write_all(response.as_bytes()).await;
    let _ = tcp.shutdown().await;
    Some(target)
}

async fn read_head(tcp: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let n = tcp.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return String::from_utf8(buf[..end].to_vec()).ok();
        }
        if buf.len() > HEAD_LIMIT {
            return None;
        }
    }
}
