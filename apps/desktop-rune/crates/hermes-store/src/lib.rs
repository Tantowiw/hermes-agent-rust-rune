//! The machine's shared Hermes stores, as pure transforms over their JSON documents.
//!
//! Three files live beside the root Hermes home and are written by native Desktop (Electron, and
//! now this client) and by every browser on the machine's Webapp (the Python server):
//!
//! - `gateway-connections.json`: the saved gateways ([`registry`], [`connection`]);
//! - `gateway-connection-tokens.json`: OAuth sign-ins for oauth-mode entries ([`tokens`]);
//! - `ui-preferences.json`: machine-level UI preferences ([`prefs`]).
//!
//! The reference is Electron's `connection-registry.ts` / `connection-config.ts`, with its Python
//! twin `hermes_cli/gateway_connections_normalize.py`; all three normalize the shared fixture
//! `tests/fixtures/gateway_connections/normalize_cases.json` to the same output. This crate does no
//! IO: reading, the `<store>.lock` directory lock and the atomic replace are the driver's
//! (`hermes-native::store`), so the same rules run on the web and on mobile.
//!
//! Documents are `serde_json` values on purpose: every key a newer writer adds must survive our
//! write untouched (`importedFrom`, `importNotices`, `safeStorage` envelopes, ...).
//!
//! Modules:
//! - [`js`]: JavaScript's loose string coercions, which the normalizers are written in terms of;
//! - [`address`]: remote URLs, SSH targets and header secrets;
//! - [`registry`]: `normalizeRegistry` and the registry operations;
//! - [`connection`]: one save (`normalizeConnectionInput`, `mergeConnectionInput`), secrets and the
//!   public view;
//! - [`tokens`]: OAuth token sets bound to the URL that issued them;
//! - [`prefs`]: per-key preference merges with seed semantics;
//! - [`doc`]: reading a store file's bytes and the document a write lands;
//! - [`home`]: which Hermes home (root) the stores and the local gateway belong to.

pub mod address;
pub mod connection;
pub mod doc;
pub mod home;
pub mod js;
pub mod prefs;
pub mod registry;
pub mod tokens;

use std::fmt;

/// Why a store operation was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// The change is invalid (bad URL, label, kind, ...); the message is the user-facing one the
    /// other writers give.
    Invalid(String),
    /// The save collides with a saved connection (label, URL or SSH target): `label` names it.
    Duplicate { message: String, label: String },
    /// No saved connection has that id.
    NoSuchConnection(String),
    /// The lock was held past the wait, was taken over, or the file exists but cannot be read.
    /// Nothing was written; try again.
    Busy(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Invalid(m) | StoreError::Busy(m) => f.write_str(m),
            StoreError::Duplicate { message, .. } => f.write_str(message),
            StoreError::NoSuchConnection(id) => write!(f, "No connection with id \"{id}\"."),
        }
    }
}

impl std::error::Error for StoreError {}

pub(crate) fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::Invalid(message.into())
}
