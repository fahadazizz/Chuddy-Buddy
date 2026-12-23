//! Keyboard chords such as `Ctrl+Alt+Backspace`, parsed from the config file.
//!
//! Key codes are Windows virtual-key codes, because Buddy only runs on Windows.
//! Parsing is strict: an unknown or ambiguous chord is an error, never a guess.

use std::fmt;

/// Modifier flags. The bit values match Win32 `MOD_ALT`, `MOD_CONTROL`,
/// `MOD_SHIFT` and `MOD_WIN`, so they can be passed to `RegisterHotKey` as is.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub struct Modifiers(u8);

impl std::ops::BitOr for Modifiers {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        self.with(other)
    }
}

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const ALT: Self = Self(0x1);
    pub const CTRL: Self = Self(0x2);
    pub const SHIFT: Self = Self(0x4);
    pub const WIN: Self = Self(0x8);

    pub const fn bits(self) -> u8 {
        self.0
    }
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A non-modifier key: its Win32 virtual-key code and canonical name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    vk: u16,
}

impl Key {
    pub const fn vk(self) -> u16 {
        self.vk
    }

    fn parse(token: &str) -> Option<Self> {
        let t = token.to_ascii_lowercase();
        let vk = match t.as_str() {
            "backspace" => 0x08,
            "tab" => 0x09,
            "enter" | "return" => 0x0D,
            "pause" | "break" => 0x13,
            "esc" | "escape" => 0x1B,
            "space" => 0x20,
            "pageup" => 0x21,
            "pagedown" => 0x22,
            "end" => 0x23,
            "home" => 0x24,
            "left" => 0x25,
            "up" => 0x26,
            "right" => 0x27,
            "down" => 0x28,
            "insert" => 0x2D,
            "delete" | "del" => 0x2E,
            "scrolllock" => 0x91,
            _ => {
                let bytes = t.as_bytes();
                match bytes {
                    [c @ b'a'..=b'z'] => u16::from(c.to_ascii_uppercase()),
                    [c @ b'0'..=b'9'] => u16::from(*c),
                    [b'f', rest @ ..] if !rest.is_empty() && rest.len() <= 2 => {
                        let n: u16 = std::str::from_utf8(rest).ok()?.parse().ok()?;
                        if !(1..=24).contains(&n) || rest[0] == b'0' {
                            return None;
                        }
                        0x70 + n - 1
                    }
                    _ => return None,
                }
            }
        };
        Some(Self { vk })
    }

    fn name(self) -> String {
        match self.vk {
            0x08 => "Backspace".into(),
            0x09 => "Tab".into(),
            0x0D => "Enter".into(),
            0x13 => "Pause".into(),
            0x1B => "Esc".into(),
            0x20 => "Space".into(),
            0x21 => "PageUp".into(),
            0x22 => "PageDown".into(),
            0x23 => "End".into(),
            0x24 => "Home".into(),
            0x25 => "Left".into(),
            0x26 => "Up".into(),
            0x27 => "Right".into(),
            0x28 => "Down".into(),
            0x2D => "Insert".into(),
            0x2E => "Delete".into(),
            0x91 => "ScrollLock".into(),
            vk @ (0x30..=0x39 | 0x41..=0x5A) => char::from(vk as u8).to_string(),
            vk @ 0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
            vk => format!("VK{vk:#04X}"),
        }
    }

    /// Keys that type a character. Taking one with Shift alone would break typing.
    fn types_text(self) -> bool {
        matches!(self.vk, 0x20 | 0x30..=0x39 | 0x41..=0x5A)
    }

    /// Keys that are safe to use without any modifier.
    fn standalone(self) -> bool {
        matches!(self.vk, 0x13 | 0x7C..=0x87) // Pause, F13–F24
    }
}

/// A validated chord: modifiers plus exactly one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    pub modifiers: Modifiers,
    pub key: Key,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChordError {
    #[error("the shortcut is empty")]
    Empty,
    #[error("unknown key or modifier {0:?}")]
    UnknownKey(String),
    #[error("{0:?} appears twice")]
    Duplicate(String),
    #[error("a shortcut needs exactly one key besides modifiers, found {0}")]
    KeyCount(usize),
    #[error("{0} needs Ctrl, Alt or Win, or it would steal normal key presses")]
    NeedsModifier(String),
    #[error("Ctrl+Alt+Delete belongs to Windows and can't be used")]
    Reserved,
}

impl Chord {
    /// A key press for Buddy to make in an app ("Enter", "F2", "Ctrl+S"):
    /// like a hotkey, but a plain key is fine, since it is sent, not listened
    /// for. Ctrl+Alt+Delete stays Windows' own.
    pub fn press(s: &str) -> Result<Self, ChordError> {
        Self::parse(s, false)
    }

