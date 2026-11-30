//! One sign-in (Electron `runNativeLogin`, plus the capability probe of its
//! `hermes:connection-config:oauth-login` handler), as a state machine:
//!
//! 1. `GET /api/status` (public): the gateway must list `native_pkce` in `auth_flows`.
//! 2. A loopback listener on an ephemeral port of `127.0.0.1` ([`Effect::LoopbackListen`]).
//! 3. The system browser opens `/auth/native/authorize` with the PKCE challenge, the `state` and
//!    the loopback redirect; the whole round trip has [`LOGIN_TIMEOUT_MS`].
//! 4. The first loopback request carrying `code` or `error` settles it (other requests, such as
//!    `/favicon.ico`, are browser noise): the `state` must match before the code is redeemed, and
//!    the listener closes on every outcome.
//! 5. `POST /auth/native/token {code, code_verifier}` (the verifier leaves the app only here).
//!
//! Every request goes to the gateway being signed in to, with the connection's extra headers.

use super::flow::{self, LOGIN_TIMEOUT_MS, LoginSeed, Pkce, STATUS_TIMEOUT_MS, TOKEN_TIMEOUT_MS, TokenSet};
use super::{SignInEvent, json_request};
use crate::Ids;
use crate::rest::{brief, read_response};
use hermes_platform::{Effect, HttpMethod, Input, OpId, Sensitive, TimerId};
use serde_json::json;

#[derive(Debug)]
enum Step {
    Probing(OpId),
    Listening(OpId),
    /// The browser is out; waiting for the redirect.
    Browsing {
        loopback: OpId,
        browser: OpId,
        timer: TimerId,
    },
    Exchanging(OpId),
}

/// Where a sign-in ended up after an input.
#[derive(Debug)]
pub(crate) enum Outcome {
    Continue,
    Done(TokenSet),
    Failed(String),
}

pub(crate) struct Login {
    pkce: Pkce,
    state: Sensitive<String>,
    provider: Option<String>,
    step: Step,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login").field("provider", &self.provider).field("step", &self.step).finish_non_exhaustive()
    }
}

/// Where the gateway and its extra headers are.
pub(crate) struct Target<'a> {
    pub base_url: &'a str,
    pub headers: &'a [(String, Sensitive<String>)],
}

impl Login {
    pub fn start(
        target: &Target<'_>,
        seed: &LoginSeed,
        provider: Option<String>,
        ids: &mut Ids,
        effects: &mut Vec<Effect>,
    ) -> Login {
        let op = ids.op();
        let url = flow::endpoint(target.base_url, "/api/status");
        let request = json_request(HttpMethod::Get, url, target.headers, None, None, STATUS_TIMEOUT_MS);
        effects.push(Effect::Http { op, request });
        Login { pkce: flow::pkce(seed), state: flow::state(seed), provider, step: Step::Probing(op) }
    }

    /// Whether `input` is this sign-in's.
    pub fn owns(&self, input: &Input) -> bool {
        match (&self.step, input) {
            (Step::Probing(o) | Step::Exchanging(o), Input::HttpDone { op, .. } | Input::HttpFailed { op, .. }) => {
                o == op
            }
            (
                Step::Listening(o),
                Input::LoopbackListening { op, .. }
                | Input::LoopbackFailed { op, .. }
                | Input::LoopbackRequest { op, .. },
            ) => o == op,
            (
                Step::Browsing { loopback, .. },
                Input::LoopbackFailed { op, .. }
                | Input::LoopbackRequest { op, .. }
                | Input::LoopbackListening { op, .. },
            ) => loopback == op,
            (Step::Browsing { browser, .. }, Input::BrowserFailed { op, .. }) => browser == op,
            (Step::Browsing { timer, .. }, Input::TimerFired { timer: t }) => timer == t,
            _ => false,
        }
    }

