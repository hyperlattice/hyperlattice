use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

pub(crate) fn search_key(value: &str) -> String {
    if value.is_ascii() {
        return value.to_lowercase();
    }
    value
        .nfd()
        .filter(|ch| {
            !(is_combining_mark(*ch)
                && matches!(*ch, '\u{0300}'..='\u{036f}' | '\u{0483}'..='\u{0489}'))
        })
        .nfc()
        .collect::<String>()
        .to_lowercase()
        .replace('ς', "σ")
}

pub(crate) fn non_ascii_search_key(value: &str) -> Option<Box<str>> {
    (!value.is_ascii()).then(|| search_key(value).into_boxed_str())
}

#[cfg(test)]
mod tests {
    use super::search_key;

    #[test]
    fn search_keys_ignore_case_and_combining_accents() {
        assert_eq!(search_key("Précision"), "precision");
        assert_eq!(search_key("CRÈME"), "creme");
        assert_eq!(search_key("ΟΣΤ"), "οστ");
        assert_eq!(search_key("ASCII Title"), "ascii title");
    }

    #[test]
    fn search_keys_preserve_script_specific_marks() {
        assert_eq!(search_key("ガギ"), "ガギ");
        assert_ne!(search_key("ガギ"), search_key("カキ"));
        assert_ne!(search_key("किताब"), search_key("कतब"));
    }
}
