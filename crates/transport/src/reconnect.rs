//! Keeps a session alive across transport failures.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::registry::ClientRegistry;
use crate::session::{Session, SessionError, SessionOptions};
use crate::transport::Transport;

/// Exponential backoff without jitter; one client per box makes jitter moot.
#[derive(Debug, Clone)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    current: Option<Duration>,
}

impl Default for Backoff {
    /// Starts at half a second, so a brief network drop recovers at once,
    /// and doubles up to 2 minutes, so a box that is off for hours costs one
    /// attempt (a new `ssh` process) every 2 minutes. Nothing else wakes a
    /// waiting link, so the cap also bounds how long a box that came back
    /// stays unreachable. [`Link::resume`] tries again at once when a
    /// person asks.
    fn default() -> Self {
        Self::new(Duration::from_millis(500), Duration::from_secs(2 * 60))
    }
}

impl Backoff {
    /// Starts at `initial`, doubling up to `max`.
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max: max.max(initial),
            current: None,
        }
    }

    /// Returns the next delay and advances.
    pub fn next_delay(&mut self) -> Duration {
        let delay = match self.current {
            None => self.initial,
            Some(current) => current.saturating_mul(2).min(self.max),
        };
        self.current = Some(delay);
        delay
    }

    /// Restarts from `initial`, after a successful connection.
    pub fn reset(&mut self) {
        self.current = None;
    }
}

/// Observable state of a [`Link`].
#[derive(Debug, Clone)]
pub enum LinkState {
    /// Attempting a connection; `attempt` counts since the last success.
    Connecting {
        /// 1-based attempt number.
        attempt: u32,
    },
    /// A session is up.
    Connected(Session),
    /// Waiting before the next attempt, or until [`Link::resume`].
    Retrying {
        /// Wait before the next attempt.
        delay: Duration,
        /// Why the previous attempt or session ended.
        error: String,
    },
    /// Waiting for a person to sign in again ([`Link::resume`]) after the
    /// transport reported [`crate::TransportError::NeedsAuth`]. Nothing is
    /// retried meanwhile, and the registry keeps the last known state.
    NeedsAuth {
        /// Why the attempt needed a person.
        error: String,
    },
    /// Waiting for a person to pair this client with the box again
    /// ([`Link::resume`], with a new code) because the box serves only paired
    /// clients and accepted no token or code ([`SessionError::is_needs_pairing`]).
    /// Nothing is retried meanwhile. The registry keeps the last known state
    /// when the client sent no token, and is empty when the box refused it.
    NeedsPairing {
        /// What the box said.
        error: String,
        /// Why the box asked for pairing, also when it then refused a code.
        reason: crate::PairingReason,
        /// The box refused a code the attempt sent; false when nobody gave one.
        refused: bool,
        /// When the box takes codes again, after too many wrong ones: a time,
        /// so a wait shown later is still right.
        retry_at: Option<std::time::SystemTime>,
    },
    /// Stopped because retrying cannot help, such as a protocol mismatch. A
    /// link from [`Link::spawn_once`] also stops here when its attempt fails.
    Failed {
        /// The failure that stopped the link.
        error: String,
    },
    /// Stopped by [`Link::shutdown`] or drop.
    Stopped,
}

/// Why [`Link::connected`] gave up.
#[derive(Debug, Clone, thiserror::Error)]
pub enum LinkError {
    /// A permanent failure stopped the link.
    #[error("{0}")]
    Failed(String),
    /// The link was shut down.
    #[error("link stopped")]
    Stopped,
}

/// A supervised connection to one box with reconnect and backoff.
///
/// The registry is shared across sessions: it keeps the last known state while
/// disconnected, so local listeners can stay bound, and each new session's
/// snapshot replaces it. A box that refuses the client's token empties it.
pub struct Link {
    state: watch::Receiver<LinkState>,
    /// The supervisor's sender, so [`Link::resume`] can leave
    /// [`LinkState::NeedsAuth`] itself, before the supervisor wakes up. Weak,
    /// so the sender still drops when the supervisor ends and receivers see
    /// the channel close.
    state_tx: Weak<watch::Sender<LinkState>>,
    registry: ClientRegistry,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
    /// Set while a failed attempt ends the link instead of being retried.
    once: Arc<AtomicBool>,
}

impl Link {
    /// Starts connecting in the background.
    pub fn spawn(transport: Arc<dyn Transport>, options: SessionOptions, backoff: Backoff) -> Self {
        Self::start(transport, options, backoff, false)
    }

