//! The Windows GUI backend: the unit's windows on the signed-in user's own
//! desktop, captured one by one with Windows.Graphics.Capture and driven
//! with the one shared pointer and keyboard. Implements
//! `devlanes_gui_host::Backend`; all calls into Windows go through
//! `devlanes-sys-windows`.
//!
//! Threads: the desktop thread (`devlanes-gui-desktop`) owns the window
//! event hook, the windows, the input and the timers; the clipboard thread
//! (`devlanes-gui-clipboard`) reads and writes the clipboard; pictures
//! arrive on Windows' thread pool, which copies each into memory and hands
//! it to the host core, which encodes it on its blocking pool.
//!
//! On other OSes the crate is empty.

#[cfg(windows)]
mod backend;
#[cfg(windows)]
mod clip;
#[cfg(windows)]
mod filter;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod keys;
#[cfg(windows)]
mod stream;
#[cfg(windows)]
mod timer;
#[cfg(windows)]
mod typing;
#[cfg(windows)]
mod unit;

#[cfg(windows)]
pub use backend::{WindowsBackend, check};

/// Pictures the captures of this process delivered so far, before the host
/// core paces them, for the frame rate example. Only the `testing` feature
/// has it.
#[cfg(all(windows, feature = "testing"))]
pub fn captured_pictures() -> u64 {
    host::CAPTURED.load(std::sync::atomic::Ordering::Relaxed)
}

// Compiles the README's example with the doc tests, so it keeps matching the API.
#[cfg(all(doctest, windows))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
