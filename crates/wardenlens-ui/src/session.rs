//! Session state and the login logic (task #297; ADR 0009 sections 3, 4 and 6, ADR 0010 sections 7 and 9).
//!
//! Pure: no browser type, so the native tests cover exactly the code the browser runs. The session lives only in the
//! `HttpOnly` cookie the server sets; the only secret this module keeps is the CSRF token, which is held in memory
//! (never written to any browser storage, `tests/login_storage_scan.rs` scans the sources for that) and is redacted
//! from `Debug`.

use crate::api::client::{ApiError, CallFailure, encode_query_value};
use crate::api::types::{Bootstrap, Secret};
use crate::routes::{LOGIN_PATH, Route, resolve};

/// The route a login lands on when no valid return route was remembered.
pub const DEFAULT_RETURN: &str = "/live";

/// Element ids and `data-` hooks that browser tests (#475) drive. They are part of the contract of this page: a
/// rename is a breaking change for those tests.
pub mod hooks {
    /// The login `<form>`.
    pub const LOGIN_FORM: &str = "login-form";
    /// The username `<input>`.
    pub const LOGIN_USERNAME: &str = "login-username";
    /// The password `<input>`.
    pub const LOGIN_PASSWORD: &str = "login-password";
    /// The `<button>` that shows and hides the password; `aria-pressed` is `true` while it is shown.
    pub const LOGIN_REVEAL: &str = "login-reveal";
    /// The submit `<button>`.
    pub const LOGIN_SUBMIT: &str = "login-submit";
    /// The error paragraph of the login form (`role="alert"`), present only while there is an error.
    pub const LOGIN_ERROR: &str = "login-error";
    /// Says at the login that an own password change may have been made (#881), present only then.
    pub const LOGIN_NOTICE: &str = "login-notice";
    /// The line that says why a signed-in user is asked again, present only then.
    pub const LOGIN_ENDED: &str = "login-ended";
    /// The "sign-in unavailable" notice (the permanent 503 stand-in of ADR 0009 #447).
    pub const SIGNIN_UNAVAILABLE: &str = "signin-unavailable";
    /// The notice shown when the session could not be read for another reason, with a manual retry button.
    pub const SESSION_FAILED: &str = "session-failed";
    /// The manual retry button of [`SESSION_FAILED`].
    pub const SESSION_RETRY: &str = "session-retry";
    /// The logout `<button>`.
    pub const LOGOUT_BUTTON: &str = "logout-button";
    /// The paragraph that reports a failed logout.
    pub const LOGOUT_ERROR: &str = "logout-error";
    /// The environment badge; carries `data-environment`.
    pub const ENV_BADGE: &str = "env-badge";
    /// The signed-in user's name in the top bar.
    pub const SESSION_USER: &str = "session-user";
    /// The attribute of the application root that holds [`super::SessionState::name`].
    pub const STATE_ATTRIBUTE: &str = "data-session-state";

    /// Every id above, for the uniqueness test.
    pub const IDS: &[&str] = &[
        LOGIN_FORM,
        LOGIN_USERNAME,
        LOGIN_PASSWORD,
        LOGIN_REVEAL,
        LOGIN_SUBMIT,
        LOGIN_ERROR,
        LOGIN_NOTICE,
        LOGIN_ENDED,
        SIGNIN_UNAVAILABLE,
        SESSION_FAILED,
        SESSION_RETRY,
        LOGOUT_BUTTON,
        LOGOUT_ERROR,
        ENV_BADGE,
        SESSION_USER,
    ];
}

/// The deployment the server runs as (`service.environment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    /// The production service: no badge.
    Production,
    /// A staging service: the orange badge.
    Staging,
    /// A value this UI does not know: no badge, never a crash.
    Other,
}

impl Environment {
    /// Reads the `environment` string of the bootstrap body.
    pub fn parse(value: &str) -> Self {
        match value {
            "production" => Self::Production,
            "staging" => Self::Staging,
            _ => Self::Other,
        }
    }

    /// The badge text, if this environment shows one.
    pub const fn badge(self) -> Option<&'static str> {
        match self {
            Self::Staging => Some("STAGING"),
            Self::Production | Self::Other => None,
        }
    }

    /// The value of the badge's `data-environment` attribute.
    pub const fn attribute(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Staging => "staging",
            Self::Other => "other",
        }
    }
}

/// A signed-in session as the UI holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    /// The login name.
    pub user: String,
    /// `admin` or `viewer`, as the server spells it.
    pub role: String,
    /// The deployment.
    pub environment: Environment,
    /// The id of the UI bundle the server serves, when it says one. After an update of the server it can be newer than the
    /// bundle this page runs, until the page is reloaded.
    pub ui_bundle: Option<String>,
    /// An admin generated the password: the user chooses their own before anything else.
    pub must_change_password: bool,
    /// The token of the last fresh check (ADR 0020 section 5), only here and only as long as the page has this session. The
    /// server says when it is too old.
    fresh: Option<Secret>,
    /// The CSRF token; redacted from `Debug`.
    csrf: Secret,
}

impl SessionInfo {
    /// Builds the session from a login or bootstrap body.
    pub fn from_bootstrap(body: Bootstrap) -> Self {
        Self {
            environment: Environment::parse(&body.environment),
            user: body.user.name,
            role: body.user.role,
            ui_bundle: body.ui_bundle,
            must_change_password: body.must_change_password.unwrap_or(false),
            fresh: body.fresh.map(|check| check.fresh_token),
            csrf: body.csrf_token,
        }
    }

    /// Whether the user is an admin. It only decides what the page offers; the server decides what is allowed.
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    /// The CSRF token to hand to `Client::with_csrf`.
    pub fn csrf_token(&self) -> String {
        self.csrf.expose().to_owned()
    }
}

/// What decides which view is built for a session state. The shell and the pages under it are rebuilt only when this
/// changes, so a change of the CSRF token alone (after `403 csrf_failed`, ADR 0009 section 3.2) keeps them, and with
/// them the page's own state and a pending `#logout-error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewKey {
    /// The bootstrap is in flight.
    Loading,
    /// The login page (or the redirect to it).
    Anonymous,
    /// The "sign-in unavailable" page.
    Unavailable,
    /// The "session failed" page.
    Failed,
    /// The shell of a signed-in user: the identity it shows, never the token.
    Active {
        /// The login name.
        user: String,
        /// `admin` or `viewer`.
        role: String,
        /// The deployment.
        environment: Environment,
        /// The user sees only the form for their own password.
        must_change_password: bool,
    },
}

