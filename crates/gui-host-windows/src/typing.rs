//! What the host injects for text and physical keys, given the modifiers
//! Windows has down at that moment: the viewer's, which the host pressed
//! for it, and the person's at the machine. Pure, so the sequences are
//! tested without a desktop.

use std::time::{Duration, Instant};

use devlanes_gui_proto::KeyCode;
use devlanes_sys_windows::input::Input;

use crate::keys::{Modifier, Scan};

/// An unassigned virtual key, pressed and released before Alt or the
/// Windows key is released, so the release does not open the focused
/// window's menu bar or the Start menu.
const MASK_KEY: u16 = 0xe8;

/// `scan` going down or up.
fn key(scan: Scan, down: bool) -> Input {
    Input::Scan {
        code: scan.code,
        extended: scan.extended,
        down,
    }
}

/// Releases `held`, masked when one of them acts on release.
fn release(held: &[Modifier], out: &mut Vec<Input>) {
    if held.iter().any(|modifier| modifier.acts_on_release()) {
        out.push(Input::Virtual {
            key: MASK_KEY,
            down: true,
        });
        out.push(Input::Virtual {
            key: MASK_KEY,
            down: false,
        });
    }
    out.extend(held.iter().map(|modifier| key(modifier.scan(), false)));
}

/// Presses `held`.
fn press(held: &[Modifier], out: &mut Vec<Input>) {
    out.extend(held.iter().map(|modifier| key(modifier.scan(), true)));
}

/// Types `text` exactly as given whatever modifiers are `down` now: they
/// are released first and pressed again after, so Shift does not change a
/// character and Ctrl or Alt do not turn one into a shortcut. Characters
/// go as Unicode input, which needs no key of the host's layout; line
/// breaks and tabs go as the Enter and Tab keys, which apps act on.
pub(crate) fn text(text: &str, down: &[Modifier]) -> Vec<Input> {
    let enter = crate::keys::scan(devlanes_gui_proto::keys::ENTER);
    let tab = crate::keys::scan(devlanes_gui_proto::keys::TAB);
    let mut out = Vec::with_capacity(text.len() * 2 + 2 * down.len() + 2);
    release(down, &mut out);
    let mut after_return = false;
    for character in text.chars() {
        let as_key = match character {
            // A CRLF line break is one Enter.
            '\n' if after_return => None,
            '\r' | '\n' => enter,
            '\t' => tab,
            _ => None,
        };
        after_return = character == '\r';
        if character == '\n' && as_key.is_none() {
            continue;
        }
        match as_key {
            Some(scan) => {
                out.push(key(scan, true));
                out.push(key(scan, false));
            }
            // Each UTF-16 unit down and up, a surrogate pair half by half, as
            // Chrome Remote Desktop sends text (`HandleText` in
            // remoting/host/input_injector_win.cc) and as Windows' emoji panel
            // does (seen in crossterm-rs/crossterm#1072). Windows makes each
            // unit a VK_PACKET key with one WM_CHAR, and apps join the pair.
            None => {
                let mut units = [0_u16; 2];
                for unit in character.encode_utf16(&mut units) {
                    out.push(Input::Unicode {
                        unit: *unit,
                        down: true,
                    });
                    out.push(Input::Unicode {
                        unit: *unit,
                        down: false,
                    });
                }
            }
        }
    }
    press(down, &mut out);
    out
}

/// The most UTF-16 units of text typed in one `SendInput` call: two events
/// each, plus the mask and every modifier released and pressed again, stay
/// under the 512 events `input::send` hands Windows at once, so each chunk
/// reaches the input queue whole.
pub(crate) const CHUNK_UNITS: usize = 240;

/// `text` cut into chunks of at most `max_units` UTF-16 units, on character
/// boundaries and never inside a CRLF line break, which would type two
/// Enters.
pub(crate) fn chunks(text: &str, max_units: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    let (mut start, mut units) = (0, 0);
    let mut previous = None;
    for (at, character) in text.char_indices() {
        let width = character.len_utf16();
        let splits_crlf = previous == Some('\r') && character == '\n';
        if units + width > max_units && at > start && !splits_crlf {
            chunks.push(&text[start..at]);
            (start, units) = (at, 0);
        }
        units += width;
        previous = Some(character);
    }
    if start < text.len() {
        chunks.push(&text[start..]);
    }
    chunks
}

