use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

pub(crate) fn search_key(value: &str) -> String {
    value
        .nfd()
        .filter(|ch| !is_combining_mark(*ch))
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
    }
}
