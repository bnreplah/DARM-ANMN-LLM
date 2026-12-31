//! The virtual-model turns whose callers are still waiting.
//!
//! A plugin works a turn out on its own time and cannot see the caller. It
//! hands the turn's id back with every model call, so once the caller has left,
//! its running calls are stopped here and further ones are refused.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tokio::sync::watch;

static NEXT: AtomicU64 = AtomicU64::new(1);
static OPEN: Mutex<Option<HashMap<String, watch::Sender<()>>>> = Mutex::new(None);

fn open() -> MutexGuard<'static, Option<HashMap<String, watch::Sender<()>>>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A turn that is open until this is dropped.
pub(super) struct OpenTurn {
    id: String,
}

impl OpenTurn {
    pub(super) fn begin() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed).to_string();
        let (sender, _) = watch::channel(());
        open().get_or_insert_default().insert(id.clone(), sender);
        Self { id }
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for OpenTurn {
    fn drop(&mut self) {
        if let Some(turns) = open().as_mut() {
            turns.remove(&self.id);
        }
    }
}

/// Returns once the turn is over, at once if it already is.
pub(super) async fn over(id: &str) {
    let receiver = open()
        .as_ref()
        .and_then(|turns| turns.get(id))
        .map(watch::Sender::subscribe);
    if let Some(mut receiver) = receiver {
        // Nothing is ever sent: only the sender going away ends the wait.
        while receiver.changed().await.is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn a_turn_is_over_when_its_caller_has_gone() {
        let turn = OpenTurn::begin();
        let id = turn.id().to_string();
        let wait = Duration::from_millis(50);
        assert!(timeout(wait, over(&id)).await.is_err(), "still open");
        let waiting = tokio::spawn({
            let id = id.clone();
            async move { over(&id).await }
        });
        tokio::task::yield_now().await;
        drop(turn);
        timeout(wait, waiting).await.expect("told").unwrap();
        timeout(wait, over(&id)).await.expect("stays over");
    }

    #[tokio::test]
    async fn turns_do_not_end_each_other() {
        let (one, two) = (OpenTurn::begin(), OpenTurn::begin());
        assert_ne!(one.id(), two.id());
        drop(one);
        assert!(
            timeout(Duration::from_millis(50), over(two.id()))
                .await
                .is_err()
        );
    }
}
