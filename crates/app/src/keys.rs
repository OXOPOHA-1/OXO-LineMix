//! Key combinations: what a hotkey is made of and how it is written.

use serde::{Deserialize, Serialize};

use crate::config::Language;

/// Virtual-key codes used for mouse buttons, so they fit in the same field.
pub const VK_LBUTTON: u16 = 0x01;
pub const VK_RBUTTON: u16 = 0x02;
pub const VK_MBUTTON: u16 = 0x04;
pub const VK_XBUTTON1: u16 = 0x05;
pub const VK_XBUTTON2: u16 = 0x06;

/// A main key (or extra mouse button) plus the modifiers held with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Combo {
    /// Windows virtual-key code of the main key.
    pub key: u16,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ctrl: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub shift: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alt: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub win: bool,
    /// The key is the keypad's Enter, which has no virtual key of its own.
    /// (The keypad's other keys are told apart by their key; see `physical`.)
    #[serde(default, skip_serializing_if = "is_false")]
    pub numpad: bool,
}

impl Combo {
    /// Whether everything this asks for is held in `held`: the same key, and
    /// at least the modifiers of this one.
    pub fn is_within(&self, held: &Combo) -> bool {
        self.key == held.key
            && self.numpad == held.numpad
            && (!self.ctrl || held.ctrl)
            && (!self.shift || held.shift)
            && (!self.alt || held.alt)
            && (!self.win || held.win)
    }

    /// The same key with one or more modifiers besides its own.
    pub fn with_more_modifiers(self) -> impl Iterator<Item = Combo> {
        (1..16u8)
            .map(move |more| Combo { ctrl: more & 1 != 0, shift: more & 2 != 0, alt: more & 4 != 0, win: more & 8 != 0, ..self })
            .filter(move |more| *more != self && self.is_within(more))
    }

