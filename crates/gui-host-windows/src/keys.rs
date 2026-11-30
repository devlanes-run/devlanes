//! Physical keys: the protocol's USB HID codes as the scan codes (set 1) a
//! PC keyboard sends, so a key is the same place on the keyboard whatever
//! layout the host has.

use devlanes_gui_proto::{KeyCode, keys};

/// A key as `SendInput` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Scan {
    /// The scan code without its prefix.
    pub(crate) code: u16,
    /// It comes with the `E0` prefix.
    pub(crate) extended: bool,
}

/// A key without the `E0` prefix.
const fn plain(code: u16) -> Scan {
    Scan {
        code,
        extended: false,
    }
}

/// A key with the `E0` prefix.
const fn extended(code: u16) -> Scan {
    Scan {
        code,
        extended: true,
    }
}

/// A modifier key, which typing releases around text and restores after.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Modifier {
    ShiftLeft,
    ShiftRight,
    ControlLeft,
    ControlRight,
    AltLeft,
    AltRight,
    MetaLeft,
    MetaRight,
}

impl Modifier {
    /// Every modifier.
    pub(crate) const ALL: [Self; 8] = [
        Self::ShiftLeft,
        Self::ShiftRight,
        Self::ControlLeft,
        Self::ControlRight,
        Self::AltLeft,
        Self::AltRight,
        Self::MetaLeft,
        Self::MetaRight,
    ];

    /// The modifier a key is, if it is one.
    pub(crate) fn of(code: KeyCode) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|modifier| modifier.code() == code)
    }

    /// Its protocol code.
    pub(crate) fn code(self) -> KeyCode {
        match self {
            Self::ShiftLeft => keys::SHIFT_LEFT,
            Self::ShiftRight => keys::SHIFT_RIGHT,
            Self::ControlLeft => keys::CONTROL_LEFT,
            Self::ControlRight => keys::CONTROL_RIGHT,
            Self::AltLeft => keys::ALT_LEFT,
            Self::AltRight => keys::ALT_RIGHT,
            Self::MetaLeft => keys::META_LEFT,
            Self::MetaRight => keys::META_RIGHT,
        }
    }

    /// Its scan code.
    pub(crate) fn scan(self) -> Scan {
        match self {
            Self::ShiftLeft => plain(0x2a),
            Self::ShiftRight => plain(0x36),
            Self::ControlLeft => plain(0x1d),
            Self::ControlRight => extended(0x1d),
            Self::AltLeft => plain(0x38),
            Self::AltRight => extended(0x38),
            Self::MetaLeft => extended(0x5b),
            Self::MetaRight => extended(0x5c),
        }
    }

    /// Its virtual-key code, which tells whether Windows has it down.
    pub(crate) fn virtual_key(self) -> u16 {
        match self {
            Self::ShiftLeft => 0xa0,
            Self::ShiftRight => 0xa1,
            Self::ControlLeft => 0xa2,
            Self::ControlRight => 0xa3,
            Self::AltLeft => 0xa4,
            Self::AltRight => 0xa5,
            Self::MetaLeft => 0x5b,
            Self::MetaRight => 0x5c,
        }
    }

    /// Whether releasing it alone does something in Windows: Alt opens the
    /// focused window's menu bar, the Windows key the Start menu.
    pub(crate) fn acts_on_release(self) -> bool {
        matches!(
            self,
            Self::AltLeft | Self::AltRight | Self::MetaLeft | Self::MetaRight
        )
    }
}

/// The scan code of `code`, or `None` for a key a PC keyboard does not have.
pub(crate) fn scan(code: KeyCode) -> Option<Scan> {
    if let Some(modifier) = Modifier::of(code) {
        return Some(modifier.scan());
    }
    table()
        .into_iter()
        .find(|(key, _)| *key == Some(code))
        .map(|(_, scan)| scan)
}

