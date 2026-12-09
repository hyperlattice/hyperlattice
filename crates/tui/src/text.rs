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
        .replace(['\u{2018}', '\u{2019}'], "'")
}

/// True when accent folding can change how this text compares, so callers can
/// skip the normalization pass for rows that only contain symbols or ASCII.
pub(crate) fn folding_useful(value: &str) -> bool {
    !value.is_ascii()
        && value.chars().any(|ch| {
            !ch.is_ascii()
                && (ch.is_alphabetic()
                    || matches!(ch, '\u{2018}' | '\u{2019}')
                    || is_combining_mark(ch))
        })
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
        assert_eq!(search_key("l\u{2019}\u{00e9}t\u{2019}\u{00e9}"), "l'et'e");
    }

    #[test]
    fn search_keys_preserve_script_specific_marks() {
        assert_eq!(search_key("ガギ"), "ガギ");
        assert_ne!(search_key("ガギ"), search_key("カキ"));
        assert_ne!(search_key("किताब"), search_key("कतब"));
    }
}
