//! Synthetic input with `SendInput`: the one pointer and keyboard of this
//! desktop, shared with the person at the machine, for the Windows GUI host.
//!
//! Input goes wherever Windows sends real input: the pointer to the window
//! under it (or the one holding the mouse capture), keys to the foreground
//! window. Windows drops input meant for a process of a higher integrity
//! level (an elevated program) without saying so (UIPI).

use std::io;
use std::time::Duration;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
    MAPVK_VK_TO_VSC_EX, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MapVirtualKeyExW, SendInput, VkKeyScanExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED, SystemParametersInfoW,
};

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// The primary button.
    Left,
    /// The secondary button.
    Right,
    /// The wheel button.
    Middle,
    /// The first side button.
    Back,
    /// The second side button.
    Forward,
}

/// One synthetic input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Input {
    /// Moves the pointer to a desktop position, in the calling thread's
    /// coordinates (physical pixels on a per-monitor aware thread).
    MoveTo {
        /// Horizontal.
        x: i32,
        /// Vertical.
        y: i32,
    },
    /// Presses or releases a button where the pointer is.
    Button {
        /// The button.
        button: MouseButton,
        /// Pressed or released.
        down: bool,
    },
    /// Turns the wheel; 120 is one notch, positive away from the user.
    Wheel {
        /// The amount.
        delta: i32,
    },
    /// Turns the horizontal wheel; 120 is one notch, positive to the right.
    HorizontalWheel {
        /// The amount.
        delta: i32,
    },
    /// A key by its scan code (set 1), as the keyboard sends it.
    Scan {
        /// The scan code without its extended prefix.
        code: u16,
        /// It comes with the `E0` prefix (right Ctrl and Alt, arrows, ...).
        extended: bool,
        /// Pressed or released.
        down: bool,
    },
    /// A key by its virtual-key code, for keys that have no scan code.
    Virtual {
        /// The virtual-key code.
        key: u16,
        /// Pressed or released.
        down: bool,
    },
    /// One UTF-16 unit typed as itself, whatever the keyboard layout.
    Unicode {
        /// The unit.
        unit: u16,
        /// Pressed or released.
        down: bool,
    },
}

/// The most events [`send`] hands Windows in one call, so a long text does
/// not hold the input queue for long at a time.
const BATCH: usize = 512;

