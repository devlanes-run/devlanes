//! Characters outside the Basic Multilingual Plane that a window of this
//! thread is typed, joined from the two `WM_CHAR` messages of their
//! surrogate pair, for the GUI test fixture.
//!
//! Text typed with `SendInput` and `KEYEVENTF_UNICODE` reaches a window as
//! one `VK_PACKET` key and one `WM_CHAR` per UTF-16 unit, so an emoji is two
//! keys, each with half a pair. Apps join the halves; winit 0.30 starts a
//! key event at each `WM_KEYDOWN` and turns the half it collected into no
//! text (`KeyEventBuilder::process_message` and `finalize` in its
//! `platform_impl/windows/keyboard.rs`), so the fixture, a winit app, reads
//! such characters here instead.

use std::io;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_NCDESTROY};

/// The subclass id this module uses on a window.
const SUBCLASS_ID: usize = 0x6465_766c;

/// What the subclass keeps for one window.
struct Watch {
    /// The high surrogate of a pair whose low one has not come yet.
    high: Option<u16>,
    /// Gets each joined character.
    sink: Box<dyn FnMut(char)>,
}

/// Calls `sink` with each character outside the Basic Multilingual Plane
/// that the window `hwnd` gets as a high and then a low surrogate in two
/// `WM_CHAR` messages, until the window is destroyed. The window must belong
/// to the calling thread, which runs its messages; other `WM_CHAR` messages
/// pass on untouched and every message still reaches the window's own
/// procedure.
pub fn on_paired_chars(hwnd: isize, sink: impl FnMut(char) + 'static) -> io::Result<()> {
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
            // SAFETY: `data` is the Watch `on_paired_chars` gave this
            // subclass, alive until WM_NCDESTROY, and only this window's
            // thread runs this procedure, so nothing else borrows it.
            let watch = unsafe { &mut *watch };
            if let Some(character) = pair(&mut watch.high, wparam as u16) {
                (watch.sink)(character);
            }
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
