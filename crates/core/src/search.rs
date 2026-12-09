use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

fn latin_fold(c: char) -> Option<&'static str> {
    Some(match c {
        'ŀ' => "l",
        'ŉ' => "n",
        'đ' | 'ð' => "d",
        'ß' => "ss",
        'ł' => "l",
        'ø' => "o",
        'æ' => "ae",
        'œ' => "oe",
        'þ' => "th",
        'ħ' => "h",
        'ı' => "i",
        'ĸ' => "q",
        'ŋ' => "n",
        'ŧ' => "t",
        _ => return None,
    })
}

fn fold_impl(text: &str, mut map: Option<&mut Vec<(usize, usize, usize)>>) -> String {
    if text.is_ascii() {
        if let Some(map) = map.as_deref_mut() {
            map.extend(
                text.char_indices()
                    .map(|(start, c)| (start, start, start + c.len_utf8())),
            );
        }
        return text.to_lowercase();
    }
    let mut folded = String::with_capacity(text.len());
    let mut position = 0;
    while position < text.len() {
        if text.as_bytes()[position].is_ascii() {
            let start = position;
            while position < text.len() && text.as_bytes()[position].is_ascii() {
                position += 1;
            }
            if map.is_some() {
                for (offset, byte) in text[start..position].bytes().enumerate() {
                    if let Some(map) = map.as_deref_mut() {
                        map.push((folded.len(), start + offset, start + offset + 1));
                    }
                    folded.push(byte.to_ascii_lowercase() as char);
                }
            } else {
                folded.push_str(&text[start..position].to_ascii_lowercase());
            }
            continue;
        }
        let original = text[position..].chars().next().unwrap();
        let original_start = position;
        let original_end = original_start + original.len_utf8();
        position = original_end;
        for lower in original.to_lowercase() {
            let lower = if original == 'Σ'
                && !text[position..]
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_alphabetic())
            {
                'ς'
            } else {
                lower
            };
            if let Some(replacement) = latin_fold(lower) {
                for c in replacement.chars() {
                    if let Some(map) = map.as_deref_mut() {
                        map.push((folded.len(), original_start, original_end));
                    }
                    folded.push(c);
                }
                continue;
            }
            for c in lower.nfd() {
                if is_combining_mark(c)
                    && folded
                        .as_bytes()
                        .last()
                        .is_some_and(u8::is_ascii_alphabetic)
                {
                    continue;
                }
                let c = match c {
                    '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
                    '\u{201c}' | '\u{201d}' | '\u{2033}' => '"',
                    _ => c,
                };
                if let Some(map) = map.as_deref_mut() {
                    map.push((folded.len(), original_start, original_end));
                }
                folded.push(c);
            }
        }
    }
    folded
}

fn ascii_run_end(bytes: &[u8], mut position: usize) -> usize {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    while position + 8 <= bytes.len() {
        let chunk = u64::from_ne_bytes(bytes[position..position + 8].try_into().unwrap());
        if chunk & HIGH_BITS != 0 {
            break;
        }
        position += 8;
    }
    while position < bytes.len() && bytes[position].is_ascii() {
        position += 1;
    }
    position
}

fn unicode_fold_needed(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut position = 0;
    let mut previous = None;
    while position < bytes.len() {
        let ascii_end = ascii_run_end(bytes, position);
        if ascii_end > position {
            previous = bytes[ascii_end - 1].is_ascii_alphabetic().then_some('a');
            position = ascii_end;
        }
        if position == bytes.len() {
            return false;
        }
        let c = text[position..].chars().next().unwrap();
        let mut lowercase = c.to_lowercase();
        let lowercase_changes = lowercase.next() != Some(c) || lowercase.next().is_some();
        let mut decomposed = c.nfd();
        let decomposition_changes = decomposed.next() != Some(c) || decomposed.next().is_some();
        if lowercase_changes
            || decomposition_changes
            || latin_fold(c).is_some()
            || matches!(
                c,
                '\u{2018}' | '\u{2019}' | '\u{2032}' | '\u{201c}' | '\u{201d}' | '\u{2033}'
            )
            || (is_combining_mark(c)
                && previous.is_some_and(|previous: char| previous.is_alphabetic()))
        {
            return true;
        }
        previous = Some(c);
        position += c.len_utf8();
    }
    false
}

/// Lowercases text and folds accented Latin letters for search while leaving
/// combining marks in other scripts intact.
pub fn fold_search_text(text: &str) -> String {
    fold_impl(text, None)
}

/// Owned form of [`fold_search_text`] that reuses the input allocation when
/// only ASCII case folding is needed.
pub fn fold_search_text_owned(mut text: String) -> String {
    if !unicode_fold_needed(&text) {
        text.make_ascii_lowercase();
        return text;
    }
    fold_impl(&text, None)
}

/// Folds search text and returns `(folded_start, original_start, original_end)`
/// byte positions for every folded character.
pub fn fold_search_text_mapped(text: &str) -> (String, Vec<(usize, usize, usize)>) {
    let mut map = Vec::new();
    let folded = fold_impl(text, Some(&mut map));
    (folded, map)
}

#[cfg(test)]
mod tests {
    use super::fold_search_text;

    #[test]
    fn search_folding_removes_latin_accents_and_case() {
        assert_eq!(
            fold_search_text("Créer une discussion"),
            "creer une discussion"
        );
        assert_eq!(fold_search_text("Cre\u{0301}er"), "creer");
        assert_eq!(fold_search_text("Café Mac"), "cafe mac");
    }

    #[test]
    fn search_folding_covers_latin_letters_without_decompositions() {
        assert_eq!(
            fold_search_text("Æsop œuvre Søren ß Łódź"),
            "aesop oeuvre soren ss lodz"
        );
    }

    #[test]
    fn search_folding_normalizes_curly_quotes() {
        assert_eq!(fold_search_text("Ada’s “Mac”"), "ada's \"mac\"");
    }

    #[test]
    fn search_folding_keeps_marks_in_non_latin_scripts() {
        assert_eq!(fold_search_text("किताब सूची"), "किताब सूची");
    }

    #[test]
    fn ascii_search_folding_is_only_case_folding() {
        assert_eq!(fold_search_text("Hello Rust"), "hello rust");
    }

    #[test]
    fn owned_search_folding_matches_borrowed_folding() {
        for text in ["Hello Rust", "Cre\u{0301}er", "Café", "a … b", "किताब सूची"]
        {
            assert_eq!(
                super::fold_search_text_owned(text.to_owned()),
                fold_search_text(text)
            );
        }
    }

    #[test]
    fn mapped_folding_tracks_original_byte_ranges() {
        let (folded, map) = super::fold_search_text_mapped("aller au CAFÉ");
        assert_eq!(folded, "aller au cafe");
        let at = folded.find("cafe").unwrap();
        let start = map
            .iter()
            .rev()
            .find(|(folded_at, _, _)| *folded_at <= at)
            .unwrap()
            .1;
        let end = map
            .iter()
            .rev()
            .find(|(folded_at, _, _)| *folded_at < at + 4)
            .unwrap()
            .2;
        assert_eq!(&"aller au CAFÉ"[start..end], "CAFÉ");
    }
}