    /// [`Link::spawn`] for a link that makes one attempt. An attempt that
    /// fails before the first connection ends the link in
    /// [`LinkState::Failed`] with its error. A sign-in or pairing still parks
    /// it. The first connection turns this off, and the link then retries
    /// like any other. [`Link::keep_retrying`] turns it off sooner.
    pub fn spawn_once(
        transport: Arc<dyn Transport>,
        options: SessionOptions,
        backoff: Backoff,
    ) -> Self {
        Self::start(transport, options, backoff, true)
    }

    /// Starts the supervisor, which makes one attempt when `once` is set.
    fn start(
        transport: Arc<dyn Transport>,
        options: SessionOptions,
        backoff: Backoff,
        once: bool,
    ) -> Self {
        let (state_tx, state) = watch::channel(LinkState::Connecting { attempt: 1 });
        let state_tx = Arc::new(state_tx);
        let weak = Arc::downgrade(&state_tx);
        let cancel = CancellationToken::new();
        let registry = options.registry.clone();
        let once = Arc::new(AtomicBool::new(once));
        let task = tokio::spawn(supervise(
            transport,
            options,
            backoff,
            state_tx,
            cancel.clone(),
            once.clone(),
        ));
        Self {
            state,
            state_tx: weak,
            registry,
            cancel,
            task: Some(task),
            once,
        }
    }

    /// Makes a link from [`Link::spawn_once`] retry failed attempts like any
    /// other link. The supervisor decides under the state's lock, so a
    /// failure either comes before this and has ended the link already, or
    /// comes after and is retried.
    pub fn keep_retrying(&self) {
        let Some(state_tx) = self.state_tx.upgrade() else {
            return;
        };
        state_tx.send_if_modified(|_| {
            self.once.store(false, Ordering::SeqCst);
            false
        });
    }

    /// Subscribes to state changes.
    pub fn state(&self) -> watch::Receiver<LinkState> {
        self.state.clone()
    }

    /// Makes a link waiting in [`LinkState::NeedsAuth`],
    /// [`LinkState::NeedsPairing`] or [`LinkState::Retrying`] try again now,
    /// with a fresh backoff. The state is [`LinkState::Connecting`] when this
    /// returns true; false means the link was not waiting or has stopped.
    pub fn resume(&self) -> bool {
        let Some(state_tx) = self.state_tx.upgrade() else {
            return false;
        };
        state_tx.send_if_modified(|state| {
            if waits_for_person(state) || matches!(state, LinkState::Retrying { .. }) {
                *state = LinkState::Connecting { attempt: 1 };
                true
            } else {
                false
            }
        })
    }

    /// Registry state shared by every session of this link.
    pub fn registry(&self) -> &ClientRegistry {
        &self.registry
    }

    /// The current session, if connected.
    pub fn session(&self) -> Option<Session> {
        match &*self.state.borrow() {
            LinkState::Connected(session) if session.end().is_none() => Some(session.clone()),
            _ => None,
        }
    }

    /// Waits for a live session, or for the link to stop. A link waiting for
    /// a sign-in or pairing keeps this waiting until it is resumed.
    pub async fn connected(&self) -> Result<Session, LinkError> {
        let mut state = self.state.clone();
        loop {
            match &*state.borrow_and_update() {
                LinkState::Connected(session) if session.end().is_none() => {
                    return Ok(session.clone());
                }
                LinkState::Failed { error } => return Err(LinkError::Failed(error.clone())),
                LinkState::Stopped => return Err(LinkError::Stopped),
                _ => {}
            }
            if state.changed().await.is_err() {
                return Err(LinkError::Stopped);
            }
        }
    }

