//! Credential re-validation of one event socket (ADR 0007 section 9, #490): every 30 s, on a task
//! of its own, never in the send loop.
//!
//! * **Cadence.** Fixed-rate ticks, `interval_at(open + 30 s, 30 s)` with
//!   `MissedTickBehavior::Skip`: never "sleep 30 s after the check", and never a plain `interval`
//!   (its first tick is immediate and would double the upgrade's own lookup). `open` is the
//!   instant the upgrade completed; the lookup that admitted the socket counts as the last
//!   successful check.
//! * **One outstanding lookup per socket.** Each period's lookup is its own spawned task, kept
//!   until it returns. The 5 s timeout abandons the **wait** for it, never the lookup (a blocking
//!   store call cannot be cancelled): while the previous lookup has not returned, the next period
//!   is **skipped and counted as a failed period**.
//! * **Outcomes.** A definite negative answer ([`Verdict::Revoked`]: the token is revoked, or the
//!   session has ended or its user is gone) closes the socket `4401`. A store error, a timeout or a
//!   skipped period is not an answer: the socket stays open. The **third consecutive** failed
//!   period closes it `1011`, which lands between `L + 90` and `L + 95 s` of the last successful
//!   check `L` (the third tick, plus up to 5 s when that attempt itself times out). A success
//!   resets the count.
//! * **No permit here.** Re-validation lookups sit outside the 16 request-path lookup permits
//!   (those belong to the wiring's store adapter and bound the upgrade's and REST's lookups): one
//!   outstanding per socket bounds them at the number of open sockets, and a socket is never held
//!   open for its lookup.
//!
//! The task ends the socket by sending [`Ended`] into a channel the session loop selects on, next
//! to the shutdown signal.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until};
use wardenlens_core::session::SessionId;
use wardenlens_core::token_store::{TokenId, TokenStore, TokenStoreError};

use crate::auth::{BoxFuture, SessionAuth};

/// Re-validation runs this often.
pub(super) const PERIOD: Duration = Duration::from_secs(30);
/// One attempt is waited for this long.
pub(super) const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// This many consecutive failed periods close the socket `1011`.
pub(super) const FAILED_PERIODS: u32 = 3;

/// What a socket was admitted with: the handle to look up again (never the secret of a token).
#[derive(Clone)]
pub(crate) enum Credential {
    /// An API token, by its id.
    Token(String),
    /// A browser session, by its id (its digest is what the store sees).
    Session(SessionId),
}

/// A definite answer about a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Still good.
    Valid,
    /// Revoked, expired, ended or its user gone: the socket closes `4401`.
    Revoked,
}

/// Why a lookup gave no answer; each is a failed period, none closes a socket by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CheckError {
    /// The store failed (I/O, schema, a row that is not valid, a lookup that panicked).
    #[error("the credential store failed")]
    StoreFailed,
    /// The store did not answer before its own deadline (no lookup permit, the lock stayed held).
    #[error("the credential store did not answer in time")]
    StoreBusy,
}

/// What the re-validation needs from the authentication side. The future is `'static` because
/// the lookup outlives the wait for it.
pub(crate) trait Revalidate: Send + Sync {
    /// Looks `credential` up again.
    fn check(
        self: Arc<Self>,
        credential: Credential,
    ) -> BoxFuture<'static, Result<Verdict, CheckError>>;
}

/// The production [`Revalidate`]: the token store and, when the router has sessions, the session
/// service.
pub(crate) struct AuthRevalidator<S> {
    store: Arc<S>,
    sessions: Option<Arc<dyn SessionAuth>>,
}

impl<S> AuthRevalidator<S> {
    pub(crate) fn new(store: Arc<S>, sessions: Option<Arc<dyn SessionAuth>>) -> Self {
        Self { store, sessions }
    }
}

impl<S: TokenStore + Send + Sync + 'static> Revalidate for AuthRevalidator<S> {
    fn check(
        self: Arc<Self>,
        credential: Credential,
    ) -> BoxFuture<'static, Result<Verdict, CheckError>> {
        Box::pin(async move {
            match credential {
                Credential::Token(id) => {
                    // An id that is not even well formed names no token.
                    let Ok(id) = TokenId::parse(&id) else {
                        return Ok(Verdict::Revoked);
                    };
                    match self.store.find(&id).await {
                        Ok(Some(record)) if !record.revoked => Ok(Verdict::Valid),
                        Ok(_) => Ok(Verdict::Revoked),
                        Err(TokenStoreError::Unavailable) => Err(CheckError::StoreBusy),
                        Err(_) => Err(CheckError::StoreFailed),
                    }
                }
                Credential::Session(id) => match &self.sessions {
                    Some(sessions) => sessions.revalidate(&id).await,
                    // A session socket without a session service cannot exist; fail closed.
                    None => Ok(Verdict::Revoked),
                },
            }
        })
    }
}