/// Sends `inputs` in order. Each batch reaches the input queue whole, with
/// no input of the person at the machine in between. An error means
/// Windows took none of a batch, such as while the input desktop is not
/// this one (a locked screen, a UAC prompt).
pub fn send(inputs: &[Input]) -> io::Result<()> {
    let screen = virtual_screen();
    for batch in inputs.chunks(BATCH) {
        let events: Vec<INPUT> = batch.iter().map(|input| to_win32(*input, screen)).collect();
        // SAFETY: `events` holds `len` initialized INPUTs of the size passed.
        let sent = unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if (sent as usize) < events.len() {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The virtual screen's origin and size, which absolute pointer positions
/// are normalized over.
fn virtual_screen() -> (i32, i32, i32, i32) {
    // SAFETY: plain queries.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// `position` on an axis that starts at `origin` and is `size` pixels long,
/// as `SendInput`'s 0 to 65535 scale. Windows maps a value back to pixel
/// `value * size / 65536`, rounded down, so the value is rounded up to land
/// on the pixel asked for and not the one before it.
pub fn normalized(position: i32, origin: i32, size: i32) -> i32 {
    let size = i64::from(size.max(1));
    let offset = (i64::from(position) - i64::from(origin)).clamp(0, size - 1);
    let value = (offset * 65536 + size - 1) / size;
    value.min(65535) as i32
}

/// One event as Win32's structure.
fn to_win32(input: Input, (x0, y0, width, height): (i32, i32, i32, i32)) -> INPUT {
    let mouse = |dx: i32, dy: i32, data: u32, flags: u32| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let key = |vk: u16, scan: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let up = |down: bool| if down { 0 } else { KEYEVENTF_KEYUP };
    match input {
        Input::MoveTo { x, y } => mouse(
            normalized(x, x0, width),
            normalized(y, y0, height),
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ),
        Input::Button { button, down } => {
            let (data, flags) = match (button, down) {
                (MouseButton::Left, true) => (0, MOUSEEVENTF_LEFTDOWN),
                (MouseButton::Left, false) => (0, MOUSEEVENTF_LEFTUP),
                (MouseButton::Right, true) => (0, MOUSEEVENTF_RIGHTDOWN),
                (MouseButton::Right, false) => (0, MOUSEEVENTF_RIGHTUP),
                (MouseButton::Middle, true) => (0, MOUSEEVENTF_MIDDLEDOWN),
                (MouseButton::Middle, false) => (0, MOUSEEVENTF_MIDDLEUP),
                // XBUTTON1 and XBUTTON2.
                (MouseButton::Back, true) => (1, MOUSEEVENTF_XDOWN),
                (MouseButton::Back, false) => (1, MOUSEEVENTF_XUP),
                (MouseButton::Forward, true) => (2, MOUSEEVENTF_XDOWN),
                (MouseButton::Forward, false) => (2, MOUSEEVENTF_XUP),
            };
            mouse(0, 0, data, flags)
        }
        Input::Wheel { delta } => mouse(0, 0, delta.cast_unsigned(), MOUSEEVENTF_WHEEL),
        Input::HorizontalWheel { delta } => mouse(0, 0, delta.cast_unsigned(), MOUSEEVENTF_HWHEEL),
        Input::Scan {
            code,
            extended,
            down,
        } => {
            let extended = if extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
            key(0, code, KEYEVENTF_SCANCODE | extended | up(down))
        }
        Input::Virtual { key: vk, down } => key(vk, 0, up(down)),
        Input::Unicode { unit, down } => key(0, unit, KEYEVENTF_UNICODE | up(down)),
    }
}

/// A keyboard layout, as Windows names it (an `HKL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout(isize);

/// The key that types a character in a layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutKey {
    /// Its scan code without the prefix.
    pub code: u16,
    /// It comes with the `E0` prefix.
    pub extended: bool,
    /// The modifiers it needs for the character: 1 Shift, 2 Ctrl, 4 Alt.
    pub shift_state: u8,
}

impl Layout {
    /// The layout of the thread that owns `window`, which is the layout
    /// Windows translates keys sent to that window with; `None` when the
    /// window is gone.
    pub fn of(window: crate::desktop::Window) -> Option<Self> {
        let hwnd = window.raw() as windows_sys::Win32::Foundation::HWND;
        // SAFETY: plain query; any value is accepted as the window.
        let thread = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                hwnd,
                std::ptr::null_mut(),
            )
        };
        if thread == 0 {
            return None;
        }
        // SAFETY: plain query on a thread id.
        let layout = unsafe { GetKeyboardLayout(thread) };
        (!layout.is_null()).then_some(Self(layout as isize))
    }

    /// The key that types the UTF-16 unit `character` in this layout, or
    /// `None` when no key does.
    pub fn key_for(self, character: u16) -> Option<LayoutKey> {
        let layout = self.0 as HKL;
        // Never a numpad key, also for `/`, `-` or `.`: VkKeyScanExW ignores
        // VK_NUMPAD0 through VK_DIVIDE and answers from the main block only
        // (its documentation's remarks).
        // SAFETY: plain query with a layout handle Windows gave.
        let found = unsafe { VkKeyScanExW(character, layout) };
        if found == -1 {
            return None;
        }
        let [virtual_key, shift_state] = found.to_le_bytes();
        // SAFETY: plain query with a layout handle Windows gave.
        let scan = unsafe { MapVirtualKeyExW(u32::from(virtual_key), MAPVK_VK_TO_VSC_EX, layout) };
        if scan == 0 {
            return None;
        }
        Some(LayoutKey {
            code: (scan & 0xff) as u16,
            extended: scan & 0xff00 == 0xe000,
            shift_state,
        })
    }
}

/// Whether the key with virtual-key code `key` is down now, as Windows
/// sees it: held by the person at the machine or by input sent earlier.
pub fn is_down(key: u16) -> bool {
    // SAFETY: plain query.
    let state = unsafe { GetAsyncKeyState(i32::from(key)) };
    state.cast_unsigned() & 0x8000 != 0
}

/// The keyboard repeat the user set in Windows: the delay before a held key
/// repeats and the time between repeats.
pub fn repeat_settings() -> io::Result<(Duration, Duration)> {
    let mut delay = 0_u32;
    let mut speed = 0_u32;
    // SAFETY: both actions fill a DWORD through the pointer.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETKEYBOARDDELAY, 0, (&raw mut delay).cast(), 0) != 0
            && SystemParametersInfoW(SPI_GETKEYBOARDSPEED, 0, (&raw mut speed).cast(), 0) != 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok(repeat_from(delay, speed))
}

/// The repeat delay and interval for Windows' settings: a delay of 0 to 3
/// is 250 ms to 1 s, a speed of 0 to 31 about 2.5 to 30 repeats a second.
pub fn repeat_from(delay: u32, speed: u32) -> (Duration, Duration) {
    let delay = Duration::from_millis(250 * u64::from(delay.min(3) + 1));
    let rate = 2.5 + f64::from(speed.min(31)) * (27.5 / 31.0);
    (delay, Duration::from_secs_f64(1.0 / rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pixel of an axis survives the trip to the 0 to 65535 scale and
    /// back the way Windows maps it, on screens of odd and even sizes and
    /// with an origin left of the primary monitor.
    #[test]
    fn normalized_positions_land_on_their_pixel() {
        for (origin, size) in [(0, 1920), (-2560, 7680), (0, 1366), (-1, 3)] {
            for position in origin..origin + size {
                let value = i64::from(normalized(position, origin, size));
                let back = value * i64::from(size) / 65536 + i64::from(origin);
                assert_eq!(back, i64::from(position), "size {size}, origin {origin}");
            }
        }
    }
}
