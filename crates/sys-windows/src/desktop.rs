//! Other programs' windows on this desktop, for the Windows GUI host: what
//! they are, where they are, events about them, and the few changes the host
//! makes to them (size, restore, close, foreground).
//!
//! Nothing here sends a message to another program's window and waits for
//! its answer, so a window whose process is suspended (a frozen lane) or
//! hung never blocks the caller: titles come from `InternalGetWindowText`,
//! sizes are set with `SWP_ASYNCWINDOWPOS`, restores with `ShowWindowAsync`
//! and close requests are posted. Coordinates are physical pixels when the
//! calling thread is per-monitor DPI aware, which [`per_monitor_dpi`] makes it.
//!
//! A window handle is only a number: Windows may give the value of a window
//! that was destroyed to a new one later, so callers that keep handles check
//! the owning process again where it matters.

use std::cell::RefCell;
use std::io;
use std::marker::PhantomData;
use std::ptr;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DispatchMessageW, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE,
    GetAncestor, GetClassNameW, GetCursorInfo, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND,
    IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
    IDC_UPARROW, IDC_WAIT, InternalGetWindowText, IsHungAppWindow, IsIconic, IsWindow,
    IsWindowVisible, IsZoomed, LoadCursorW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_NOREMOVE, PM_REMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, QS_ALLINPUT,
    SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    SetForegroundWindow, SetWindowPos, ShowWindowAsync, TranslateMessage, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLOSE, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

use crate::util::hresult_error;

/// A top-level window of any process, by its handle's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Window(isize);

impl Window {
    /// The window whose handle has this value.
    pub fn from_raw(value: isize) -> Self {
        Self(value)
    }

    /// The handle's value, as a number.
    pub fn raw(self) -> isize {
        self.0
    }

    /// The handle for Win32 calls.
    fn hwnd(self) -> HWND {
        self.0 as HWND
    }
}

/// A rectangle on the desktop: left and top inside, right and bottom just
/// outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    /// The left edge.
    pub left: i32,
    /// The top edge.
    pub top: i32,
    /// One past the right edge.
    pub right: i32,
    /// One past the bottom edge.
    pub bottom: i32,
}

impl Rect {
    /// The width, 0 for an empty rectangle.
    pub fn width(self) -> u32 {
        self.right.saturating_sub(self.left).max(0).cast_unsigned()
    }

    /// The height, 0 for an empty rectangle.
    pub fn height(self) -> u32 {
        self.bottom.saturating_sub(self.top).max(0).cast_unsigned()
    }

    /// Whether the point lies inside.
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// From Win32's rectangle.
    fn from_win32(rect: RECT) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }
}

/// What a window is, read without asking its program anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFacts {
    /// The process that owns it.
    pub pid: u32,
    /// Its window class, such as `#32770` for a dialog box.
    pub class: String,
    /// Its title as Windows keeps it.
    pub title: String,
    /// Its `WS_*` style bits.
    pub style: u32,
    /// Its `WS_EX_*` extended style bits.
    pub ex_style: u32,
    /// The window that owns it (dialogs and popups have one).
    pub owner: Option<Window>,
    /// It has the visible style.
    pub visible: bool,
    /// The desktop window manager hides it (another virtual desktop, a
    /// suspended Store app) although it may have the visible style.
    pub cloaked: bool,
    /// It is minimized.
    pub minimized: bool,
    /// It is maximized.
    pub maximized: bool,
}

