//! Typing text through a keyboard that has no text injection.
//!
//! Wayland apps get keys, not text: a client turns each key into a symbol
//! with the keymap the compositor sent and the modifier state it last
//! reported. So the host owns a US keymap and types `Text` with it:
//!
//! - A character of the main block (letters, digits, punctuation, space,
//!   Enter, Tab) is its key on the US layout, with Shift for the upper level.
//! - Any other character (accented letters, symbols, emoji) gets a spare key
//!   whose only symbol is that character. Spare keys are key codes 203 to
//!   255, which no viewer sends (their evdev codes have no HID usage); a
//!   keymap with the new characters is sent before them, and characters stay
//!   on their keys, least recently used ones replaced first, so repeated text
//!   needs no new keymap. Up to 255 because Xwayland drops higher codes.
//! - An X11 app does not read the keymap that came before its keys: on the
//!   keymap notification it fetches the X server's current one, which may
//!   already be a later keymap when it lags behind. So a spare key typed into
//!   an X11 window keeps its character for [`X11_SETTLE`] after it was last
//!   typed, whichever window the next keymap is for (Xwayland gets every
//!   keymap): until then a later keymap only changes other spare keys, and
//!   text that needs one waits. A Wayland client gets each keymap in order
//!   with its keys and never waits.
//! - Around each character the client is told the modifiers that character
//!   needs (none, or Shift) instead of the ones the viewer holds, so held
//!   Shift, Control or AltGr (Control and Alt on a Windows viewer) never
//!   combine with the text; the held state is told again after it.
//!
//! The host's own state of held keys is never changed by typing.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use smithay::input::keyboard::{ModifiersState, xkb};

use crate::keys::XKB_OFFSET;

/// The keymap the seat starts with and every typing keymap extends: what
/// `evdev`, `pc105` and `us` give, spelled out so the spare keys can be
/// overridden in the same text.
const RULES: &str = r#"xkb_keycodes { include "evdev+aliases(qwerty)" };
  xkb_types { include "complete" };
  xkb_compat { include "complete" };"#;

/// The symbols of the US layout.
const SYMBOLS: &str = r#"include "pc+us+inet(evdev)""#;

/// The evdev codes of the main block: the keys whose upper level is Shift.
const MAIN_BLOCK: [u32; 48] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, // digits, minus, equal
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, // q to ]
    30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, // a to `
    43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 57, // \ to /, space
];

/// Spare xkb key codes, as described above.
const SPARE: std::ops::RangeInclusive<u32> = 203..=255;

/// How long a spare key typed into an X11 window keeps its character: the
/// time an X11 app may take to read the keys it was sent before the keymap
/// it fetches changes under them. A busy app lagging longer than this can
/// still read a few keys with a later keymap's characters.
pub(crate) const X11_SETTLE: Duration = Duration::from_millis(250);

/// The evdev codes of Enter and Tab, which type a newline and a tab.
const ENTER: u32 = 28;
const TAB: u32 = 15;

/// Why the keymap could not be built.
#[derive(Debug, thiserror::Error)]
#[error(
    "the US keyboard layout of xkeyboard-config does not compile; install the xkb-data package (Debian, Ubuntu) or xkeyboard-config (Fedora, Arch, Alpine)"
)]
pub(crate) struct KeymapMissing;

/// One key to tap, as the seat names it, and whether it needs Shift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tap {
    /// The xkb key code.
    pub code: u32,
    /// Whether the character is on the Shift level.
    pub shift: bool,
}

/// A part of a text that one keymap types: send `keymap` (when set), then
/// tap `taps` in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    /// A new keymap to send first.
    pub keymap: Option<String>,
    /// The keys.
    pub taps: Vec<Tap>,
    /// The bytes of the text this step covers, from its start.
    pub consumed: usize,
    /// The rest of the text needs a spare key that is not free before this
    /// time: an X11 app may still read it with its current character.
    pub wait_until: Option<Instant>,
}

/// A spare key's character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Slot {
    /// The character.
    c: char,
    /// The tap count when it was last typed, for least recently used.
    used: u64,
    /// When it was last typed into an X11 window.
    x11: Option<Instant>,
}

impl Slot {
    /// When the key may take another character, if an X11 app read it lately.
    fn free_at(&self) -> Option<Instant> {
        self.x11.map(|at| at + X11_SETTLE)
    }
}

/// The spare keys as a [`Typist::snapshot`] keeps them.
pub(crate) type Snapshot = (Vec<Option<Slot>>, u64);

/// The US layout's characters and the spare keys' characters.
pub(crate) struct Typist {
    /// Each US character's key.
    base: HashMap<char, Tap>,
    /// The xkb names of the spare keys, by code.
    spare_names: Vec<(u32, String)>,
    /// The character on each spare key, and when it was last used.
    spare: Vec<Option<Slot>>,
    /// Counts taps, for least recently used.
    clock: u64,
    /// The Shift modifier's mask.
    shift_mask: u32,
}