impl ViewKey {
    /// Whether the page does not know yet if somebody is signed in.
    #[must_use]
    pub const fn is_undecided(&self) -> bool {
        matches!(self, Self::Loading | Self::Failed)
    }
}

/// What the login page says to a user who was signed in a moment ago and did not ask to leave.
pub const SIGN_IN_ENDED: &str = "Your sign-in has ended. Sign in again to go on where you were.";

/// Whether the login page says [`SIGN_IN_ENDED`] when the view changes from `was` to `now`. `is_leaving`: the user has asked to
/// sign out.
#[must_use]
pub const fn sign_in_ended(was: Option<&ViewKey>, now: &ViewKey, is_leaving: bool) -> bool {
    matches!(
        (was, now),
        (Some(ViewKey::Active { .. }), ViewKey::Anonymous)
    ) && !is_leaving
}

/// What the UI knows about the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    /// The bootstrap request is in flight.
    Loading,
    /// No valid session: show the login page.
    Anonymous,
    /// Signed in.
    Active(SessionInfo),
    /// The server answered `503` to the session route. ADR 0009 (#447): the stand-in is permanent until the operator
    /// repairs it and restarts, so this state is final and is never polled; a transient `503` lands here too and the
    /// page offers no retry either (a reload is the retry).
    Unavailable,
    /// The session could not be read for another reason (network, an unexpected status): a manual retry is offered.
    Failed,
}

impl SessionState {
    /// The state after the session bootstrap (`ops::GET_SESSION`).
    pub fn from_bootstrap(result: Result<Bootstrap, ApiError>) -> Self {
        match result {
            Ok(body) => Self::Active(SessionInfo::from_bootstrap(body)),
            Err(ApiError::Unauthenticated) => Self::Anonymous,
            Err(ApiError::Status(503)) => Self::Unavailable,
            Err(_) => Self::Failed,
        }
    }

    /// The state after any other API call failed: a `401` ends the session whatever the call was.
    #[must_use]
    pub fn after_error(&self, error: &ApiError) -> Self {
        match error {
            ApiError::Unauthenticated => Self::Anonymous,
            _ => self.clone(),
        }
    }

    /// The state after a `401` answered a request made while the session's CSRF token was `captured` (read when the call
    /// started, or the token the request itself sent; `None`: made while not signed in). A signed-in state ends only if it is still that session: a slow `401` that
    /// arrives after the user signed in again (a new session, so a new token) must not end the new session. A state
    /// that is not signed in ends as [`Self::after_error`] says. A token the session replaced by a refresh
    /// (`after_refresh`) is a residual for an HTTP call: a `401` of a call started before the refresh is then ignored, and
    /// the next call's own `401` ends the session. The event socket has no next call: `EventLink` keeps the token of each
    /// connection and, on a `4401` under an older token than the page has now, re-checks the session (`recheck_session`)
    /// instead of ignoring the revoke (`event_stream::Identity`).
    #[must_use]
    pub fn after_unauthenticated_from(&self, captured: Option<&str>) -> Self {
        match self {
            Self::Active(info) if captured != Some(info.csrf.expose()) => self.clone(),
            _ => self.after_error(&ApiError::Unauthenticated),
        }
    }

    /// The key of the view this state builds: equal keys mean "keep the view", different keys mean "rebuild it". A
    /// signed-in state's key is its user, role, environment and whether the password must be changed, so a new token for the
    /// same identity keeps the view and another identity rebuilds it.
    pub fn view_key(&self) -> ViewKey {
        match self {
            Self::Loading => ViewKey::Loading,
            Self::Anonymous => ViewKey::Anonymous,
            Self::Unavailable => ViewKey::Unavailable,
            Self::Failed => ViewKey::Failed,
            Self::Active(info) => ViewKey::Active {
                user: info.user.clone(),
                role: info.role.clone(),
                environment: info.environment,
                must_change_password: info.must_change_password,
            },
        }
    }

    /// The value of [`hooks::STATE_ATTRIBUTE`].
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Anonymous => "anonymous",
            Self::Active(_) => "active",
            Self::Unavailable => "unavailable",
            Self::Failed => "failed",
        }
    }

    /// The state after a bootstrap was re-fetched because of `403 csrf_failed`. A signed-in state is rebuilt from the
    /// whole bootstrap: the cookie may now belong to another user (a sign-in in another tab), and the old user, role
    /// and environment must not stay beside the new session's token. A state that is not signed in keeps itself.
    #[must_use]
    pub fn after_refresh(&self, refetched: Option<&Bootstrap>) -> Self {
        match (self, refetched) {
            (Self::Active(_), Some(boot)) => Self::from_bootstrap(Ok(boot.clone())),
            _ => self.clone(),
        }
    }

    /// [`Self::after_refresh`] for a bootstrap re-fetched by a call that started while the session's token was `captured`:
    /// the bootstrap is the session's truth only while the state still holds that token. Another token means a newer
    /// sign-in (kept), or a sibling call that already adopted a re-fetched bootstrap (its adopt stands).
    ///
    /// Decision (#666): "the newest re-fetch wins" is not implemented. Telling a sibling's older adopt from a newer sign-in
    /// would need the state to remember which writer set it, and the window it closes heals by itself: when two recoveries
    /// overlap and bob signs in between them, the page keeps the sibling's bootstrap for one call, the server (which follows
    /// the cookie) authorises nothing differently, and the next call refused `csrf_failed` re-fetches and adopts bob
    /// (`tests/adv_542_r2.rs`, `overlapping_recoveries_keep_the_sibling_adopt_and_the_next_refused_call_heals_it`).
    #[must_use]
    pub fn after_refresh_from(
        &self,
        captured: Option<&str>,
        refetched: Option<&Bootstrap>,
    ) -> Self {
        match self {
            Self::Active(info) if captured == Some(info.csrf.expose()) => {
                self.after_refresh(refetched)
            }
            _ => self.clone(),
        }
    }

    /// The state after a fresh check that began while the session's token was `captured` (`Some`: its token), or after the
    /// server refused the token of the last one (`None`). Another session than that one keeps what it has.
    #[must_use]
    pub fn after_check(&self, captured: Option<&str>, fresh: Option<Secret>) -> Self {
        match self {
            Self::Active(info) if captured == Some(info.csrf.expose()) => {
                Self::Active(SessionInfo {
                    fresh,
                    ..info.clone()
                })
            }
            _ => self.clone(),
        }
    }

    /// The token of the last fresh check of this session.
    pub fn fresh_token(&self) -> Option<Secret> {
        match self {
            Self::Active(info) => info.fresh.clone(),
            _ => None,
        }
    }

    /// The CSRF token, while signed in.
    pub fn csrf_token(&self) -> Option<String> {
        match self {
            Self::Active(info) => Some(info.csrf_token()),
            _ => None,
        }
    }
}