/// What the loop needs to start re-validating one socket.
pub(super) struct Revalidation {
    pub(super) credential: Credential,
    pub(super) checker: Arc<dyn Revalidate>,
}

/// Why the re-validation ended the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    /// A definite negative answer: `4401`.
    Revoked,
    /// Three consecutive failed periods: `1011`.
    Failed,
}

impl Ended {
    pub(super) fn code(self) -> u16 {
        match self {
            Self::Revoked => 4401,
            Self::Failed => axum::extract::ws::close_code::ERROR,
        }
    }

    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Revoked => "credential revoked",
            Self::Failed => "server busy",
        }
    }
}

/// The count of consecutive failed periods.
#[derive(Debug, Default)]
pub(super) struct Periods(u32);

impl Periods {
    /// A period succeeded: the count starts again.
    pub(super) fn succeeded(&mut self) {
        self.0 = 0;
    }

    /// A period failed; `true` when this was the [`FAILED_PERIODS`]th in a row.
    pub(super) fn failed(&mut self) -> bool {
        self.0 = self.0.saturating_add(1);
        self.0 >= FAILED_PERIODS
    }
}

/// The handle of a socket's re-validation task; dropping it stops the task (a lookup it already
/// started goes on to its own end).
pub(super) struct Watch {
    ended: oneshot::Receiver<Ended>,
    task: JoinHandle<()>,
}

impl Watch {
    /// Resolves when the re-validation ends the socket; pending for ever if the task is gone
    /// without having said so. Cancel safe.
    pub(super) async fn ended(&mut self) -> Ended {
        match (&mut self.ended).await {
            Ok(ended) => ended,
            Err(_) => std::future::pending().await,
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts the re-validation of a socket opened at `open`.
pub(super) fn spawn(open: Instant, revalidation: Revalidation) -> Watch {
    let (tx, ended) = oneshot::channel();
    let task = tokio::spawn(watch(open, revalidation, tx));
    Watch { ended, task }
}

/// One period's lookup, from its start until it returns.
struct Lookup {
    handle: JoinHandle<Result<Verdict, CheckError>>,
    /// While the wait for it is live: when it gives up. `None` once abandoned.
    wait_until: Option<Instant>,
}

/// Waits for the live lookup's answer; pending when none is being waited for.
async fn answer(lookup: &mut Option<Lookup>) -> Result<Verdict, CheckError> {
    match lookup {
        Some(l) if l.wait_until.is_some() => match (&mut l.handle).await {
            Ok(result) => result,
            // A panic in the lookup is a failed lookup, not a reason to take the process down.
            Err(_) => Err(CheckError::StoreFailed),
        },
        _ => std::future::pending().await,
    }
}

async fn watch(open: Instant, revalidation: Revalidation, ended: oneshot::Sender<Ended>) {
    let Revalidation {
        credential,
        checker,
    } = revalidation;
    let mut ticker = interval_at(open.checked_add(PERIOD).unwrap_or(open), PERIOD);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut periods = Periods::default();
    let mut lookup: Option<Lookup> = None;
    let verdict = loop {
        let waiting = lookup.as_ref().and_then(|l| l.wait_until);
        let failed = tokio::select! {
            biased;
            result = answer(&mut lookup) => {
                lookup = None;
                match result {
                    Ok(Verdict::Valid) => {
                        periods.succeeded();
                        false
                    }
                    Ok(Verdict::Revoked) => break Ended::Revoked,
                    Err(error) => {
                        tracing::warn!(%error, "an event socket's re-validation got no answer");
                        true
                    }
                }
            }
            () = sleep_until(waiting.unwrap_or(open)), if waiting.is_some() => {
                // The wait is abandoned, the lookup is not: it stays outstanding until it returns.
                if let Some(l) = lookup.as_mut() {
                    l.wait_until = None;
                }
                tracing::warn!("an event socket's re-validation timed out");
                true
            }
            _ = ticker.tick() => {
                match &mut lookup {
                    // The previous lookup has not returned: this period is skipped and counts as
                    // failed. Its wait is never live here: it ended at `ATTEMPT_TIMEOUT`, 25 s
                    // before this tick, and the timeout branch outranks the tick if both are due.
                    Some(l) if !l.handle.is_finished() => true,
                    _ => {
                        let handle = tokio::spawn(Arc::clone(&checker).check(credential.clone()));
                        let now = Instant::now();
                        let wait_until = Some(now.checked_add(ATTEMPT_TIMEOUT).unwrap_or(now));
                        lookup = Some(Lookup { handle, wait_until });
                        false
                    }
                }
            }
        };
        if failed && periods.failed() {
            break Ended::Failed;
        }
    };
    // ERR-4: a receiver that is gone means the socket already ended, which is what this wanted.
    let _ = ended.send(verdict);
}
