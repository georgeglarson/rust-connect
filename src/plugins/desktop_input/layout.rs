//! Which key types a character
//!
//! Single Responsibility: look characters up in a keyboard layout, and make
//! the layout of a keyboard of our own that has all of them.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use evdev::KeyCode;
use xkbcommon::xkb;

/// X11 and Wayland count from here.
const EVDEV_OFFSET: u32 = 8;

/// `$` and `€` on keys of their own, which hardly any keyboard has and every
/// layout knows. Programs for X11 hear nothing of them.
pub(super) const MONEY: [KeyCode; 2] = [KeyCode(434), KeyCode(435)];

const SHIFT: u32 = 1;
/// The fifth modifier: the third level of a key, reached with AltGr.
const THIRD_LEVEL: u32 = 1 << 7;

/// How to type a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Key {
    pub code: KeyCode,
    pub shift: bool,
    pub alt_gr: bool,
}

/// The characters of a keyboard.
pub(super) struct Layout {
    keys: HashMap<char, Key>,
    /// The keys that do anything.
    used: HashSet<u16>,
    /// What another layout has on another key or not at all, where there are
    /// several and which is in use is not known.
    doubted: HashSet<char>,
}

impl Layout {
    /// Layout number `active` of a keymap in the text format of xkb, or the
    /// first where that is not known.
    pub fn parse(keymap: &str, active: Option<u32>) -> Option<Self> {
        let keymap = xkb::Keymap::new_from_string(
            &quiet(),
            keymap.to_string(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )?;
        Some(Self::of(&keymap, active))
    }

    /// The one on keyboards in the US.
    pub fn us() -> &'static Self {
        static US: OnceLock<Layout> = OnceLock::new();
        US.get_or_init(|| {
            Self::parse(&of_our_own(&[]), None).unwrap_or(Self {
                keys: HashMap::new(),
                used: HashSet::new(),
                doubted: HashSet::new(),
            })
        })
    }

    fn of(keymap: &xkb::Keymap, active: Option<u32>) -> Self {
        let mut this = Self::number(keymap, active.unwrap_or(0));
        if active.is_none() {
            for other in 1..keymap.num_layouts() {
                let other = Self::number(keymap, other);
                let differs =
                    |(ch, key): (&char, &Key)| (other.key(*ch) != Some(*key)).then_some(*ch);
                this.doubted.extend(this.keys.iter().filter_map(differs));
            }
        }
        this
    }

    fn number(keymap: &xkb::Keymap, number: u32) -> Self {
        // A key that has fewer of them starts over.
        let group = |raw: u32| {
            let count = keymap.num_layouts_for_key(raw.into()).max(1);
            number % count
        };
        let mut keys = HashMap::from([('\n', KeyCode::KEY_ENTER), ('\t', KeyCode::KEY_TAB)])
            .into_iter()
            .map(|(ch, code)| {
                let key = Key {
                    code,
                    shift: false,
                    alt_gr: false,
                };
                (ch, key)
            })
            .collect::<HashMap<_, _>>();
        let codes = keymap.min_keycode().raw()..=keymap.max_keycode().raw();
        let codes: Vec<u32> = codes.filter(|c| *c > EVDEV_OFFSET).collect();
        // A key that types it on its own comes before one that needs help,
        // and one that not every keyboard has after all others.
        for (rarity, level) in (0..3).flat_map(|r| (0..4).map(move |l| (r, l))) {
            for &raw in codes.iter().filter(|raw| self::rarity(**raw) == rarity) {
                if level >= keymap.num_levels_for_key(raw.into(), group(raw)) {
                    continue;
                }
                let Some((shift, alt_gr)) = held(keymap, raw, group(raw), level) else {
                    continue;
                };
                let Ok(code) = u16::try_from(raw - EVDEV_OFFSET) else {
                    continue;
                };
                for sym in keymap.key_get_syms_by_level(raw.into(), group(raw), level) {
                    // The number block depends on NumLock.
                    if (0xff80..=0xffbf).contains(&sym.raw()) {
                        continue;
                    }
                    let ch = char::from_u32(xkb::keysym_to_utf32(*sym));
                    if let Some(ch) = ch.filter(|ch| !ch.is_control()) {
                        keys.entry(ch).or_insert(Key {
                            code: KeyCode(code),
                            shift,
                            alt_gr,
                        });
                    }
                }
            }
        }
        keys.entry(' ').or_insert(Key {
            code: KeyCode::KEY_SPACE,
            shift: false,
            alt_gr: false,
        });
        let used = codes
            .iter()
            .filter(|raw| keymap.num_layouts_for_key((**raw).into()) > 0);
        let used = used.filter_map(|raw| u16::try_from(raw - EVDEV_OFFSET).ok());
        Self {
            keys,
            used: used.collect(),
            doubted: HashSet::new(),
        }
    }

