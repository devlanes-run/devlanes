//! Physical keys and buttons as the Linux input layer numbers them.

use devlanes_gui_proto::{Buttons, KeyCode};

/// xkb key codes are evdev codes plus 8, a leftover of X11.
pub(crate) const XKB_OFFSET: u32 = 8;

/// The evdev code of a HID usage on the keyboard page, as the kernel's HID
/// driver maps it (`hid_keyboard` in `drivers/hid/hid-input.c`); 0 where it
/// maps none.
const KEYBOARD: [u16; 0xe8] = {
    let mut map = [0u16; 0xe8];
    // a to z, in the evdev order of a QWERTY board.
    let letters = [
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47,
        17, 45, 21, 44,
    ];
    let mut i = 0;
    while i < letters.len() {
        map[0x04 + i] = letters[i];
        i += 1;
    }
    // 1 to 9, then 0.
    let mut digit = 0;
    while digit < 10 {
        map[0x1e + digit] = 2 + digit as u16;
        digit += 1;
    }
    let rest: [(usize, u16); 81] = [
        (0x28, 28),  // Enter
        (0x29, 1),   // Escape
        (0x2a, 14),  // Backspace
        (0x2b, 15),  // Tab
        (0x2c, 57),  // Space
        (0x2d, 12),  // Minus
        (0x2e, 13),  // Equal
        (0x2f, 26),  // Left bracket
        (0x30, 27),  // Right bracket
        (0x31, 43),  // Backslash
        (0x32, 43),  // Non-US hash, the same key as backslash
        (0x33, 39),  // Semicolon
        (0x34, 40),  // Quote
        (0x35, 41),  // Backquote
        (0x36, 51),  // Comma
        (0x37, 52),  // Period
        (0x38, 53),  // Slash
        (0x39, 58),  // Caps Lock
        (0x3a, 59),  // F1
        (0x3b, 60),  // F2
        (0x3c, 61),  // F3
        (0x3d, 62),  // F4
        (0x3e, 63),  // F5
        (0x3f, 64),  // F6
        (0x40, 65),  // F7
        (0x41, 66),  // F8
        (0x42, 67),  // F9
        (0x43, 68),  // F10
        (0x44, 87),  // F11
        (0x45, 88),  // F12
        (0x46, 99),  // Print Screen (SysRq)
        (0x47, 70),  // Scroll Lock
        (0x48, 119), // Pause
        (0x49, 110), // Insert
        (0x4a, 102), // Home
        (0x4b, 104), // Page Up
        (0x4c, 111), // Delete
        (0x4d, 107), // End
        (0x4e, 109), // Page Down
        (0x4f, 106), // Right
        (0x50, 105), // Left
        (0x51, 108), // Down
        (0x52, 103), // Up
        (0x53, 69),  // Num Lock
        (0x54, 98),  // Keypad divide
        (0x55, 55),  // Keypad multiply
        (0x56, 74),  // Keypad subtract
        (0x57, 78),  // Keypad add
        (0x58, 96),  // Keypad Enter
        (0x59, 79),  // Keypad 1
        (0x5a, 80),  // Keypad 2
        (0x5b, 81),  // Keypad 3
        (0x5c, 75),  // Keypad 4
        (0x5d, 76),  // Keypad 5
        (0x5e, 77),  // Keypad 6
        (0x5f, 71),  // Keypad 7
        (0x60, 72),  // Keypad 8
        (0x61, 73),  // Keypad 9
        (0x62, 82),  // Keypad 0
        (0x63, 83),  // Keypad decimal
        (0x64, 86),  // The key between left Shift and Z (102ND)
        (0x65, 127), // Context menu (Compose)
        (0x67, 117), // Keypad equal
        (0x87, 89),  // Ro
        (0x88, 93),  // Katakana and hiragana
        (0x89, 124), // Yen
        (0x8a, 92),  // Henkan
        (0x8b, 94),  // Muhenkan
        (0x90, 122), // Hangeul
        (0x91, 123), // Hanja
        (0xe0, 29),  // Left Control
        (0xe1, 42),  // Left Shift
        (0xe2, 56),  // Left Alt
        (0xe3, 125), // Left Meta
        (0xe4, 97),  // Right Control
        (0xe5, 54),  // Right Shift
        (0xe6, 100), // Right Alt
        (0xe7, 126), // Right Meta
        (0x68, 183), // F13
        (0x73, 194), // F24
        (0x66, 116), // Power
    ];
    let mut j = 0;
    while j < rest.len() {
        map[rest[j].0] = rest[j].1;
        j += 1;
    }
    // F14 to F23, between the two ends set above.
    let mut f = 1;
    while f < 11 {
        map[0x68 + f] = 183 + f as u16;
        f += 1;
    }
    map
};

/// The evdev code of `key`, or `None` for a key this keyboard has no code for.
pub(crate) fn evdev(key: KeyCode) -> Option<u32> {
    let usage = usize::from(key.usage());
    let code = match key.page() {
        KeyCode::KEYBOARD_PAGE => KEYBOARD.get(usage).copied().unwrap_or(0),
        KeyCode::CONSUMER_PAGE => match usage {
            0xb5 => 163, // Next song
            0xb6 => 165, // Previous song
            0xb7 => 166, // Stop
            0xcd => 164, // Play and pause
            0xe2 => 113, // Mute
            0xe9 => 115, // Volume up
            0xea => 114, // Volume down
            _ => 0,
        },
        _ => 0,
    };
    (code != 0).then_some(u32::from(code))
}

/// Each protocol button with its evdev code (`BTN_LEFT` and on).
pub(crate) const BUTTONS: [(Buttons, u32); 5] = [
    (Buttons::LEFT, 0x110),
    (Buttons::RIGHT, 0x111),
    (Buttons::MIDDLE, 0x112),
    (Buttons::BACK, 0x113),
    (Buttons::FORWARD, 0x114),
];

#[cfg(test)]
mod tests {
    use devlanes_gui_proto::keys;

    use super::*;

    /// Keys of every kind map as the kernel maps them, and keys without a
    /// Linux code map to nothing.
    #[test]
    fn hid_usages_map_to_evdev_codes() {
        let letter = |c| keys::letter(c).expect("letter");
        assert_eq!(evdev(letter(b'a')), Some(30));
        assert_eq!(evdev(letter(b'z')), Some(44));
        assert_eq!(evdev(keys::digit(b'1').expect("digit")), Some(2));
        assert_eq!(evdev(keys::digit(b'0').expect("digit")), Some(11));
        assert_eq!(evdev(keys::function(12).expect("F12")), Some(88));
        assert_eq!(evdev(keys::function(17).expect("F17")), Some(187));
        assert_eq!(evdev(keys::function(24).expect("F24")), Some(194));
        assert_eq!(evdev(keys::ENTER), Some(28));
        assert_eq!(evdev(keys::ALT_RIGHT), Some(100));
        assert_eq!(evdev(keys::SHIFT_LEFT), Some(42));
        assert_eq!(evdev(keys::VOLUME_UP), Some(115));
        assert_eq!(evdev(KeyCode::keyboard(0x01)), None);
        assert_eq!(evdev(KeyCode::new(0x01, 0x30)), None);
    }
}