/// Presses `scan` with exactly the modifiers `wanted` (the viewer's) held:
/// modifiers that are `down` without being wanted (the person's at the
/// machine) are released around the press and pressed again after it, and
/// wanted ones Windows does not have down any more (the person released a
/// key the viewer holds too) are pressed and stay down.
pub(crate) fn key_press(scan: Scan, wanted: &[Modifier], down: &[Modifier]) -> Vec<Input> {
    let extra: Vec<Modifier> = down
        .iter()
        .copied()
        .filter(|m| !wanted.contains(m))
        .collect();
    let missing: Vec<Modifier> = wanted
        .iter()
        .copied()
        .filter(|m| !down.contains(m))
        .collect();
    let mut out = Vec::new();
    release(&extra, &mut out);
    press(&missing, &mut out);
    out.push(key(scan, true));
    press(&extra, &mut out);
    out
}

/// The repeats of the last physical key held, as a keyboard makes them: the
/// viewer sends none, since its own OS repeats are dropped.
#[derive(Debug)]
pub(crate) struct Repeater {
    delay: Duration,
    interval: Duration,
    /// The key that repeats and when it repeats next.
    held: Option<(KeyCode, Instant)>,
}

impl Repeater {
    /// Repeats after `delay`, then every `interval`.
    pub(crate) fn new(delay: Duration, interval: Duration) -> Self {
        Self {
            delay,
            interval,
            held: None,
        }
    }

    /// `code` went down at `now`: it repeats from now on, instead of any
    /// key that repeated before.
    pub(crate) fn press(&mut self, code: KeyCode, now: Instant) {
        self.held = Some((code, now + self.delay));
    }

    /// `code` went up: it stops repeating.
    pub(crate) fn release(&mut self, code: KeyCode) {
        if self.held.is_some_and(|(held, _)| held == code) {
            self.held = None;
        }
    }

    /// Nothing repeats any more.
    pub(crate) fn stop(&mut self) {
        self.held = None;
    }

    /// When the next repeat is due.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.held.map(|(_, due)| due)
    }

    /// The key to repeat once at `now`, if one is due. A repeat that came
    /// late is sent once, and the next follows an interval after `now`, as a
    /// keyboard's do: a stalled host does not burst.
    pub(crate) fn due(&mut self, now: Instant) -> Option<KeyCode> {
        let (code, due) = self.held?;
        if now < due {
            return None;
        }
        self.held = Some((code, now + self.interval));
        Some(code)
    }
}

#[cfg(test)]
mod tests {
    use devlanes_gui_proto::keys;

    use super::*;

    /// What a sequence does, in words a failure can show.
    fn describe(inputs: &[Input]) -> Vec<String> {
        inputs
            .iter()
            .map(|input| match input {
                Input::Scan {
                    code,
                    extended,
                    down,
                } => format!(
                    "{}{code:02x}{}",
                    if *extended { "e0 " } else { "" },
                    if *down { " down" } else { " up" }
                ),
                Input::Virtual { key, down } => {
                    format!("vk {key:02x}{}", if *down { " down" } else { " up" })
                }
                Input::Unicode { unit, down } => format!(
                    "{}{}",
                    char::from_u32(u32::from(*unit)).unwrap_or('?'),
                    if *down { " down" } else { " up" }
                ),
                other => format!("{other:?}"),
            })
            .collect()
    }

