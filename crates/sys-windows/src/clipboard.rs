//! Text on the Windows clipboard, which every program of the session shares,
//! for the Windows GUI host.
//!
//! [`Clipboard`] owns a message-only window because writing needs an owner.
//! Another program emptying the clipboard sends that window a message and
//! waits, so the thread that made it keeps reading its messages
//! ([`crate::desktop::Pump`]). Reading can wait on the program that put the
//! text there when it renders on demand, so the host keeps clipboard work on
//! a thread of its own.

use std::ffi::OsStr;
use std::io;
use std::marker::PhantomData;
use std::ptr;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, GlobalFree, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowThreadProcessId, HWND_MESSAGE,
    RegisterClassW, WNDCLASSW,
};

use crate::util::{wide, win32_error};

/// The class of the owner windows; registered once per process.
const CLASS: &str = "devlanes-gui-clipboard";

/// How often opening the clipboard is tried while another program has it open.
const OPEN_TRIES: u32 = 20;

/// The clipboard as the calling thread uses it. Bound to that thread, which
/// must keep reading its messages while this exists.
#[derive(Debug)]
pub struct Clipboard {
    window: HWND,
    _thread: PhantomData<*const ()>,
}

impl Clipboard {
    /// Creates the owner window on the calling thread.
    pub fn new() -> io::Result<Self> {
        let class = wide(OsStr::new(CLASS))?;
        // SAFETY: a null name asks for this executable's module handle.
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        let definition = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        // SAFETY: `definition` and the class name it points to outlive the call.
        if unsafe { RegisterClassW(&raw const definition) } == 0 {
            // SAFETY: reads this thread's last error right after the failed call.
            let error = unsafe { GetLastError() };
            if error != ERROR_CLASS_ALREADY_EXISTS {
                return Err(win32_error(error));
            }
        }
        // SAFETY: the class is registered and its name outlives the call; a
        // message-only parent makes a window nobody sees or enumerates.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            window,
            _thread: PhantomData,
        })
    }

    /// The clipboard's sequence number, which changes with every change of
    /// its contents by any program.
    pub fn sequence() -> u32 {
        // SAFETY: plain query.
        unsafe { GetClipboardSequenceNumber() }
    }

    /// The window that owns the clipboard's contents and its process, when
    /// the program that put them there named a window as their owner.
    /// Programs that put text there without one leave this `None`.
    pub fn owner() -> Option<(crate::desktop::Window, u32)> {
        // SAFETY: plain query.
        let owner = unsafe { GetClipboardOwner() };
        if owner.is_null() {
            return None;
        }
        let mut pid = 0;
        // SAFETY: `pid` is writable.
        unsafe { GetWindowThreadProcessId(owner, &raw mut pid) };
        (pid != 0).then_some((crate::desktop::Window::from_raw(owner as isize), pid))
    }

    /// The clipboard's text, `None` when it holds no text or the program
    /// that put it there marked it private: the
    /// `ExcludeClipboardContentFromMonitorProcessing` format, or
    /// `CanIncludeInClipboardHistory` set to 0, as password managers do.
    /// Reading text a program renders on demand waits for that program.
    pub fn read_text(&self) -> io::Result<Option<String>> {
        let _open = self.open()?;
        let (exclude, history) = private_formats();
        // SAFETY: plain queries while the clipboard is open.
        let excluded = exclude != 0 && unsafe { IsClipboardFormatAvailable(exclude) } != 0;
        if excluded || (history != 0 && dword(history) == Some(0)) {
            return Ok(None);
        }
        // SAFETY: plain query while the clipboard is open.
        if unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT)) } == 0 {
            return Ok(None);
        }
        // SAFETY: the clipboard is open by this thread; the handle stays the
        // clipboard's and is only read until it closes.
        let data = unsafe { GetClipboardData(u32::from(CF_UNICODETEXT)) };
        if data.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `data` is a global memory handle of the clipboard; it is
        // locked for the read and unlocked right after.
        unsafe {
            let size = GlobalSize(data);
            let pointer = GlobalLock(data).cast::<u16>();
            if pointer.is_null() {
                return Err(io::Error::last_os_error());
            }
            let units = std::slice::from_raw_parts(pointer, size / 2);
            let end = units
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(units.len());
            let text = String::from_utf16_lossy(&units[..end]);
            GlobalUnlock(data);
            Ok(Some(text))
        }
    }

    /// Replaces the clipboard's contents with `text`, owned by this
    /// thread's window, and returns the sequence number after the change.
    pub fn write_text(&self, text: &str) -> io::Result<u32> {
        let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = units.len() * 2;
        // SAFETY: a fresh movable block of `bytes` bytes, freed below unless
        // the clipboard takes it.
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
        if memory.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the block holds `bytes` bytes, as many as `units` has; it is
        // unlocked before it is handed over.
        unsafe {
            let pointer = GlobalLock(memory).cast::<u16>();
            if pointer.is_null() {
                let error = io::Error::last_os_error();
                GlobalFree(memory);
                return Err(error);
            }
            ptr::copy_nonoverlapping(units.as_ptr(), pointer, units.len());
            GlobalUnlock(memory);
        }
        let open = match self.open() {
            Ok(open) => open,
            Err(error) => {
                // SAFETY: nothing took the block, so it is still ours.
                unsafe { GlobalFree(memory) };
                return Err(error);
            }
        };
        // SAFETY: the clipboard is open by this thread with its window, so
        // emptying makes that window the owner and setting data succeeds.
        let set = unsafe {
            EmptyClipboard() != 0
                && !SetClipboardData(u32::from(CF_UNICODETEXT), memory as HANDLE).is_null()
        };
        if !set {
            let error = io::Error::last_os_error();
            // SAFETY: the clipboard did not take the block, so it is still ours.
            unsafe { GlobalFree(memory) };
            return Err(error);
        }
        drop(open);
        Ok(Self::sequence())
    }

    /// Opens the clipboard for this thread's window, trying again for a
    /// moment while another program has it open.
    fn open(&self) -> io::Result<Open> {
        let mut last = None;
        for _ in 0..OPEN_TRIES {
            // SAFETY: the window belongs to this thread.
            if unsafe { OpenClipboard(self.window) } != 0 {
                return Ok(Open);
            }
            last = Some(io::Error::last_os_error());
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(last.unwrap_or_else(|| io::Error::other("the clipboard stays open elsewhere")))
    }
}

