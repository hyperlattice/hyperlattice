//! Text that spans two compressed blocks was missed several times, each time at another kind
//! of boundary. These hold for any text, however it was appended.

use super::*;
use crate::history::AccountRef;
use hl_core::AccountSlot;
use proptest::collection::vec;
use proptest::prelude::*;
use std::path::Path;

fn line(text: &str) -> String {
    format!(
        "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"{text}\"}}]}}}}\n"
    )
}

fn found(path: &Path) -> Found {
    Found {
        account: AccountRef::from_slot(AccountSlot::CodexMain),
        native_id: "one".into(),
        title: "Title".into(),
        cwd: "/code".into(),
        updated_at: FileFingerprint::at(path).unwrap().time(),
        source: Source::Codex(path.into()),
    }
}

/// Words made from a number, so that a long text needs only a few choices.
fn words(seed: u64, count: usize) -> String {
    let mut state = seed | 1;
    let mut text = String::new();
    for index in 0..count {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        if index > 0 {
            text.push(' ');
        }
        let accent = if seed.is_multiple_of(3) && state.is_multiple_of(50) {
            "é"
        } else {
            ""
        };
        text.push_str(&format!("w{:x}{accent}", state % 0xfff_ffff));
    }
    text
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 40, failure_persistence: None, ..Default::default() })]

    #[test]
    fn whatever_was_written_is_found(
        messages in vec((any::<u64>(), prop_oneof![1..40usize, 1500..6000usize]), 1..6),
        picks in vec((any::<prop::sample::Index>(), any::<prop::sample::Index>(), 3..40usize), 24),
    ) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rollout-one.jsonl");
        let texts: Vec<String> = messages.iter().map(|(seed, count)| words(*seed, *count)).collect();
        let mut written = String::new();
        let mut index = SearchIndex::new();
        for text in &texts {
            written.push_str(&line(text));
            std::fs::write(&path, &written).unwrap();
            index.refresh(&[found(&path)]);
        }
        let mut fresh = SearchIndex::new();
        fresh.refresh(&[found(&path)]);
        for (message, start, len) in picks {
            let text = &texts[message.index(texts.len())];
            let start = text.floor_char_boundary(start.index(text.len()));
            let end = text.floor_char_boundary((start + len).min(text.len()));
            let query = text[start..end].trim();
            if query.is_empty() {
                continue;
            }
            let hits = index.search(query, 5);
            prop_assert_eq!(hits.len(), 1, "{:?} was written but not found", query);
            prop_assert_eq!(&hits, &fresh.search(query, 5));
            let absent = format!("{query}zq");
            prop_assert!(index.search(&absent, 5).is_empty(), "{:?} was never written", absent);
        }
    }
}