/// The facts of `window`, or `None` when it is gone.
pub fn facts(window: Window) -> Option<WindowFacts> {
    let hwnd = window.hwnd();
    // SAFETY: IsWindow accepts any value and only answers.
    if unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    let mut pid = 0;
    // SAFETY: `pid` is writable; a window that went meanwhile gives 0.
    unsafe { GetWindowThreadProcessId(hwnd, &raw mut pid) };
    if pid == 0 {
        return None;
    }
    let mut class = [0_u16; 256];
    // SAFETY: the buffer holds the count passed.
    let class_len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    let mut title = [0_u16; 512];
    // SAFETY: the buffer holds the count passed. InternalGetWindowText reads
    // the title Windows stores and sends the window no message.
    let title_len = unsafe { InternalGetWindowText(hwnd, title.as_mut_ptr(), title.len() as i32) };
    // SAFETY: plain queries on a window handle; a gone window gives zeros.
    let (style, ex_style, owner, visible, minimized, maximized) = unsafe {
        (
            GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
            GetWindow(hwnd, GW_OWNER),
            IsWindowVisible(hwnd) != 0,
            IsIconic(hwnd) != 0,
            IsZoomed(hwnd) != 0,
        )
    };
    Some(WindowFacts {
        pid,
        class: String::from_utf16_lossy(&class[..class_len.max(0) as usize]),
        title: String::from_utf16_lossy(&title[..title_len.max(0) as usize]),
        style,
        ex_style,
        owner: (!owner.is_null()).then_some(Window(owner as isize)),
        visible,
        cloaked: cloaked(window),
        minimized,
        maximized,
    })
}

/// Whether the desktop window manager hides `window`.
fn cloaked(window: Window) -> bool {
    let mut value = 0_u32;
    // SAFETY: `value` is the DWORD this attribute fills, with its size passed.
    let result = unsafe {
        DwmGetWindowAttribute(
            window.hwnd(),
            DWMWA_CLOAKED as u32,
            (&raw mut value).cast(),
            size_of::<u32>() as u32,
        )
    };
    result >= 0 && value != 0
}

/// The process that owns `window`, or `None` when it is gone.
pub fn pid_of(window: Window) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: `pid` is writable; any value is accepted as the window.
    unsafe { GetWindowThreadProcessId(window.hwnd(), &raw mut pid) };
    (pid != 0).then_some(pid)
}

/// The top-level window `window` belongs to (itself for a top-level one).
pub fn root(window: Window) -> Option<Window> {
    // SAFETY: plain query; any value is accepted.
    let root = unsafe { GetAncestor(window.hwnd(), GA_ROOT) };
    (!root.is_null()).then_some(Window(root as isize))
}

/// The visible part of `window` on screen: its frame as the desktop window
/// manager draws it, without the invisible resize borders Windows 10 and
/// 11 add around it. Windows.Graphics.Capture pictures exactly this.
pub fn frame_bounds(window: Window) -> io::Result<Rect> {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `rect` is the RECT this attribute fills, with its size passed.
    let result = unsafe {
        DwmGetWindowAttribute(
            window.hwnd(),
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if result < 0 {
        return Err(hresult_error(result));
    }
    Ok(Rect::from_win32(rect))
}

/// The rectangle Windows positions `window` by, invisible borders included.
pub fn window_rect(window: Window) -> io::Result<Rect> {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `rect` is writable.
    if unsafe { GetWindowRect(window.hwnd(), &raw mut rect) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Rect::from_win32(rect))
}

/// Every top-level window on this desktop with the process that owns it,
/// the topmost first.
pub fn top_level_windows() -> Vec<(Window, u32)> {
    let mut windows = Vec::new();
    crate::window::for_each_window(|hwnd, pid| {
        windows.push((Window(hwnd as isize), pid));
        true
    });
    windows
}

/// The topmost window on screen at the point, as a click there would reach
/// it: visible, not hidden by the desktop window manager, not a
/// click-through overlay. Walks the windows in their stacking order instead
/// of calling `WindowFromPoint`, which asks windows to hit-test themselves.
pub fn window_at(x: i32, y: i32) -> Option<Window> {
    let mut found = None;
    crate::window::for_each_window(|hwnd, _| {
        let window = Window(hwnd as isize);
        // SAFETY: plain queries on an enumerated window.
        let (visible, ex_style) = unsafe {
            (
                IsWindowVisible(hwnd) != 0,
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
            )
        };
        let click_through = ex_style & WS_EX_TRANSPARENT != 0 && ex_style & WS_EX_LAYERED != 0;
        if !visible || click_through || cloaked(window) {
            return true;
        }
        if frame_bounds(window).is_ok_and(|rect| rect.contains(x, y)) {
            found = Some(window);
            return false;
        }
        true
    });
    found
}

/// The refresh rate of the primary display in hertz, as Windows reports it;
/// `None` when it cannot be read or is the hardware default (0 or 1).
pub fn refresh_rate() -> Option<u32> {
    display_frequency(std::ptr::null())
}

/// The refresh rate in hertz of the monitor `window` is on (the nearest
/// one when it is on none), read now; `None` when Windows cannot tell.
pub fn refresh_rate_of(window: Window) -> Option<u32> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
    };
    // SAFETY: plain query; a window that is gone gives a null monitor.
    let monitor = unsafe { MonitorFromWindow(window.hwnd(), MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is a MONITORINFOEXW whose size is in `cbSize`, which
    // tells Windows to fill the device name after the MONITORINFO it starts
    // with.
    let ok = unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) };
    if ok == 0 {
        return None;
    }
    // Windows ends the name with a NUL inside the array; one more makes
    // sure even a full array is terminated.
    let mut device = info.szDevice.to_vec();
    device.push(0);
    display_frequency(device.as_ptr())
}

