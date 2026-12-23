//! Keeps the channels running: one that fails for a reason that may pass is started again.

use std::sync::Arc;
use std::time::Duration;

use okbot_core::{CancellationToken, Channel, ChannelError, CommandInfo, InboundSink};
use tokio::time::Instant;

/// The longest wait before a channel is started again.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// A channel that ran this long was healthy: its next failure starts the waits over.
const HEALTHY: Duration = Duration::from_secs(300);

/// The wait before the next start, after `failures` failures in a row (the first is 0).
fn wait_for(error: &ChannelError, failures: u32) -> Duration {
    let backoff = Duration::from_secs(1u64 << failures.min(6)).min(MAX_WAIT);
    match error {
        ChannelError::RateLimited {
            retry_after: Some(wait),
        } => backoff.max(*wait),
        _ => backoff,
    }
}

/// Runs `channel` until `stop`. A temporary failure (the network, the platform being down) starts it again, after
/// longer and longer waits; rejected credentials and other permanent failures end it, since only the operator can fix
/// those.
pub(crate) async fn run(
    channel: Arc<dyn Channel>,
    menu: Arc<Vec<CommandInfo>>,
    sink: Arc<dyn InboundSink>,
    stop: CancellationToken,
) {
    let id = channel.id().clone();
    let mut failures: u32 = 0;
    let mut listed = menu.is_empty();
    loop {
        if !listed {
            match channel.set_commands(&menu).await {
                Ok(()) => listed = true,
                Err(error) => {
                    tracing::warn!(channel = %id, %error, "cannot list the commands in the menu");
                }
            }
        }
        tracing::info!(channel = %id, "channel starting");
        let started = Instant::now();
        let error = match channel.run(sink.clone(), stop.clone()).await {
            Ok(()) => {
                tracing::info!(channel = %id, "channel stopped");
                return;
            }
            Err(error) => error,
        };
        if !error.is_retryable() {
            tracing::error!(channel = %id, %error, "channel failed; it stays off until okbot restarts");
            return;
        }
        if started.elapsed() >= HEALTHY {
            failures = 0;
        }
        let wait = wait_for(&error, failures);
        failures = failures.saturating_add(1);
        tracing::warn!(channel = %id, %error, ?wait, "channel failed; starting it again");
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // test code: a panic is the failure report
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use okbot_core::{
        ChannelCaps, ChannelId, InboundEvent, RenderedMessage, ReplyTarget, SentRef, SinkClosed,
        async_trait,
    };

    use super::*;

    /// Fails with each of `errors` in turn, then runs until it is stopped.
    struct Flaky {
        id: ChannelId,
        caps: ChannelCaps,
        errors: Mutex<VecDeque<ChannelError>>,
        starts: Mutex<Vec<Instant>>,
    }

    impl Flaky {
        fn new(errors: impl IntoIterator<Item = ChannelError>) -> Arc<Self> {
            Arc::new(Self {
                id: "fake:test".parse().unwrap(),
                caps: ChannelCaps::basic(),
                errors: Mutex::new(errors.into_iter().collect()),
                starts: Mutex::default(),
            })
        }

        /// Seconds between the starts.
        fn waits(&self) -> Vec<u64> {
            let starts = self.starts.lock().unwrap();
            starts.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect()
        }
    }

    #[async_trait]
    impl Channel for Flaky {
        fn id(&self) -> &ChannelId {
            &self.id
        }

        fn caps(&self) -> &ChannelCaps {
            &self.caps
        }

        async fn run(
            &self,
            _sink: Arc<dyn InboundSink>,
            shutdown: CancellationToken,
        ) -> Result<(), ChannelError> {
            self.starts.lock().unwrap().push(Instant::now());
            let next = self.errors.lock().unwrap().pop_front();
            if let Some(error) = next {
                return Err(error);
            }
            shutdown.cancelled().await;
            Ok(())
        }

        async fn send(
            &self,
            _to: &ReplyTarget,
            _message: &RenderedMessage,
        ) -> Result<SentRef, ChannelError> {
            Err(ChannelError::Unsupported("send"))
        }
    }

    struct NoSink;

    #[async_trait]
    impl InboundSink for NoSink {
        async fn deliver(&self, _event: InboundEvent) -> Result<(), SinkClosed> {
            Ok(())
        }
    }

    fn timeout() -> ChannelError {
        ChannelError::Transient("request timed out".into())
    }

    /// Runs `channel` for `secs` seconds of (paused) time; whether it had ended by itself.
    async fn run_for(channel: &Arc<Flaky>, secs: u64) -> bool {
        let stop = CancellationToken::new();
        let mut task = tokio::spawn(run(
            channel.clone(),
            Arc::default(),
            Arc::new(NoSink),
            stop.clone(),
        ));
        let ended = tokio::time::timeout(Duration::from_secs(secs), &mut task)
            .await
            .is_ok();
        stop.cancel();
        if !ended {
            task.await.unwrap();
        }
        ended
    }

    #[tokio::test(start_paused = true)]
    async fn a_temporary_failure_starts_the_channel_again_after_growing_waits() {
        let channel = Flaky::new((0..8).map(|_| timeout()));
        assert!(!run_for(&channel, 600).await);
        assert_eq!(channel.waits(), [1, 2, 4, 8, 16, 32, 60, 60]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_platform_says_how_long_to_wait() {
        let channel = Flaky::new([ChannelError::RateLimited {
            retry_after: Some(Duration::from_secs(90)),
        }]);
        assert!(!run_for(&channel, 600).await);
        assert_eq!(channel.waits(), [90]);
    }

    #[tokio::test(start_paused = true)]
    async fn rejected_credentials_and_permanent_failures_end_it() {
        for error in [
            ChannelError::Auth("401".into()),
            ChannelError::Failed("bad request".into()),
            ChannelError::Unsupported("run"),
        ] {
            let channel = Flaky::new([error]);
            assert!(run_for(&channel, 600).await);
            assert_eq!(channel.starts.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_does_not_wait_for_the_next_start() {
        let channel = Flaky::new((0..20).map(|_| timeout()));
        let before = Instant::now();
        // stopped within a 60 s wait
        assert!(!run_for(&channel, 70).await);
        assert_eq!(before.elapsed().as_secs(), 70);
    }
}
