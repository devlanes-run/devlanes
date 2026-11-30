//! The `WM_CHAR` messages a window of this thread gets, as Windows delivers
//! them, with characters outside the Basic Multilingual Plane joined from
//! the two messages of their surrogate pair, for the GUI test fixture.
//!
//! Text typed with `SendInput` and `KEYEVENTF_UNICODE` reaches a window as
//! one `VK_PACKET` key and one `WM_CHAR` per UTF-16 unit, so an emoji is two
//! keys, each with half a pair. Apps join the halves; winit 0.30 starts a
//! key event at each `WM_KEYDOWN` and turns the half it collected into no
//! text (`KeyEventBuilder::process_message` and `finalize` in its
//! `platform_impl/windows/keyboard.rs`), so the fixture, a winit app, reads
//! such characters here instead. Each message's repeat count shows whether
//! Windows merged identical presses into one message.

use std::io;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_NCDESTROY};

/// The subclass id this module uses on a window.
const SUBCLASS_ID: usize = 0x6465_766c;

/// One `WM_CHAR` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Char {
    /// The UTF-16 unit it carries.
    pub unit: u16,
    /// Its repeat count: how many presses Windows merged into it.
    pub repeat: u16,
    /// The character outside the Basic Multilingual Plane that this low
    /// surrogate completes after the high one before it.
    pub paired: Option<char>,
}

/// What the subclass keeps for one window.
struct Watch {
    /// The high surrogate of a pair whose low one has not come yet.
    high: Option<u16>,
    /// Gets each message.
    sink: Box<dyn FnMut(Char)>,
}

/// Calls `sink` with each `WM_CHAR` message the window `hwnd` gets, until
/// it is destroyed. The window must belong to the calling thread, which
/// runs its messages; every message still reaches the window's own
/// procedure. `sink` must not send the window a message (no `SendMessage`,
/// nothing that dispatches messages), which would run the subclass again
/// while it calls the sink.
pub fn on_chars(hwnd: isize, sink: impl FnMut(Char) + 'static) -> io::Result<()> {
    let watch = Box::into_raw(Box::new(Watch {
        high: None,
        sink: Box::new(sink),
    }));
    // SAFETY: SetWindowSubclass checks the handle and refuses a window of
    // another thread; on success `watch` is owned by the subclass until
    // WM_NCDESTROY frees it, and on failure it is freed below.
    let set =
        unsafe { SetWindowSubclass(hwnd as HWND, Some(subclass), SUBCLASS_ID, watch as usize) };
    if set == 0 {
        // SAFETY: the subclass was not set, so nothing else holds `watch`.
        drop(unsafe { Box::from_raw(watch) });
        return Err(io::Error::other("cannot subclass the window"));
    }
    Ok(())
}

/// The subclass procedure: joins surrogate pairs, frees its state when the
/// window goes, and passes every message on.
unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let watch = data as *mut Watch;
    match message {
        WM_CHAR => {
            // SAFETY: `data` is the Watch `on_chars` gave this
            // subclass, alive until WM_NCDESTROY, and only this window's
            // thread runs this procedure. The borrow is unique only while
            // the sink sends the window no message, which would run this
            // procedure again inside it: `on_chars` requires that, and the
            // one sink, the GUI fixture's, only writes a line to standard
            // output.
            let watch = unsafe { &mut *watch };
            let unit = wparam as u16;
            (watch.sink)(Char {
                unit,
                repeat: (lparam & 0xffff) as u16,
                paired: pair(&mut watch.high, unit),
            });
        }
        WM_NCDESTROY => {
            // SAFETY: the last message the window gets: the subclass goes,
            // then its Watch, which nothing uses after this.
            unsafe {
                RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID);
                drop(Box::from_raw(watch));
            }
        }
        _ => {}
    }
    // SAFETY: passes the message on with the arguments it came with.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// The character `unit` completes after the high surrogate kept in `high`,
/// if any: a high surrogate is kept for the next unit, a low one after it
/// makes the character, and any other unit drops what was kept.
fn pair(high: &mut Option<u16>, unit: u16) -> Option<char> {
    match unit {
        0xd800..=0xdbff => {
            *high = Some(unit);
            None
        }
        0xdc00..=0xdfff => high
            .take()
            .and_then(|first| char::decode_utf16([first, unit]).next())
            .and_then(Result::ok),
        _ => {
            *high = None;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pair;

    /// A high and then a low surrogate make one character; a lone half,
    /// halves in the wrong order and units of the Basic Multilingual Plane
    /// make none.
    #[test]
    fn surrogate_halves_are_joined_in_order() {
        let joined = |units: &[u16]| {
            let mut high = None;
            units
                .iter()
                .filter_map(|unit| pair(&mut high, *unit))
                .collect::<String>()
        };
        assert_eq!(joined(&[0xd83d, 0xde00]), "😀");
        assert_eq!(joined(&[0xd83d, 0x0041, 0xde00]), "");
        assert_eq!(joined(&[0xde00, 0xd83d]), "");
        assert_eq!(joined(&[0x00e9, 0xd83d, 0xde00, 0xd83d, 0xde01]), "😀😁");
    }
}