    /// Stops reconnecting, closes the session and waits for the supervisor.
    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Whether `state` waits for a person: a sign-in or pairing.
fn waits_for_person(state: &LinkState) -> bool {
    matches!(
        state,
        LinkState::NeedsAuth { .. } | LinkState::NeedsPairing { .. }
    )
}

/// Connect, wait for the session to end, back off, repeat. A failure that
/// needs a person parks the link in [`LinkState::NeedsAuth`] or
/// [`LinkState::NeedsPairing`] until [`Link::resume`] moves it on, which
/// also ends a backoff wait early. While `once` is set, a failed attempt
/// ends the link in [`LinkState::Failed`] instead of being retried.
async fn supervise(
    transport: Arc<dyn Transport>,
    options: SessionOptions,
    mut backoff: Backoff,
    state: Arc<watch::Sender<LinkState>>,
    cancel: CancellationToken,
    once: Arc<AtomicBool>,
) {
    let mut attempt = 0u32;
    loop {
        attempt = attempt.saturating_add(1);
        state.send_replace(LinkState::Connecting { attempt });
        let connecting = async {
            let connection = transport.connect().await?;
            Session::establish(connection, options.clone()).await
        };
        // A transport that hangs (a stuck ssh, a dead network path) must not
        // stall the link forever; the attempt fails and the backoff continues.
        let limited = async {
            tokio::time::timeout(options.connect_timeout, connecting)
                .await
                .unwrap_or(Err(SessionError::ConnectTimeout))
        };
        let result: Result<Session, SessionError> = tokio::select! {
            result = limited => result,
            () = cancel.cancelled() => break,
        };
        let error = match result {
            Ok(session) => {
                once.store(false, Ordering::SeqCst);
                backoff.reset();
                attempt = 0;
                state.send_replace(LinkState::Connected(session.clone()));
                let end = tokio::select! {
                    end = session.closed() => end,
                    () = cancel.cancelled() => {
                        session.close();
                        break;
                    }
                };
                end.to_string()
            }
            Err(error) if error.is_permanent() => {
                state.send_replace(LinkState::Failed {
                    error: error.to_string(),
                });
                return;
            }
            Err(error) if error.is_needs_auth() || error.is_needs_pairing() => {
                let waiting = if error.is_needs_pairing() {
                    tracing::debug!("waiting for pairing: {error}");
                    let (reason, retry_after) = match &error {
                        SessionError::PairingRefused {
                            retry_after,
                            reason,
                            ..
                        } => (*reason, *retry_after),
                        SessionError::NeedsPairing(reason) => (*reason, None),
                        _ => (crate::PairingReason::Missing, None),
                    };
                    LinkState::NeedsPairing {
                        error: error.to_string(),
                        reason,
                        refused: matches!(error, SessionError::PairingRefused { .. }),
                        retry_at: retry_after
                            .and_then(|wait| std::time::SystemTime::now().checked_add(wait)),
                    }
                } else {
                    tracing::debug!("waiting for sign-in: {error}");
                    LinkState::NeedsAuth {
                        error: error.to_string(),
                    }
                };
                state.send_replace(waiting);
                let mut resumed = state.subscribe();
                // This task holds the only sender, so the wait cannot fail.
                tokio::select! {
                    _ = resumed.wait_for(|current| !waits_for_person(current)) => {}
                    () = cancel.cancelled() => break,
                }
                backoff.reset();
                attempt = 0;
                continue;
            }
            Err(error) => {
                let error = error.to_string();
                // Under the state's lock, as `Link::keep_retrying` clears it.
                let stopped = state.send_if_modified(|current| {
                    if !once.load(Ordering::SeqCst) {
                        return false;
                    }
                    *current = LinkState::Failed {
                        error: error.clone(),
                    };
                    true
                });
                if stopped {
                    return;
                }
                error
            }
        };
        let delay = backoff.next_delay();
        tracing::debug!("reconnecting in {delay:?}: {error}");
        state.send_replace(LinkState::Retrying { delay, error });
        let mut resumed = state.subscribe();
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            _ = resumed.wait_for(|current| !matches!(current, LinkState::Retrying { .. })) => {
                backoff.reset();
                attempt = 0;
            }
            () = cancel.cancelled() => break,
        }
    }
    state.send_replace(LinkState::Stopped);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transport whose connect never finishes, like an ssh stuck on the network.
    struct Hanging;