/// Every key but the modifiers, by its protocol code.
fn table() -> Vec<(Option<KeyCode>, Scan)> {
    const LETTERS: [u16; 26] = [
        0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c,
    ];
    // 1 to 9, then 0.
    const DIGITS: [u16; 10] = [0x0b, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a];
    const FUNCTIONS: [u16; 24] = [
        0x3b, 0x3c, 0x3d, 0x3e, 0x3f, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58, 0x64, 0x65, 0x66,
        0x67, 0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x76,
    ];
    // 0 to 9.
    const KEYPAD: [u16; 10] = [0x52, 0x4f, 0x50, 0x51, 0x4b, 0x4c, 0x4d, 0x47, 0x48, 0x49];
    let mut table = Vec::with_capacity(128);
    for (at, code) in LETTERS.into_iter().enumerate() {
        table.push((keys::letter(b'a' + at as u8), plain(code)));
    }
    for (at, code) in DIGITS.into_iter().enumerate() {
        table.push((keys::digit(b'0' + at as u8), plain(code)));
    }
    for (at, code) in FUNCTIONS.into_iter().enumerate() {
        table.push((keys::function(at as u8 + 1), plain(code)));
    }
    for (at, code) in KEYPAD.into_iter().enumerate() {
        table.push((keys::keypad_digit(b'0' + at as u8), plain(code)));
    }
    let named = [
        (keys::ENTER, plain(0x1c)),
        (keys::ESCAPE, plain(0x01)),
        (keys::BACKSPACE, plain(0x0e)),
        (keys::TAB, plain(0x0f)),
        (keys::SPACE, plain(0x39)),
        (keys::MINUS, plain(0x0c)),
        (keys::EQUAL, plain(0x0d)),
        (keys::BRACKET_LEFT, plain(0x1a)),
        (keys::BRACKET_RIGHT, plain(0x1b)),
        (keys::BACKSLASH, plain(0x2b)),
        (keys::NON_US_HASH, plain(0x2b)),
        (keys::SEMICOLON, plain(0x27)),
        (keys::QUOTE, plain(0x28)),
        (keys::BACKQUOTE, plain(0x29)),
        (keys::COMMA, plain(0x33)),
        (keys::PERIOD, plain(0x34)),
        (keys::SLASH, plain(0x35)),
        (keys::CAPS_LOCK, plain(0x3a)),
        (keys::PRINT_SCREEN, extended(0x37)),
        (keys::SCROLL_LOCK, plain(0x46)),
        // Pause is left out: its scan code has an E1 prefix, which SendInput
        // cannot send.
        (keys::INSERT, extended(0x52)),
        (keys::HOME, extended(0x47)),
        (keys::PAGE_UP, extended(0x49)),
        (keys::DELETE, extended(0x53)),
        (keys::END, extended(0x4f)),
        (keys::PAGE_DOWN, extended(0x51)),
        (keys::RIGHT, extended(0x4d)),
        (keys::LEFT, extended(0x4b)),
        (keys::DOWN, extended(0x50)),
        (keys::UP, extended(0x48)),
        // Without the prefix SendInput takes 45 for Pause.
        (keys::NUM_LOCK, extended(0x45)),
        (keys::KEYPAD_DIVIDE, extended(0x35)),
        (keys::KEYPAD_MULTIPLY, plain(0x37)),
        (keys::KEYPAD_SUBTRACT, plain(0x4a)),
        (keys::KEYPAD_ADD, plain(0x4e)),
        (keys::KEYPAD_ENTER, extended(0x1c)),
        (keys::KEYPAD_DECIMAL, plain(0x53)),
        (keys::KEYPAD_EQUAL, plain(0x59)),
        (keys::INTL_BACKSLASH, plain(0x56)),
        (keys::CONTEXT_MENU, extended(0x5d)),
        (keys::INTL_RO, plain(0x73)),
        (keys::KANA_MODE, plain(0x70)),
        (keys::INTL_YEN, plain(0x7d)),
        (keys::CONVERT, plain(0x79)),
        (keys::NON_CONVERT, plain(0x7b)),
        (keys::LANG1, plain(0xf2)),
        (keys::LANG2, plain(0xf1)),
        (keys::MEDIA_NEXT, extended(0x19)),
        (keys::MEDIA_PREVIOUS, extended(0x10)),
        (keys::MEDIA_STOP, extended(0x24)),
        (keys::MEDIA_PLAY_PAUSE, extended(0x22)),
        (keys::VOLUME_MUTE, extended(0x20)),
        (keys::VOLUME_UP, extended(0x30)),
        (keys::VOLUME_DOWN, extended(0x2e)),
    ];
    table.extend(named.into_iter().map(|(key, scan)| (Some(key), scan)));
    table
}