    /// Whether the key does nothing in this layout.
    pub fn has_no(&self, key: KeyCode) -> bool {
        !self.used.contains(&key.0)
    }

    /// Whether its key types it in whichever layout is in use.
    pub fn is_sure_of(&self, ch: char) -> bool {
        !self.doubted.contains(&ch)
    }

    pub fn key(&self, ch: char) -> Option<Key> {
        self.keys.get(&ch).copied()
    }
}

/// How few keyboards have this key.
fn rarity(raw: u32) -> u8 {
    const RARE: u32 = KeyCode::KEY_102ND.0 as u32;
    match raw - EVDEV_OFFSET {
        RARE => 1,
        1..=111 | 117..=127 => 0,
        _ => 2,
    }
}

/// Whether Shift and AltGr are held for this level of a key. `None` when it
/// takes anything else.
fn held(keymap: &xkb::Keymap, raw: u32, group: u32, level: u32) -> Option<(bool, bool)> {
    let mut masks = [0; 16];
    let count = keymap.key_get_mods_for_level(raw.into(), group, level, &mut masks);
    let usable = |mask: &&u32| **mask & !(SHIFT | THIRD_LEVEL) == 0;
    let mask = masks[..count].iter().filter(usable).min()?;
    Some((mask & SHIFT != 0, mask & THIRD_LEVEL != 0))
}

/// It writes to the terminal otherwise, also about keymaps that are fine.
fn quiet() -> xkb::Context {
    let mut context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    context.set_log_level(xkb::LogLevel::Critical);
    context
}

/// The keymap of a US keyboard, with a key for each of `extra` besides.
pub(super) fn of_our_own(extra: &[(Spare, char)]) -> String {
    let mut keys = String::new();
    for (spare, ch) in extra {
        let sym = xkb::utf32_to_keysym(u32::from(*ch)).raw();
        keys.push_str(&format!("key <{}> {{ [ {sym:#x} ] }};\n", spare.name));
    }
    format!(
        "xkb_keymap {{\n\
         xkb_keycodes {{ include \"evdev+aliases(qwerty)\" }};\n\
         xkb_types {{ include \"complete\" }};\n\
         xkb_compat {{ include \"complete\" }};\n\
         xkb_symbols {{ include \"pc+us\"\n{keys}}};\n\
         }};\n"
    )
}

/// A key that a US keyboard does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Spare {
    name: &'static str,
    code: u16,
}

/// Those X11 programs can hear too: none is above 255 there.
fn spares() -> &'static [Spare] {
    static SPARES: OnceLock<Vec<Spare>> = OnceLock::new();
    SPARES.get_or_init(|| {
        let keymap = xkb::Keymap::new_from_string(
            &quiet(),
            of_our_own(&[]),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        let Some(keymap) = keymap else {
            return Vec::new();
        };
        (keymap.min_keycode().raw() + 1..=255)
            .filter(|raw| keymap.num_layouts_for_key((*raw).into()) == 0)
            .filter_map(|raw| {
                let name = keymap.key_get_name(raw.into())?.to_string();
                Some(Spare {
                    name: name.leak(),
                    code: u16::try_from(raw - EVDEV_OFFSET).ok()?,
                })
            })
            .collect()
    })
}

/// A keyboard of our own: that of the US, and keys that become whatever else
/// is to be typed.
#[derive(Default)]
pub(super) struct OwnKeyboard {
    extra: Vec<(Spare, char)>,
    /// The one to take next when all are taken.
    oldest: usize,
}

impl OwnKeyboard {
    /// The key for `ch`, and whether [`Self::keymap`] is another one for it.
    pub fn key(&mut self, ch: char) -> Option<(Key, bool)> {
        if let Some(key) = Layout::us().key(ch) {
            return Some((key, false));
        }
        if ch.is_control() {
            return None;
        }
        let key = |spare: Spare| Key {
            code: KeyCode(spare.code),
            shift: false,
            alt_gr: false,
        };
        if let Some((spare, _)) = self.extra.iter().find(|(_, has)| *has == ch) {
            return Some((key(*spare), false));
        }
        let spare = if let Some(unused) = spares().get(self.extra.len()) {
            self.extra.push((*unused, ch));
            *unused
        } else {
            let count = self.extra.len();
            let replaced = self.extra.get_mut(self.oldest)?;
            replaced.1 = ch;
            self.oldest = (self.oldest + 1) % count;
            replaced.0
        };
        Some((key(spare), true))
    }