impl Drop for Clipboard {
    /// Destroys the owner window.
    fn drop(&mut self) {
        // SAFETY: the window this value made on this thread.
        unsafe { DestroyWindow(self.window) };
    }
}

/// The registered formats that mark clipboard contents private:
/// `ExcludeClipboardContentFromMonitorProcessing` and
/// `CanIncludeInClipboardHistory`, 0 where registering failed.
fn private_formats() -> (u32, u32) {
    static FORMATS: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    *FORMATS.get_or_init(|| {
        let register = |name: &str| {
            let Ok(name) = wide(OsStr::new(name)) else {
                return 0;
            };
            // SAFETY: a NUL-terminated name that outlives the call.
            unsafe { RegisterClipboardFormatW(name.as_ptr()) }
        };
        (
            register("ExcludeClipboardContentFromMonitorProcessing"),
            register("CanIncludeInClipboardHistory"),
        )
    })
}

/// The DWORD the open clipboard holds in `format`, if it holds one.
fn dword(format: u32) -> Option<u32> {
    // SAFETY: the caller has the clipboard open; the handle stays the
    // clipboard's and is only read while locked.
    unsafe {
        if IsClipboardFormatAvailable(format) == 0 {
            return None;
        }
        let data = GetClipboardData(format);
        if data.is_null() || GlobalSize(data) < size_of::<u32>() {
            return None;
        }
        let pointer = GlobalLock(data).cast::<u32>();
        if pointer.is_null() {
            return None;
        }
        let value = pointer.read_unaligned();
        GlobalUnlock(data);
        Some(value)
    }
}

/// The clipboard, open; closing it on drop.
struct Open;

impl Drop for Open {
    /// Closes the clipboard.
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened by this thread.
        unsafe { CloseClipboard() };
    }
}

/// The owner window's procedure: nothing of its own.
unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the arguments are those Windows passed.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}