/// Why a login did not succeed, from the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginFailure {
    /// `401` (wrong credentials, one body for every cause) or a `403` without a known code.
    Refused,
    /// [`LoginFailure::Refused`] for a password that begins or ends with white space, which is easy to paste and hard to see.
    RefusedWithEdgeSpace,
    /// `403 origin_not_allowed` or `insecure_transport`: the password was not looked at. The address is not configured, or
    /// the browser hid it (`Origin: null`); the page cannot tell which.
    Address,
    /// `429`: throttled.
    Throttled,
    /// `503`: sign-in is unavailable.
    Unavailable,
    /// Anything else, including a network failure.
    Other,
}

impl LoginFailure {
    /// Classifies the error of the login call.
    pub fn from_error(error: &ApiError) -> Self {
        match error {
            ApiError::Unauthenticated | ApiError::Status(403) => Self::Refused,
            ApiError::Status(429) => Self::Throttled,
            ApiError::Status(503) => Self::Unavailable,
            _ => Self::Other,
        }
    }

    /// [`Self::Address`] for a `403` whose code says that the server refused where the request comes from, else `None`: then
    /// [`Self::from_error`] decides.
    pub fn from_address_code(failure: &CallFailure) -> Option<Self> {
        let known = matches!(
            failure.code.as_deref(),
            Some("origin_not_allowed" | "insecure_transport")
        );
        (failure.error == ApiError::Status(403) && known).then_some(Self::Address)
    }

    /// The failure of a login with a password that has white space at an end (`edge_space`, [`has_edge_space`]) or not.
    #[must_use]
    pub const fn with_edge_space(self, edge_space: bool) -> Self {
        match self {
            Self::Refused if edge_space => Self::RefusedWithEdgeSpace,
            other => other,
        }
    }

    /// The message shown under the form. It never says which part of the credentials was wrong.
    pub const fn message(self) -> &'static str {
        match self {
            Self::Refused => "Sign-in failed. Check the username and password and try again.",
            Self::RefusedWithEdgeSpace => {
                "Sign-in failed. Check the username and password and try again. The password you entered begins or ends with a \
                 space or a line break."
            }
            Self::Address => {
                "The server did not accept this address or this browser. Open Wardenlens at one of the addresses configured for it, or try another browser."
            }
            Self::Throttled => "Too many attempts. Wait a few minutes and try again.",
            Self::Unavailable => "Sign-in unavailable.",
            Self::Other => "Sign-in did not complete. Try again.",
        }
    }
}

/// Whether `password` begins or ends with a space, a line break or other white space. It is sent as it is; a refused login
/// says so ([`LoginFailure::RefusedWithEdgeSpace`]).
pub fn has_edge_space(password: &str) -> bool {
    password.trim() != password
}

/// The login path that remembers `requested`: `/login?next=<percent-encoded route>`. A path that is not a route of this
/// application is not remembered, so the query is never a way to carry anything else.
pub fn login_path_for(requested: &str) -> String {
    match resolve(requested) {
        Route::Section(_) => format!("{LOGIN_PATH}?next={}", encode_query_value(requested)),
        Route::Login | Route::NotFound => LOGIN_PATH.to_owned(),
    }
}

/// Where a login lands: `next` when it is a route of a section (the pass-list rule of `resolve`: valid segments, a
/// known root, never `login`, no scheme, no host, no query), else [`DEFAULT_RETURN`]. A crafted `?next=` can never
/// leave the site.
pub fn return_route(next: Option<&str>) -> String {
    match next {
        Some(path) if matches!(resolve(path), Route::Section(_)) => path.to_owned(),
        _ => DEFAULT_RETURN.to_owned(),
    }
}

/// The navigation the current state demands at `path`, or `None` to stay. `next` is the decoded `next` query value.
///
/// Anonymous on any page but login goes to login (remembering `path`). Signed in on the login page goes to the
/// return route. Every result is a fixed point: applying the guard at the result does not navigate again.
pub fn guard(state: &SessionState, path: &str, next: Option<&str>) -> Option<String> {
    let on_login = resolve(path) == Route::Login;
    match state {
        SessionState::Anonymous if !on_login => Some(login_path_for(path)),
        SessionState::Active(_) if on_login => Some(return_route(next)),
        _ => None,
    }
}

/// The token of the session that a `401` just ended, if the page has to ask the server once whether there is a session
/// before it shows the login; `None`: no question. `last` is the token the page was signed in with until now. After a
/// logout that the server confirmed (`signed_out`) there is nothing to ask.
///
/// A `401` can answer a request that was sent with the cookie of an older session, while a login in another tab has
/// already brought a new one. The server then leaves the cookie alone (ADR 0020 section 2), so the question finds it.
pub fn ask_before_login(
    last: Option<&str>,
    now: &SessionState,
    signed_out: bool,
) -> Option<String> {
    match now {
        SessionState::Anonymous if !signed_out => last.map(str::to_owned),
        _ => None,
    }
}

/// The state after the question of [`ask_before_login`] was answered. The session that was refused does not come back: a
/// server that says `401` to its requests and still knows it would send the page round for ever.
#[must_use]
pub fn after_question(refused: &str, answer: SessionState) -> SessionState {
    if answer.csrf_token().as_deref() == Some(refused) {
        SessionState::Anonymous
    } else {
        answer
    }
}

/// Where a page's session lives: a signal in the browser, a plain cell in the native tests. The one thing the API entry
/// needs from it (`SessionLink`, below).
pub trait StateCell: Clone + 'static {
    /// The state now (`None`: the owner of the state is gone).
    fn read(&self) -> Option<SessionState>;
    /// Replaces the state with `change` of it (nothing when the owner is gone).
    fn modify(&self, change: impl FnOnce(&SessionState) -> SessionState);
}

