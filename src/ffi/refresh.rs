use std::sync::Arc;

use tokio::sync::{watch, Mutex};
use tokio_util::sync::CancellationToken;

use crate::{BarkError, RefreshReport};

/// A view of Bark's refresh manager. Keeps no wallet alive. Each subscription
/// observes the latest report and generation, coalescing intervening updates.
pub struct RefreshManager {
    reports: Mutex<watch::Receiver<Option<Arc<bark::refresh::FlushReport>>>>,
    changes: Mutex<watch::Receiver<u64>>,
    stopped: CancellationToken,
}

impl RefreshManager {
    pub(crate) fn new(manager: &bark::refresh::RefreshManager) -> Self {
        Self {
            reports: Mutex::new(manager.reports()),
            changes: Mutex::new(manager.subscribe_changes()),
            stopped: CancellationToken::new(),
        }
    }

    async fn next<T: Clone>(
        receiver: &Mutex<watch::Receiver<T>>,
        stopped: &CancellationToken,
    ) -> Result<Option<T>, BarkError> {
        let mut rx = receiver
            .try_lock()
            .map_err(|_| "a refresh wait is already pending")?;
        tokio::select! {
            biased;
            _ = stopped.cancelled() => Ok(None),
            result = rx.changed() => Ok(result.ok().map(|_| rx.borrow_and_update().clone())),
        }
    }
}

#[boltffi::export]
impl RefreshManager {
    /// Wait for a new report published by automatic, conditional or shutdown flushes.
    pub async fn next_report(&self) -> Result<Option<RefreshReport>, BarkError> {
        Ok(Self::next(&self.reports, &self.stopped)
            .await?
            .flatten()
            .as_deref()
            .map(Into::into))
    }

    /// Wait for the generation to advance when the refresh inputs change.
    pub async fn next_change(&self) -> Result<Option<u64>, BarkError> {
        Self::next(&self.changes, &self.stopped).await
    }

    /// Permanently stop both waits on this subscription. The manager keeps running.
    pub fn stop(&self) {
        self.stopped.cancel();
    }
}
