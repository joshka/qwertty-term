//! Joins the two halves of a character that an input source sends separately.
//!
//! Unicode Hex Input types a character above U+FFFF as two `insertText:` calls, each with half of
//! a UTF-16 surrogate pair. Port of `LeadSurrogate` and `TrailSurrogate` in upstream's
//! `SurfaceView_AppKit.swift`.

/// The first half of a surrogate pair, while it waits for the second.
#[derive(Debug, Default, Clone)]
pub struct Surrogates {
    lead: Option<u16>,
}

impl Surrogates {
    /// Decodes one `insertText:` string.
    ///
    /// The result is empty while the pair is incomplete, and for a second half without a first.
    /// Any other text drops a first half that is still waiting.
    pub fn decode(&mut self, utf16: &[u16]) -> String {
        match *utf16 {
            [lead @ 0xD800..=0xDBFF] => {
                self.lead = Some(lead);
                String::new()
            }
            [trail @ 0xDC00..=0xDFFF] => match self.lead.take() {
                Some(lead) => String::from_utf16_lossy(&[lead, trail]),
                None => String::new(),
            },
            _ => {
                self.lead = None;
                String::from_utf16_lossy(utf16)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_the_two_halves_of_an_emoji() {
        let mut s = Surrogates::default();
        assert_eq!(s.decode(&[0xD83D]), "");
        assert_eq!(s.decode(&[0xDE00]), "\u{1F600}");
        // The first half is used up.
        assert_eq!(s.decode(&[0xDE00]), "");
    }

    #[test]
    fn ignores_a_second_half_alone() {
        assert_eq!(Surrogates::default().decode(&[0xDE00]), "");
    }

    #[test]
    fn other_text_drops_a_waiting_half() {
        let mut s = Surrogates::default();
        assert_eq!(s.decode(&[0xD83D]), "");
        assert_eq!(s.decode(&[u16::from(b'a')]), "a");
        assert_eq!(s.decode(&[0xDE00]), "");
    }

    #[test]
    fn a_later_first_half_replaces_an_earlier_one() {
        let mut s = Surrogates::default();
        assert_eq!(s.decode(&[0xD83C]), "");
        assert_eq!(s.decode(&[0xD83D]), "");
        assert_eq!(s.decode(&[0xDE00]), "\u{1F600}");
    }

    #[test]
    fn whole_text_is_unchanged() {
        let text = "e\u{301} \u{1F600} \u{AC00}";
        let utf16: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(Surrogates::default().decode(&utf16), text);
    }
}