/// The current refresh rate of the display named `device` (a
/// NUL-terminated name such as `\\.\DISPLAY2`, or null for the primary).
fn display_frequency(device: *const u16) -> Option<u32> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };
    // SAFETY: DEVMODEW is plain data, all zero is a valid value.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: `device` is null or a NUL-terminated name the caller keeps
    // alive for the call, and `mode` is a DEVMODEW with its size set.
    let ok = unsafe { EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &raw mut mode) };
    (ok != 0 && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
}

/// Whether the point lies on a monitor, not in the dead area between
/// monitors of different sizes or off the screen.
pub fn on_monitor(x: i32, y: i32) -> bool {
    // SAFETY: plain query.
    !unsafe {
        windows_sys::Win32::Graphics::Gdi::MonitorFromPoint(
            POINT { x, y },
            windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL,
        )
    }
    .is_null()
}

/// Asks Windows to give `window` an outer size of `width` by `height`,
/// invisible borders included, keeping its position and stacking, without
/// activating it. Returns at once: the change is posted to the window's
/// thread, so a hung or suspended program never blocks the caller.
pub fn resize(window: Window, width: u32, height: u32) -> io::Result<()> {
    let flags = SWP_ASYNCWINDOWPOS | SWP_NOMOVE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE;
    let (width, height) = (
        i32::try_from(width).unwrap_or(i32::MAX),
        i32::try_from(height).unwrap_or(i32::MAX),
    );
    // SAFETY: plain call; asynchronous, so no message is waited for.
    if unsafe { SetWindowPos(window.hwnd(), ptr::null_mut(), 0, 0, width, height, flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Asks Windows to restore a minimized or maximized `window` to its normal
/// size, without waiting for its program.
pub fn restore(window: Window) -> bool {
    // SAFETY: plain call; ShowWindowAsync posts the change.
    unsafe { ShowWindowAsync(window.hwnd(), SW_RESTORE) != 0 }
}

/// Posts `WM_CLOSE` to `window`, as its close button would.
pub fn close(window: Window) -> bool {
    // SAFETY: posting to another process's window is allowed; a window that
    // vanished only makes the call fail.
    unsafe { PostMessageW(window.hwnd(), WM_CLOSE, 0, 0) != 0 }
}

/// The window that gets keyboard input now, if any.
pub fn foreground() -> Option<Window> {
    // SAFETY: plain query.
    let window = unsafe { GetForegroundWindow() };
    (!window.is_null()).then_some(Window(window as isize))
}

/// Asks Windows to make `window` the foreground window. Windows refuses
/// when the calling process may not take the foreground now (another
/// program is in use); the answer says whether it did.
pub fn bring_to_front(window: Window) -> bool {
    // SAFETY: plain call; it posts the activation and does not wait for the
    // window's program.
    unsafe { SetForegroundWindow(window.hwnd()) != 0 }
}

/// Whether Windows considers `window`'s program hung: it has not read its
/// messages for several seconds.
pub fn is_hung(window: Window) -> bool {
    // SAFETY: plain query.
    unsafe { IsHungAppWindow(window.hwnd()) != 0 }
}

/// Makes the calling thread per-monitor DPI aware (version 2), so the
/// positions and sizes it reads and sets are physical pixels on every
/// monitor whatever the scale. Returns whether that took.
pub fn per_monitor_dpi() -> bool {
    // SAFETY: plain call with a predefined context.
    !unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.is_null()
}

/// A shape of the system's own cursor set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemCursor {
    /// The arrow.
    Arrow,
    /// The text I-beam.
    IBeam,
    /// The hourglass or spinner.
    Wait,
    /// The arrow with a spinner.
    AppStarting,
    /// The crosshair.
    Cross,
    /// The pointing hand.
    Hand,
    /// The arrow with a question mark.
    Help,
    /// The forbidden sign.
    No,
    /// Four arrows.
    SizeAll,
    /// Up and down.
    SizeNs,
    /// Left and right.
    SizeWe,
    /// Top-left to bottom-right.
    SizeNwse,
    /// Top-right to bottom-left.
    SizeNesw,
    /// An arrow pointing up.
    UpArrow,
}

/// The pointer now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorFacts {
    /// Its position on the desktop.
    pub x: i32,
    /// Its position on the desktop.
    pub y: i32,
    /// Whether a cursor is shown at all.
    pub shown: bool,
    /// Which system cursor it is; `None` for a picture a program made.
    pub system: Option<SystemCursor>,
}

/// The pointer's position and cursor.
pub fn cursor() -> io::Result<CursorFacts> {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        flags: 0,
        hCursor: ptr::null_mut(),
        ptScreenPos: POINT { x: 0, y: 0 },
    };
    // SAFETY: `info` is writable with its size set.
    if unsafe { GetCursorInfo(&raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let shape = info.hCursor as isize;
    let system = system_cursors()
        .iter()
        .find(|(handle, _)| *handle == shape && shape != 0)
        .map(|(_, cursor)| *cursor);
    Ok(CursorFacts {
        x: info.ptScreenPos.x,
        y: info.ptScreenPos.y,
        shown: info.flags & CURSOR_SHOWING != 0,
        system,
    })
}

/// The handles of the system cursors, which are shared by every program in
/// the session, so a program showing one has the same handle.
fn system_cursors() -> &'static [(isize, SystemCursor)] {
    static CURSORS: std::sync::OnceLock<Vec<(isize, SystemCursor)>> = std::sync::OnceLock::new();
    CURSORS.get_or_init(|| {
        [
            (IDC_ARROW, SystemCursor::Arrow),
            (IDC_IBEAM, SystemCursor::IBeam),
            (IDC_WAIT, SystemCursor::Wait),
            (IDC_APPSTARTING, SystemCursor::AppStarting),
            (IDC_CROSS, SystemCursor::Cross),
            (IDC_HAND, SystemCursor::Hand),
            (IDC_HELP, SystemCursor::Help),
            (IDC_NO, SystemCursor::No),
            (IDC_SIZEALL, SystemCursor::SizeAll),
            (IDC_SIZENS, SystemCursor::SizeNs),
            (IDC_SIZEWE, SystemCursor::SizeWe),
            (IDC_SIZENWSE, SystemCursor::SizeNwse),
            (IDC_SIZENESW, SystemCursor::SizeNesw),
            (IDC_UPARROW, SystemCursor::UpArrow),
        ]
        .into_iter()
        // SAFETY: a null instance with a predefined id loads a shared system
        // cursor, which is never freed.
        .map(|(id, cursor)| (unsafe { LoadCursorW(ptr::null_mut(), id) } as isize, cursor))
        .filter(|(handle, _)| *handle != 0)
        .collect()
    })
}

/// What happened to a window, as the window event hook reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowEventKind {
    /// It was created.
    Created,
    /// It was destroyed; its process can no longer be read.
    Destroyed,
    /// It was shown.
    Shown,
    /// It was hidden.
    Hidden,
    /// Its title changed.
    TitleChanged,
    /// It moved or changed size.
    Moved,
    /// It was minimized.
    Minimized,
    /// It was restored from minimized.
    Restored,
    /// The desktop window manager hid it.
    Cloaked,
    /// The desktop window manager showed it again.
    Uncloaked,
}