    /// Release what the sign-in holds (its listener, its deadline). It may not continue.
    pub fn cancel(&self, effects: &mut Vec<Effect>) {
        match &self.step {
            Step::Listening(op) => effects.push(Effect::LoopbackClose { op: *op }),
            Step::Browsing { loopback, timer, .. } => {
                effects.push(Effect::LoopbackClose { op: *loopback });
                effects.push(Effect::TimerCancel { timer: *timer });
            }
            Step::Probing(_) | Step::Exchanging(_) => {}
        }
    }

    pub fn handle(
        &mut self,
        now: hermes_platform::Millis,
        target: &Target<'_>,
        ids: &mut Ids,
        input: Input,
        effects: &mut Vec<Effect>,
        events: &mut Vec<SignInEvent>,
    ) -> Outcome {
        match input {
            Input::HttpDone { response, .. } => match self.step {
                Step::Probing(_) => match read_response(&response) {
                    Ok(status) if flow::status_supports_native(&status.0) => {
                        let op = ids.op();
                        effects.push(Effect::LoopbackListen { op });
                        self.step = Step::Listening(op);
                        Outcome::Continue
                    }
                    Ok(_) => Outcome::Failed(format!(
                        "{} does not offer the system-browser sign-in (native_pkce): it has no interactive \
                         sign-in provider, or runs an older Hermes. Update that gateway or connect with a \
                         session token.",
                        target.base_url
                    )),
                    Err(e) => Outcome::Failed(format!("{} answered /api/status with {}", target.base_url, brief(&e))),
                },
                Step::Exchanging(_) => match read_response(&response) {
                    Ok(body) => match TokenSet::from_response(&body.0) {
                        Ok(set) => Outcome::Done(set),
                        Err(e) => Outcome::Failed(e),
                    },
                    Err(e) => Outcome::Failed(format!("{} refused the sign-in code ({})", target.base_url, brief(&e))),
                },
                _ => Outcome::Continue,
            },
            Input::HttpFailed { message, .. } => {
                Outcome::Failed(format!("Could not reach {} to sign in: {message}", target.base_url))
            }
            Input::LoopbackListening { port, .. } => {
                let Step::Listening(loopback) = self.step else { return Outcome::Continue };
                let redirect = flow::redirect_uri(port);
                let url = flow::authorize_url(
                    target.base_url,
                    &self.pkce.challenge,
                    &redirect,
                    &self.state.0,
                    self.provider.as_deref(),
                );
                let browser = ids.op();
                let timer = ids.timer();
                effects.push(Effect::TimerSet { timer, at: now.plus(LOGIN_TIMEOUT_MS) });
                effects.push(Effect::OpenBrowser { op: browser, url: Sensitive(url) });
                self.step = Step::Browsing { loopback, browser, timer };
                events.push(SignInEvent::BrowserOpened);
                Outcome::Continue
            }
            Input::LoopbackRequest { target: request, .. } => {
                if !flow::is_callback(&request.0) {
                    return Outcome::Continue;
                }
                self.cancel(effects);
                match flow::parse_callback(&request.0, &self.state.0) {
                    Ok(code) => {
                        let op = ids.op();
                        let body = json!({"code": code.0, "code_verifier": self.pkce.verifier.0});
                        let url = flow::endpoint(target.base_url, "/auth/native/token");
                        let request =
                            json_request(HttpMethod::Post, url, target.headers, None, Some(&body), TOKEN_TIMEOUT_MS);
                        effects.push(Effect::Http { op, request });
                        self.step = Step::Exchanging(op);
                        Outcome::Continue
                    }
                    Err(e) => Outcome::Failed(e),
                }
            }
            Input::LoopbackFailed { message, .. } => {
                self.cancel(effects);
                Outcome::Failed(format!("Failed to listen for the sign-in redirect: {message}"))
            }
            Input::BrowserFailed { message, .. } => {
                self.cancel(effects);
                Outcome::Failed(format!("Could not open the system browser for sign-in: {message}"))
            }
            Input::TimerFired { .. } => {
                self.cancel(effects);
                Outcome::Failed("Sign-in timed out: the browser did not complete it. Try signing in again.".to_owned())
            }
            _ => Outcome::Continue,
        }
    }
}
