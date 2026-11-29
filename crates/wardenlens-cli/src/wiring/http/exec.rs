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

use tokio::task::JoinSet;

/// Tasks owned by one holder; cheap to clone, all clones share the set.
#[derive(Clone, Default)]
pub(super) struct TaskSet {
    tasks: Arc<Mutex<JoinSet<()>>>,
}

impl TaskSet {
    /// Runs `fut` as a task of this set, first reaping the tasks that have finished, so the set
    /// stays as small as the work still running.
    pub(super) fn spawn<F>(&self, fut: F)
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let mut set = match self.tasks.lock() {
            Ok(set) => set,
            Err(poisoned) => poisoned.into_inner(),
        };
        while set.try_join_next().is_some() {}
        set.spawn(async move {
            let _ = fut.await;
        });
    }

    fn take(&self) -> JoinSet<()> {
        match self.tasks.lock() {
            Ok(mut tasks) => std::mem::take(&mut *tasks),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        }
    }

    /// Waits until every task has finished by itself.
    pub(super) async fn join_all(&self) {
        let mut set = self.take();
        while set.join_next().await.is_some() {}
    }

    /// Aborts every task and waits until each has dropped what it owned.
    pub(super) async fn shutdown(&self) {
        self.take().shutdown().await;
    }

    /// Tasks held now, finished ones not yet reaped included.
    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.tasks.lock().map_or(0, |t| t.len())
    }
}

/// hyper's stream tasks go into the connection's set.
impl<F> hyper::rt::Executor<F> for TaskSet
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, fut: F) {
        self.spawn(fut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let set = TaskSet::default();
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

    #[tokio::test]
    async fn join_all_waits_for_a_task_and_does_not_abort_it() {
        let set = TaskSet::default();
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        set.spawn(async move {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            flag.store(true, Ordering::SeqCst);
        });
        set.join_all().await;
        assert!(done.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn finished_tasks_are_reaped_so_the_set_does_not_grow() {
        let set = TaskSet::default();
        for _ in 0..1000 {
            set.spawn(async {});
            tokio::task::yield_now().await;
        }
        assert!(set.held() <= 2, "{} tasks held", set.held());
    }
}
