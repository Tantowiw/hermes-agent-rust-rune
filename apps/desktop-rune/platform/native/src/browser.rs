//! [`Effect::OpenBrowser`](hermes_platform::Effect::OpenBrowser): the system browser, where an
//! OAuth sign-in happens (the app embeds no web view: plan §1.3).

use futures_util::future::BoxFuture;
use std::sync::Arc;
use std::time::Duration;

/// Opens a URL in a browser. The default is the system's ([`system_browser`]); tests and
/// embedders supply their own with [`crate::Driver::with_browser`].
pub type BrowserOpener = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// How long the opener command may run before it counts as launched (an `xdg-open` that hands
/// the URL to an already-running browser returns at once; one that starts a browser may not).
const OPENER_GRACE: Duration = Duration::from_secs(10);

/// `open` on macOS, `xdg-open` elsewhere on Unix, `url.dll`'s handler on Windows (it takes the URL
/// verbatim, where `cmd /c start` would split it at `&`). The URL is always `http(s)://...`, so no
/// opener can read it as an option.
pub fn system_browser() -> BrowserOpener {
    Arc::new(|url: String| Box::pin(open_system(url)))
}

/// Whether `url` is a web address (the scheme in any case, and no control character or space).
pub fn is_web_url(url: &str) -> bool {
    let scheme = |s: &str| url.get(..s.len()).is_some_and(|head| head.eq_ignore_ascii_case(s));
    (scheme("https://") || scheme("http://")) && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

async fn open_system(url: String) -> Result<(), String> {
    if !is_web_url(&url) {
        return Err("only http(s) URLs are opened".into());
    }
    let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url.as_str()])
    } else if cfg!(windows) {
        ("rundll32", vec!["url.dll,FileProtocolHandler", url.as_str()])
    } else {
        ("xdg-open", vec![url.as_str()])
    };
    let mut command = tokio::process::Command::new(program);
    command.args(&args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    let mut child = command.spawn().map_err(|e| format!("{program}: {e}"))?;
    match tokio::time::timeout(OPENER_GRACE, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!("{program} exited with {status}")),
        Ok(Err(e)) => Err(format!("{program}: {e}")),
        // Still running: it launched something.
        Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn only_web_urls_are_handed_to_the_opener() {
        for url in ["file:///etc/passwd", "-a Calculator", "javascript:alert(1)", "https://x/\u{1b}[2J"] {
            assert!(super::system_browser()(url.to_owned()).await.is_err(), "{url}");
        }
    }
}
