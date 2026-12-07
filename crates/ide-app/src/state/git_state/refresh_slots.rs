//! Bounds how many background Git refreshes occupy executor threads at once.

use std::sync::Arc;

use gpui::{App, BorrowAppContext, Global};
use smol::lock::{Semaphore, SemaphoreGuardArc};

/// Matches the slots behind `ide_core::git::BackgroundGitPermit`, so a refresh
/// that reaches the executor never has another refresh ahead of it there.
const MAX_CONCURRENT_REFRESHES: usize = 2;

/// Refreshes queue here without holding a thread. Activating the window
/// refreshes every open repository; letting each one block on the Git permit
/// instead can fill the 64-thread GCD worker pool that GPUI shares with AppKit
/// and the system frameworks, stalling their work for many seconds.
pub(super) struct RefreshSlots(Arc<Semaphore>);

impl Global for RefreshSlots {}

impl Default for RefreshSlots {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(MAX_CONCURRENT_REFRESHES)))
    }
}

/// Waits for a refresh slot. Await this before dispatching to the executor.
pub(super) fn acquire(
    cx: &mut App,
) -> impl std::future::Future<Output = SemaphoreGuardArc> + 'static {
    cx.update_default_global(|slots: &mut RefreshSlots, _| slots.0.clone())
        .acquire_arc()
}

#[cfg(all(test, feature = "ui-layout-tests"))]
mod tests {
    use std::{cell::RefCell, path::Path, rc::Rc};

    use gpui::{AppContext, TestAppContext};

    use super::super::GitState;
    use super::{acquire, MAX_CONCURRENT_REFRESHES};

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        init_repository(dir.path());
        dir
    }

    fn init_repository(path: &Path) {
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[gpui::test]
    async fn refresh_waits_for_a_slot_without_dispatching(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT_REFRESHES {
            held.push(cx.update(acquire).await);
        }

        let dir = repository();
        let state = cx.new(|cx| GitState::new(dir.path().to_path_buf(), cx));
        cx.run_until_parked();
        state.read_with(cx, |state, _| {
            assert!(state.is_refreshing);
            assert!(state.snapshot.is_none() && state.last_error.is_none());
        });

        held.clear();
        cx.run_until_parked();
        state.read_with(cx, |state, _| assert!(!state.is_refreshing));
    }

    /// Two refreshes finishing before the UI thread polls must wake two waiters.
    #[gpui::test]
    async fn slots_freed_together_each_wake_a_waiter(cx: &mut TestAppContext) {
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT_REFRESHES {
            held.push(cx.update(acquire).await);
        }

        let acquired = Rc::new(RefCell::new(Vec::new()));
        for _ in 0..MAX_CONCURRENT_REFRESHES {
            let slot = cx.update(acquire);
            let acquired = acquired.clone();
            cx.update(|cx| {
                cx.spawn(async move |_| {
                    let slot = slot.await;
                    acquired.borrow_mut().push(slot);
                })
                .detach();
            });
        }
        cx.run_until_parked();
        assert!(acquired.borrow().is_empty());

        held.clear();
        cx.run_until_parked();
        assert_eq!(acquired.borrow().len(), MAX_CONCURRENT_REFRESHES);
    }

    /// Background tasks run on the test thread, so a watcher that received
    /// ticks synchronously would hang this test instead of going idle.
    #[gpui::test]
    async fn idle_watchers_do_not_occupy_the_executor(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = repository();
        let state =
            cx.new(|cx| GitState::new_with_worktree_watcher(dir.path().to_path_buf(), cx));
        cx.run_until_parked();
        state.read_with(cx, |state, _| assert!(!state.is_refreshing));
    }
}