impl<C: StateCell> crate::api::resilience::SessionLink for C {
    fn csrf_token(&self) -> Option<String> {
        self.read().and_then(|state| state.csrf_token())
    }

    fn adopt(&self, captured: Option<&str>, fresh: &Bootstrap) {
        self.modify(|state| state.after_refresh_from(captured, Some(fresh)));
    }

    fn ended(&self, captured: Option<&str>) {
        self.modify(|state| state.after_unauthenticated_from(captured));
    }
}

#[cfg(target_arch = "wasm32")]
impl StateCell for leptos::prelude::RwSignal<SessionState> {
    fn read(&self) -> Option<SessionState> {
        use leptos::prelude::GetUntracked;
        self.try_get_untracked()
    }

    fn modify(&self, change: impl FnOnce(&SessionState) -> SessionState) {
        use leptos::prelude::Update;
        let _ = self.try_update(|state| *state = change(state));
    }
}

/// The client every page uses for its API calls (#640, #542): the one session-aware entry. Every call reads the CSRF
/// token of the session when it starts and sends it, a `GET` that fails `403 csrf_failed` recovers once, and a `401`
/// from any of its calls, however spelled (`get`, `call`), makes the session `Anonymous` before the error is returned,
/// which the route guard turns into the login page. It ends only the session the call was made under
/// ([`SessionState::after_unauthenticated_from`]), so a late `401` of an old page cannot end a newer sign-in. Updating a
/// signal whose owner is gone does nothing (that is `try_update`: `None`, not a panic). The few flows that must treat a
/// `401` differently (the bootstrap, the login form) build their own client; `tests/api_401_scan.rs` pins who may.
#[cfg(target_arch = "wasm32")]
pub(crate) fn authed_client(
    session: leptos::prelude::RwSignal<SessionState>,
) -> crate::api::resilience::SessionClient<
    crate::web::FetchTransport,
    leptos::prelude::RwSignal<SessionState>,
> {
    crate::api::resilience::SessionClient::new(crate::web::FetchTransport, session)
}

/// [`authed_client`] over a transport that ends its requests when `signal`'s controller aborts (#717): for the one call
/// whose caller gives up on a timeout and must not leave the request hanging. Everything else is the same client.
#[cfg(target_arch = "wasm32")]
pub(crate) fn authed_client_abortable(
    session: leptos::prelude::RwSignal<SessionState>,
    signal: Option<web_sys::AbortSignal>,
) -> crate::api::resilience::SessionClient<
    crate::web::AbortableFetchTransport,
    leptos::prelude::RwSignal<SessionState>,
> {
    crate::api::resilience::SessionClient::new(
        crate::web::AbortableFetchTransport::new(signal),
        session,
    )
}

/// How long a page waits for an answer, milliseconds (#880, #881). Longer than the server works on a request (30 s), so that
/// its own answer comes first when there is one.
#[cfg(target_arch = "wasm32")]
const ANSWER_LIMIT_MS: i32 = 35_000;

/// For [`authed_client_abortable`]: ends its calls [`ANSWER_LIMIT_MS`] from now at the latest, as requests that did not
/// complete. Make a new one for each call.
#[cfg(target_arch = "wasm32")]
pub(crate) fn answer_limit() -> Option<web_sys::AbortSignal> {
    let controller = web_sys::AbortController::new().ok()?;
    let signal = controller.signal();
    leptos::task::spawn_local(async move {
        crate::web::sleep_ms(ANSWER_LIMIT_MS).await;
        // Nothing happens to a call that has its answer.
        controller.abort();
    });
    Some(signal)
}

/// The CSRF token of the session as it is now (`None`: not signed in, or the signal's owner is gone): the identity a
/// request carries to the `401` that answers it, for [`end_session_from`].
#[cfg(target_arch = "wasm32")]
pub(crate) fn session_token(session: leptos::prelude::RwSignal<SessionState>) -> Option<String> {
    use leptos::prelude::GetUntracked;
    session
        .try_get_untracked()
        .and_then(|state| state.csrf_token())
}

/// Re-checks the session for the event socket after a `4401` on a connection opened under another token than the page has now
/// (`Identity::on_revoke`): fetches the bootstrap through [`authed_client`], so a `401` ends the session the client was built
/// under, and reports how it went.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn recheck_session(
    session: leptos::prelude::RwSignal<SessionState>,
) -> crate::event_stream::Recheck {
    let result = authed_client(session)
        .get::<Bootstrap>(&crate::api::ops::GET_SESSION, &[], &[])
        .await;
    crate::event_stream::Recheck::from_result(&result)
}

/// Ends the session a `401` answered, if it is still the one the request was made under (`captured`, from
/// [`session_token`] when the request started, or the very token it sent). Every `401` a page handles itself (a media
/// fetch, the event socket's revoke) goes through here, as the client's hook does, so a late `401` of an old request
/// cannot end a newer sign-in ([`SessionState::after_unauthenticated_from`] decides).
#[cfg(target_arch = "wasm32")]
pub(crate) fn end_session_from(
    session: leptos::prelude::RwSignal<SessionState>,
    captured: Option<&str>,
) {
    use leptos::prelude::Update;
    let _ = session.try_update(|state| *state = state.after_unauthenticated_from(captured));
}

/// What a logout call leaves behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogoutOutcome {
    /// The session is gone: `204`, or `401` (it was already gone). Return to login.
    SignedOut,
    /// The server did not end the session (`403`, `503`, network): stay signed in and say so.
    Failed,
}

