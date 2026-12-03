//! The manual "Check for updates": ask the fork's GitHub Releases for the newest desktop release,
//! compare it with this build's version, and (when it is newer) offer its download page. There is
//! no auto-update in Fase 2a: nothing is downloaded or installed here.
//!
//! The feed is this fork's own (`REPO`); never Nous Research's. The repository also carries the
//! Hermes releases it was forked from, so only a release tagged `desktop-rune-v<version>` counts.
//! The request is GET-only, goes through the system TLS trust store, follows no redirect (a
//! renamed repository is a configuration change, not something to chase) and sends nothing about
//! the user: a fixed `User-Agent` with this version, no credential, no identifier.

use hermes_model::update::Update;
use serde_json::Value;
use std::time::Duration;

/// `owner/name` of the repository whose releases are the update feed.
pub const REPO: &str = "Tantowiw/hermes-agent-rust-rune";
/// A desktop release's tag is this followed by its version.
pub const TAG_PREFIX: &str = "desktop-rune-v";
const API: &str = "https://api.github.com";
const TIMEOUT: Duration = Duration::from_secs(15);
/// The most of the feed that is read (30 releases with their notes are far below it).
const MAX_BODY: usize = 4 * 1024 * 1024;

/// A release of this app, from the feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub page: String,
}

/// The newest published (not draft, not prerelease) desktop release in a `GET /releases` answer,
/// which GitHub orders newest first.
pub fn newest_release(releases: &Value, repo: &str) -> Option<Release> {
    releases.as_array()?.iter().find_map(|r| {
        let flag = |k: &str| r.get(k).and_then(Value::as_bool).unwrap_or(false);
        let version = r.get("tag_name")?.as_str()?.strip_prefix(TAG_PREFIX)?;
        let page = r.get("html_url")?.as_str()?;
        (!flag("draft") && !flag("prerelease") && parse_version(version).is_some() && is_release_page(page, repo))
            .then(|| Release { version: version.to_owned(), page: page.to_owned() })
    })
}

/// `1.2.3` as numbers (a pre-release suffix such as `-rc1` is not a release).
pub fn parse_version(text: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = text.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty() && p.len() <= 4)
}

/// Whether `latest` is a later version than `current` (missing parts are zero).
pub fn is_newer(current: &str, latest: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parse_version(current), parse_version(latest)) else { return false };
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    b > a
}

/// A page of the feed's own repository on github.com: the only thing the app ever opens for an
/// update, whatever the API said.
pub fn is_release_page(url: &str, repo: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str() == Some("github.com")
            && u.username().is_empty()
            && u.password().is_none()
            && u.path().starts_with(&format!("/{repo}/releases"))
    })
}

/// Ask `base` (GitHub's API; a test's server) for the feed's releases and compare with `current`.
pub async fn check(base: &str, repo: &str, current: &str) -> Result<Update, String> {
    let client = crate::http::client()?;
    let url = format!("{}/repos/{repo}/releases?per_page=30", base.trim_end_matches('/'));
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", format!("hermes-desktop-rune/{current}"))
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("could not reach the update feed: {}", e.without_url()))?;
    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err("GitHub is limiting requests from this network right now. Try again later.".into());
    }
    if !status.is_success() {
        return Err(format!("the update feed answered {status}"));
    }
    let bytes = response.bytes().await.map_err(|e| format!("the update feed was cut off: {}", e.without_url()))?;
    if bytes.len() > MAX_BODY {
        return Err("the update feed's answer is too large".into());
    }
    let body: Value =
        serde_json::from_slice(&bytes).map_err(|_| "the update feed did not answer with JSON".to_owned())?;
    // No desktop release in the feed yet: nothing is newer than this build.
    let Some(release) = newest_release(&body, repo) else {
        return Ok(Update {
            current: current.to_owned(),
            newer: false,
            latest: current.to_owned(),
            page: String::new(),
        });
    };
    Ok(Update {
        current: current.to_owned(),
        newer: is_newer(current, &release.version),
        latest: release.version,
        page: release.page,
    })
}

/// [`check`] against GitHub.
pub async fn check_github(current: &str) -> Result<Update, String> {
    check(API, REPO, current).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, url: &str, draft: bool, prerelease: bool) -> Value {
        json!({"tag_name": tag, "html_url": url, "draft": draft, "prerelease": prerelease})
    }

    const PAGE: &str = "https://github.com/Tantowiw/hermes-agent-rust-rune/releases/tag/desktop-rune-v0.2.0";

    #[test]
    fn only_a_published_desktop_release_of_this_feed_counts() {
        let feed = json!([
            release(
                "v2026.11.1",
                "https://github.com/Tantowiw/hermes-agent-rust-rune/releases/tag/v2026.11.1",
                false,
                false
            ),
            release("desktop-rune-v0.3.0", PAGE, true, false),
            release("desktop-rune-v0.3.0-rc1", PAGE, false, false),
            release("desktop-rune-v0.2.5", PAGE, false, true),
            release("desktop-rune-v0.2.0", PAGE, false, false),
            release("desktop-rune-v0.1.0", PAGE, false, false),
        ]);
        assert_eq!(newest_release(&feed, REPO), Some(Release { version: "0.2.0".into(), page: PAGE.into() }));
        // A page that is not this repository's is never offered, whatever the API says.
        let elsewhere = json!([release("desktop-rune-v9.9.9", "https://evil.example/releases", false, false)]);
        assert_eq!(newest_release(&elsewhere, REPO), None);
        assert_eq!(newest_release(&json!([]), REPO), None);
        assert_eq!(newest_release(&json!({"message": "Not Found"}), REPO), None);
    }

    #[test]
    fn versions_compare_by_number_not_by_text() {
        assert!(is_newer("0.1.0", "0.2.0") && is_newer("0.9.0", "0.10.0") && is_newer("1.0", "1.0.1"));
        assert!(!is_newer("0.2.0", "0.2.0") && !is_newer("0.2.1", "0.2.0") && !is_newer("1.0", "1.0.0"));
        // Anything that is not a plain version is never "newer".
        assert!(!is_newer("0.1.0", "0.2.0-rc1") && !is_newer("dev", "0.2.0") && !is_newer("0.1.0", ""));
    }

    #[test]
    fn only_the_feeds_own_release_pages_open() {
        assert!(is_release_page(PAGE, REPO));
        assert!(is_release_page("https://github.com/Tantowiw/hermes-agent-rust-rune/releases", REPO));
        for bad in [
            "http://github.com/Tantowiw/hermes-agent-rust-rune/releases",
            "https://github.com.evil.example/Tantowiw/hermes-agent-rust-rune/releases",
            "https://user:pw@github.com/Tantowiw/hermes-agent-rust-rune/releases",
            "https://github.com/NousResearch/hermes-agent/releases",
            "https://github.com/Tantowiw/hermes-agent-rust-rune-other/releases",
            "file:///etc/passwd",
        ] {
            assert!(!is_release_page(bad, REPO), "{bad}");
        }
    }
}
