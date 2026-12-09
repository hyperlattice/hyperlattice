use unicode_normalization::char::{
    decompose_canonical, is_combining_mark as unicode_combining_mark,
};

pub fn is_combining_mark(ch: char) -> bool {
    unicode_combining_mark(ch)
}

fn push_folded_char(out: &mut String, ch: char) {
    if ch.is_ascii() {
        out.push(ch.to_ascii_lowercase());
        return;
    }
    for lower in ch.to_lowercase() {
        if lower.is_ascii() {
            out.push(lower);
        } else {
            decompose_canonical(lower, |decomposed| {
                if !is_combining_mark(decomposed) {
                    out.push(if decomposed == 'ς' { 'σ' } else { decomposed });
                }
            });
        }
    }
}

fn folded_char_len(ch: char) -> usize {
    if ch.is_ascii() {
        return 1;
    }
    let mut len = 0;
    for lower in ch.to_lowercase() {
        if lower.is_ascii() {
            len += 1;
        } else {
            decompose_canonical(lower, |decomposed| {
                if !is_combining_mark(decomposed) {
                    let mapped = if decomposed == 'ς' { 'σ' } else { decomposed };
                    len += mapped.len_utf8();
                }
            });
        }
    }
    len
}

pub fn push_search_folded(out: &mut String, text: &str) {
    if text.is_ascii() {
        let start = out.len();
        out.push_str(text);
        out[start..].make_ascii_lowercase();
        return;
    }
    out.reserve(text.len());
    for ch in text.chars() {
        push_folded_char(out, ch);
    }
}

pub fn fold_search_text(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len());
    push_search_folded(&mut out, text);
    out
}

pub fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    let Some((&first, rest)) = needle.split_first() else {
        return Some(0);
    };
    let first = first.to_ascii_lowercase();
    let first_upper = first.to_ascii_uppercase();
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        let end = haystack.len() - needle.len() + 1;
        let position = memchr::memchr2(first, first_upper, &haystack[offset..end])?;
        let start = offset + position;
        if haystack[start + 1..start + needle.len()].eq_ignore_ascii_case(rest) {
            return Some(start);
        }
        offset = start + 1;
    }
    None
}

pub fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    find_ascii_case_insensitive(haystack, needle).is_some()
}

pub fn contains_search_folded(haystack: &str, folded_needle: &str) -> bool {
    if folded_needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() {
        return folded_needle.is_ascii()
            && contains_ascii_case_insensitive(haystack, folded_needle);
    }
    fold_search_text(haystack).contains(folded_needle)
}

pub fn contains_search_folded_with_scratch(
    haystack: &str,
    folded_needle: &str,
    finder: &memchr::memmem::Finder<'_>,
    scratch: &mut String,
) -> bool {
    if folded_needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() {
        return folded_needle.is_ascii()
            && contains_ascii_case_insensitive(haystack, folded_needle);
    }
    scratch.clear();
    push_search_folded(scratch, haystack);
    finder.find(scratch.as_bytes()).is_some()
}

pub fn map_folded_span(
    original: &str,
    folded_start: usize,
    folded_end: usize,
) -> Option<(usize, usize)> {
    if folded_start >= folded_end {
        return None;
    }
    if original.is_ascii() {
        return (folded_end <= original.len()).then_some((folded_start, folded_end));
    }
    let mut folded_pos = 0;
    let mut orig_start = None;
    let mut orig_end = None;
    for (byte_idx, ch) in original.char_indices() {
        let len = folded_char_len(ch);
        if orig_end.is_some() {
            if len == 0 {
                orig_end = Some(byte_idx + ch.len_utf8());
                continue;
            }
            break;
        }
        if orig_start.is_none() && len > 0 && folded_pos + len > folded_start {
            orig_start = Some(byte_idx);
        }
        folded_pos += len;
        if orig_start.is_some() && folded_pos >= folded_end {
            orig_end = Some(byte_idx + ch.len_utf8());
        }
    }
    Some((orig_start?, orig_end.unwrap_or(original.len())))
}

pub fn find_search_span(original: &str, folded_needle: &str) -> Option<(usize, usize)> {
    if folded_needle.is_empty() {
        return None;
    }
    if original.is_ascii() {
        if !folded_needle.is_ascii() {
            return None;
        }
        let start = find_ascii_case_insensitive(original, folded_needle)?;
        return Some((start, start + folded_needle.len()));
    }
    let folded = fold_search_text(original);
    let at = folded.find(folded_needle)?;
    map_folded_span(original, at, at + folded_needle.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_accents_case_and_composed_decomposed_forms() {
        assert_eq!(fold_search_text("Café"), "cafe");
        assert_eq!(fold_search_text("Cafe\u{0301}"), "cafe");
        assert_eq!(fold_search_text("CAFÉ"), "cafe");
        assert_eq!(fold_search_text("résumé"), "resume");
        assert_eq!(fold_search_text("RE\u{0301}SUME\u{0301}"), "resume");
        assert_eq!(fold_search_text("Überprüfe"), "uberprufe");
        assert_eq!(fold_search_text("İstanbul"), "istanbul");
        assert_eq!(fold_search_text("Straße"), "straße");
        assert_eq!(fold_search_text("STRAẞE"), "straße");
        assert_eq!(fold_search_text("ΟΣ"), "οσ");
        assert_eq!(fold_search_text("ος"), "οσ");
        assert_eq!(fold_search_text("\u{0301}"), "");
    }

    #[test]
    fn maps_folded_spans_including_trailing_combining_marks() {
        let decomposed = "Visit Cafe\u{0301} au lait";
        let (start, end) = find_search_span(decomposed, "cafe").unwrap();
        assert_eq!(&decomposed[start..end], "Cafe\u{0301}");

        let composed = "Überprüfe den Café";
        let (start, end) = find_search_span(composed, "cafe").unwrap();
        assert_eq!(&composed[start..end], "Café");

        let leading_mark = "\u{0301}cafe";
        let (start, end) = find_search_span(leading_mark, "cafe").unwrap();
        assert_eq!(&leading_mark[start..end], "cafe");
    }

    #[test]
    fn ascii_fast_path_matches_and_rejects_non_ascii_needle() {
        assert!(contains_search_folded("Hello World", "world"));
        assert!(!contains_search_folded("Hello World", "straße"));
        assert_eq!(find_search_span("Hello World", "world"), Some((6, 11)));
        assert_eq!(find_search_span("Hello World", "straße"), None);
    }
}
