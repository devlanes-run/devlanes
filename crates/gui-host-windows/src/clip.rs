//! The clipboard thread: viewers' text onto the Windows clipboard, and the
//! clipboard's text to viewers when the unit put it there.
//!
//! The clipboard is the machine's own, shared with the person at it, so
//! the host passes on only changes made by the unit: the clipboard's owner
//! window is the unit's, or a window of the unit was in front when it
//! changed. Text the person copies in other programs stays on the machine.
//! The thread is apart from the desktop thread because reading text that a
//! program renders on demand waits for that program, and while the lane is
//! frozen nothing is read and the viewers' newest text waits for the thaw.

use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use devlanes_gui_host::{Event, EventSink};
use devlanes_sys_windows::clipboard::Clipboard;
use devlanes_sys_windows::desktop::{self, Pump, Waker};

use crate::host::Shared;

/// How often the clipboard's sequence number is read. Viewers get clipboard
/// changes at most this late; the host core passes viewers' text on at most
/// every 200 ms anyway.
const POLL: Duration = Duration::from_millis(200);

/// What the desktop thread asks of the clipboard thread.
#[derive(Debug)]
pub(crate) enum Order {
    /// Put a viewer's text on the clipboard.
    Set(String),
    /// The lane thawed: text that waited goes on the clipboard now.
    Thawed,
}

/// The way to the clipboard thread. Dropping it ends the thread.
#[derive(Debug)]
pub(crate) struct Handle {
    orders: mpsc::Sender<Order>,
    waker: Waker,
}

impl Handle {
    /// Hands `order` to the thread.
    pub(crate) fn send(&self, order: Order) {
        if self.orders.send(order).is_ok() {
            self.waker.wake();
        }
    }
}

impl Drop for Handle {
    /// Wakes the thread, which finds the channel closed and ends.
    fn drop(&mut self) {
        let (closed, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.orders, closed));
        self.waker.wake();
    }
}

/// Starts the clipboard thread.
pub(crate) fn start(sink: EventSink, shared: Arc<Shared>) -> io::Result<Handle> {
    let (orders, inbox) = mpsc::channel();
    let (ready, up) = mpsc::channel();
    std::thread::Builder::new()
        .name("devlanes-gui-clipboard".into())
        .spawn(move || run(sink, shared, inbox, ready))?;
    let waker = up
        .recv()
        .map_err(|_| io::Error::other("the clipboard thread ended early"))??;
    Ok(Handle { orders, waker })
}

/// The thread: polls the clipboard and applies orders until the handle goes.
fn run(
    sink: EventSink,
    shared: Arc<Shared>,
    inbox: mpsc::Receiver<Order>,
    ready: mpsc::Sender<io::Result<Waker>>,
) {
    let pump = Pump::new();
    let clipboard = match Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(pump.waker()));
    // Text the clipboard held before the host started is nobody's news.
    let mut seen = Clipboard::sequence();
    let mut last: Option<String> = None;
    let mut waiting: Option<String> = None;
    loop {
        pump.wait(POLL);
        loop {
            match inbox.try_recv() {
                Ok(Order::Set(text)) => waiting = Some(text),
                Ok(Order::Thawed) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if shared.frozen() {
            continue;
        }
        if let Some(text) = waiting.take() {
            match clipboard.write_text(&text) {
                Ok(sequence) => {
                    seen = sequence;
                    last = Some(text);
                }
                Err(error) => tracing::warn!(%error, "cannot put a viewer's text on the clipboard"),
            }
        }
        let sequence = Clipboard::sequence();
        if sequence == seen {
            continue;
        }
        seen = sequence;
        if !changed_by_unit(&shared) {
            continue;
        }
        match clipboard.read_text() {
            Ok(Some(text)) if last.as_ref() != Some(&text) => {
                last = Some(text.clone());
                if sink.send(Event::Clipboard(text)).is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(error) => tracing::debug!(%error, "cannot read the clipboard"),
        }
    }
}

/// Whether the unit made the clipboard's last change: it owns the
/// clipboard, or one of its windows is in front.
fn changed_by_unit(shared: &Shared) -> bool {
    if Clipboard::owner_pid().is_some_and(|pid| shared.owns(pid)) {
        return true;
    }
    desktop::foreground()
        .and_then(desktop::root)
        .and_then(desktop::pid_of)
        .is_some_and(|pid| shared.owns(pid))
}
