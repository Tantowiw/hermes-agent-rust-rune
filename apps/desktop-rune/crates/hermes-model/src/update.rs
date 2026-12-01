//! The manual update check: what the user asked, and what it found. The model only holds the
//! result; asking the feed and opening the download page are the platform's (the bridge).

/// What a check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    /// This build's version.
    pub current: String,
    /// The newest published release's version.
    pub latest: String,
    /// Whether `latest` is later than `current`.
    pub newer: bool,
    /// Its download page (a page of the feed's own repository).
    pub page: String,
}

/// Where the check stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current: String,
    },
    Available(Update),
    /// The check, or opening the page, did not work, and why.
    Failed(hermes_text::Text),
}