impl std::fmt::Debug for Typist {
    /// The spare keys in use.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Typist")
            .field("spare", &self.spare)
            .finish_non_exhaustive()
    }
}

impl Typist {
    /// Compiles the US keymap and reads its characters.
    pub(crate) fn new() -> Result<Self, KeymapMissing> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            keymap_text(&[]),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or(KeymapMissing)?;
        let mut base = HashMap::new();
        for evdev in MAIN_BLOCK {
            let code = evdev + XKB_OFFSET;
            for (level, shift) in [(0, false), (1, true)] {
                let syms = keymap.key_get_syms_by_level(code.into(), 0, level);
                let Some(c) = syms
                    .first()
                    .and_then(|sym| char::from_u32(xkb::keysym_to_utf32(*sym)))
                else {
                    continue;
                };
                base.entry(c).or_insert(Tap { code, shift });
            }
        }
        base.insert('\n', tap(ENTER));
        base.insert('\r', tap(ENTER));
        base.insert('\t', tap(TAB));
        if !base.contains_key(&'a') {
            return Err(KeymapMissing);
        }
        let spare_names = SPARE
            .filter_map(|code| {
                keymap
                    .key_get_name(code.into())
                    .map(|name| (code, name.to_owned()))
            })
            .collect::<Vec<_>>();
        let spare = vec![None; spare_names.len()];
        Ok(Self {
            base,
            spare_names,
            spare,
            clock: 0,
            shift_mask: 1 << keymap.mod_get_index(xkb::MOD_NAME_SHIFT),
        })
    }

    /// The keymap the seat starts with.
    pub(crate) fn base_keymap() -> String {
        keymap_text(&[])
    }

    /// The first step of typing `text`, keeping off the keys in `held` (xkb
    /// codes the viewer holds down, which a tap would release): it ends
    /// where the spare keys run out, and `consumed` says how many bytes of
    /// `text` it covers, so the caller plans the rest later, after this
    /// step's keymap went out. Characters no key can make, such as control
    /// characters, are left out. `now` is when the step's keys go out, and
    /// `to_x11` whether they go to an X11 window: a spare key typed into one
    /// keeps its character for [`X11_SETTLE`], and when the rest of the text
    /// needs such a key, the step ends with `wait_until` set.
    pub(crate) fn plan(
        &mut self,
        text: &str,
        held: &HashSet<u32>,
        now: Instant,
        to_x11: bool,
    ) -> Step {
        let mut taps = Vec::new();
        // The spare keys this step uses, which stay put until it ends.
        let mut pinned: HashSet<usize> = HashSet::new();
        let mut changed = false;
        for (at_byte, c) in text.char_indices() {
            if let Some(&key) = self.base.get(&c).filter(|key| !held.contains(&key.code)) {
                taps.push(key);
                continue;
            }
            let sym = xkb::utf32_to_keysym(c as u32);
            if sym.raw() == 0 {
                continue;
            }
            let at = match self.spare_of(c) {
                Some(at) => at,
                None => match self.free_spare(&pinned, now) {
                    Ok(at) => {
                        self.spare[at] = Some(Slot {
                            c,
                            used: self.clock,
                            x11: None,
                        });
                        changed = true;
                        at
                    }
                    // Every spare key holds a character of this step, or one
                    // an X11 app may still be reading.
                    Err(wait_until) => {
                        let mut step = self.step(changed, taps, at_byte);
                        step.wait_until = wait_until;
                        return step;
                    }
                },
            };
            self.clock += 1;
            if let Some(slot) = self.spare.get_mut(at).and_then(Option::as_mut) {
                slot.used = self.clock;
                if to_x11 {
                    slot.x11 = Some(now);
                }
            }
            pinned.insert(at);
            taps.push(self.spare_tap(at));
        }
        self.step(changed, taps, text.len())
    }

    /// The spare keys as they are, for [`Typist::restore`].
    pub(crate) fn snapshot(&self) -> Snapshot {
        (self.spare.clone(), self.clock)
    }

    /// Puts the spare keys back as a [`Typist::snapshot`] had them, when the
    /// keymap of a step did not go out.
    pub(crate) fn restore(&mut self, snapshot: Snapshot) {
        (self.spare, self.clock) = snapshot;
    }

    /// The modifiers a client must see for `tap`: Shift or nothing.
    pub(crate) fn modifiers(&self, tap: Tap) -> ModifiersState {
        let mut state = ModifiersState::default();
        if tap.shift {
            state.shift = true;
            state.serialized.depressed = self.shift_mask;
        }
        state
    }

    /// A step of `taps` covering `consumed` bytes, with the current keymap
    /// when the spare keys changed.
    fn step(&self, changed: bool, taps: Vec<Tap>, consumed: usize) -> Step {
        let keymap = changed.then(|| {
            let keys: Vec<(&str, char)> = self
                .spare
                .iter()
                .zip(&self.spare_names)
                .filter_map(|(slot, (_, name))| slot.map(|slot| (name.as_str(), slot.c)))
                .collect();
            keymap_text(&keys)
        });
        Step {
            keymap,
            taps,
            consumed,
            wait_until: None,
        }
    }

    /// The spare key that holds `c`.
    fn spare_of(&self, c: char) -> Option<usize> {
        self.spare
            .iter()
            .position(|slot| slot.is_some_and(|slot| slot.c == c))
    }

    /// An empty spare key, else the least recently used one not `pinned` and
    /// not still settling for an X11 app at `now`. Without one, when the
    /// first settling key is free, or `None` when every key holds a
    /// character of this step.
    fn free_spare(&self, pinned: &HashSet<usize>, now: Instant) -> Result<usize, Option<Instant>> {
        if let Some(at) = self.spare.iter().position(Option::is_none) {
            return Ok(at);
        }
        let unpinned = || {
            self.spare
                .iter()
                .enumerate()
                .filter(|(at, _)| !pinned.contains(at))
                .filter_map(|(at, slot)| slot.map(|slot| (at, slot)))
        };
        unpinned()
            .filter(|(_, slot)| slot.free_at().is_none_or(|free| free <= now))
            .min_by_key(|(_, slot)| slot.used)
            .map(|(at, _)| at)
            .ok_or_else(|| unpinned().filter_map(|(_, slot)| slot.free_at()).min())
    }

    /// The tap of spare key `at`.
    fn spare_tap(&self, at: usize) -> Tap {
        Tap {
            code: self.spare_names[at].0,
            shift: false,
        }
    }
}

