//! A password while Helm holds it in the clear.

use zeroize::Zeroizing;

/// The longest password kept.
const MAX: usize = 1024;

/// A password. It is wiped when dropped and prints without its text, so a stray `{:?}` never
/// writes it to a log. It has no `Serialize`: nothing can hand it out by accident.
pub struct Password(Zeroizing<String>);

impl Password {
    /// Take the string over. The refusal never holds what was typed.
    pub fn new(typed: String) -> Result<Self, &'static str> {
        let typed = Zeroizing::new(typed);
        if typed.is_empty() {
            return Err("Type the password.");
        }
        if typed.chars().count() > MAX {
            return Err("That password is longer than Helm keeps.");
        }
        if typed.chars().any(char::is_control) {
            return Err("A password cannot hold a line break or other control character.");
        }
        Ok(Self(typed))
    }

    /// The text, for sealing it and for the ticket.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(..)")
    }
}
