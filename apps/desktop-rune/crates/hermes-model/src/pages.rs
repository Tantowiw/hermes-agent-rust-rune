//! What the user does on the Models and Profiles pages, in the profile switcher and in the chat's
//! model overlay, as events (`Event::Page`), and what the model does with them. The state they
//! change is in [`models`](crate::models), [`profiles`](crate::profiles) and
//! [`edits`](crate::edits); this is only the table between the two.

use crate::edits::{self, Edit};
use crate::profiles::{self, DialogKind};
use crate::{Command, Route, SettingsPage, State, models};
use hermes_platform::Sensitive;
use hermes_text::Text;
use std::fmt;

/// An event of the pages named in the module docs.
#[derive(Clone)]
pub enum PageEvent {
    /// Look at another profile (the connection stays).
    SelectProfile {
        name: String,
    },
    RefreshProfiles,
    OpenProfileDialog {
        kind: DialogKind,
    },
    CloseProfileDialog,
    /// Submit the dialog `serial` with what its fields hold.
    SubmitProfileDialog {
        serial: u64,
        name: String,
        description: String,
        clone_from: Option<String>,
    },
    DismissProfileBanner,
    OpenProfileDetail {
        name: String,
    },
    CloseProfileDetail,
    /// Save the editor `serial`: its description, and the model pin when it changed.
    SaveProfileDetail {
        serial: u64,
        description: String,
        pin: Option<(String, String)>,
    },
    ConfirmProfilePin {
        serial: u64,
        description: String,
    },
    DeclineProfilePin,
    /// Read the catalog the editor's pin is picked from (the edited profile's own).
    LoadPinCatalog,
    /// Read the Models page again.
    RefreshModels,
    /// Save an API key of a provider (the secret only ever travels in this event).
    SaveProviderKey {
        slug: String,
        key: Sensitive<String>,
    },
    AskDisconnectProvider {
        slug: String,
    },
    CancelDisconnectProvider,
    DisconnectProvider {
        slug: String,
    },
    DismissProviderOutcome {
        slug: String,
    },
    StartProviderLogin {
        id: String,
    },
    CancelProviderLogin,
    OpenProviderLoginUrl,
    SetMainModel {
        provider: String,
        model: String,
    },
    ConfirmMainModel,
    DeclineMainModel,
    /// A timer the model asked for ran out ([`Command::After`]).
    Elapsed {
        epoch: u64,
        id: u64,
    },
    /// What opening a page in the system browser came to ([`Command::OpenUrl`]).
    UrlOpened {
        epoch: u64,
        serial: u64,
        result: Result<(), Text>,
    },
    /// Set the reasoning effort of a session (`request_id`: a fresh id the app made).
    SetReasoning {
        session_id: String,
        effort: String,
        request_id: String,
    },
    /// Set the speed tier of a session.
    SetSpeed {
        session_id: String,
        tier: String,
        request_id: String,
    },
}

// Names and counts only: a key is a credential, a description is the user's.
impl fmt::Debug for PageEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = |s: &str| format!("<{} chars>", s.chars().count());
        match self {
            PageEvent::SaveProviderKey { slug, .. } => {
                f.debug_struct("SaveProviderKey").field("slug", slug).field("key", &"<redacted>").finish()
            }
            PageEvent::SubmitProfileDialog { serial, name, description, clone_from } => f
                .debug_struct("SubmitProfileDialog")
                .field("serial", serial)
                .field("name", name)
                .field("description", &len(description))
                .field("clone_from", clone_from)
                .finish(),
            PageEvent::SaveProfileDetail { serial, description, pin } => f
                .debug_struct("SaveProfileDetail")
                .field("serial", serial)
                .field("description", &len(description))
                .field("pin", pin)
                .finish(),
            PageEvent::ConfirmProfilePin { serial, description } => f
                .debug_struct("ConfirmProfilePin")
                .field("serial", serial)
                .field("description", &len(description))
                .finish(),
            PageEvent::UrlOpened { epoch, serial, result } => f
                .debug_struct("UrlOpened")
                .field("epoch", epoch)
                .field("serial", serial)
                .field("ok", &result.is_ok())
                .finish(),
            PageEvent::SetReasoning { session_id, effort, request_id } => f
                .debug_struct("SetReasoning")
                .field("session_id", session_id)
                .field("effort", effort)
                .field("request_id", request_id)
                .finish(),
            PageEvent::SetSpeed { session_id, tier, request_id } => f
                .debug_struct("SetSpeed")
                .field("session_id", session_id)
                .field("tier", tier)
                .field("request_id", request_id)
                .finish(),
            PageEvent::SelectProfile { name } => f.debug_struct("SelectProfile").field("name", name).finish(),
            PageEvent::OpenProfileDialog { kind } => f.debug_struct("OpenProfileDialog").field("kind", kind).finish(),
            PageEvent::OpenProfileDetail { name } => f.debug_struct("OpenProfileDetail").field("name", name).finish(),
            PageEvent::AskDisconnectProvider { slug } => {
                f.debug_struct("AskDisconnectProvider").field("slug", slug).finish()
            }
            PageEvent::DisconnectProvider { slug } => f.debug_struct("DisconnectProvider").field("slug", slug).finish(),
            PageEvent::DismissProviderOutcome { slug } => {
                f.debug_struct("DismissProviderOutcome").field("slug", slug).finish()
            }
            PageEvent::StartProviderLogin { id } => f.debug_struct("StartProviderLogin").field("id", id).finish(),
            PageEvent::SetMainModel { provider, model } => {
                f.debug_struct("SetMainModel").field("provider", provider).field("model", model).finish()
            }
            PageEvent::Elapsed { epoch, id } => {
                f.debug_struct("Elapsed").field("epoch", epoch).field("id", id).finish()
            }
            PageEvent::RefreshProfiles => f.write_str("RefreshProfiles"),
            PageEvent::CloseProfileDialog => f.write_str("CloseProfileDialog"),
            PageEvent::DismissProfileBanner => f.write_str("DismissProfileBanner"),
            PageEvent::CloseProfileDetail => f.write_str("CloseProfileDetail"),
            PageEvent::DeclineProfilePin => f.write_str("DeclineProfilePin"),
            PageEvent::RefreshModels => f.write_str("RefreshModels"),
            PageEvent::LoadPinCatalog => f.write_str("LoadPinCatalog"),
            PageEvent::CancelDisconnectProvider => f.write_str("CancelDisconnectProvider"),
            PageEvent::CancelProviderLogin => f.write_str("CancelProviderLogin"),
            PageEvent::OpenProviderLoginUrl => f.write_str("OpenProviderLoginUrl"),
            PageEvent::ConfirmMainModel => f.write_str("ConfirmMainModel"),
            PageEvent::DeclineMainModel => f.write_str("DeclineMainModel"),
        }
    }
}

