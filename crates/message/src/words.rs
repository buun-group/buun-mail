//! Taking out characters nobody can see but which change what a name seems to say: a right-to-left override makes
//! `invoice\u{202e}fdp.exe` read as `invoiceexe.pdf`, and a zero-width space makes two names look the same.

/// True for a character that changes the direction of the text around it.
fn reorders(letter: char) -> bool {
    matches!(letter, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// True for a character that shows as nothing and joins nothing.
fn hides(letter: char) -> bool {
    matches!(letter, '\u{00ad}' | '\u{180e}' | '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
}

/// A subject or a person's name without hidden characters or control characters, trimmed. The two joiners stay: emoji and several
/// scripts are spelled with them.
pub(crate) fn plain_words(text: &str) -> String {
    text.chars().filter(|letter| !letter.is_control() && !reorders(*letter) && !hides(*letter)).collect::<String>().trim().to_owned()
}

/// A file name without hidden characters, the joiners included: what it seems to end in is what it ends in.
pub(crate) fn plain_file_name(name: &str) -> String {
    plain_words(name).chars().filter(|letter| !matches!(letter, '\u{200c}' | '\u{200d}')).collect::<String>().trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_ends_in_what_it_seems_to() {
        assert_eq!(plain_file_name("invoice\u{202e}fdp.exe"), "invoicefdp.exe");
        assert_eq!(plain_file_name("a.pdf\u{200d}\u{200b}.exe"), "a.pdf.exe");
    }

    #[test]
    fn keeps_joiners_in_words_and_plain_text_as_it_is() {
        let family = "\u{1f468}\u{200d}\u{1f469}";
        assert_eq!(plain_words(family), family);
        assert_eq!(plain_words("  Quote for 3 June "), "Quote for 3 June");
    }
}