    fn parse(s: &str, hotkey: bool) -> Result<Self, ChordError> {
        let tokens: Vec<&str> = s.split('+').map(str::trim).collect();
        if tokens.iter().all(|t| t.is_empty()) {
            return Err(ChordError::Empty);
        }
        let mut modifiers = Modifiers::default();
        let mut keys = Vec::new();
        for token in tokens {
            let modifier = match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => Some(Modifiers::CTRL),
                "alt" => Some(Modifiers::ALT),
                "shift" => Some(Modifiers::SHIFT),
                "win" | "super" | "meta" => Some(Modifiers::WIN),
                _ => None,
            };
            match modifier {
                Some(m) if modifiers.contains(m) => {
                    return Err(ChordError::Duplicate(token.to_owned()));
                }
                Some(m) => modifiers = modifiers.with(m),
                None => keys.push(
                    Key::parse(token).ok_or_else(|| ChordError::UnknownKey(token.to_owned()))?,
                ),
            }
        }
        let [key] = keys[..] else {
            return Err(ChordError::KeyCount(keys.len()));
        };
        let chord = Self { modifiers, key };
        let shift_only = modifiers == Modifiers::SHIFT;
        if hotkey
            && ((modifiers.is_empty() && !key.standalone()) || (shift_only && key.types_text()))
        {
            return Err(ChordError::NeedsModifier(chord.to_string()));
        }
        if modifiers == Modifiers::CTRL.with(Modifiers::ALT) && key.vk == 0x2E {
            return Err(ChordError::Reserved);
        }
        Ok(chord)
    }
}

impl std::str::FromStr for Chord {
    type Err = ChordError;

    /// A hotkey Buddy listens for (see `press` for keys Buddy sends).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s, true)
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (m, name) in [
            (Modifiers::CTRL, "Ctrl+"),
            (Modifiers::ALT, "Alt+"),
            (Modifiers::SHIFT, "Shift+"),
            (Modifiers::WIN, "Win+"),
        ] {
            if self.modifiers.contains(m) {
                f.write_str(name)?;
            }
        }
        f.write_str(&self.key.name())
    }
}

// Chords are stored as text in buddy.toml.
impl TryFrom<String> for Chord {
    type Error = ChordError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}
impl From<Chord> for String {
    fn from(c: Chord) -> Self {
        c.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(s: &str) -> Result<Chord, ChordError> {
        s.parse()
    }

    #[test]
    fn parses_and_normalises() {
        let c = chord(" alt + CTRL+backspace ").unwrap();
        assert_eq!(c.modifiers, Modifiers::CTRL.with(Modifiers::ALT));
        assert_eq!(c.key.vk(), 0x08);
        assert_eq!(c.to_string(), "Ctrl+Alt+Backspace");
        assert_eq!(chord("Win+Shift+f24").unwrap().to_string(), "Shift+Win+F24");
        assert_eq!(chord("Ctrl+Alt+s").unwrap().key.vk(), u16::from(b'S'));
        assert_eq!(chord("Ctrl+7").unwrap().key.vk(), u16::from(b'7'));
        assert_eq!(chord("Ctrl+F1").unwrap().key.vk(), 0x70);
    }

    #[test]
    fn round_trips_through_display() {
        for s in [
            "Ctrl+Alt+Backspace",
            "Pause",
            "F13",
            "Ctrl+Shift+Space",
            "Alt+Win+PageDown",
        ] {
            assert_eq!(chord(s).unwrap().to_string(), s);
            assert_eq!(
                chord(&chord(s).unwrap().to_string()).unwrap(),
                chord(s).unwrap()
            );
        }
    }

    #[test]
    fn rejects_bad_chords() {
        assert_eq!(chord(""), Err(ChordError::Empty));
        assert_eq!(chord("Ctrl+Alt"), Err(ChordError::KeyCount(0)));
        assert_eq!(chord("Ctrl+A+B"), Err(ChordError::KeyCount(2)));
        assert_eq!(
            chord("Ctrl+Ctrl+A"),
            Err(ChordError::Duplicate("Ctrl".into()))
        );
        assert!(matches!(
            chord("Ctrl+Banana"),
            Err(ChordError::UnknownKey(_))
        ));
        assert!(matches!(chord("Ctrl+F25"), Err(ChordError::UnknownKey(_))));
        assert!(matches!(chord("Ctrl+F0"), Err(ChordError::UnknownKey(_))));
        assert!(matches!(chord("Ctrl+F01"), Err(ChordError::UnknownKey(_))));
        assert_eq!(chord("Ctrl+Alt+Delete"), Err(ChordError::Reserved));
    }

    #[test]
    fn keys_buddy_sends_may_be_plain_but_never_ctrl_alt_delete() {
        for k in [
            "Enter", "Esc", "A", "Shift+A", "F2", "Ctrl+S", "Alt+F4", "Tab",
        ] {
            assert!(Chord::press(k).is_ok(), "{k}");
        }
        assert_eq!(Chord::press("Enter").unwrap().key.vk(), 0x0D);
        assert!(
            Chord::press("Ctrl+S")
                .unwrap()
                .modifiers
                .contains(Modifiers::CTRL)
        );
        assert!(matches!(
            Chord::press("Ctrl+Alt+Delete"),
            Err(ChordError::Reserved)
        ));
        assert!(Chord::press("Ctrl+").is_err());
    }

    #[test]
    fn refuses_to_steal_typing() {
        assert!(matches!(chord("A"), Err(ChordError::NeedsModifier(_))));
        assert!(matches!(chord("Esc"), Err(ChordError::NeedsModifier(_))));
        assert!(matches!(
            chord("Shift+A"),
            Err(ChordError::NeedsModifier(_))
        ));
        assert!(matches!(
            chord("Shift+Space"),
            Err(ChordError::NeedsModifier(_))
        ));
        assert!(chord("Shift+F5").is_ok());
        assert!(chord("Pause").is_ok());
        assert!(chord("F20").is_ok());
    }
}
