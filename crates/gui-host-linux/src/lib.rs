//! The Linux GUI backend: a headless Wayland compositor per GUI service,
//! built on Smithay, that implements `devlanes_gui_host::Backend`.
//!
//! The compositor runs on a thread of its own (`devlanes-gui-compositor`)
//! with a calloop event loop: the Wayland socket, the clients, a 16 ms frame
//! timer, Xwayland and the host's commands are all sources of that loop. It
//! draws each window with Pixman into memory, cropped to the window
//! geometry, only when something committed and someone watches, and hands
//! the pictures to the host core, which encodes them on its blocking pool.
//! Clipboard pipes are read and written on short-lived threads, because a
//! client writes or reads only after the loop dispatched its request.
//!
//! On other OSes the crate is empty.

#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
mod clipboard;
#[cfg(target_os = "linux")]
mod focus;
#[cfg(target_os = "linux")]
mod handlers;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod keys;
#[cfg(target_os = "linux")]
mod runtime;
#[cfg(target_os = "linux")]
mod state;
#[cfg(target_os = "linux")]
mod typing;
#[cfg(target_os = "linux")]
mod windows;
#[cfg(target_os = "linux")]
mod xwayland;

#[cfg(target_os = "linux")]
pub use backend::{LinuxBackend, LinuxOptions};

// Compiles the README's example with the doc tests, so it keeps matching the API.
#[cfg(all(doctest, target_os = "linux"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
