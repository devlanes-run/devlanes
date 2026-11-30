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

use std::cell::{Cell, RefCell};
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

/// What the subclass keeps for one window. The procedure only ever takes
/// a shared reference to it; the sink's `RefCell` is also the flag that it
/// is running, so a message the sink causes, which runs the procedure
/// again inside it, never reaches it a second time.
struct Watch {
    /// The high surrogate of a pair whose low one has not come yet.
    high: Cell<Option<u16>>,
    /// Gets each message; borrowed while it runs.
    sink: RefCell<Box<dyn FnMut(Char)>>,
}

/// Calls `sink` with each `WM_CHAR` message the window `hwnd` gets, until
/// it is destroyed. The window must belong to the calling thread, which
/// runs its messages; every message still reaches the window's own
/// procedure. A `WM_CHAR` the sink itself causes is passed on without
/// calling the sink again.
pub fn on_chars(hwnd: isize, sink: impl FnMut(Char) + 'static) -> io::Result<()> {
    let watch = Box::into_raw(Box::new(Watch {
        high: Cell::new(None),
        sink: RefCell::new(Box::new(sink)),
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
    let raw = data as *mut Watch;
    // SAFETY: `data` is the Watch `on_chars` gave this subclass, alive until
    // it is freed at WM_NCDESTROY below, and only this window's thread runs
    // this procedure. Only shared references to it are made, so a call of
    // this procedure inside the sink (a message the sink causes) makes no
    // second `&mut`: the RefCell's borrow tells it the sink runs.
    let watch = unsafe { &*raw };
    match message {
        WM_CHAR => {
            if let Ok(mut sink) = watch.sink.try_borrow_mut() {
                let unit = wparam as u16;
                let mut high = watch.high.get();
                let paired = pair(&mut high, unit);
                watch.high.set(high);
                sink(Char {
                    unit,
                    repeat: (lparam & 0xffff) as u16,
                    paired,
                });
            }
        }
        WM_NCDESTROY => {
            // SAFETY: the subclass goes first, so the procedure never runs
            // for this window again.
            unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) };
            // Freed unless the sink is running further up this thread's
            // stack (it destroyed the window), which still holds a reference:
            // then it is leaked rather than freed under it.
            if watch.sink.try_borrow_mut().is_ok() {
                // SAFETY: nothing else references the Watch: the sink is
                // not running, and the subclass that held it is gone.
                drop(unsafe { Box::from_raw(raw) });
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
