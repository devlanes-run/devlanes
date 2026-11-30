//! The host core's waits on a high-resolution timer: Windows wakes the
//! async runtime on its 15.6 ms tick, so a wait for the next encode a few
//! milliseconds away would end up to a tick late, past the frame pacer's
//! slack. One thread waits on the timer for the latest deadline asked for.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use devlanes_gui_host::Wait;
use devlanes_sys_windows::timer::HighResolutionTimer;
use tokio::sync::oneshot;

/// The latest deadline and who waits for it.
type Pending = Option<(Instant, oneshot::Sender<()>)>;

/// What the waiting thread shares.
struct Shared {
    timer: HighResolutionTimer,
    /// Set and read under this lock, with the timer set under it too, so the
    /// timer always stands for the latest deadline.
    pending: Mutex<Pending>,
    stop: AtomicBool,
    /// The thread ended on an error; the runtime's timer takes over.
    broken: AtomicBool,
}

/// Waits until a deadline on a thread of its own; dropping it ends the
/// thread.
pub(crate) struct Timer(Arc<Shared>);

impl Timer {
    /// Starts the waiting thread.
    pub(crate) fn start() -> io::Result<Self> {
        let shared = Arc::new(Shared {
            timer: HighResolutionTimer::new()?,
            pending: Mutex::new(None),
            stop: AtomicBool::new(false),
            broken: AtomicBool::new(false),
        });
        let thread = shared.clone();
        std::thread::Builder::new()
            .name("devlanes-gui-timer".into())
            .spawn(move || run(&thread))?;
        Ok(Self(shared))
    }

    /// A wait until `at`, which replaces any earlier one: the host core
    /// waits for one deadline at a time. `None` once the thread ended on an
    /// error.
    pub(crate) fn wait_until(&self, at: Instant) -> Option<Wait> {
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self
                .0
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.0.broken.load(Ordering::SeqCst) {
                return None;
            }
            *pending = Some((at, tx));
            // Wakes the thread, which sets the timer for the new deadline.
            let _ = self.0.timer.set(std::time::Duration::ZERO);
        }
        // A wait whose thread ended resolves too, early, and the host core
        // asks again.
        Some(Box::pin(async move {
            let _ = rx.await;
        }))
    }
}

impl Drop for Timer {
    /// Ends the thread.
    fn drop(&mut self) {
        let _pending = self
            .0
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.0.stop.store(true, Ordering::SeqCst);
        let _ = self.0.timer.set(std::time::Duration::ZERO);
    }
}

/// The thread: [`wait`] until it is stopped or fails; on a failure the
/// runtime's timer takes over.
fn run(shared: &Shared) {
    if let Err(error) = wait(shared) {
        tracing::warn!(%error, "the host's timer failed; using the runtime's");
        let mut pending = shared
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        shared.broken.store(true, Ordering::SeqCst);
        // Its waiter wakes and asks again.
        *pending = None;
    }
}

/// Answers the deadline once due, else sets the timer for it, and waits.
fn wait(shared: &Shared) -> io::Result<()> {
    loop {
        {
            let mut pending = shared
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if shared.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            if pending.as_ref().is_some_and(|(_, tx)| tx.is_closed()) {
                *pending = None;
            }
            if let Some((at, _)) = pending.as_ref() {
                let left = at.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    if let Some((_, tx)) = pending.take() {
                        let _ = tx.send(());
                    }
                    continue;
                }
                shared.timer.set(left)?;
            }
        }
        shared.timer.wait()?;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A wait ends at its deadline, a later wait replaces an earlier one,
    /// and the replaced one ends too.
    #[tokio::test]
    async fn waits_end_at_their_deadline() {
        let timer = Timer::start().expect("a timer");
        let at = Instant::now() + Duration::from_millis(5);
        timer.wait_until(at).expect("a wait").await;
        assert!(Instant::now() >= at);
        let first = timer
            .wait_until(Instant::now() + Duration::from_secs(60))
            .expect("a wait");
        let soon = Instant::now() + Duration::from_millis(3);
        let second = timer.wait_until(soon).expect("a wait");
        tokio::time::timeout(Duration::from_secs(5), first)
            .await
            .expect("the replaced wait ends");
        tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("the new wait ends");
        assert!(Instant::now() >= soon);
    }
}
