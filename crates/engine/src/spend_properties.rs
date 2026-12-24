//! Reasoning tokens were once lost, counted twice, or put in the wrong hour when a log left
//! them out for a while. These hold for any log.

use super::*;
use proptest::collection::vec;
use proptest::prelude::*;

/// Samples of a counter: seconds since the last one, tokens spent, and the reasoning tokens
/// among them if the log mentions them. `true` starts the counter again.
fn samples() -> impl Strategy<Value = Vec<(i64, u64, Option<u64>, bool)>> {
    let one = (
        0..4000i64,
        0..500u64,
        proptest::option::of(0..=100u64),
        prop::bool::weighted(0.1),
    );
    vec(one, 0..30)
}

fn log(samples: &[(i64, u64, Option<u64>, bool)]) -> Vec<String> {
    let mut at = Utc::now().timestamp() - 200_000;
    let (mut total, mut reasoning) = (0, 0);
    samples
        .iter()
        .map(|&(after, spent, percent, restart)| {
            if restart {
                (total, reasoning) = (0, 0);
            }
            at += after;
            total += spent;
            // Part of what was spent, whether or not this line mentions it.
            reasoning += spent * percent.unwrap_or(50) / 100;
            let time = DateTime::from_timestamp(at, 0).unwrap().to_rfc3339();
            let mention = percent.map_or(String::new(), |_| {
                format!(",\"reasoning_output_tokens\":{reasoning}")
            });
            format!(
                "{{\"timestamp\":\"{time}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":{total}{mention}}}}}}}}}\n"
            )
        })
        .collect()
}

fn sum(spent: &[(i64, u64)]) -> u64 {
    spent.iter().map(|(_, tokens)| tokens).sum()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..Default::default() })]

    #[test]
    fn shares_add_up_and_never_exceed_their_weight(
        weights in vec((0..100i64, 0..1000u64), 0..12), amount in 0..8000u64,
    ) {
        let total: u64 = weights.iter().map(|(_, weight)| weight).sum();
        let shares = allocate_weighted(amount, &weights);
        prop_assert_eq!(sum(&shares), if amount <= total { amount } else { 0 });
        for at in 0..100 {
            let of = |list: &[(i64, u64)]| -> u64 {
                list.iter().filter(|(time, _)| *time == at).map(|(_, tokens)| tokens).sum()
            };
            prop_assert!(of(&shares) <= of(&weights));
        }
    }

    #[test]
    fn reasoning_is_part_of_what_was_spent_at_any_time(samples in samples()) {
        let mut tally = Tally::default();
        for line in log(&samples) {
            tally.record(&line, Format::Codex);
            for &(at, _) in &tally.reasoning_spent {
                let of = |list: &[(i64, u64)]| -> u64 {
                    list.iter().filter(|(time, _)| *time == at).map(|(_, tokens)| tokens).sum()
                };
                prop_assert!(of(&tally.reasoning_spent) <= of(&tally.spent));
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..Default::default() })]

    /// A log is read while it is being written, so a read can end inside a line.
    #[test]
    fn reading_in_parts_equals_reading_at_once(
        samples in samples(), cuts in vec(any::<prop::sample::Index>(), 0..5),
    ) {
        let text = log(&samples).concat();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("log.jsonl");
        let mut cuts: Vec<usize> = cuts.iter().map(|cut| cut.index(text.len() + 1)).collect();
        cuts.push(text.len());
        cuts.sort_unstable();
        let mut parts = Tally::default();
        for cut in cuts {
            std::fs::write(&path, &text[..cut]).unwrap();
            parts.read(&path, None, Format::Codex);
        }
        let mut whole = Tally::default();
        whole.read(&path, None, Format::Codex);
        prop_assert_eq!(parts.offset, whole.offset);
        prop_assert_eq!(parts.spent, whole.spent);
        prop_assert_eq!(parts.reasoning_spent, whole.reasoning_spent);
    }
}