    /// How many modifiers go with the key.
    pub fn modifiers(&self) -> usize {
        [self.ctrl, self.shift, self.alt, self.win].into_iter().filter(|held| *held).count()
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Shift, Ctrl, Alt and Win in all their left/right variants.
pub fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// Which physical key a key event is, as `(virtual key, keypad Enter)`,
/// from the virtual key and the "extended" (E0) flag that Raw Input and the
/// keyboard hook report.
///
/// With Num Lock off, keypad 7 sends the virtual key of Home, keypad 1 that
/// of End, and so on; the dedicated keys are told apart by being extended.
/// (Raw Input reports them so whatever Num Lock says.) A keypad key is
/// therefore turned into its digit, `VK_NUMPAD7`, whatever Num Lock says:
/// the hotkey is the key under the finger, and giving Home to LineMix does
/// not take keypad 7 as well. The keypad's Enter, which is the extended one,
/// keeps Enter's virtual key and is marked instead.
///
/// Input injected by another program carries the extended flag only if that
/// program sets it, and programs sending Home mean the Home key: injected
/// keys are never taken for the keypad.
pub fn physical(vk: u16, extended: bool, injected: bool) -> (u16, bool) {
    if injected {
        return (vk, false);
    }
    let digit = match vk {
        0x2D => Some(0x60), // Insert: 0
        0x23 => Some(0x61), // End: 1
        0x28 => Some(0x62), // Down: 2
        0x22 => Some(0x63), // Page Down: 3
        0x25 => Some(0x64), // Left: 4
        0x0C => Some(0x65), // Clear: 5
        0x27 => Some(0x66), // Right: 6
        0x24 => Some(0x67), // Home: 7
        0x26 => Some(0x68), // Up: 8
        0x21 => Some(0x69), // Page Up: 9
        0x2E => Some(0x6E), // Delete: decimal point
        _ => None,
    };
    match digit {
        Some(digit) if !extended => (digit, false),
        _ => (vk, vk == 0x0D && extended),
    }
}

/// Whether `vk` is a mouse button rather than a key.
pub fn is_mouse(vk: u16) -> bool {
    matches!(vk, VK_LBUTTON | VK_RBUTTON | VK_MBUTTON | VK_XBUTTON1 | VK_XBUTTON2)
}

impl Combo {
    /// A key with no modifiers, not from the keypad.
    #[cfg(test)]
    pub fn plain(key: u16) -> Self {
        Self { key, ..Default::default() }
    }

    /// How the combination is written on a key cap, e.g. `Ctrl+Shift+M`.
    pub fn label(&self, language: Language) -> String {
        let mut text = String::new();
        for (held, name) in [(self.ctrl, "Ctrl"), (self.shift, "Shift"), (self.alt, "Alt"), (self.win, "Win")] {
            if held {
                text.push_str(name);
                text.push('+');
            }
        }
        text.push_str(&key_name(self.key, self.numpad, language));
        text
    }

    /// The combination in one number, for passing between threads in a
    /// window message: the key in the low 16 bits, then one bit each.
    pub fn pack(&self) -> usize {
        let flags = [self.ctrl, self.shift, self.alt, self.win, self.numpad];
        flags.iter().enumerate().fold(self.key as usize, |packed, (bit, on)| packed | (*on as usize) << (16 + bit))
    }

    pub fn unpack(packed: usize) -> Self {
        let bit = |n: usize| packed >> (16 + n) & 1 == 1;
        Self { key: packed as u16, ctrl: bit(0), shift: bit(1), alt: bit(2), win: bit(3), numpad: bit(4) }
    }
}

/// The name of a key as it is written on a key cap. Keys that are words
/// (media, browser and launch keys, mouse buttons) are translated; the
/// names printed on keyboards are the same in both languages.
pub fn key_name(vk: u16, numpad: bool, language: Language) -> String {
    if numpad && vk == 0x0D {
        return "Num Enter".to_string();
    }
    let worded = match vk {
        0x01 => Some(["Mouse 1", "Мышь 1", "Миша 1"]),
        0x02 => Some(["Mouse 2", "Мышь 2", "Миша 2"]),
        0x04 => Some(["Mouse 3", "Мышь 3", "Миша 3"]),
        0x05 => Some(["Mouse 4", "Мышь 4", "Миша 4"]),
        0x06 => Some(["Mouse 5", "Мышь 5", "Миша 5"]),
        0x5F => Some(["Sleep", "Сон", "Сон"]),
        0xA6 => Some(["Browser Back", "Браузер: назад", "Браузер: назад"]),
        0xA7 => Some(["Browser Forward", "Браузер: вперёд", "Браузер: вперед"]),
        0xA8 => Some(["Browser Refresh", "Браузер: обновить", "Браузер: оновити"]),
        0xA9 => Some(["Browser Stop", "Браузер: стоп", "Браузер: стоп"]),
        0xAA => Some(["Search", "Поиск", "Пошук"]),
        0xAB => Some(["Favorites", "Избранное", "Обране"]),
        0xAC => Some(["Browser Home", "Браузер: домой", "Браузер: домів"]),
        0xAD => Some(["Mute", "Без звука", "Без звуку"]),
        0xAE => Some(["Vol−", "Громк−", "Гучн−"]),
        0xAF => Some(["Vol+", "Громк+", "Гучн+"]),
        0xB0 => Some(["Next Track", "След. трек", "Наст. трек"]),
        0xB1 => Some(["Prev Track", "Пред. трек", "Попер. трек"]),
        0xB2 => Some(["Stop", "Стоп", "Стоп"]),
        0xB3 => Some(["Play/Pause", "Пуск/Пауза", "Пуск/Пауза"]),
        0xB4 => Some(["Mail", "Почта", "Пошта"]),
        0xB5 => Some(["Media", "Медиаплеер", "Медіаплеєр"]),
        0xB6 => Some(["App 1", "Программа 1", "Програма 1"]),
        0xB7 => Some(["App 2", "Программа 2", "Програма 2"]),
        _ => None,
    };
    if let Some([en, russian, ukrainian]) = worded {
        return match language {
            Language::Ru => russian,
            Language::Uk => ukrainian,
            Language::En => en,
        }
        .to_string();
    }
    let fixed = match vk {
        0x03 => "Break",
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0C => "Clear",
        0x0D => "Enter",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "←",
        0x26 => "↑",
        0x27 => "→",
        0x28 => "↓",
        0x29 => "Select",
        0x2A => "Print",
        0x2B => "Execute",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x2F => "Help",
        0x5B => "Win",
        0x5C => "Right Win",
        0x5D => "Menu",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6C => "Num ,",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        0x90 => "Num Lock",
        0x91 => "Scroll Lock",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        0xE2 => "\\ (102)",
        0xF6 => "Attn",
        0xFA => "Play",
        0xFB => "Zoom",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.to_string();
    }
    match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        // Whatever a driver or a mouse program sends that has no name still
        // works; it is shown by its number.
        _ => format!("{} {vk:02X}", match language {
            Language::Ru => "Клавиша",
            Language::Uk => "Клавіша",
            Language::En => "Key",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN: Language = Language::En;
    const RU: Language = Language::Ru;

    #[test]
    fn labels() {
        let combo = Combo { key: 0x4D, ctrl: true, shift: true, ..Default::default() };
        assert_eq!(combo.label(EN), "Ctrl+Shift+M");
        assert_eq!(Combo::plain(0x7C).label(EN), "F13");
        assert_eq!(Combo { key: VK_XBUTTON2, alt: true, ..Default::default() }.label(EN), "Alt+Mouse 5");
        assert_eq!(key_name(0x65, false, EN), "Num 5");
    }

    #[test]
    fn keys_from_drivers_and_mouse_programs_have_readable_names() {
        // F13..F24, which mouse software likes to send for extra buttons.
        for (vk, name) in [(0x7C, "F13"), (0x80, "F17"), (0x87, "F24")] {
            assert_eq!(key_name(vk, false, EN), name);
            assert_eq!(key_name(vk, false, RU), name);
        }
        // Media keys: in the language of the interface.
        assert_eq!(key_name(0xB3, false, EN), "Play/Pause");
        assert_eq!(key_name(0xB3, false, RU), "Пуск/Пауза");
        assert_eq!(key_name(0xAF, false, EN), "Vol+");
        assert_eq!(key_name(0xAE, false, RU), "Громк−");
        assert_eq!(key_name(0xA6, false, EN), "Browser Back");
        assert_eq!(key_name(0xB6, false, RU), "Программа 1");
        assert_eq!(Combo::plain(VK_XBUTTON1).label(RU), "Мышь 4");
        // Ctrl+Pause arrives as Break.
        assert_eq!(Combo { key: 0x03, ctrl: true, ..Default::default() }.label(EN), "Ctrl+Break");
        // A code nobody named is still shown, by number.
        assert_eq!(key_name(0x97, false, EN), "Key 97");
        assert_eq!(key_name(0x97, false, RU), "Клавиша 97");
    }

    #[test]
    fn keypad_twins_of_the_dedicated_keys_are_told_apart() {
        // The dedicated keys are extended and stay what they are.
        for vk in [0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2D, 0x2E] {
            assert_eq!(physical(vk, true, false), (vk, false), "{vk:02X}");
        }
        // The keypad sends the same virtual keys without the flag (Num Lock
        // off): they become its digits, the same as with Num Lock on.
        assert_eq!(physical(0x24, false, false), (0x67, false));
        assert_eq!(physical(0x21, false, false), (0x69, false));
        assert_eq!(physical(0x2D, false, false), (0x60, false));
        assert_eq!(physical(0x2E, false, false), (0x6E, false));
        assert_eq!(physical(0x0C, false, false), (0x65, false));
        assert_eq!(physical(0x67, false, false), (0x67, false));
        // Enter: the keypad's is the extended one.
        assert_eq!(physical(0x0D, true, false), (0x0D, true));
        assert_eq!(physical(0x0D, false, false), (0x0D, false));
        // Keys that exist once stay themselves, whatever the flag says.
        for vk in [0x2C, 0x13, 0x03, 0x91, 0x7C, 0x41, 0xB3] {
            assert_eq!(physical(vk, true, false), (vk, false));
            assert_eq!(physical(vk, false, false), (vk, false));
        }
        // Another program injecting Home without the flag means Home.
        assert_eq!(physical(0x24, false, true), (0x24, false));
        assert_eq!(physical(0x7C, false, true), (0x7C, false));

        let home = Combo::plain(0x24);
        let keypad_7 = Combo::plain(physical(0x24, false, false).0);
        assert_ne!(home, keypad_7);
        assert_eq!(home.label(EN), "Home");
        assert_eq!(keypad_7.label(EN), "Num 7");
        assert_eq!(Combo { key: 0x0D, numpad: true, ..Default::default() }.label(EN), "Num Enter");
        assert_eq!(Combo::plain(0x0D).label(EN), "Enter");
    }

    #[test]
    fn a_combo_survives_a_window_message() {
        for combo in [
            Combo::plain(0x7C),
            Combo { key: 0x24, ctrl: true, win: true, numpad: true, ..Default::default() },
            Combo { key: VK_XBUTTON2, shift: true, alt: true, ..Default::default() },
        ] {
            assert_eq!(Combo::unpack(combo.pack()), combo);
        }
    }

    #[test]
    fn an_old_file_without_the_keypad_flag_means_the_dedicated_key() {
        let combo: Combo = serde_json::from_str(r#"{"key": 36, "ctrl": true}"#).unwrap();
        assert_eq!(combo, Combo { key: 0x24, ctrl: true, ..Default::default() });
        assert_eq!(serde_json::to_string(&combo).unwrap(), r#"{"key":36,"ctrl":true}"#);
    }

    #[test]
    fn modifiers() {
        for vk in [0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA5] {
            assert!(is_modifier(vk));
        }
        assert!(!is_modifier(0x41));
    }
}
