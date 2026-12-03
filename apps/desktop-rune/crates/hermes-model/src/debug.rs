//! Shape-only debug output for the model's commands and events.

use super::*;

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Command::Connect { epoch, connection_id, remember } => f
                .debug_struct("Connect")
                .field("epoch", epoch)
                .field("connection_id", connection_id)
                .field("remember", remember)
                .finish(),
            Command::Call { tag, method, params } => f
                .debug_struct("Call")
                .field("tag", tag)
                .field("method", method)
                .field("params", &Shape(params))
                .finish(),
            Command::Rest { tag, request } => {
                f.debug_struct("Rest").field("tag", tag).field("request", request).finish()
            }
            Command::Unwatch { session_id } => f.debug_struct("Unwatch").field("session_id", session_id).finish(),
            Command::Watch { session_id, profile, cursor } => f
                .debug_struct("Watch")
                .field("session_id", session_id)
                .field("profile", profile)
                .field("cursor", cursor)
                .finish(),
            // The page of a sign-in carries the user's code in its URL on some providers: it is
            // never printed, only its length.
            Command::OpenUrl { epoch, serial, url } => {
                f.debug_struct("OpenUrl").field("epoch", epoch).field("serial", serial).field("url", &Len(url)).finish()
            }
            Command::After { epoch, id, millis } => {
                f.debug_struct("After").field("epoch", epoch).field("id", id).field("millis", millis).finish()
            }
            Command::Submit { input_id, params } => {
                f.debug_struct("Submit").field("input_id", input_id).field("params", &Shape(params)).finish()
            }
            Command::RetryInput { input_id } => f.debug_struct("RetryInput").field("input_id", input_id).finish(),
            Command::DiscardInput { input_id } => f.debug_struct("DiscardInput").field("input_id", input_id).finish(),
            Command::OpenDownload { url } => f.debug_struct("OpenDownload").field("url", url).finish(),
            Command::OpenSettings { connection_id } => {
                f.debug_struct("OpenSettings").field("connection_id", connection_id).finish()
            }
            Command::SaveConnection { generation, payload } => f
                .debug_struct("SaveConnection")
                .field("generation", generation)
                .field("payload", &Shape(&Value::Object(payload.clone())))
                .finish(),
            Command::RemoveConnection { generation, id } => {
                f.debug_struct("RemoveConnection").field("generation", generation).field("id", id).finish()
            }
            Command::SetPrimaryConnection { generation, id } => {
                f.debug_struct("SetPrimaryConnection").field("generation", generation).field("id", id).finish()
            }
            Command::SetLaunchMode { generation, mode } => {
                f.debug_struct("SetLaunchMode").field("generation", generation).field("mode", mode).finish()
            }
            Command::TestConnection { generation, id } => {
                f.debug_struct("TestConnection").field("generation", generation).field("id", id).finish()
            }
            Command::OAuthSignIn { id } => f.debug_struct("OAuthSignIn").field("id", id).finish(),
            Command::OAuthSignOut { id } => f.debug_struct("OAuthSignOut").field("id", id).finish(),
            Command::OAuthCancel { id } => f.debug_struct("OAuthCancel").field("id", id).finish(),
            Command::ReadFile { session_id, id, max_bytes, .. } => f
                .debug_struct("ReadFile")
                .field("session_id", session_id)
                .field("id", id)
                .field("max_bytes", max_bytes)
                .finish(),
            Command::Respond { request_id, result } => f
                .debug_struct("Respond")
                .field("request_id", request_id)
                .field("result", &result.as_ref().map(Shape).map_err(|e| Len(e)))
                .finish(),
            Command::SavePref { key, serial, .. } => {
                f.debug_struct("SavePref").field("key", key).field("serial", serial).finish()
            }
            // The rest carry nothing but their name.
            unit => f.write_str(command_name(unit)),
        }
    }
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::ConnectionsLoaded { connections, last_used } => f
                .debug_struct("ConnectionsLoaded")
                .field("connections", connections)
                .field("last_used", last_used)
                .finish(),
            Event::SelectConnection { connection_id } => {
                f.debug_struct("SelectConnection").field("connection_id", connection_id).finish()
            }
            Event::Gateway { epoch, event } => {
                f.debug_struct("Gateway").field("epoch", epoch).field("event", event).finish()
            }
            Event::Answered { tag, result } => f
                .debug_struct("Answered")
                .field("tag", tag)
                .field("result", &result.as_ref().map(Shape).map_err(|e| (e.code, Len(&e.message))))
                .finish(),
            Event::AskRest { slot, request } => {
                f.debug_struct("AskRest").field("slot", slot).field("request", request).finish()
            }
            Event::ForgetRest { slot } => f.debug_struct("ForgetRest").field("slot", slot).finish(),
            Event::RestAnswered { tag, result } => f
                .debug_struct("RestAnswered")
                .field("tag", tag)
                .field("result", &result.as_ref().map(|v| Shape(&v.0)))
                .finish(),
            Event::OpenSession { session_id } => f.debug_struct("OpenSession").field("session_id", session_id).finish(),
            Event::DraftChanged { session_id, text } => {
                f.debug_struct("DraftChanged").field("session_id", session_id).field("text", &Len(text)).finish()
            }
            Event::Send { session_id, input_id } => {
                f.debug_struct("Send").field("session_id", session_id).field("input_id", input_id).finish()
            }
            Event::SendQueued { session_id, input_id } => {
                f.debug_struct("SendQueued").field("session_id", session_id).field("input_id", input_id).finish()
            }
            Event::Steer { session_id, input_id } => {
                f.debug_struct("Steer").field("session_id", session_id).field("input_id", input_id).finish()
            }
            Event::Interrupt { session_id } => f.debug_struct("Interrupt").field("session_id", session_id).finish(),
            Event::CancelQueued { session_id, admission_id } => f
                .debug_struct("CancelQueued")
                .field("session_id", session_id)
                .field("admission_id", admission_id)
                .finish(),
            Event::SteerQueued { session_id, admission_id } => f
                .debug_struct("SteerQueued")
                .field("session_id", session_id)
                .field("admission_id", admission_id)
                .finish(),
            Event::ResolveUnknown { session_id, admission_id } => f
                .debug_struct("ResolveUnknown")
                .field("session_id", session_id)
                .field("admission_id", admission_id)
                .finish(),
            Event::Attach { session_id, items } => {
                f.debug_struct("Attach").field("session_id", session_id).field("items", &items.len()).finish()
            }
            Event::FileRead { session_id, id, result } => f
                .debug_struct("FileRead")
                .field("session_id", session_id)
                .field("id", id)
                .field("result", &result.as_ref().map(|d| d.bytes.len()))
                .finish(),
            Event::UpdateChecked { result } => {
                f.debug_struct("UpdateChecked").field("result", &result.as_ref().map(|u| &u.latest)).finish()
            }
            Event::DownloadOpened { result } => f.debug_struct("DownloadOpened").field("result", result).finish(),
            Event::LanguagesPreferred { tags } => f.debug_struct("LanguagesPreferred").field("tags", tags).finish(),
            Event::SettingsOpened { result } => f.debug_struct("SettingsOpened").field("result", result).finish(),
            Event::RemoveAttachment { session_id, id } => {
                f.debug_struct("RemoveAttachment").field("session_id", session_id).field("id", id).finish()
            }
            Event::Complete { session_id, kind, query } => f
                .debug_struct("Complete")
                .field("session_id", session_id)
                .field("kind", kind)
                .field("query", &Len(query))
                .finish(),
            Event::CloseCompletion { session_id } => {
                f.debug_struct("CloseCompletion").field("session_id", session_id).finish()
            }
            Event::RetryInput { input_id } => f.debug_struct("RetryInput").field("input_id", input_id).finish(),
            Event::DiscardInput { input_id } => f.debug_struct("DiscardInput").field("input_id", input_id).finish(),
            Event::AnswerApproval { session_id, prompt_id, choice } => f
                .debug_struct("AnswerApproval")
                .field("session_id", session_id)
                .field("prompt_id", prompt_id)
                .field("choice", choice)
                .finish(),
            Event::AnswerClarify { session_id, prompt_id, answer } => f
                .debug_struct("AnswerClarify")
                .field("session_id", session_id)
                .field("prompt_id", prompt_id)
                .field("answer", &Len(answer))
                .finish(),
            Event::AnswerRequest { request_id, value } => {
                f.debug_struct("AnswerRequest").field("request_id", request_id).field("value", &Shape(value)).finish()
            }
            Event::DeclineRequest { request_id, reason } => {
                f.debug_struct("DeclineRequest").field("request_id", request_id).field("reason", &Len(reason)).finish()
            }
            Event::RenameSession { session_id, title, request_id } => f
                .debug_struct("RenameSession")
                .field("session_id", session_id)
                .field("title", &Len(title))
                .field("request_id", request_id)
                .finish(),
            Event::ArchiveSession { session_id, archived, request_id } => f
                .debug_struct("ArchiveSession")
                .field("session_id", session_id)
                .field("archived", archived)
                .field("request_id", request_id)
                .finish(),
            Event::CompressSession { session_id, focus, literal, request_id } => f
                .debug_struct("CompressSession")
                .field("session_id", session_id)
                .field("focus", &focus.as_ref().map(|f| Len(f)))
                .field("literal", literal)
                .field("request_id", request_id)
                .finish(),
            Event::LoadModelOptions { session_id } => {
                f.debug_struct("LoadModelOptions").field("session_id", session_id).finish()
            }
            Event::SelectModel { session_id, model, provider, request_id } => f
                .debug_struct("SelectModel")
                .field("session_id", session_id)
                .field("model", model)
                .field("provider", provider)
                .field("request_id", request_id)
                .finish(),
            Event::ConfirmModel { session_id, request_id } => {
                f.debug_struct("ConfirmModel").field("session_id", session_id).field("request_id", request_id).finish()
            }
            Event::DeclineModel { session_id } => {
                f.debug_struct("DeclineModel").field("session_id", session_id).finish()
            }
            Event::DismissEdit { session_id } => f.debug_struct("DismissEdit").field("session_id", session_id).finish(),
            Event::ConnectionRegistryLoaded { registry } => {
                f.debug_struct("ConnectionRegistryLoaded").field("registry", &Shape(registry)).finish()
            }
            Event::Navigate { route } => f.debug_struct("Navigate").field("route", route).finish(),
            Event::OpenConnectionEditor { id, kind } => {
                f.debug_struct("OpenConnectionEditor").field("id", id).field("kind", kind).finish()
            }
            Event::ConnectionField { field, value } => {
                f.debug_struct("ConnectionField").field("field", field).field("value", &Len(value)).finish()
            }
            Event::ConnectionSecretTouched { field, header, empty } => f
                .debug_struct("ConnectionSecretTouched")
                .field("field", field)
                .field("header", header)
                .field("empty", empty)
                .finish(),
            Event::ConnectionHeaderName { index, name } => {
                f.debug_struct("ConnectionHeaderName").field("index", index).field("name", &Len(name)).finish()
            }
            Event::ConnectionHeaderRemove { index } => {
                f.debug_struct("ConnectionHeaderRemove").field("index", index).finish()
            }
            Event::SaveConnection { secrets } => f.debug_struct("SaveConnection").field("secrets", secrets).finish(),
            Event::AskRemoveConnection { id } => f.debug_struct("AskRemoveConnection").field("id", id).finish(),
            Event::RemoveConnection { id } => f.debug_struct("RemoveConnection").field("id", id).finish(),
            Event::SetPrimaryConnection { id } => f.debug_struct("SetPrimaryConnection").field("id", id).finish(),
            Event::SetLaunchMode { mode } => f.debug_struct("SetLaunchMode").field("mode", mode).finish(),
            Event::TestConnection { id } => f.debug_struct("TestConnection").field("id", id).finish(),
            Event::ConnectionStoreAnswered { generation, result } => f
                .debug_struct("ConnectionStoreAnswered")
                .field("generation", generation)
                .field("result", &result.as_ref().map(|_| ()).map_err(|e| (e.code, Len(&e.message))))
                .finish(),
            Event::ConnectionTested { generation, id, result } => f
                .debug_struct("ConnectionTested")
                .field("generation", generation)
                .field("id", id)
                .field("ok", &result.is_ok())
                .finish(),
            Event::OAuthSignIn { id } => f.debug_struct("OAuthSignIn").field("id", id).finish(),
            Event::OAuthSignOut { id } => f.debug_struct("OAuthSignOut").field("id", id).finish(),
            Event::OAuthProgress { id, action, result } => f
                .debug_struct("OAuthProgress")
                .field("id", id)
                .field("action", action)
                .field("ok", &result.is_ok())
                .finish(),
            Event::OAuthCancel { id } => f.debug_struct("OAuthCancel").field("id", id).finish(),
            Event::ConnectionDialChanged { id } => f.debug_struct("ConnectionDialChanged").field("id", id).finish(),
            Event::Page(event) => f.debug_tuple("Page").field(event).finish(),
            Event::Compose(event) => f.debug_tuple("Compose").field(event).finish(),
            Event::Roster(event) => f.debug_tuple("Roster").field(event).finish(),
            Event::PrefsLoaded { values } => {
                f.debug_struct("PrefsLoaded").field("values", &Shape(&Value::Object(values.clone()))).finish()
            }
            // The rest carry nothing but their name.
            unit => f.write_str(event_name(unit)),
        }
    }
}

/// The names of the variants with no fields. A variant that has fields and no arm of its own in
/// `fmt` prints only its kind: nothing it carries can leak by omission.
fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Reconnect => "Reconnect",
        Command::CheckUpdate => "CheckUpdate",
        _ => "Command",
    }
}

/// The names of the variants with no fields. A variant that has fields and no arm of its own in
/// `fmt` prints only its kind: nothing it carries can leak by omission.
fn event_name(event: &Event) -> &'static str {
    match event {
        Event::CheckUpdate => "CheckUpdate",
        Event::OpenDownload => "OpenDownload",
        Event::DismissUpdate => "DismissUpdate",
        Event::PrefsUnreadable => "PrefsUnreadable",
        Event::OpenSettings => "OpenSettings",
        Event::DismissSettings => "DismissSettings",
        Event::Reconnect => "Reconnect",
        Event::LoadMoreSessions => "LoadMoreSessions",
        Event::RefreshSessions => "RefreshSessions",
        Event::CloseConnectionEditor => "CloseConnectionEditor",
        Event::ConnectionHeaderAdd => "ConnectionHeaderAdd",
        Event::CancelRemoveConnection => "CancelRemoveConnection",
        _ => "Event",
    }
}

#[cfg(test)]
mod tests;