    #[async_trait::async_trait]
    impl Transport for Hanging {
        async fn connect(&self) -> Result<crate::BoxConnection, crate::TransportError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn a_hanging_connect_is_retried() -> Result<(), Box<dyn std::error::Error>> {
        let mut options = SessionOptions::new("client");
        options.connect_timeout = Duration::from_millis(100);
        let link = Link::spawn(
            Arc::new(Hanging),
            options,
            Backoff::new(Duration::from_millis(10), Duration::from_millis(10)),
        );
        let mut state = link.state();
        let retried = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let LinkState::Retrying { error, .. } = &*state.borrow_and_update() {
                    return error.clone();
                }
                if state.changed().await.is_err() {
                    return String::new();
                }
            }
        })
        .await?;
        assert!(retried.contains("timed out"), "{retried}");
        link.shutdown().await;
        Ok(())
    }

    /// A transport whose every attempt needs a person to sign in, counting attempts.
    #[derive(Default)]
    struct SignInRequired {
        attempts: std::sync::atomic::AtomicU32,
    }

    #[async_trait::async_trait]
    impl Transport for SignInRequired {
        async fn connect(&self) -> Result<crate::BoxConnection, crate::TransportError> {
            self.attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(crate::TransportError::needs_auth(
                "Permission denied (publickey)",
            ))
        }
    }

    /// Waits until the link reports [`LinkState::NeedsAuth`] and returns its error.
    async fn needs_auth(state: &mut watch::Receiver<LinkState>) -> String {
        loop {
            if let LinkState::NeedsAuth { error } = &*state.borrow_and_update() {
                return error.clone();
            }
            if state.changed().await.is_err() {
                return String::new();
            }
        }
    }

    /// A failure that needs a person parks the link without retrying until
    /// `resume`, which tries once more; `resume` does nothing otherwise.
    #[tokio::test]
    async fn needing_sign_in_waits_for_resume() -> Result<(), Box<dyn std::error::Error>> {
        let transport = Arc::new(SignInRequired::default());
        let link = Link::spawn(
            transport.clone(),
            SessionOptions::new("client"),
            Backoff::new(Duration::from_millis(10), Duration::from_millis(10)),
        );
        let mut state = link.state();
        let attempts = || transport.attempts.load(std::sync::atomic::Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(5), async {
            let error = needs_auth(&mut state).await;
            assert!(error.contains("Permission denied"), "{error}");
            // Twenty backoff periods: a retrying link would have tried again.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(attempts(), 1);
            assert!(matches!(*state.borrow(), LinkState::NeedsAuth { .. }));

            assert!(link.resume());
            assert!(matches!(
                *link.state().borrow(),
                LinkState::Connecting { .. }
            ));
            state.borrow_and_update();
            needs_auth(&mut state).await;
            assert_eq!(attempts(), 2);
        })
        .await?;
        link.shutdown().await;
        let connecting = Link::spawn(
            Arc::new(Hanging),
            SessionOptions::new("client"),
            Backoff::default(),
        );
        assert!(
            !connecting.resume(),
            "a link that is not waiting is not resumed"
        );
        connecting.shutdown().await;
        Ok(())
    }

    /// A link to a box that pairs nobody without a code parks in
    /// `NeedsPairing` with the box's reason, without retrying, and `resume`
    /// tries once more. It keeps its registry when it sent no token, and
    /// drops it when the box refused the token.
    #[tokio::test]
    async fn needing_pairing_waits_for_resume() -> Result<(), Box<dyn std::error::Error>> {
        use crate::PairingReason;
        for reason in [
            PairingReason::Missing,
            PairingReason::Invalid,
            PairingReason::Revoked,
        ] {
            let lanes = needing_pairing(reason).await?;
            assert_eq!(
                lanes,
                usize::from(reason == PairingReason::Missing),
                "{reason:?}"
            );
        }
        Ok(())
    }

    /// Runs [`needing_pairing_waits_for_resume`] for a box that answers
    /// `reason`, and returns how many lanes the registry kept.
    async fn needing_pairing(
        reason: crate::PairingReason,
    ) -> Result<usize, Box<dyn std::error::Error>> {
        struct Unpaired(crate::PairingReason);

        #[async_trait::async_trait]
        impl crate::PairingGate for Unpaired {
            async fn check(
                &self,
                _: &crate::ClientInfo,
                _: Option<&str>,
            ) -> Result<crate::PairingCheck, crate::BoxError> {
                Ok(crate::PairingCheck::Required(self.0))
            }

            async fn claim(
                &self,
                _: &crate::ClientInfo,
                _: &str,
            ) -> Result<crate::PairingClaim, crate::BoxError> {
                Err("not asked".into())
            }
        }

        let (transport, mut listener) = crate::memory::memory_transport();
        let accepted = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counted = accepted.clone();
        let acceptor = tokio::spawn(async move {
            while let Some(stream) = listener.accept().await {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let services = crate::BoxServices {
                    registry: Arc::new(crate::SharedRegistry::new(
                        crate::RegistrySnapshot::default(),
                        4,
                    )),
                    dialer: Arc::new(crate::LoopbackDialer),
                    sync: Arc::new(crate::NoSync),
                    pairing: Arc::new(Unpaired(reason)),
                };
                tokio::spawn(crate::serve(
                    stream,
                    services,
                    crate::ServeOptions::new("box"),
                ));
            }
        });
        let options = SessionOptions::new("client");
        // What an earlier session of the link mirrored.
        options.registry.replace(crate::RegistrySnapshot {
            lanes: vec![crate::LaneInfo {
                key: crate::LaneKey {
                    project: "app".into(),
                    lane: "main".into(),
                },
                index: 0,
                domain: None,
            }],
            units: Vec::new(),
        });
        let link = Link::spawn(
            Arc::new(transport),
            options,
            Backoff::new(Duration::from_millis(10), Duration::from_millis(10)),
        );
        let mut state = link.state();
        let attempts = || accepted.load(std::sync::atomic::Ordering::SeqCst);
        let parked = |state: &LinkState| matches!(state, LinkState::NeedsPairing { .. });
        tokio::time::timeout(Duration::from_secs(5), async {
            let (error, parked_for) = match &*state.wait_for(parked).await? {
                LinkState::NeedsPairing { error, reason, .. } => (error.clone(), Some(*reason)),
                _ => (String::new(), None),
            };
            assert!(error.contains("devlanes daemon pair"), "{error}");
            assert_eq!(parked_for, Some(reason));
            // Twenty backoff periods: a retrying link would have tried again.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(attempts(), 1);
            assert!(link.resume());
            state.borrow_and_update();
            state.wait_for(parked).await?;
            assert_eq!(attempts(), 2);
            Ok::<_, watch::error::RecvError>(())
        })
        .await??;
        let lanes = link.registry().current().lanes().count();
        link.shutdown().await;
        acceptor.abort();
        Ok(lanes)
    }

    /// A transport whose every attempt fails as an unreachable box does,
    /// counting attempts.
    #[derive(Default)]
    struct Unreachable {
        attempts: std::sync::atomic::AtomicU32,
    }

    #[async_trait::async_trait]
    impl Transport for Unreachable {
        async fn connect(&self) -> Result<crate::BoxConnection, crate::TransportError> {
            self.attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(crate::TransportError::transient("connection timed out"))
        }
    }

    /// `resume` ends a backoff wait early: a link due to retry in an hour
    /// tries again at once, then waits again.
    #[tokio::test]
    async fn resume_cuts_a_backoff_wait_short() -> Result<(), Box<dyn std::error::Error>> {
        let transport = Arc::new(Unreachable::default());
        let hour = Duration::from_secs(60 * 60);
        let link = Link::spawn(
            transport.clone(),
            SessionOptions::new("client"),
            Backoff::new(hour, hour),
        );
        let mut state = link.state();
        let retrying = |state: &LinkState| matches!(state, LinkState::Retrying { .. });
        tokio::time::timeout(Duration::from_secs(5), async {
            state.wait_for(retrying).await?;
            assert!(link.resume());
            state.borrow_and_update();
            state.wait_for(retrying).await?;
            Ok::<_, watch::error::RecvError>(())
        })
        .await??;
        assert_eq!(
            transport.attempts.load(std::sync::atomic::Ordering::SeqCst),
            2
        );
        link.shutdown().await;
        Ok(())
    }

    /// A transport whose every attempt fails for good.
    struct Refused;

    #[async_trait::async_trait]
    impl Transport for Refused {
        async fn connect(&self) -> Result<crate::BoxConnection, crate::TransportError> {
            Err(crate::TransportError::permanent(
                "devlanes is not installed",
            ))
        }
    }

    /// When the supervisor ends on its own, receivers see the channel close
    /// although the [`Link`] is still alive, and `resume` does nothing.
    #[tokio::test]
    async fn a_failed_link_closes_its_state() -> Result<(), Box<dyn std::error::Error>> {
        let link = Link::spawn(
            Arc::new(Refused),
            SessionOptions::new("client"),
            Backoff::default(),
        );
        let mut state = link.state();
        tokio::time::timeout(Duration::from_secs(5), async {
            while state.changed().await.is_ok() {}
        })
        .await?;
        assert!(matches!(*state.borrow(), LinkState::Failed { .. }));
        assert!(!link.resume());
        link.shutdown().await;
        Ok(())
    }

    /// A transport that connects over `memory` on its first attempt and then
    /// fails as an unreachable box does, counting attempts. An attempt waits
    /// for `go` first when one is set.
    struct OnceThenGone {
        memory: crate::memory::MemoryTransport,
        attempts: std::sync::atomic::AtomicU32,
        connects: bool,
        go: Option<Arc<tokio::sync::Notify>>,
    }

    #[async_trait::async_trait]
    impl Transport for OnceThenGone {
        async fn connect(&self) -> Result<crate::BoxConnection, crate::TransportError> {
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
            if let Some(go) = &self.go {
                go.notified().await;
            }
            if self.connects && attempt == 0 {
                return self.memory.connect().await;
            }
            Err(crate::TransportError::transient("connection timed out"))
        }
    }

    /// Serves every connection `listener` accepts as a box until the
    /// returned task is aborted, which ends them.
    fn serve_box(mut listener: crate::memory::MemoryListener) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut served = tokio::task::JoinSet::new();
            while let Some(stream) = listener.accept().await {
                let services = crate::BoxServices {
                    registry: Arc::new(crate::SharedRegistry::new(
                        crate::RegistrySnapshot::default(),
                        4,
                    )),
                    dialer: Arc::new(crate::LoopbackDialer),
                    sync: Arc::new(crate::NoSync),
                    pairing: Arc::new(crate::NoPairing),
                };
                served.spawn(crate::serve(
                    stream,
                    services,
                    crate::ServeOptions::new("box"),
                ));
            }
        })
    }

    /// A link that makes one attempt ends `Failed` with the error of a first
    /// attempt that fails, and makes no other. One that connected first
    /// retries when the session drops. `keep_retrying` during the attempt
    /// makes its failure a retry. A sign-in parks it without failing.
    #[tokio::test]
    async fn a_link_that_makes_one_attempt() -> Result<(), Box<dyn std::error::Error>> {
        let short = Backoff::new(Duration::from_millis(10), Duration::from_millis(10));
        let gone = |connects: bool, go: Option<Arc<tokio::sync::Notify>>| {
            let (memory, listener) = crate::memory::memory_transport();
            let transport = Arc::new(OnceThenGone {
                memory,
                attempts: std::sync::atomic::AtomicU32::new(0),
                connects,
                go,
            });
            (transport, listener)
        };
        let retrying = |state: &LinkState| matches!(state, LinkState::Retrying { .. });
        tokio::time::timeout(Duration::from_secs(10), async {
            let (failing, _listener) = gone(false, None);
            let link = Link::spawn_once(failing.clone(), SessionOptions::new("c"), short.clone());
            let mut state = link.state();
            while state.changed().await.is_ok() {}
            let ended = match &*state.borrow() {
                LinkState::Failed { error } => error.clone(),
                other => format!("{other:?}"),
            };
            assert!(ended.contains("connection timed out"), "{ended}");
            assert_eq!(failing.attempts.load(Ordering::SeqCst), 1);

            let (connecting, listener) = gone(true, None);
            let serving = serve_box(listener);
            let link =
                Link::spawn_once(connecting.clone(), SessionOptions::new("c"), short.clone());
            link.connected().await?;
            serving.abort();
            // Retrying once after the session ended, then after an attempt.
            let mut state = link.state();
            let again = || connecting.attempts.load(Ordering::SeqCst) >= 2;
            while !(again() && retrying(&state.borrow_and_update())) {
                state.changed().await?;
            }

            let go = Arc::new(tokio::sync::Notify::new());
            let (held, _listener) = gone(false, Some(go.clone()));
            let link = Link::spawn_once(held.clone(), SessionOptions::new("c"), short.clone());
            while held.attempts.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
            link.keep_retrying();
            go.notify_one();
            link.state().wait_for(retrying).await?;

            let signing = Arc::new(SignInRequired::default());
            let link = Link::spawn_once(signing.clone(), SessionOptions::new("c"), short.clone());
            let mut state = link.state();
            needs_auth(&mut state).await;
            assert!(link.resume());
            state.borrow_and_update();
            needs_auth(&mut state).await;
            assert_eq!(signing.attempts.load(Ordering::SeqCst), 2);
            Ok::<_, Box<dyn std::error::Error>>(())
        })
        .await??;
        Ok(())
    }

    #[test]
    fn backoff_doubles_to_cap_and_resets() {
        let mut backoff = Backoff::new(Duration::from_millis(100), Duration::from_millis(350));
        let delays: Vec<_> = (0..4).map(|_| backoff.next_delay().as_millis()).collect();
        assert_eq!(delays, [100, 200, 350, 350]);
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(100));
    }
}
