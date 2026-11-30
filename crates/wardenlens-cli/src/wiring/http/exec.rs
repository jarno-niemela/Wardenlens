//! Task sets owned by the accept loop and by each connection (#344, ruling R9).
//!
//! hyper spawns one task per h2 stream, and that task owns the response body. With a plain
//! `tokio::spawn`, dropping the connection leaves those tasks to notice the closed connection
//! later, so a pump that waits for the connection to end could still see its body alive. Here
//! every stream task lives in the connection's own [`TaskSet`], and [`TaskSet::shutdown`] aborts
//! and joins them, so the bodies are dropped before the connection is reported as ended. The
//! accept loop keeps its connection tasks in a set of its own for the same reason: a stop that
//! runs out of grace aborts them instead of leaving them detached.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::{JoinError, JoinSet};

/// Logs a task that panicked (a cancelled one is expected and silent); true when it did.
fn note(result: &Result<(), JoinError>) -> bool {
    match result {
        Err(e) if e.is_panic() => {
            tracing::warn!("an API connection task panicked");
            true
        }
        _ => false,
    }
}

/// Tasks owned by one holder.
#[derive(Default)]
pub(super) struct TaskSet {
    tasks: JoinSet<()>,
}

impl TaskSet {
    /// Runs `fut` as a task of this set, first reaping the tasks that have finished, so the set
    /// stays as small as the work still running.
    pub(super) fn spawn<F>(&mut self, fut: F)
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        while let Some(done) = self.tasks.try_join_next() {
            note(&done);
        }
        self.tasks.spawn(async move {
            let _ = fut.await;
        });
    }

    /// Waits up to `limit` for every task to finish by itself; false if some are still running
    /// (they are left in the set, not aborted).
    pub(super) async fn join_within(&mut self, limit: Duration) -> bool {
        let tasks = &mut self.tasks;
        tokio::time::timeout(limit, async {
            while let Some(done) = tasks.join_next().await {
                note(&done);
            }
        })
        .await
        .is_ok()
    }

    /// Aborts every task and waits until each has dropped what it owned.
    pub(super) async fn shutdown(&mut self) {
        self.tasks.shutdown().await;
    }

    /// Tasks held now, finished ones not yet reaped included.
    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.tasks.len()
    }
}

/// The stream tasks of one HTTP/2 connection, shared with hyper (which spawns through
/// [`hyper::rt::Executor`]). After [`SharedTasks::shutdown`] nothing more is accepted.
#[derive(Clone)]
pub(super) struct SharedTasks {
    state: Arc<Mutex<Option<TaskSet>>>,
}

impl SharedTasks {
    /// A set that accepts tasks.
    pub(super) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(Some(TaskSet::default()))),
        }
    }

    /// Aborts every stream task, waits until each has dropped what it owned, and refuses new
    /// ones.
    pub(super) async fn shutdown(&self) {
        let taken = match self.state.lock() {
            Ok(mut s) => s.take(),
            Err(p) => p.into_inner().take(),
        };
        if let Some(mut set) = taken {
            set.shutdown().await;
        }
    }
}

impl<F> hyper::rt::Executor<F> for SharedTasks
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, fut: F) {
        let mut state = match self.state.lock() {
            Ok(s) => s,
            Err(p) => p.into_inner(),
        };
        // After `shutdown` the future is dropped unpolled.
        if let Some(set) = state.as_mut() {
            set.spawn(fut);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::rt::Executor;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Sets a flag when dropped.
    struct OnDrop(Arc<AtomicBool>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn shutdown_drops_what_a_stuck_task_owns_before_it_returns() {
        let mut set = TaskSet::default();
        let dropped = Arc::new(AtomicBool::new(false));
        let owned = OnDrop(Arc::clone(&dropped));
        set.spawn(async move {
            let _owned = owned;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        assert!(!dropped.load(Ordering::SeqCst));
        set.shutdown().await;
        assert!(
            dropped.load(Ordering::SeqCst),
            "the task's state outlived `shutdown`"
        );
        assert_eq!(set.held(), 0);
    }

    /// The grace ran out: the tasks stay in the set, so the `shutdown` that follows aborts and
    /// joins them (it used to run on an empty set).
    #[tokio::test(start_paused = true)]
    async fn a_join_that_times_out_leaves_the_tasks_for_shutdown() {
        let mut set = TaskSet::default();
        let dropped = Arc::new(AtomicBool::new(false));
        let owned = OnDrop(Arc::clone(&dropped));
        set.spawn(async move {
            let _owned = owned;
            std::future::pending::<()>().await;
        });
        assert!(!set.join_within(Duration::from_secs(5)).await);
        assert_eq!(set.held(), 1, "the timed-out join dropped the task");
        assert!(!dropped.load(Ordering::SeqCst));
        set.shutdown().await;
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn join_within_waits_for_a_task_and_does_not_abort_it() {
        let mut set = TaskSet::default();
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        set.spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            flag.store(true, Ordering::SeqCst);
        });
        assert!(set.join_within(Duration::from_secs(5)).await);
        assert!(done.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn finished_tasks_are_reaped_so_the_set_does_not_grow() {
        let mut set = TaskSet::default();
        for _ in 0..1000 {
            set.spawn(async {});
            tokio::task::yield_now().await;
        }
        assert!(set.held() <= 2, "{} tasks held", set.held());
    }

    #[tokio::test]
    async fn a_panicked_task_is_reported_and_a_cancelled_one_is_not() {
        let mut panicked = JoinSet::new();
        panicked.spawn(async { panic!("boom") });
        let r = panicked.join_next().await.unwrap();
        assert!(note(&r));
        let mut cancelled: JoinSet<()> = JoinSet::new();
        cancelled.spawn(std::future::pending());
        cancelled.abort_all();
        let r = cancelled.join_next().await.unwrap();
        assert!(!note(&r));
        assert!(!note(&Ok(())));
    }

    #[tokio::test]
    async fn the_shared_set_aborts_its_tasks_on_shutdown_and_refuses_later_ones() {
        let shared = SharedTasks::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let owned = OnDrop(Arc::clone(&dropped));
        shared.execute(async move {
            let _owned = owned;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        shared.shutdown().await;
        assert!(dropped.load(Ordering::SeqCst));
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        shared.execute(async move { flag.store(true, Ordering::SeqCst) });
        tokio::task::yield_now().await;
        assert!(!ran.load(Ordering::SeqCst), "a task ran after shutdown");
        // Shutting down twice is harmless.
        shared.shutdown().await;
    }
}