    /// Text typed while a viewer holds Control and right Alt (AltGr on a
    /// Windows viewer) arrives as itself: both are released, masked so the
    /// Alt release opens no menu, before the characters, and pressed again
    /// after them; a character outside the basic plane goes as its two
    /// UTF-16 units, and a CRLF line break is one Enter.
    #[test]
    fn text_is_typed_as_given_whatever_is_held() {
        let held = [Modifier::ControlLeft, Modifier::AltRight];
        let got = describe(&text("€\r\n😀", &held));
        let want = [
            "vk e8 down",
            "vk e8 up",
            "1d up",
            "e0 38 up",
            "€ down",
            "€ up",
            "1c down",
            "1c up",
            "? down",
            "? up",
            "? down",
            "? up",
            "1d down",
            "e0 38 down",
        ];
        assert_eq!(got, want);
        // With nothing held there is nothing to release or restore.
        assert_eq!(describe(&text("a", &[])), ["a down", "a up"]);
    }

    /// An emoji goes as its high surrogate down and up, then its low one
    /// down and up, in one call, as Chrome Remote Desktop and Windows' emoji
    /// panel send it.
    #[test]
    fn a_surrogate_pair_goes_half_by_half() {
        let unicode = |unit, down| Input::Unicode { unit, down };
        assert_eq!(
            text("😀", &[]),
            [
                unicode(0xd83d, true),
                unicode(0xd83d, false),
                unicode(0xde00, true),
                unicode(0xde00, false),
            ]
        );
    }

    /// A long text is cut on character boundaries into chunks of at most
    /// the given units, a CRLF and a surrogate pair kept whole, and every
    /// chunk typed with modifiers held is one call that lifts them first and
    /// presses them again last, within the events Windows takes at once.
    #[test]
    fn long_text_goes_in_whole_chunks() {
        assert_eq!(chunks("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(chunks("abc\r\nd", 4), ["abc\r\n", "d"]);
        assert_eq!(chunks("abc😀d", 4), ["abc", "😀d"]);
        assert!(chunks("", 4).is_empty());
        let text = "αβγ😀\r\n".repeat(300);
        let pieces = chunks(&text, CHUNK_UNITS);
        assert_eq!(pieces.concat(), text);
        let held = Modifier::ALL;
        for piece in pieces {
            let sent = super::text(piece, &held);
            assert!(sent.len() <= 512, "{} events", sent.len());
            assert_eq!(
                sent.first(),
                Some(&Input::Virtual {
                    key: MASK_KEY,
                    down: true
                })
            );
            let last = held.last().expect("a modifier").scan();
            assert_eq!(
                sent.last(),
                Some(&Input::Scan {
                    code: last.code,
                    extended: last.extended,
                    down: true
                })
            );
        }
    }

    /// A shortcut from a viewer that holds Control gets exactly Control: a
    /// Shift the person at the machine holds is lifted around the key and
    /// put back, and a Control the person let go of meanwhile is pressed
    /// again for the viewer.
    #[test]
    fn a_key_gets_the_viewers_modifiers_and_not_the_persons() {
        let z = keys::letter(b'z').and_then(crate::keys::scan).expect("Z");
        let got = describe(&key_press(
            z,
            &[Modifier::ControlLeft],
            &[Modifier::ShiftLeft],
        ));
        assert_eq!(got, ["2a up", "1d down", "2c down", "2a down"]);
    }

    /// A held key repeats after the delay and then at the interval, only
    /// the last key pressed repeats, and a late tick sends one repeat.
    #[test]
    fn the_last_key_held_repeats_at_the_users_pace() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let (a, b) = (
            keys::letter(b'a').expect("A"),
            keys::letter(b'b').expect("B"),
        );
        let mut repeater = Repeater::new(ms(500), ms(30));
        repeater.press(a, start);
        assert_eq!(repeater.due(start + ms(499)), None);
        assert_eq!(repeater.due(start + ms(500)), Some(a));
        assert_eq!(repeater.due(start + ms(520)), None);
        assert_eq!(repeater.due(start + ms(530)), Some(a));
        // B takes over; releasing A no longer stops anything.
        repeater.press(b, start + ms(540));
        repeater.release(a);
        assert_eq!(repeater.due(start + ms(1040)), Some(b));
        // Late by a second: one repeat, the next an interval after it.
        assert_eq!(repeater.due(start + ms(2040)), Some(b));
        assert_eq!(repeater.deadline(), Some(start + ms(2070)));
        repeater.release(b);
        assert_eq!(repeater.deadline(), None);
    }
}
