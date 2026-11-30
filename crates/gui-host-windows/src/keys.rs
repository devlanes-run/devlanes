//! Physical keys: the protocol's USB HID codes as the scan codes (set 1) a
//! PC keyboard sends.
//!
//! Windows translates a scan code with the layout of the window that gets
//! it, which on a Windows host is the person's, not a US one. A viewer sends
//! a shortcut on a letter or a US punctuation key as the US key that types
//! its character, so the host sends the key that types that character in
//! the target's layout when one does without a modifier ([`mapped`]): Ctrl+Z
//! is Ctrl+Z on a German or AZERTY host too. Other keys, the digit row among
//! them, go by their position, as the shortcut rule says.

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

/// A keyboard layout, as far as the host needs one.
pub(crate) trait LayoutKeys {
    /// The key that types `character` with no modifier held, if one does.
    fn unshifted(&self, character: char) -> Option<Scan>;
}

/// The character a US layout types on the letter or punctuation key
/// `code` without a modifier: the keys a viewer sends by character.
fn us_character(code: KeyCode) -> Option<char> {
    let punctuation = [
        (keys::BACKQUOTE, '`'),
        (keys::MINUS, '-'),
        (keys::EQUAL, '='),
        (keys::BRACKET_LEFT, '['),
        (keys::BRACKET_RIGHT, ']'),
        (keys::BACKSLASH, '\\'),
        (keys::SEMICOLON, ';'),
        (keys::QUOTE, '\''),
        (keys::COMMA, ','),
        (keys::PERIOD, '.'),
        (keys::SLASH, '/'),
    ];
    (b'a'..=b'z')
        .find(|letter| keys::letter(*letter) == Some(code))
        .map(char::from)
        .or_else(|| {
            punctuation
                .into_iter()
                .find(|(key, _)| *key == code)
                .map(|(_, character)| character)
        })
}

/// The key to send for `code` into a window of `layout`: for a letter or US
/// punctuation key, the key that types the same character in that layout
/// without a modifier; otherwise, or when the layout has no such key, the
/// key at the same position ([`scan`]).
pub(crate) fn mapped(code: KeyCode, layout: &impl LayoutKeys) -> Option<Scan> {
    us_character(code)
        .and_then(|character| layout.unshifted(character))
        .or_else(|| scan(code))
}

/// The key to press for `code` while the keys `held` are down: [`mapped`],
/// or when that key is down already (two codes that map to one key, such as
/// US Minus by character and US Slash by position on a German layout), the
/// key at `code`'s position; `None` when that is down too, so no key goes
/// down twice and one release never lifts two.
pub(crate) fn to_press(code: KeyCode, layout: &impl LayoutKeys, held: &[Scan]) -> Option<Scan> {
    let free = |scan: &Scan| !held.contains(scan);
    mapped(code, layout)
        .filter(free)
        .or_else(|| scan(code).filter(free))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A layout given as the scan code of each character it types without
    /// a modifier, for the characters these tests use; every other
    /// character, like those of the US layout's main block, sits where the
    /// US layout has it unless the layout moved or shifted it.
    struct Fake {
        moved: &'static [(char, u16)],
        shifted: &'static [char],
    }

    impl LayoutKeys for Fake {
        fn unshifted(&self, character: char) -> Option<Scan> {
            if self.shifted.contains(&character) {
                return None;
            }
            if let Some((_, code)) = self.moved.iter().find(|(c, _)| *c == character) {
                return Some(plain(*code));
            }
            let us = (b'a'..=b'z')
                .find(|l| char::from(*l) == character)
                .and_then(keys::letter)
                .or_else(|| keys::us_key(character))?;
            scan(us)
        }
    }

    /// The keys from layouts the shortcut rule names: Ctrl+Z, Ctrl+Y,
    /// Ctrl+A, Ctrl+W, Ctrl+V and Ctrl+- reach the app as those letters, and
    /// a character the layout types only with a modifier, or a digit, goes
    /// by position.
    #[test]
    fn shortcut_keys_follow_the_hosts_layout() {
        let us = Fake {
            moved: &[],
            shifted: &[],
        };
        let german = Fake {
            moved: &[('y', 0x2c), ('z', 0x15), ('-', 0x35)],
            shifted: &['/', '[', ']', ';', '\'', '`', '\\', '='],
        };
        let azerty = Fake {
            moved: &[
                ('a', 0x10),
                ('q', 0x1e),
                ('z', 0x11),
                ('w', 0x2c),
                ('m', 0x27),
                (',', 0x32),
                (';', 0x33),
                ('-', 0x07),
            ],
            shifted: &['.', '/'],
        };
        let dvorak = Fake {
            moved: &[('v', 0x34), ('z', 0x35), ('-', 0x28), ('/', 0x1a)],
            shifted: &[],
        };
        let letter = |l| keys::letter(l).expect("a letter");
        let at = |layout: &Fake, code| mapped(code, layout).map(|scan| scan.code);
        assert_eq!(at(&us, letter(b'z')), Some(0x2c));
        assert_eq!(at(&german, letter(b'z')), Some(0x15));
        assert_eq!(at(&german, letter(b'y')), Some(0x2c));
        assert_eq!(at(&german, keys::MINUS), Some(0x35));
        assert_eq!(
            at(&german, keys::SLASH),
            Some(0x35),
            "by position: German types / with Shift"
        );
        assert_eq!(at(&azerty, letter(b'a')), Some(0x10));
        assert_eq!(at(&azerty, letter(b'w')), Some(0x2c));
        assert_eq!(
            at(&azerty, keys::digit(b'1').expect("1")),
            Some(0x02),
            "digits by position"
        );
        assert_eq!(at(&dvorak, letter(b'v')), Some(0x34));
        assert_eq!(at(&dvorak, keys::ENTER), Some(0x1c));

        // On German, Minus by character and Slash by position are one key:
        // with one held the other goes by position, or not at all.
        let held = |code| [mapped(code, &german).expect("a key")];
        let press = |code, held: &[Scan]| to_press(code, &german, held).map(|scan| scan.code);
        assert_eq!(press(keys::SLASH, &held(keys::MINUS)), None);
        assert_eq!(press(keys::MINUS, &held(keys::SLASH)), Some(0x0c));
        assert_eq!(press(keys::MINUS, &[]), Some(0x35));
    }
}
