//! Ruleset refresh with a retry schedule for failed fetches.

use std::sync::Arc;

use tokio::time::Instant;

use crate::backoff::Backoff;
use crate::provider::FlapsProviderConfig;
use crate::shared::ProviderShared;
use crate::sync::fetch_and_store;

/// Fetches the ruleset and remembers when a failed fetch is due for a retry.
///
/// A notification announces a change only once. Without a retry, a fetch that
/// fails right after it would leave the previous ruleset in service until the
/// next poll, minutes later.
pub(crate) struct RulesetRefresher<'a> {
    client: &'a reqwest::Client,
    config: &'a FlapsProviderConfig,
    shared: &'a Arc<ProviderShared>,
    backoff: Backoff,
    retry_at: Option<Instant>,
}

impl<'a> RulesetRefresher<'a> {
    /// Creates a refresher with no retry scheduled.
    pub(crate) fn new(
        client: &'a reqwest::Client,
        config: &'a FlapsProviderConfig,
        shared: &'a Arc<ProviderShared>,
    ) -> Self {
        Self {
            client,
            config,
            shared,
            backoff: Backoff::new(config.backoff_base, config.backoff_max),
            retry_at: None,
        }
    }

    /// Fetches the ruleset now. A failure schedules a retry, a success cancels
    /// any scheduled one.
    pub(crate) async fn refresh(&mut self) {
        let is_synced = fetch_and_store(
            self.client,
            &self.config.base_url,
            &self.config.sdk_key,
            self.shared,
            self.config.snapshot_path.as_deref(),
        )
        .await;

        self.retry_at = if is_synced {
            self.backoff.reset();
            None
        } else {
            Some(Instant::now() + self.backoff.next_delay())
        };
    }

    /// Resolves when a retry is due; never resolves while none is scheduled.
    ///
    /// Cancel safe: the schedule only changes in [`Self::refresh`]. The future
    /// borrows nothing from `self`, which is not `Sync`.
    pub(crate) fn retry_due(&self) -> impl Future<Output = ()> + Send + use<> {
        let retry_at = self.retry_at;
        async move {
            match retry_at {
                Some(retry_at) => tokio::time::sleep_until(retry_at).await,
                None => std::future::pending().await,
            }
        }
    }
}
