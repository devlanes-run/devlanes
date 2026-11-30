//! Safe wrappers over the Win32 calls devlanes needs on Windows: security
//! identifiers and descriptors, private directories, named pipes, the process
//! table, job objects, process creation, suspension and efficiency mode,
//! consoles, windows, the registry, the shell's `ShellExecuteExW`, file
//! identity, certificate stores, socket options and the computer name.
//!
//! The wrappers hold no policy and produce no user-facing text; the crates that
//! call them decide what a result means. Every call blocks, so async callers use
//! `spawn_blocking` except where a function says otherwise. On other platforms
//! the crate is empty.
//!
//! ```
//! # #[cfg(windows)]
//! # fn main() -> std::io::Result<()> {
//! let me = devlanes_sys_windows::token::current_user()?;
//! assert!(me.to_string().starts_with("S-1-"));
//! # Ok(())
//! # }
//! # #[cfg(not(windows))]
//! # fn main() {}
//! ```

#![cfg(windows)]
// Unsafe code is limited to the FFI modules below; each block documents its invariants.
#![deny(unsafe_code)]
#![warn(clippy::undocumented_unsafe_blocks)]

#[cfg(feature = "gui-host")]
#[allow(unsafe_code)]
pub mod capture;
#[allow(unsafe_code)]
pub mod cert;
#[cfg(feature = "gui-host")]
#[allow(unsafe_code)]
pub mod clipboard;
#[allow(unsafe_code)]
pub mod conpty;
#[allow(unsafe_code)]
pub mod console;
#[cfg(feature = "gui-host")]
#[allow(unsafe_code)]
pub mod desktop;
#[allow(unsafe_code)]
pub mod file;
#[cfg(feature = "gui-host")]
#[allow(unsafe_code)]
pub mod input;
#[allow(unsafe_code)]
pub mod job;
#[cfg(feature = "media-foundation")]
#[allow(unsafe_code)]
pub mod media_foundation;
#[allow(unsafe_code)]
pub mod net;
#[allow(unsafe_code)]
pub mod pipe;
#[allow(unsafe_code)]
pub mod power;
#[allow(unsafe_code)]
pub mod proc;
#[allow(unsafe_code)]
pub mod registry;
#[allow(unsafe_code)]
pub mod security;
#[allow(unsafe_code)]
pub mod shell_execute;
#[allow(unsafe_code)]
pub mod spawn;
#[allow(unsafe_code)]
pub mod system;
#[cfg(feature = "gui-host")]
#[allow(unsafe_code)]
pub mod timer;
#[allow(unsafe_code)]
pub mod token;
#[cfg(feature = "test-support")]
#[allow(unsafe_code)]
pub mod typed;
#[allow(unsafe_code)]
pub mod usage;
#[allow(unsafe_code)]
mod util;
#[allow(unsafe_code)]
pub mod window;
