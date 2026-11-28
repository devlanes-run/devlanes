//! Moving clipboard text through pipes, off the compositor's thread: a
//! client writes its selection only once the loop dispatched the request,
//! and reads ours at its own pace.
//!
//! Both ends are non-blocking and given [`DEADLINE`] in all, so a client
//! that never closes its end or stops reading ends the thread, not the host.
//! The reading thread hands the text back through the loop's channel and
//! holds nothing of the host's: when the compositor's thread ends, its
//! channel goes and the text with it.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use devlanes_gui_proto::MAX_CLIPBOARD;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::OFlags;
use rustix::io::Errno;
use smithay::reexports::calloop::channel::Sender;

/// The text types offered and asked for: the UTF-8 ones only, under the
/// names Wayland and X11 use. Plain `text/plain`, `TEXT` and `STRING` may be
/// another encoding (Latin-1 for `STRING`), so they are neither offered nor
/// read.
pub(crate) const TEXT_TYPES: [&str; 2] = ["text/plain;charset=utf-8", "UTF8_STRING"];

/// The longest a transfer takes before its thread gives up and closes its end.
pub(crate) const DEADLINE: Duration = Duration::from_secs(5);

/// What the seat's selection is when the compositor set it.
#[derive(Debug, Clone)]
pub(crate) enum Selection {
    /// Text a viewer sent.
    Host(Arc<str>),
    /// An X11 app's, which Xwayland's window manager serves.
    X11,
}

/// The text type to ask for among `offered`, if any is UTF-8 text.
pub(crate) fn text_type(offered: &[String]) -> Option<String> {
    TEXT_TYPES
        .iter()
        .find(|wanted| offered.iter().any(|mime| mime == *wanted))
        .map(|mime| (*mime).to_owned())
}

/// A non-blocking pipe: the write end for whoever has the text, the read
/// end for [`report`].
pub(crate) fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (reader, writer) = std::io::pipe()?;
    let reader = OwnedFd::from(reader);
    rustix::fs::fcntl_setfl(&reader, OFlags::NONBLOCK)?;
    Ok((writer.into(), reader))
}

/// Reads the text from `reader` on a thread of its own and sends it to the
/// loop through `to`, unless the writer took longer than [`DEADLINE`] or
/// wrote more than [`MAX_CLIPBOARD`] bytes.
pub(crate) fn report(reader: OwnedFd, to: Sender<String>) {
    let spawned = std::thread::Builder::new()
        .name("devlanes-gui-clipboard".into())
        .spawn(move || match read_all(&reader, DEADLINE) {
            Ok(bytes) => {
                // A loop that ended needs nothing more.
                let _ = to.send(String::from_utf8_lossy(&bytes).into_owned());
            }
            Err(why) => tracing::info!("an app's clipboard text was not read: {why}"),
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "cannot start a thread for the clipboard");
    }
}

/// Writes `text` into `fd` and closes it, on a thread of its own, giving up
/// after [`DEADLINE`].
pub(crate) fn write_from(text: Arc<str>, fd: OwnedFd) {
    let spawned = std::thread::Builder::new()
        .name("devlanes-gui-clipboard".into())
        .spawn(move || {
            if let Err(why) = write_all(&fd, text.as_bytes(), DEADLINE) {
                tracing::debug!("an app did not read the clipboard: {why}");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "cannot start a thread for the clipboard");
    }
}

/// Everything until the writer closes its end, within `deadline` and
/// [`MAX_CLIPBOARD`] bytes.
pub(crate) fn read_all(fd: &OwnedFd, deadline: Duration) -> Result<Vec<u8>, String> {
    let end = Instant::now() + deadline;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        wait(fd, PollFlags::IN, end)?;
        match rustix::io::read(fd, &mut chunk) {
            Ok(0) => return Ok(bytes),
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.len() > MAX_CLIPBOARD {
                    return Err("the text is over 4 MiB".into());
                }
            }
            Err(Errno::AGAIN | Errno::INTR) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Writes all of `bytes`, within `deadline`.
pub(crate) fn write_all(fd: &OwnedFd, mut bytes: &[u8], deadline: Duration) -> Result<(), String> {
    rustix::fs::fcntl_setfl(fd, OFlags::NONBLOCK).map_err(|error| error.to_string())?;
    let end = Instant::now() + deadline;
    while !bytes.is_empty() {
        wait(fd, PollFlags::OUT, end)?;
        match rustix::io::write(fd, bytes) {
            Ok(written) => bytes = &bytes[written..],
            Err(Errno::AGAIN | Errno::INTR) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

/// Waits until `fd` is ready for `flags` or `end` passed.
fn wait(fd: &OwnedFd, flags: PollFlags, end: Instant) -> Result<(), String> {
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err("it took longer than 5 seconds".into());
    }
    let timeout = rustix::time::Timespec::try_from(left).map_err(|error| error.to_string())?;
    let borrowed = fd.as_fd();
    let mut fds = [PollFd::new(&borrowed, flags)];
    match poll(&mut fds, Some(&timeout)) {
        Ok(0) => Err("it took longer than 5 seconds".into()),
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer that never closes its end ends the read at the deadline, and
    /// a reader that never reads ends the write at the deadline, so neither
    /// thread outlives a stuck app.
    #[test]
    fn stuck_peers_end_at_the_deadline() {
        let (writer, reader) = pipe().expect("a pipe");
        let started = Instant::now();
        assert!(read_all(&reader, Duration::from_millis(200)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(writer);

        let (writer, _reader) = pipe().expect("a pipe");
        // More than a pipe buffer holds.
        let text = vec![b'a'; 1 << 20];
        let started = Instant::now();
        assert!(write_all(&writer, &text, Duration::from_millis(200)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// Text that is written and closed in time arrives whole.
    #[test]
    fn text_arrives_whole() {
        let (writer, reader) = pipe().expect("a pipe");
        let text = "acme é".repeat(20_000);
        let sent = text.clone();
        let thread = std::thread::spawn(move || write_all(&writer, sent.as_bytes(), DEADLINE));
        let got = read_all(&reader, DEADLINE).expect("reads");
        assert_eq!(thread.join().expect("joins"), Ok(()));
        assert_eq!(String::from_utf8(got).expect("utf-8"), text);
    }
}