    pub fn keymap(&self) -> String {
        of_our_own(&self.extra)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn named(layout: &str) -> Layout {
        let keymap = xkb::Keymap::new_from_names(
            &quiet(),
            "evdev",
            "pc105",
            layout,
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        Layout::parse(
            &keymap.unwrap().get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1),
            None,
        )
        .unwrap()
    }

    fn key(code: KeyCode, held: &str) -> Option<Key> {
        Some(Key {
            code,
            shift: held.contains("shift"),
            alt_gr: held.contains("altgr"),
        })
    }

    #[test]
    fn characters_are_where_the_layout_has_them() {
        use KeyCode as K;
        let us = Layout::us();
        for (ch, code, held) in [
            ('a', K::KEY_A, ""),
            ('A', K::KEY_A, "shift"),
            ('7', K::KEY_7, ""),
            ('*', K::KEY_8, "shift"),
            ('+', K::KEY_EQUAL, "shift"),
            ('?', K::KEY_SLASH, "shift"),
            ('<', K::KEY_COMMA, "shift"),
            ('\n', K::KEY_ENTER, ""),
            ('\t', K::KEY_TAB, ""),
            (' ', K::KEY_SPACE, ""),
        ] {
            assert_eq!(us.key(ch), key(code, held), "{ch:?}");
        }
        let printable = (' '..='~').filter(|ch| us.key(*ch).is_none());
        assert_eq!(printable.collect::<String>(), "");
        assert_eq!(us.key('ü'), None);
        assert!(us.is_sure_of('z'));

        let german = named("de");
        for (ch, code, held) in [
            ('z', K::KEY_Y, ""),
            ('ü', K::KEY_LEFTBRACE, ""),
            ('/', K::KEY_7, "shift"),
            ('@', K::KEY_Q, "altgr"),
            ('\\', K::KEY_MINUS, "altgr"),
            ('<', K::KEY_102ND, ""),
        ] {
            assert_eq!(german.key(ch), key(code, held), "{ch:?}");
        }
        // There are keys of their own for these, which no keyboard has.
        for (ch, code) in [('$', K::KEY_4), ('(', K::KEY_9), (')', K::KEY_0)] {
            assert_eq!(named("us").key(ch), key(code, "shift"), "{ch:?}");
        }
        assert_eq!(named("us").key('€'), key(MONEY[1], ""));
        assert_eq!(german.key('€'), key(K::KEY_E, "altgr"));
        // AZERTY needs Shift for what others need none.
        assert_eq!(named("fr").key('1'), key(K::KEY_1, "shift"));
        let two = named("ru,us");
        assert!(!two.is_sure_of('ф') && two.is_sure_of(' '));
        assert_eq!(two.key('ф'), key(K::KEY_A, ""));
        // Khmer has another character there, and the space with Shift.
        assert_eq!(named("kh").key(' '), key(K::KEY_SPACE, "shift"));
        assert!(!named("us,kh").is_sure_of(' '));
        assert!(Layout::parse("nonsense", None).is_none());
    }

    /// The kernel drops any other without a word.
    #[test]
    fn every_key_is_one_that_we_have() {
        let ours: HashSet<KeyCode> = super::super::kernel::registered_keys().collect();
        for name in ["us", "de", "fr", "ch", "gb", "es", "br", "jp", "ru", "gr"] {
            let layout = named(name);
            let lost = |(_, key): &(&char, &Key)| !ours.contains(&key.code);
            let lost: Vec<_> = layout.keys.iter().filter(lost).collect();
            assert!(lost.is_empty(), "{name}: {lost:?}");
        }
    }

    #[test]
    fn a_keyboard_of_our_own_has_every_character() {
        let mut own = OwnKeyboard::default();
        assert_eq!(own.key('A'), Some((Layout::us().key('A').unwrap(), false)));
        for ch in "üж漢🎉€".chars() {
            let (typed, new) = own.key(ch).unwrap();
            assert!(new);
            assert_eq!(own.key(ch), Some((typed, false)));
            let layout = Layout::parse(&own.keymap(), None).unwrap();
            assert_eq!(layout.key(ch), Some(typed), "{ch}");
            assert_eq!(layout.key('A'), Layout::us().key('A'));
        }
        assert_eq!(own.key('\u{7}'), None);

        // More than there are keys for: the oldest gives way.
        let many: Vec<char> = ('\u{4e00}'..'\u{5000}').collect();
        for ch in &many {
            let (typed, _) = own.key(*ch).unwrap();
            assert!(own
                .extra
                .iter()
                .any(|e| *e == (e.0, *ch) && e.0.code == typed.code.0));
        }
        let layout = Layout::parse(&own.keymap(), None).unwrap();
        assert_eq!(layout.key('ü'), None);
        for last in many.iter().rev().take(20) {
            assert!(layout.key(*last).is_some());
        }
    }
}