/// The tap of a key on its first level, by evdev code.
fn tap(evdev: u32) -> Tap {
    Tap {
        code: evdev + XKB_OFFSET,
        shift: false,
    }
}

/// A keymap of the US layout with each named key replaced by one that types
/// its character whatever modifiers are held.
fn keymap_text(spare: &[(&str, char)]) -> String {
    let mut symbols = String::from(SYMBOLS);
    for (name, c) in spare {
        let sym = xkb::keysym_get_name(xkb::utf32_to_keysym(*c as u32));
        symbols.push_str(&format!(
            "\n    override key <{name}> {{ type[Group1] = \"ONE_LEVEL\", symbols[Group1] = [ {sym} ] }};"
        ));
    }
    format!("xkb_keymap {{\n  {RULES}\n  xkb_symbols {{ {symbols}\n  }};\n}};\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keysym each tap of `steps` types under the keymap it is sent with.
    fn typed(steps: &[Step]) -> String {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let mut keymap = keymap_text(&[]);
        let mut out = String::new();
        for step in steps {
            if let Some(next) = &step.keymap {
                keymap = next.clone();
            }
            let compiled = xkb::Keymap::new_from_string(
                &context,
                keymap.clone(),
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
            .expect("keymap compiles");
            for tap in &step.taps {
                let level = u32::from(tap.shift);
                let syms = compiled.key_get_syms_by_level(tap.code.into(), 0, level);
                let c = char::from_u32(xkb::keysym_to_utf32(syms[0])).expect("a character");
                out.push(c);
            }
        }
        out
    }

    /// A typist, or `None` with the reason printed where the keymap data is
    /// missing; where `DEVLANES_REQUIRE_X11` is set (the Linux CI job, which
    /// installs the keymap data with Xwayland) that fails.
    fn typist() -> Option<Typist> {
        match Typist::new() {
            Ok(typist) => Some(typist),
            Err(error) => {
                assert!(
                    std::env::var_os("DEVLANES_REQUIRE_X11").is_none_or(|v| v.is_empty()),
                    "the keymap is required here: {error}"
                );
                eprintln!("skipped: {error}");
                None
            }
        }
    }

    /// Every step of `text` into a Wayland window, planned one after the
    /// other as the compositor does.
    fn plan_all(typist: &mut Typist, text: &str, held: &HashSet<u32>) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            let step = typist.plan(rest, held, Instant::now(), false);
            rest = &rest[step.consumed..];
            steps.push(step);
        }
        steps
    }

    /// Typed into an X11 window, a long text never gives a spare key a new
    /// character within the settle time of its last use: an X11 app that
    /// reads a step's keys only after a later keymap arrived still gets the
    /// step's characters. The rest waits until the keys are free, then
    /// comes out whole.
    #[test]
    fn x11_keys_keep_their_characters_while_an_app_may_read_them() {
        let Some(mut typist) = typist() else { return };
        let text: String = (0..120)
            .filter_map(|i| char::from_u32(0x4e00 + i))
            .collect();
        let start = Instant::now();
        let mut now = start;
        let mut steps: Vec<(Instant, Step)> = Vec::new();
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let step = typist.plan(rest, &HashSet::new(), now, true);
            rest = &rest[step.consumed..];
            // The compositor's next turn, or the time the step waits for.
            let next = step.wait_until.unwrap_or(now + Duration::from_millis(17));
            assert!(next >= now, "a wait in the past");
            steps.push((now, step));
            now = next;
            assert!(steps.len() < 50, "the text never ends");
        }
        let only: Vec<Step> = steps.iter().map(|(_, step)| step.clone()).collect();
        assert_eq!(typed(&only), text);
        // Each step's keys under every keymap sent within the settle time
        // after it type what the step typed.
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let mut keymaps: Vec<(Instant, String)> = Vec::new();
        let mut current = keymap_text(&[]);
        for (at, step) in &steps {
            if let Some(keymap) = &step.keymap {
                current = keymap.clone();
                keymaps.push((*at, current.clone()));
            }
            let wanted = typed(&[Step {
                keymap: Some(current.clone()),
                ..step.clone()
            }]);
            for (sent, later) in keymaps
                .iter()
                .filter(|(sent, _)| *sent > *at && *sent < *at + X11_SETTLE)
            {
                let compiled = xkb::Keymap::new_from_string(
                    &context,
                    later.clone(),
                    xkb::KEYMAP_FORMAT_TEXT_V1,
                    xkb::KEYMAP_COMPILE_NO_FLAGS,
                )
                .expect("keymap compiles");
                let read: String = step
                    .taps
                    .iter()
                    .map(|tap| {
                        let syms = compiled.key_get_syms_by_level(tap.code.into(), 0, 0);
                        char::from_u32(xkb::keysym_to_utf32(syms[0])).unwrap_or('?')
                    })
                    .collect();
                assert_eq!(
                    read,
                    wanted,
                    "keys of the step at {:?} read with the keymap sent at {:?}",
                    *at - start,
                    *sent - start
                );
            }
        }
        assert!(
            now - start >= X11_SETTLE,
            "120 distinct characters need more than the spare keys, so the text waits once"
        );
    }

    /// ASCII types on the US keys with Shift where needed and never changes
    /// the keymap.
    #[test]
    fn ascii_needs_no_keymap() {
        let Some(mut typist) = typist() else { return };
        let steps = plan_all(&mut typist, "Acme 42!\tok", &HashSet::new());
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].keymap, None);
        assert!(steps[0].taps[0].shift, "A is on the Shift level");
        assert_eq!(typed(&steps), "Acme 42!\tok");
    }

    /// Other characters get spare keys with a new keymap once, and the same
    /// characters again need none.
    #[test]
    fn other_characters_get_spare_keys_once() {
        let Some(mut typist) = typist() else { return };
        let steps = plan_all(&mut typist, "café € 😀", &HashSet::new());
        assert_eq!(steps.len(), 1);
        assert!(steps[0].keymap.is_some());
        assert_eq!(typed(&steps), "café € 😀");
        let again = plan_all(&mut typist, "€é", &HashSet::new());
        assert_eq!(again[0].keymap, None);
    }

    /// More distinct characters than spare keys take one step per keymap,
    /// and the text still comes out whole.
    #[test]
    fn long_text_splits_into_steps() {
        let Some(mut typist) = typist() else { return };
        let text: String = (0..70).filter_map(|i| char::from_u32(0x4e00 + i)).collect();
        let steps = plan_all(&mut typist, &text, &HashSet::new());
        assert!(steps.len() >= 2);
        assert!(steps.iter().all(|step| step.keymap.is_some()));
        assert_eq!(typed(&steps), text);
    }

    /// A step whose keymap did not go out is undone, so the next plan does
    /// not count on spare keys the clients never got.
    #[test]
    fn a_restored_snapshot_forgets_the_step() {
        let Some(mut typist) = typist() else { return };
        let before = typist.snapshot();
        let step = typist.plan("é", &HashSet::new(), Instant::now(), false);
        assert!(step.keymap.is_some());
        typist.restore(before);
        let again = typist.plan("é", &HashSet::new(), Instant::now(), false);
        assert!(
            again.keymap.is_some(),
            "the character needs its keymap again"
        );
    }

    /// A character whose US key the viewer holds goes through a spare key,
    /// so typing it never releases the held key.
    #[test]
    fn held_keys_are_never_tapped() {
        let Some(mut typist) = typist() else { return };
        let a = 30 + XKB_OFFSET;
        let steps = plan_all(&mut typist, "a", &HashSet::from([a]));
        assert!(steps[0].taps.iter().all(|tap| tap.code != a));
        assert_eq!(typed(&steps), "a");
    }
}