/// What the page the window is on reads: the Models page its catalog and sign-ins, the Profiles
/// page the list. Asked when the page is opened, when the gateway becomes ready while it is open,
/// and when the window looks at another profile.
pub(crate) fn load_open_page(state: &mut State, out: &mut Vec<Command>) {
    match state.route {
        Route::Settings(SettingsPage::Models) => models::load(state, out),
        Route::Settings(SettingsPage::Profiles) => profiles::refresh(state, out),
        _ => {}
    }
}

/// A model clock went off. Roster clocks are model-local and intentionally sent with epoch 0;
/// their unique token is the fence, so they are handled before the connection-epoch check.
fn elapsed(state: &mut State, epoch: u64, id: u64, out: &mut Vec<Command>) {
    if id & crate::roster::TIMER != 0 {
        crate::roster::elapsed(state, id, out);
    } else if epoch == state.epoch() {
        if id & crate::slash::TIMER != 0 {
            crate::slash::elapsed(state, id);
        } else {
            models::elapsed(state, id, out);
        }
    }
}

pub(crate) fn step(state: &mut State, event: PageEvent, out: &mut Vec<Command>) {
    match event {
        PageEvent::SelectProfile { name } => {
            profiles::select(state, name, out);
            load_open_page(state, out);
        }
        PageEvent::RefreshProfiles => profiles::refresh(state, out),
        PageEvent::OpenProfileDialog { kind } => profiles::open_dialog(state, kind),
        PageEvent::CloseProfileDialog => profiles::close_dialog(state),
        PageEvent::SubmitProfileDialog { serial, name, description, clone_from } => {
            profiles::submit(state, serial, &name, &description, clone_from, out);
        }
        PageEvent::DismissProfileBanner => profiles::dismiss_banner(state),
        PageEvent::OpenProfileDetail { name } => profiles::open_detail(state, name, out),
        PageEvent::CloseProfileDetail => profiles::close_detail(state),
        PageEvent::SaveProfileDetail { serial, description, pin } => {
            profiles::save_detail(state, serial, &description, pin, false, out);
        }
        PageEvent::ConfirmProfilePin { serial, description } => profiles::confirm_pin(state, serial, &description, out),
        PageEvent::DeclineProfilePin => profiles::dismiss_confirm(state),
        PageEvent::RefreshModels => models::load(state, out),
        PageEvent::LoadPinCatalog => profiles::load_pin_catalog(state, out),
        PageEvent::SaveProviderKey { slug, key } => models::save_key(state, slug, &key, out),
        PageEvent::AskDisconnectProvider { slug } => models::ask_disconnect(state, slug),
        PageEvent::CancelDisconnectProvider => models::cancel_disconnect(state),
        PageEvent::DisconnectProvider { slug } => models::disconnect(state, slug, out),
        PageEvent::DismissProviderOutcome { slug } => models::dismiss_outcome(state, &slug),
        PageEvent::StartProviderLogin { id } => models::start_login(state, id, out),
        PageEvent::CancelProviderLogin => models::cancel_login(state, out),
        PageEvent::OpenProviderLoginUrl => models::open_login_url(state, out),
        PageEvent::SetMainModel { provider, model } => models::set_main(state, provider, model, false, out),
        PageEvent::ConfirmMainModel => models::confirm_main(state, out),
        PageEvent::DeclineMainModel => models::decline_main(state),
        PageEvent::Elapsed { epoch, id } => elapsed(state, epoch, id, out),
        PageEvent::UrlOpened { epoch, serial, result } => {
            if epoch == state.epoch() {
                models::url_opened(state, serial, result);
            }
        }
        PageEvent::SetReasoning { session_id, effort, request_id } => {
            edits::start(state, &session_id, Edit::Reasoning { effort }, request_id, out);
        }
        PageEvent::SetSpeed { session_id, tier, request_id } => {
            edits::start(state, &session_id, Edit::Speed { tier }, request_id, out);
        }
    }
}

/// The window went to another route: what a page held open (a dialog, a question, an editor) is
/// closed, a page that was opened reads its data. A sign-in in progress is not a dialog: it is
/// kept, and the page shows it again.
pub(crate) fn navigated(state: &mut State, out: &mut Vec<Command>) {
    if !matches!(state.route, Route::Settings(SettingsPage::Profiles)) {
        state.profiles.dialog = None;
        state.profiles.detail = None;
        state.profiles.banner = None;
    }
    if !matches!(state.route, Route::Settings(SettingsPage::Models)) {
        state.models_page.disconnect = None;
        state.models_page.main.confirm = None;
        state.models_page.main.applied = None;
    }
    load_open_page(state, out);
}

#[cfg(test)]
mod tests;
