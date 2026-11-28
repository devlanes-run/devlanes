//! Moving clipboard text through pipes, off the compositor's thread: a
//! client writes its selection only once the loop dispatched the request,
//! and reads ours at its own pace.

use std::io::{PipeReader, Read, Write};
use std::os::fd::OwnedFd;
use std::sync::Arc;

use devlanes_gui_host::{Event, EventSink};
use devlanes_gui_proto::MAX_CLIPBOARD;

/// The text types offered and asked for, most precise first. The last two
/// are the X11 names Xwayland's bridge uses.
pub(crate) const TEXT_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "TEXT",
    "STRING",
];

/// What the seat's selection is when the compositor set it.
#[derive(Debug, Clone)]
pub(crate) enum Selection {
    /// Text a viewer sent.
    Host(Arc<str>),
    /// An X11 app's, which Xwayland's window manager serves.
    X11,
}

/// The text type to ask for among `offered`, if any is text.
pub(crate) fn text_type(offered: &[String]) -> Option<String> {
    TEXT_TYPES
        .iter()
        .find(|wanted| offered.iter().any(|mime| mime == *wanted))
        .map(|mime| (*mime).to_owned())
}

/// A pipe: the write end for whoever has the text, the read end for
/// [`report`].
pub(crate) fn pipe() -> std::io::Result<(OwnedFd, PipeReader)> {
    let (reader, writer) = std::io::pipe()?;
    Ok((writer.into(), reader))
}

/// Reports the text read from `reader` as the app's clipboard, at most
/// [`MAX_CLIPBOARD`] bytes, on a thread of its own.
pub(crate) fn report(mut reader: PipeReader, sink: EventSink) {
    let spawned = std::thread::Builder::new()
        .name("devlanes-gui-clipboard".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            // One byte more than allowed tells a too large selection apart.
            let limit = MAX_CLIPBOARD as u64 + 1;
            if let Err(error) = (&mut reader).take(limit).read_to_end(&mut bytes) {
                tracing::debug!(%error, "reading an app's clipboard failed");
                return;
            }
            if bytes.len() > MAX_CLIPBOARD {
                tracing::info!("an app's clipboard text is over 4 MiB; viewers do not get it");
                return;
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            // A host that stopped needs nothing more.
            let _ = sink.send(Event::Clipboard(text));
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "cannot start a thread for the clipboard");
    }
}

/// Writes `text` into `fd` and closes it, on a thread of its own.
pub(crate) fn write_from(text: Arc<str>, fd: OwnedFd) {
    let spawned = std::thread::Builder::new()
        .name("devlanes-gui-clipboard".into())
        .spawn(move || {
            let mut file = std::fs::File::from(fd);
            if let Err(error) = file.write_all(text.as_bytes()) {
                tracing::debug!(%error, "an app stopped reading the clipboard");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "cannot start a thread for the clipboard");
    }
}