/// One window event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowEvent {
    /// What happened.
    pub kind: WindowEventKind,
    /// To which window.
    pub window: Window,
}

thread_local! {
    /// Events the hooks of this thread received and nobody took yet.
    static EVENTS: RefCell<Vec<WindowEvent>> = const { RefCell::new(Vec::new()) };
}

/// The window event hook of the calling thread, for windows of every other
/// process on this desktop. Windows delivers its events while the thread
/// reads its messages ([`Pump::wait`]); [`WindowEvents::take`] hands them
/// over. Bound to the thread that installed it.
#[derive(Debug)]
pub struct WindowEvents {
    hooks: Vec<HWINEVENTHOOK>,
    /// Hooks belong to the thread that set them.
    _thread: PhantomData<*const ()>,
}

/// `EVENT_SYSTEM_MINIMIZESTART`.
const MINIMIZE_START: u32 = 0x0016;
/// `EVENT_SYSTEM_MINIMIZEEND`.
const MINIMIZE_END: u32 = 0x0017;
/// `EVENT_OBJECT_CREATE`.
const OBJECT_CREATE: u32 = 0x8000;
/// `EVENT_OBJECT_DESTROY`.
const OBJECT_DESTROY: u32 = 0x8001;
/// `EVENT_OBJECT_SHOW`.
const OBJECT_SHOW: u32 = 0x8002;
/// `EVENT_OBJECT_HIDE`.
const OBJECT_HIDE: u32 = 0x8003;
/// `EVENT_OBJECT_LOCATIONCHANGE`.
const OBJECT_LOCATION_CHANGE: u32 = 0x800B;
/// `EVENT_OBJECT_NAMECHANGE`.
const OBJECT_NAME_CHANGE: u32 = 0x800C;
/// `EVENT_OBJECT_CLOAKED`.
const OBJECT_CLOAKED: u32 = 0x8017;
/// `EVENT_OBJECT_UNCLOAKED`.
const OBJECT_UNCLOAKED: u32 = 0x8018;

