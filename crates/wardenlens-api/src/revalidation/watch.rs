//! Credential re-validation of one long-lived response (ADR 0007 section 9, #490; ADR 0008
//! section 6, #504): every 30 s, on a task of its own, never in the send loop or the pump. The
//! event socket and the HTTP live stream share this one implementation.
//!
//! * **Cadence.** Fixed-rate ticks, `interval_at(L + 30 s, 30 s)` with
//!   `MissedTickBehavior::Skip`: never "sleep 30 s after the check", and never a plain `interval`
//!   (its first tick is immediate and would double the upgrade's own lookup). `L` is the start of
//!   the upgrade's own credential lookup (the layer's [`LookupStart`](super::LookupStart)),
//!   which counts as the last successful check; counting from the end of the upgrade instead would
//!   push the `1011` past `L + 95 s` by as long as the lookup took (up to its 2 s deadline).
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
//! * **Permits.** Re-validation lookups take the **authenticated share** of the 16 request-path
//!   lookup permits (`find_authenticated` of the stores, which the wiring's adapter gives the
//!   4 reserved permits too), so an unauthenticated flood, which can hold at most 12, cannot fail
//!   a period. The outstanding blocking lookups of the whole service therefore stay at most 16;
//!   one outstanding per socket and the permit wait inside the lookup's own 2 s deadline keep a
//!   socket from being held open for its lookup.
//!
//! The task ends the response by sending [`Ended`] into a channel the owner selects on, next to
//! the shutdown signal.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until};

use super::{CheckError, Credential, Revalidate, Verdict};

/// Re-validation runs this often.
pub(crate) const PERIOD: Duration = Duration::from_secs(30);
/// One attempt is waited for this long.
pub(crate) const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// This many consecutive failed periods close the socket `1011`.
pub(crate) const FAILED_PERIODS: u32 = 3;

/// What the loop needs to start re-validating one socket.
pub(crate) struct Revalidation {
    /// `L`: when the upgrade's own credential lookup started.
    pub(crate) since: Instant,
    pub(crate) credential: Credential,
    pub(crate) checker: Arc<dyn Revalidate>,
}

/// Why the re-validation ended the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// A definite negative answer: `4401`.
    Revoked,
    /// Three consecutive failed periods: `1011`.
    Failed,
}

impl Ended {
    pub(crate) fn code(self) -> u16 {
        match self {
            Self::Revoked => 4401,
            Self::Failed => axum::extract::ws::close_code::ERROR,
        }
    }

    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Revoked => "credential revoked",
            Self::Failed => "server busy",
        }
    }
}

/// The count of consecutive failed periods.
#[derive(Debug, Default)]
pub(crate) struct Periods(u32);

impl Periods {
    /// A period succeeded: the count starts again.
    pub(crate) fn succeeded(&mut self) {
        self.0 = 0;
    }

    /// A period failed; `true` when this was the [`FAILED_PERIODS`]th in a row.
    pub(crate) fn failed(&mut self) -> bool {
        self.0 = self.0.saturating_add(1);
        self.0 >= FAILED_PERIODS
    }
}

/// The handle of a socket's re-validation task; dropping it stops the task (a lookup it already
/// started goes on to its own end).
pub(crate) struct Watch {
    pub(crate) ended: oneshot::Receiver<Ended>,
    pub(crate) task: JoinHandle<()>,
}

impl Watch {
    /// Resolves when the re-validation ends the socket. A task that is gone without having said
    /// so (it panicked) can no longer re-validate: the socket must not stay open unchecked, so
    /// that is [`Ended::Failed`] (`1011`). Cancel safe.
    pub(crate) async fn ended(&mut self) -> Ended {
        (&mut self.ended).await.unwrap_or(Ended::Failed)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// When the first tick falls: `L + 30 s`; never at or before `now` (an interval whose start has
/// passed ticks at once, which would double the upgrade's own lookup), so a `L` more than 30 s
/// old, which an upgrade's 2 s lookup deadline rules out, counts from `now` instead.
pub(crate) fn first_tick(since: Instant, now: Instant) -> Instant {
    let from_now = now.checked_add(PERIOD).unwrap_or(now);
    since
        .checked_add(PERIOD)
        .filter(|first| *first > now)
        .unwrap_or(from_now)
}

/// Starts the re-validation of a socket; its ticks count from `revalidation.since`.
pub(crate) fn spawn(revalidation: Revalidation) -> Watch {
    let (tx, ended) = oneshot::channel();
    let task = tokio::spawn(watch(revalidation, tx));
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

async fn watch(revalidation: Revalidation, ended: oneshot::Sender<Ended>) {
    let Revalidation {
        since,
        credential,
        checker,
    } = revalidation;
    let open = Instant::now();
    let mut ticker = interval_at(first_tick(since, open), PERIOD);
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
                        tracing::warn!(%error, "a re-validation got no answer");
                        true
                    }
                }
            }
            () = sleep_until(waiting.unwrap_or(open)), if waiting.is_some() => {
                // The wait is abandoned, the lookup is not: it stays outstanding until it returns.
                if let Some(l) = lookup.as_mut() {
                    l.wait_until = None;
                }
                tracing::warn!("a re-validation timed out");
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
