//! Decides who wrote a change. Pure logic over evidence from session logs.

use chrono::{DateTime, Duration, Utc};
use hl_core::{Author, Certainty, SessionId};
use hl_engine::history::activity::Via;

/// How far a file time and a log time may disagree about the same write.
const BEFORE: Duration = Duration::milliseconds(1000);
const AFTER: Duration = Duration::milliseconds(1500);
/// File times come from a clock that only advances every few milliseconds, 16 on Windows.
const FILE_CLOCK_LAG: Duration = Duration::milliseconds(20);

/// A log entry saying that `thread` wrote `path` between `started` and `finished`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub thread: SessionId,
    /// Identifies the tool call, so that its finish time can be filled in later.
    pub call: String,
    /// From `hl_core::paths::identity_text`, so spelling differences do not matter.
    pub path: String,
    pub via: Via,
    pub started: DateTime<Utc>,
    pub finished: Option<DateTime<Utc>>,
}

impl Evidence {
    /// Whether the call was running at `at`, as far as the clocks can tell. Logs drop
    /// fractions of a millisecond.
    fn spans(&self, at: DateTime<Utc>) -> bool {
        at + FILE_CLOCK_LAG >= self.started
            && self
                .finished
                .is_none_or(|finished| at.timestamp_millis() <= finished.timestamp_millis())
    }

    fn covers(&self, path: &str, at: DateTime<Utc>) -> bool {
        self.path == path
            && at >= self.started - BEFORE
            && self.finished.is_none_or(|finished| at <= finished + AFTER)
    }
}

/// `active` lists the threads that were in a turn in this worktree at `at`.
pub fn attribute<'a>(
    evidence: impl IntoIterator<Item = &'a Evidence>,
    active: &[SessionId],
    path: &str,
    at: DateTime<Utc>,
) -> Author {
    let (mut direct, shell): (Vec<_>, Vec<_>) = evidence
        .into_iter()
        .filter(|entry| entry.covers(path, at))
        .partition(|entry| entry.via == Via::Direct);
    // A call that was running at the time beats one that only just missed it.
    let exact = direct.iter().any(|entry| entry.spans(at));
    if exact {
        direct.retain(|entry| entry.spans(at));
    }
    let author = |thread, certain| Author::Thread {
        thread,
        certainty: if certain {
            Certainty::Certain
        } else {
            Certainty::Likely
        },
    };
    let latest = |entries: &[&Evidence]| {
        let latest = entries.iter().max_by_key(|entry| entry.started)?;
        let agreed = entries.iter().all(|entry| entry.thread == latest.thread);
        Some((latest.thread, agreed))
    };
    let alone = |thread| active.iter().all(|other| *other == thread);
    if let Some((thread, agreed)) = latest(&direct) {
        // Some tools log an edit only after it is done. While another thread is active, a
        // near miss may turn out to be that thread's edit.
        return author(thread, agreed && (exact || alone(thread)));
    }
    // A shell record lists everything that changed while the command ran. That proves the
    // author only when nobody else was working in the same files.
    if let Some((thread, agreed)) = latest(&shell) {
        return if agreed {
            author(thread, alone(thread))
        } else {
            Author::Unknown
        };
    }
    match active {
        [thread] => author(*thread, false),
        _ => Author::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: SessionId = SessionId::from_u128(1);
    const B: SessionId = SessionId::from_u128(2);

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + second, 0).unwrap()
    }

    fn wrote(thread: SessionId, via: Via, started: i64, finished: Option<i64>) -> Evidence {
        Evidence {
            thread,
            call: "c".into(),
            path: "a".into(),
            via,
            started: at(started),
            finished: finished.map(at),
        }
    }

    fn certain(thread: SessionId) -> Author {
        Author::Thread {
            thread,
            certainty: Certainty::Certain,
        }
    }

    fn likely(thread: SessionId) -> Author {
        Author::Thread {
            thread,
            certainty: Certainty::Likely,
        }
    }

    #[test]
    fn a_logged_edit_is_certain_even_when_others_are_active() {
        let evidence = [wrote(A, Via::Direct, 10, Some(12))];
        assert_eq!(attribute(&evidence, &[A, B], "a", at(11)), certain(A));
        assert_eq!(attribute(&evidence, &[A, B], "a", at(30)), Author::Unknown);
        assert_eq!(attribute(&evidence, &[A, B], "b", at(11)), Author::Unknown);
    }

    #[test]
    fn a_running_edit_covers_changes_until_it_finishes() {
        let evidence = [wrote(A, Via::Direct, 10, None)];
        assert_eq!(attribute(&evidence, &[], "a", at(500)), certain(A));
        assert_eq!(attribute(&evidence, &[], "a", at(5)), Author::Unknown);
    }

    #[test]
    fn shell_changes_are_certain_only_when_the_thread_was_alone() {
        let evidence = [wrote(A, Via::Shell, 10, Some(20))];
        assert_eq!(attribute(&evidence, &[A], "a", at(15)), certain(A));
        assert_eq!(attribute(&evidence, &[A, B], "a", at(15)), likely(A));
        let both = [
            wrote(A, Via::Shell, 10, Some(20)),
            wrote(B, Via::Shell, 12, Some(20)),
        ];
        assert_eq!(attribute(&both, &[A, B], "a", at(15)), Author::Unknown);
    }

    #[test]
    fn a_direct_edit_outranks_a_shell_command_that_saw_it() {
        let evidence = [
            wrote(A, Via::Shell, 5, Some(60)),
            wrote(B, Via::Direct, 30, Some(31)),
        ];
        assert_eq!(attribute(&evidence, &[A, B], "a", at(30)), certain(B));
    }

    #[test]
    fn overlapping_direct_edits_by_two_threads_are_only_likely() {
        let evidence = [
            wrote(A, Via::Direct, 10, Some(12)),
            wrote(B, Via::Direct, 11, Some(12)),
        ];
        assert_eq!(attribute(&evidence, &[A, B], "a", at(12)), likely(B));
    }

    #[test]
    fn a_near_miss_gives_way_to_the_thread_that_was_editing() {
        let evidence = [
            wrote(A, Via::Direct, 10, Some(11)),
            wrote(B, Via::Direct, 12, Some(13)),
        ];
        assert_eq!(attribute(&evidence, &[A, B], "a", at(12)), certain(B));
        assert_eq!(attribute(&evidence[..1], &[A, B], "a", at(12)), likely(A));
        assert_eq!(attribute(&evidence[..1], &[A], "a", at(12)), certain(A));
    }

    #[test]
    fn without_evidence_only_a_lone_active_thread_is_likely() {
        assert_eq!(attribute(&[], &[A], "a", at(0)), likely(A));
        assert_eq!(attribute(&[], &[A, B], "a", at(0)), Author::Unknown);
        assert_eq!(attribute(&[], &[], "a", at(0)), Author::Unknown);
    }
}