impl LogoutOutcome {
    /// Classifies the result of the logout call.
    pub fn from_result(result: &Result<(), ApiError>) -> Self {
        match result {
            Ok(()) | Err(ApiError::Unauthenticated) => Self::SignedOut,
            Err(_) => Self::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::client::TransportError;
    use crate::api::types::BootstrapUser;

    fn body(env: &str) -> Bootstrap {
        Bootstrap {
            user: BootstrapUser {
                name: "ann".into(),
                role: "viewer".into(),
            },
            csrf_token: Secret::new("CSRF-TOKEN-VALUE".into()),
            environment: env.into(),
            idle_expires_at_ms: 1,
            absolute_expires_at_ms: 2,
            ui_bundle: None,
            must_change_password: None,
            fresh: None,
        }
    }

    #[test]
    fn a_late_401_ends_only_the_session_the_client_was_built_under() {
        let first = active();
        let mut again = body("production");
        again.csrf_token = Secret::new("OTHER-SESSION-TOKEN".into());
        let second = SessionState::from_bootstrap(Ok(again));
        let token = first.csrf_token();
        // The same session: ended.
        assert_eq!(
            first.after_unauthenticated_from(token.as_deref()),
            SessionState::Anonymous
        );
        // A newer sign-in of the same user (another token): kept.
        assert_eq!(second.after_unauthenticated_from(token.as_deref()), second);
        // A client built when not signed in cannot end a signed-in session.
        assert_eq!(first.after_unauthenticated_from(None), first);
        // Not signed in: as `after_error` says, whatever was captured.
        for state in [
            SessionState::Loading,
            SessionState::Anonymous,
            SessionState::Unavailable,
            SessionState::Failed,
        ] {
            assert_eq!(
                state.after_unauthenticated_from(token.as_deref()),
                SessionState::Anonymous
            );
            assert_eq!(
                state.after_unauthenticated_from(None),
                SessionState::Anonymous
            );
        }
    }

    /// #647: a tile opens its stream under the token the page has then (`player::session_loop` reads `session_token`),
    /// and the `401` of that old stream arrives after the user signed in again. The new session must stay.
    #[test]
    fn an_old_tiles_late_401_does_not_end_the_session_of_a_new_sign_in() {
        let old_tile_opened_under = active().csrf_token();
        assert!(old_tile_opened_under.is_some());
        // Sign-out, sign-in: the page now holds another session with another token.
        let mut again = body("production");
        again.csrf_token = Secret::new("NEW-SIGN-IN-TOKEN".into());
        let new_session = SessionState::from_bootstrap(Ok(again));
        let after = new_session.after_unauthenticated_from(old_tile_opened_under.as_deref());
        assert_eq!(after, new_session, "the new sign-in survives");
        // The new tile's own `401` (opened under the new token) does end it.
        let new_token = new_session.csrf_token();
        assert_eq!(
            new_session.after_unauthenticated_from(new_token.as_deref()),
            SessionState::Anonymous
        );
    }

    fn active() -> SessionState {
        SessionState::from_bootstrap(Ok(body("production")))
    }

    #[test]
    fn a_401_is_asked_about_once_before_the_login() {
        let token = active().csrf_token();
        let last = token.as_deref();
        let gone = SessionState::Anonymous;
        assert_eq!(ask_before_login(last, &gone, false), token);
        // Not after a confirmed logout, not at the start of the page, and only when the session is gone.
        assert_eq!(ask_before_login(last, &gone, true), None);
        assert_eq!(ask_before_login(None, &gone, false), None);
        for state in [
            SessionState::Loading,
            SessionState::Unavailable,
            SessionState::Failed,
            active(),
        ] {
            assert_eq!(ask_before_login(last, &state, false), None, "{state:?}");
        }
    }

    #[test]
    fn the_answer_counts_unless_it_is_the_session_that_was_refused() {
        // A login in another tab has another token.
        assert_eq!(after_question("OTHER-SESSION-TOKEN", active()), active());
        assert_eq!(
            after_question("CSRF-TOKEN-VALUE", active()),
            SessionState::Anonymous
        );
        for state in [
            SessionState::Anonymous,
            SessionState::Unavailable,
            SessionState::Failed,
        ] {
            assert_eq!(after_question("CSRF-TOKEN-VALUE", state.clone()), state);
        }
    }

    #[test]
    fn the_bootstrap_maps_every_outcome() {
        assert!(matches!(active(), SessionState::Active(ref i) if i.user == "ann"));
        assert_eq!(active().csrf_token().as_deref(), Some("CSRF-TOKEN-VALUE"));
        for (err, want) in [
            (ApiError::Unauthenticated, SessionState::Anonymous),
            (ApiError::Status(503), SessionState::Unavailable),
            (ApiError::Status(403), SessionState::Failed),
            (ApiError::Status(500), SessionState::Failed),
            (ApiError::Decode, SessionState::Failed),
            (
                ApiError::Transport(TransportError::Network),
                SessionState::Failed,
            ),
        ] {
            assert_eq!(
                SessionState::from_bootstrap(Err(err.clone())),
                want,
                "{err:?}"
            );
        }
        assert_eq!(SessionState::Anonymous.csrf_token(), None);
        assert_eq!(SessionState::Unavailable.csrf_token(), None);
    }

    #[test]
    fn a_refetched_bootstrap_rebuilds_a_signed_in_state_whole() {
        let mut other = body("staging");
        other.user.name = "bob".into();
        other.user.role = "admin".into();
        other.csrf_token = Secret::new("BOB-TOKEN".into());
        let after = active().after_refresh(Some(&other));
        assert_eq!(after, SessionState::from_bootstrap(Ok(other.clone())));
        match &after {
            SessionState::Active(i) => {
                assert_eq!((i.user.as_str(), i.role.as_str()), ("bob", "admin"));
                assert_eq!(i.environment, Environment::Staging);
            }
            _ => panic!("still signed in"),
        }
        assert_eq!(after.csrf_token().as_deref(), Some("BOB-TOKEN"));
        assert!(!format!("{after:?}").contains("BOB-TOKEN"));
    }

    #[test]
    fn a_refetch_for_the_same_user_keeps_the_state_and_takes_the_new_token() {
        let mut same = body("production");
        same.csrf_token = Secret::new("NEW".into());
        let after = active().after_refresh(Some(&same));
        assert_eq!(after, SessionState::from_bootstrap(Ok(same)));
        assert_eq!(after.csrf_token().as_deref(), Some("NEW"));
        assert!(matches!(after, SessionState::Active(ref i) if i.user == "ann"));
    }

    /// Whether the view is rebuilt between two states is `view_key` inequality (TEST-9: the field that changes).
    #[test]
    fn only_a_change_of_identity_rebuilds_the_view() {
        let base = body("production");
        let key = |b: &Bootstrap| SessionState::from_bootstrap(Ok(b.clone())).view_key();
        let mut token = base.clone();
        token.csrf_token = Secret::new("OTHER".into());
        assert_eq!(key(&base), key(&token), "a new token keeps the view");
        let mut expiry = base.clone();
        expiry.idle_expires_at_ms = 99;
        assert_eq!(key(&base), key(&expiry), "an expiry keeps the view");
        let mut user = base.clone();
        user.user.name = "bob".into();
        assert_ne!(key(&base), key(&user));
        let mut role = base.clone();
        role.user.role = "admin".into();
        assert_ne!(key(&base), key(&role));
        let env = body("staging");
        assert_ne!(key(&base), key(&env));
        // The form for a generated password, and the application after it.
        let mut must_change = base.clone();
        must_change.must_change_password = Some(true);
        assert_ne!(key(&base), key(&must_change));
        must_change.must_change_password = Some(false);
        assert_eq!(key(&base), key(&must_change), "a missing field is a no");
        // Every state has its own key, and none equals a signed-in one.
        let keys = [
            SessionState::Loading.view_key(),
            SessionState::Anonymous.view_key(),
            SessionState::Unavailable.view_key(),
            SessionState::Failed.view_key(),
            key(&base),
        ];
        for (i, a) in keys.iter().enumerate() {
            for (j, b) in keys.iter().enumerate() {
                assert_eq!(a == b, i == j, "{a:?} {b:?}");
            }
        }
        // The key never holds the token.
        assert!(!format!("{:?}", key(&token)).contains("OTHER"));
    }

    /// A refresh for the same user (token-only change) must not change the view key; another user's must.
    #[test]
    fn a_csrf_refresh_for_the_same_user_keeps_the_view_and_another_user_rebuilds_it() {
        let mut same = body("production");
        same.csrf_token = Secret::new("NEW".into());
        assert_eq!(
            active().after_refresh(Some(&same)).view_key(),
            active().view_key()
        );
        let mut bob = body("production");
        bob.user.name = "bob".into();
        assert_ne!(
            active().after_refresh(Some(&bob)).view_key(),
            active().view_key()
        );
    }

    /// TEST-9: the held token against the captured one, every state.
    #[test]
    fn a_refetch_is_adopted_only_while_the_state_holds_the_captured_token() {
        let mut fresh = body("production");
        fresh.csrf_token = Secret::new("FRESH".into());
        let held = active().csrf_token();
        // The token the state holds: adopted.
        assert_eq!(
            active().after_refresh_from(held.as_deref(), Some(&fresh)),
            SessionState::from_bootstrap(Ok(fresh.clone()))
        );
        // Another token, none, or the fresh one itself (a sibling adopted it): the state stays as it is.
        for captured in [Some("OTHER"), None, Some("FRESH")] {
            assert_eq!(
                active().after_refresh_from(captured, Some(&fresh)),
                active(),
                "{captured:?}"
            );
        }
        // Not signed in: never signed in by a refetch.
        for other in [
            SessionState::Loading,
            SessionState::Anonymous,
            SessionState::Unavailable,
            SessionState::Failed,
        ] {
            assert_eq!(other.after_refresh_from(None, Some(&fresh)), other);
        }
    }

    #[test]
    fn no_refetch_or_no_session_changes_nothing() {
        assert_eq!(active().after_refresh(None), active());
        for other in [
            SessionState::Loading,
            SessionState::Anonymous,
            SessionState::Unavailable,
            SessionState::Failed,
        ] {
            assert_eq!(other.after_refresh(Some(&body("production"))), other);
        }
    }

    #[test]
    fn the_state_never_prints_the_csrf_token() {
        let shown = format!("{:?} {:?}", active(), body("production"));
        assert!(!shown.contains("CSRF-TOKEN-VALUE"), "{shown}");
    }

    #[test]
    fn a_401_from_any_call_ends_the_session_and_nothing_else_does() {
        assert_eq!(
            active().after_error(&ApiError::Unauthenticated),
            SessionState::Anonymous
        );
        assert_eq!(
            SessionState::Loading.after_error(&ApiError::Unauthenticated),
            SessionState::Anonymous
        );
        // Every variant, through a match without a wildcard: a new `ApiError` variant must be placed here (a `401` ends the
        // session, any other error leaves it alone) before this compiles.
        let every = [
            ApiError::NotHttp("x"),
            ApiError::InvalidPathParam("x"),
            ApiError::PathParamMismatch("x"),
            ApiError::UnknownQuery {
                op: "x",
                name: "n".into(),
            },
            ApiError::MissingQuery { op: "x", name: "n" },
            ApiError::DuplicateQuery { op: "x", name: "n" },
            ApiError::InvalidQueryValue {
                op: "x",
                name: "n",
                expected: "e",
            },
            ApiError::Encode,
            ApiError::Transport(TransportError::Network),
            ApiError::Transport(TransportError::TooLarge),
            ApiError::TooLarge,
            ApiError::Unauthenticated,
            ApiError::Status(403),
            ApiError::Status(500),
            ApiError::Status(503),
            ApiError::Decode,
        ];
        for err in every {
            let ends = match &err {
                ApiError::Unauthenticated => true,
                ApiError::NotHttp(_)
                | ApiError::InvalidPathParam(_)
                | ApiError::PathParamMismatch(_)
                | ApiError::UnknownQuery { .. }
                | ApiError::MissingQuery { .. }
                | ApiError::DuplicateQuery { .. }
                | ApiError::InvalidQueryValue { .. }
                | ApiError::Encode
                | ApiError::Transport(_)
                | ApiError::TooLarge
                | ApiError::Status(_)
                | ApiError::Decode => false,
            };
            let want = if ends {
                SessionState::Anonymous
            } else {
                active()
            };
            assert_eq!(active().after_error(&err), want, "{err:?}");
        }
    }

    #[test]
    fn the_badge_shows_for_staging_only() {
        assert_eq!(Environment::parse("staging").badge(), Some("STAGING"));
        for other in ["production", "", "Staging", "STAGING", "dev", "staging "] {
            assert_eq!(Environment::parse(other).badge(), None, "{other:?}");
        }
        assert_eq!(Environment::parse("staging").attribute(), "staging");
        assert_eq!(Environment::parse("production").attribute(), "production");
        assert_eq!(Environment::parse("x").attribute(), "other");
        let SessionState::Active(info) = SessionState::from_bootstrap(Ok(body("staging"))) else {
            panic!("active");
        };
        assert_eq!(info.environment.badge(), Some("STAGING"));
    }

    #[test]
    fn login_failures_are_classified_and_never_name_the_cause() {
        for (err, want) in [
            (ApiError::Unauthenticated, LoginFailure::Refused),
            (ApiError::Status(403), LoginFailure::Refused),
            (ApiError::Status(429), LoginFailure::Throttled),
            (ApiError::Status(503), LoginFailure::Unavailable),
            (ApiError::Status(400), LoginFailure::Other),
            (ApiError::Status(408), LoginFailure::Other),
            (ApiError::Status(500), LoginFailure::Other),
            (ApiError::Decode, LoginFailure::Other),
            (
                ApiError::Transport(TransportError::Network),
                LoginFailure::Other,
            ),
        ] {
            assert_eq!(LoginFailure::from_error(&err), want, "{err:?}");
        }
        let messages = [
            LoginFailure::Refused,
            LoginFailure::RefusedWithEdgeSpace,
            LoginFailure::Address,
            LoginFailure::Throttled,
            LoginFailure::Unavailable,
            LoginFailure::Other,
        ]
        .map(LoginFailure::message);
        for (i, a) in messages.iter().enumerate() {
            assert_ne!(*a, "");
            for b in &messages[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert!(LoginFailure::Unavailable.message().contains("unavailable"));
    }

    /// #919: only a `403` with one of the two codes is the address; its text blames neither the name nor the password.
    #[test]
    fn a_403_with_a_known_code_is_the_address_and_any_other_answer_keeps_its_text() {
        let failure = |error: ApiError, code: Option<&str>| CallFailure {
            error,
            code: code.map(str::to_owned),
            retry_after: None,
        };
        for (error, code, want) in [
            (
                ApiError::Status(403),
                Some("origin_not_allowed"),
                LoginFailure::Address,
            ),
            (
                ApiError::Status(403),
                Some("insecure_transport"),
                LoginFailure::Address,
            ),
            (
                ApiError::Status(403),
                Some("csrf_failed"),
                LoginFailure::Refused,
            ),
            (ApiError::Status(403), Some(""), LoginFailure::Refused),
            (ApiError::Status(403), None, LoginFailure::Refused),
            (
                ApiError::Unauthenticated,
                Some("origin_not_allowed"),
                LoginFailure::Refused,
            ),
            (
                ApiError::Status(503),
                Some("origin_not_allowed"),
                LoginFailure::Unavailable,
            ),
            (
                ApiError::Status(429),
                Some("too_many_attempts"),
                LoginFailure::Throttled,
            ),
            (
                ApiError::Status(500),
                Some("insecure_transport"),
                LoginFailure::Other,
            ),
        ] {
            let failure = failure(error.clone(), code);
            let got = LoginFailure::from_address_code(&failure)
                .unwrap_or_else(|| LoginFailure::from_error(&failure.error));
            assert_eq!(got, want, "{error:?} {code:?}");
        }
        let text = LoginFailure::Address.message();
        assert!(text.contains("this address or this browser"), "{text}");
        for word in ["password", "username", "http", "://"] {
            assert!(!text.contains(word), "{word}: {text}");
        }
    }

    #[test]
    fn white_space_at_an_end_of_the_password_is_named_only_when_the_login_was_refused() {
        for (password, want) in [
            ("", false),
            ("abc", false),
            ("a b\nc", false),
            (" abc", true),
            ("abc ", true),
            ("abc\n", true),
            ("\r\nabc", true),
            ("abc\u{a0}", true),
            (" ", true),
        ] {
            assert_eq!(has_edge_space(password), want, "{password:?}");
        }
        for failure in [
            LoginFailure::Address,
            LoginFailure::Throttled,
            LoginFailure::Unavailable,
            LoginFailure::Other,
        ] {
            assert_eq!(failure.with_edge_space(true), failure);
        }
        assert_eq!(
            LoginFailure::Refused.with_edge_space(false),
            LoginFailure::Refused
        );
        let named = LoginFailure::Refused.with_edge_space(true);
        assert_eq!(named, LoginFailure::RefusedWithEdgeSpace);
        assert!(named.message().starts_with(LoginFailure::Refused.message()));
        assert!(named.message().contains("begins or ends with a space"));
    }

    #[test]
    fn a_requested_route_is_remembered_encoded() {
        assert_eq!(login_path_for("/live"), "/login?next=%2Flive");
        assert_eq!(
            login_path_for("/archive/cam-1/2026-11-29T10:00:00+02:00"),
            "/login?next=%2Farchive%2Fcam-1%2F2026-11-29T10%3A00%3A00%2B02%3A00"
        );
    }

    #[test]
    fn a_path_that_is_not_a_route_is_not_remembered() {
        for path in [
            "",
            "/login",
            "/login/a",
            "//evil.example",
            "/nope",
            "/live?x=1",
            "/live#a",
            "https://evil.example/",
            "/live/%2e%2e",
            "/live/a/b/c",
        ] {
            assert_eq!(login_path_for(path), "/login", "{path:?}");
        }
    }

    #[test]
    fn the_return_route_is_a_validated_section_route_or_the_default() {
        for good in [
            "/live",
            "/recent",
            "/",
            "/cameras/reolink-1",
            "/archive/a/b",
        ] {
            assert_eq!(return_route(Some(good)), good);
        }
        for bad in [
            "",
            "login",
            "/login",
            "/login/x",
            "//evil.example",
            "///",
            "/\\evil.example",
            "https://evil.example",
            "javascript:alert(1)",
            "/live?next=/x",
            "/live#x",
            "/live/../x",
            "/live/%2e%2e",
            "/live\n",
            "/live/a/b/c",
            "/api",
            "/assets/x.js",
            " /live",
        ] {
            assert_eq!(return_route(Some(bad)), DEFAULT_RETURN, "{bad:?}");
        }
        assert_eq!(return_route(None), DEFAULT_RETURN);
    }

    #[test]
    fn remembered_routes_round_trip_through_the_return_route() {
        for path in [
            "/live",
            "/settings",
            "/archive/cam-1/2026-11-29T10:00:00+02:00",
        ] {
            let login = login_path_for(path);
            let next = login.strip_prefix("/login?next=").expect("has next");
            // The router hands the page the decoded value; decode the two escapes these routes can carry.
            let decoded = next
                .replace("%2F", "/")
                .replace("%3A", ":")
                .replace("%2B", "+");
            assert_eq!(return_route(Some(&decoded)), path);
        }
    }

    #[test]
    fn the_guard_sends_anonymous_users_to_login_and_back() {
        // A 401 anywhere routes to login and keeps the requested route ...
        assert_eq!(
            guard(&SessionState::Anonymous, "/cameras/c1", None).as_deref(),
            Some("/login?next=%2Fcameras%2Fc1")
        );
        // ... and signing in returns there.
        assert_eq!(
            guard(&active(), "/login", Some("/cameras/c1")).as_deref(),
            Some("/cameras/c1")
        );
        // Anonymous on the login page stays; signed in elsewhere stays.
        assert_eq!(guard(&SessionState::Anonymous, "/login", None), None);
        assert_eq!(guard(&active(), "/live", None), None);
    }

    #[test]
    fn only_a_sign_in_that_ended_by_itself_is_announced() {
        let was = active().view_key();
        let others = [ViewKey::Loading, ViewKey::Unavailable, ViewKey::Failed];
        assert!(sign_in_ended(Some(&was), &ViewKey::Anonymous, false));
        assert!(!sign_in_ended(Some(&was), &ViewKey::Anonymous, true));
        assert!(!sign_in_ended(Some(&was), &was, false));
        assert!(!sign_in_ended(None, &ViewKey::Anonymous, false));
        let undecided = others.each_ref().map(ViewKey::is_undecided);
        assert_eq!(undecided, [true, false, true]);
        assert!(!was.is_undecided() && !ViewKey::Anonymous.is_undecided());
        for other in &others {
            assert!(!sign_in_ended(Some(other), &ViewKey::Anonymous, false));
            assert!(!sign_in_ended(Some(&was), other, false));
        }
    }

    #[test]
    fn the_guard_does_not_navigate_while_loading_unavailable_or_failed() {
        for state in [
            SessionState::Loading,
            SessionState::Unavailable,
            SessionState::Failed,
        ] {
            for path in ["/", "/live", "/login", "/nope"] {
                assert_eq!(guard(&state, path, Some("/live")), None, "{state:?} {path}");
            }
        }
    }

    #[test]
    fn a_signed_in_user_on_login_with_a_hostile_next_lands_on_the_default() {
        for next in [
            None,
            Some("//evil.example"),
            Some("/login"),
            Some("https://x"),
        ] {
            assert_eq!(
                guard(&active(), "/login", next).as_deref(),
                Some(DEFAULT_RETURN)
            );
        }
    }

    #[test]
    fn every_guard_result_is_a_fixed_point() {
        let paths = [
            "/",
            "/live",
            "/login",
            "/login/x",
            "/nope",
            "/live/a",
            "//x",
            "/archive/a/b",
        ];
        let nexts = [
            None,
            Some("/live"),
            Some("/login"),
            Some("//evil"),
            Some("/cameras/c"),
        ];
        for state in [SessionState::Anonymous, active()] {
            for path in paths {
                for next in nexts {
                    let Some(target) = guard(&state, path, next) else {
                        continue;
                    };
                    // Split off the query the way the router does.
                    let (target_path, query) = target
                        .split_once('?')
                        .map_or((target.as_str(), None), |(p, q)| (p, Some(q)));
                    let next_again = query.and_then(|q| q.strip_prefix("next=")).map(|v| {
                        v.replace("%2F", "/")
                            .replace("%3A", ":")
                            .replace("%2B", "+")
                    });
                    assert_eq!(
                        guard(&state, target_path, next_again.as_deref()),
                        None,
                        "{state:?} {path} {next:?} -> {target}"
                    );
                }
            }
        }
    }

    #[test]
    fn logout_returns_to_login_unless_the_server_refused() {
        assert_eq!(
            LogoutOutcome::from_result(&Ok(())),
            LogoutOutcome::SignedOut
        );
        assert_eq!(
            LogoutOutcome::from_result(&Err(ApiError::Unauthenticated)),
            LogoutOutcome::SignedOut
        );
        for err in [
            ApiError::Status(403),
            ApiError::Status(503),
            ApiError::Status(500),
            ApiError::Transport(TransportError::Network),
        ] {
            assert_eq!(
                LogoutOutcome::from_result(&Err(err.clone())),
                LogoutOutcome::Failed,
                "{err:?}"
            );
        }
    }

    #[test]
    fn the_hook_ids_are_unique_non_empty_and_css_safe() {
        let mut seen = std::collections::BTreeSet::new();
        for id in hooks::IDS {
            assert_ne!(*id, "");
            assert!(
                id.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
                "{id}"
            );
            assert!(seen.insert(*id), "duplicate {id}");
        }
        assert!(hooks::STATE_ATTRIBUTE.starts_with("data-"));
    }

    #[test]
    fn the_state_names_are_distinct() {
        let names = [
            SessionState::Loading.name(),
            SessionState::Anonymous.name(),
            active().name(),
            SessionState::Unavailable.name(),
            SessionState::Failed.name(),
        ];
        let set: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(set.len(), names.len());
    }

    /// The token of a check: of the session it was made in only, never in a `Debug` text, and gone when the session is read
    /// again.
    #[test]
    fn a_fresh_check_belongs_to_its_session() {
        let secret = |text: &str| Some(Secret::new(text.to_owned()));
        let mut boot = body("production");
        boot.csrf_token = Secret::new("T".to_owned());
        let state = SessionState::from_bootstrap(Ok(boot.clone()));
        assert_eq!(state.fresh_token(), None);
        let checked = state.after_check(Some("T"), secret("FRESH-1"));
        assert_eq!(checked.fresh_token(), secret("FRESH-1"));
        assert!(!format!("{checked:?}").contains("FRESH-1"));
        // The answer of another session changes nothing, and neither does its refusal.
        for captured in [None, Some("OLD")] {
            assert_eq!(checked.after_check(captured, None), checked);
            assert_eq!(state.after_check(captured, secret("X")), state);
        }
        assert_eq!(checked.after_check(Some("T"), None), state);
        assert_eq!(SessionState::from_bootstrap(Ok(boot)).fresh_token(), None);
        for ended in [SessionState::Anonymous, SessionState::Loading] {
            assert_eq!(ended.after_check(None, secret("X")).fresh_token(), None);
        }
    }

    #[test]
    fn only_the_role_admin_is_an_admin() {
        for (role, want) in [
            ("admin", true),
            ("viewer", false),
            ("Admin", false),
            ("", false),
        ] {
            let mut boot = body("production");
            boot.user.role = role.to_owned();
            let SessionState::Active(info) = SessionState::from_bootstrap(Ok(boot)) else {
                panic!("signed in");
            };
            assert_eq!(info.is_admin(), want, "{role:?}");
        }
    }
}
