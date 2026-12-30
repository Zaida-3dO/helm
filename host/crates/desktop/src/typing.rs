//! How a text is typed. A character the keyboard layout in use has goes as the keys a person
//! would press for it; only the rest go as the character itself (a "packet"), because some
//! programs read packets late and write a later character in place of an earlier one.

/// The modifiers held for a key, numbered as `VkKeyScanExW` numbers them.
pub const SHIFT: u8 = 1;
pub const CTRL: u8 = 2;
pub const ALT: u8 = 4;
/// The right Alt key of the layouts that have one: Ctrl and Alt together.
pub const ALT_GR: u8 = CTRL | ALT;

const TAB: u8 = 0x09;
const ENTER: u8 = 0x0d;

/// What the plan asks of a keyboard layout.
pub trait Layout {
    /// The key and modifiers that write a character, when the layout has it.
    fn scan(&self, unit: u16) -> Option<(u8, u8)>;
    /// What that key writes now, Caps Lock included. `None` for a dead key, which writes nothing
    /// until the next one, and for anything but one unit.
    fn gives(&self, vk: u8, mods: u8) -> Option<u16>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Stroke {
    Key {
        vk: u8,
        mods: u8,
    },
    /// The character itself, in its UTF-16 units.
    Packet(Vec<u16>),
}

fn stroke(c: char, layout: &impl Layout) -> Stroke {
    let plain = |vk| Stroke::Key { vk, mods: 0 };
    match c {
        '\n' => return plain(ENTER),
        '\t' => return plain(TAB),
        _ => {}
    }
    let mut units = [0u16; 2];
    let units = c.encode_utf16(&mut units);
    if let [unit] = *units {
        if let Some((vk, mods)) = layout.scan(unit) {
            // Ctrl or Alt alone is a shortcut, not a way to write.
            if matches!(mods & !SHIFT, 0 | ALT_GR) {
                // Caps Lock turns Shift round for the keys it reaches.
                for mods in [mods, mods ^ SHIFT] {
                    if layout.gives(vk, mods) == Some(unit) {
                        return Stroke::Key { vk, mods };
                    }
                }
            }
        }
    }
    Stroke::Packet(units.to_vec())
}

/// One stroke for each character of a text.
pub fn plan(text: &str, layout: &impl Layout) -> Vec<Stroke> {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| stroke(c, layout))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layout with a letter Caps Lock reaches, a digit it does not, an AltGr sign and a dead key.
    struct Made {
        caps: bool,
    }

    impl Layout for Made {
        fn scan(&self, unit: u16) -> Option<(u8, u8)> {
            Some(match char::from_u32(unit.into())? {
                'a' => (b'A', 0),
                'A' => (b'A', SHIFT),
                '1' => (b'1', 0),
                '@' => (b'Q', ALT_GR),
                '^' => (b'6', SHIFT),
                '\u{1}' => (b'A', CTRL),
                _ => return None,
            })
        }
        fn gives(&self, vk: u8, mods: u8) -> Option<u16> {
            let shift = mods & SHIFT != 0;
            let c = match (vk, mods & !SHIFT) {
                (b'A', 0) if shift != self.caps => 'A',
                (b'A', 0) => 'a',
                (b'1', 0) if !shift => '1',
                (b'Q', ALT_GR) if !shift => '@',
                _ => return None,
            };
            Some(c as u16)
        }
    }

    #[test]
    fn ordinary_keys_where_the_layout_has_them_and_packets_for_the_rest() {
        let key = |vk, mods| Stroke::Key { vk, mods };
        let packet = |s: &str| Stroke::Packet(s.encode_utf16().collect());
        for (caps, text, want) in [
            (
                false,
                "aA1",
                vec![key(b'A', 0), key(b'A', SHIFT), key(b'1', 0)],
            ),
            // With Caps Lock on, Shift turns round for letters and nothing else changes.
            (
                true,
                "aA1",
                vec![key(b'A', SHIFT), key(b'A', 0), key(b'1', 0)],
            ),
            (false, "@", vec![key(b'Q', ALT_GR)]),
            (false, "\r\n\t", vec![key(ENTER, 0), key(TAB, 0)]),
            // A dead key, a shortcut, a character the layout lacks and one of two units.
            (
                false,
                "^\u{1}é😀",
                vec![packet("^"), packet("\u{1}"), packet("é"), packet("😀")],
            ),
        ] {
            assert_eq!(plan(text, &Made { caps }), want, "caps={caps} {text:?}");
        }
    }
}
