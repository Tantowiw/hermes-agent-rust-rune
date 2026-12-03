//! The manual update check against a feed that is a local server: what it asks, what it makes of
//! each answer, and that it never follows a redirect or sends anything about the user.

use hermes_native::update_check::{REPO, check};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PAGE: &str = "https://github.com/Tantowiw/hermes-agent-rust-rune/releases/tag/desktop-rune-v0.2.0";

/// A server that answers every request with `status` and `body`, remembering what it was asked.
async fn feed(status: &'static str, body: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let (body, log) = (body.clone(), log.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                log.lock().expect("log").push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nlocation: https://elsewhere.example/\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (base, seen)
}

fn releases() -> String {
    json!([
        {"tag_name": "v2026.11.1", "html_url": "https://github.com/Tantowiw/hermes-agent-rust-rune/releases/tag/v2026.11.1", "draft": false, "prerelease": false},
        {"tag_name": "desktop-rune-v0.2.0", "html_url": PAGE, "draft": false, "prerelease": false},
        {"tag_name": "desktop-rune-v0.1.0", "html_url": PAGE, "draft": false, "prerelease": false},
    ])
    .to_string()
}

#[tokio::test]
async fn a_newer_release_is_offered_and_the_same_one_is_not() {
    let (base, seen) = feed("200 OK", releases()).await;
    let update = check(&base, REPO, "0.1.0").await.expect("a result");
    assert_eq!((update.latest.as_str(), update.newer, update.page.as_str()), ("0.2.0", true, PAGE));
    let update = check(&base, REPO, "0.2.0").await.expect("a result");
    assert!(!update.newer);
    // What was asked: the feed's own repository, nothing about the user.
    let request = seen.lock().expect("log")[0].to_lowercase();
    assert!(request.starts_with("get /repos/tantowiw/hermes-agent-rust-rune/releases"), "{request}");
    assert!(request.contains("user-agent: hermes-desktop-rune/0.1.0"), "{request}");
    for secret in ["authorization", "cookie", "x-hermes", "token"] {
        assert!(!request.contains(secret), "the request carries {secret}: {request}");
    }
}

#[tokio::test]
async fn a_feed_with_no_release_yet_means_nothing_newer() {
    // Not a failure to show the user: there is simply no newer version.
    let (base, _) = feed("200 OK", "[]".into()).await;
    let update = check(&base, REPO, "0.1.0").await.expect("no release is an answer");
    assert!(!update.newer);
    assert_eq!(update.current, "0.1.0");
}

#[tokio::test]
async fn every_way_the_feed_can_fail_says_so_in_words() {
    let (base, _) = feed("200 OK", "<html>".into()).await;
    assert!(check(&base, REPO, "0.1.0").await.expect_err("not JSON").contains("did not answer with JSON"));

    let (base, _) = feed("403 Forbidden", "{}".into()).await;
    assert!(check(&base, REPO, "0.1.0").await.expect_err("limited").contains("limiting requests"));

    let (base, _) = feed("404 Not Found", "{}".into()).await;
    assert!(check(&base, REPO, "0.1.0").await.expect_err("404").contains("404"));

    // A redirect is a failure to report, never a hop to follow.
    let (base, seen) = feed("301 Moved Permanently", "{}".into()).await;
    assert!(check(&base, REPO, "0.1.0").await.expect_err("redirect").contains("301"));
    assert_eq!(seen.lock().expect("log").len(), 1, "nothing else was asked");

    // Nobody listening.
    let gone = {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        format!("http://{}", l.local_addr().expect("addr"))
    };
    assert!(check(&gone, REPO, "0.1.0").await.expect_err("unreachable").contains("could not reach"));
}