/// The event ranges hooked, each only the events [`WindowEventKind`] has,
/// so the callback never runs for focus, selection, value or the caret and
/// cursor moving in other programs.
const HOOKED: [(u32, u32); 4] = [
    (MINIMIZE_START, MINIMIZE_END),
    (OBJECT_CREATE, OBJECT_HIDE),
    (OBJECT_LOCATION_CHANGE, OBJECT_NAME_CHANGE),
    (OBJECT_CLOAKED, OBJECT_UNCLOAKED),
];

impl WindowEvents {
    /// Installs the hooks on the calling thread.
    pub fn install() -> io::Result<Self> {
        let mut hooks = Vec::new();
        for (first, last) in HOOKED {
            // SAFETY: an out-of-context hook with a callback that lives for
            // the program; no module handle is needed for out-of-context hooks.
            let hook = unsafe {
                SetWinEventHook(
                    first,
                    last,
                    ptr::null_mut(),
                    Some(on_window_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if hook.is_null() {
                let error = io::Error::last_os_error();
                for hook in hooks {
                    // SAFETY: a hook this call set.
                    unsafe { UnhookWinEvent(hook) };
                }
                return Err(error);
            }
            hooks.push(hook);
        }
        Ok(Self {
            hooks,
            _thread: PhantomData,
        })
    }

    /// The events received since the last call, in order.
    pub fn take(&self) -> Vec<WindowEvent> {
        EVENTS.with(|events| std::mem::take(&mut *events.borrow_mut()))
    }
}

impl Drop for WindowEvents {
    /// Removes the hooks.
    fn drop(&mut self) {
        for hook in &self.hooks {
            // SAFETY: hooks this value set on this thread.
            unsafe { UnhookWinEvent(*hook) };
        }
        EVENTS.with(|events| events.borrow_mut().clear());
    }
}

/// The hook callback: keeps events about whole windows for [`WindowEvents::take`].
unsafe extern "system" fn on_window_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_WINDOW and CHILDID_SELF: the window itself, not its caret,
    // cursor, scroll bars or accessible children.
    if object != 0 || child != 0 || hwnd.is_null() {
        return;
    }
    let kind = match event {
        MINIMIZE_START => WindowEventKind::Minimized,
        MINIMIZE_END => WindowEventKind::Restored,
        OBJECT_CREATE => WindowEventKind::Created,
        OBJECT_DESTROY => WindowEventKind::Destroyed,
        OBJECT_SHOW => WindowEventKind::Shown,
        OBJECT_HIDE => WindowEventKind::Hidden,
        OBJECT_LOCATION_CHANGE => WindowEventKind::Moved,
        OBJECT_NAME_CHANGE => WindowEventKind::TitleChanged,
        OBJECT_CLOAKED => WindowEventKind::Cloaked,
        OBJECT_UNCLOAKED => WindowEventKind::Uncloaked,
        _ => return,
    };
    let window = Window(hwnd as isize);
    // A callback during a take would find the list borrowed; Windows calls
    // it only while the thread reads messages, never inside `take`.
    EVENTS.with(|events| {
        if let Ok(mut events) = events.try_borrow_mut() {
            events.push(WindowEvent { kind, window });
        }
    });
}

/// The message loop of a thread that hooks window events or owns windows:
/// [`Pump::wait`] sleeps until a message, a [`Waker`] or a timeout, and
/// handles the messages that came. Bound to the thread that made it.
#[derive(Debug)]
pub struct Pump {
    thread: u32,
    _thread: PhantomData<*const ()>,
}

/// The message a [`Waker`] posts.
const WAKE: u32 = WM_APP + 0x47;

impl Pump {
    /// The loop of the calling thread, whose message queue this makes.
    pub fn new() -> Self {
        let mut message = empty_message();
        // SAFETY: `message` is writable; peeking makes the thread's queue, so
        // a waker can post to it at once.
        unsafe { PeekMessageW(&raw mut message, ptr::null_mut(), 0, 0, PM_NOREMOVE) };
        Self {
            // SAFETY: plain query.
            thread: unsafe { GetCurrentThreadId() },
            _thread: PhantomData,
        }
    }

    /// Something other threads use to end a [`Pump::wait`] early.
    pub fn waker(&self) -> Waker {
        Waker {
            thread: self.thread,
        }
    }

    /// Waits up to `timeout` for a message or a wake, then handles every
    /// message waiting, which runs the hooks' callbacks.
    pub fn wait(&self, timeout: Duration) {
        let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: no handles; waits for input of this thread's queue.
        unsafe {
            MsgWaitForMultipleObjectsEx(0, ptr::null(), millis, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        let mut message = empty_message();
        // SAFETY: `message` is writable; window messages go to their
        // window procedures, thread messages (wakes) are dropped.
        unsafe {
            while PeekMessageW(&raw mut message, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if message.hwnd.is_null() {
                    continue;
                }
                TranslateMessage(&raw const message);
                DispatchMessageW(&raw const message);
            }
        }
    }
}

impl Default for Pump {
    /// Same as [`Pump::new`].
    fn default() -> Self {
        Self::new()
    }
}

/// Ends the [`Pump::wait`] of another thread; usable from any thread.
#[derive(Debug, Clone, Copy)]
pub struct Waker {
    thread: u32,
}

impl Waker {
    /// Wakes the loop; `false` once its thread is gone.
    pub fn wake(&self) -> bool {
        // SAFETY: posting a thread message without pointers.
        unsafe { PostThreadMessageW(self.thread, WAKE, 0, 0) != 0 }
    }
}

/// A zeroed message for the calls that fill one.
fn empty_message() -> MSG {
    MSG {
        hwnd: ptr::null_mut(),
        message: 0,
        wParam: 0,
        lParam: 0,
        time: 0,
        pt: POINT { x: 0, y: 0 },
    }
}
