//! File contents and the text diffs between them.

use hl_core::{Body, ChangeKind, Hunk, Opaque};
use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};
use std::sync::Arc;

/// Files above this size are tracked by hash only.
pub const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const CONTEXT_LINES: usize = 3;
/// Diffing stops looking for the smallest result after this long and returns a valid but
/// coarser one, so one huge rewrite cannot stall the watcher.
const DIFF_DEADLINE: std::time::Duration = std::time::Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub hash: String,
    pub data: Data,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    Text(Arc<str>),
    Opaque(Opaque),
}

impl Content {
    /// Line endings are normalized to `\n`. Git rewrites them on checkout, so `HEAD` and an
    /// untouched file on Windows would otherwise look different on every line.
    pub fn new(bytes: &[u8]) -> Self {
        let opaque = |reason| Self {
            hash: hash(bytes),
            data: Data::Opaque(reason),
        };
        if bytes.len() > MAX_TEXT_BYTES {
            return opaque(Opaque::TooLarge);
        }
        if bytes[..bytes.len().min(8000)].contains(&0) {
            return opaque(Opaque::Binary);
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return opaque(Opaque::Binary);
        };
        let text: Arc<str> = if text.contains("\r\n") {
            text.replace("\r\n", "\n").into()
        } else {
            text.into()
        };
        Self {
            hash: hash(text.as_bytes()),
            data: Data::Text(text),
        }
    }

    /// A file too large to read. Its size and time stand in for a hash.
    pub fn large(len: u64, modified: Option<std::time::SystemTime>) -> Self {
        Self {
            hash: hash(format!("{len}:{modified:?}").as_bytes()),
            data: Data::Opaque(Opaque::TooLarge),
        }
    }

    pub fn text(&self) -> Option<&str> {
        match &self.data {
            Data::Text(text) => Some(text),
            Data::Opaque(_) => None,
        }
    }
}

fn hash(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    digest[..16].iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Describes how a file went from `before` to `after`. Either side is `None` when the file
/// does not exist there.
pub fn compare(before: Option<&Content>, after: Option<&Content>) -> (ChangeKind, Body) {
    let kind = match (before, after) {
        (None, _) => ChangeKind::Added,
        (Some(_), None) => ChangeKind::Deleted,
        (Some(_), Some(_)) => ChangeKind::Modified,
    };
    let opaque = [before, after]
        .into_iter()
        .flatten()
        .find_map(|content| match content.data {
            Data::Opaque(reason) => Some(reason),
            Data::Text(_) => None,
        });
    let body = match opaque {
        Some(reason) => Body::Opaque(reason),
        None => {
            let text = |content: Option<&Content>| -> Arc<str> {
                match content.map(|content| &content.data) {
                    Some(Data::Text(text)) => text.clone(),
                    _ => "".into(),
                }
            };
            Body::Hunks(hunks(&text(before), &text(after)))
        }
    };
    (kind, body)
}

pub fn hunks(before: &str, after: &str) -> Vec<Hunk> {
    let diff = TextDiff::configure()
        .timeout(DIFF_DEADLINE)
        .diff_lines(before, after);
    diff.grouped_ops(CONTEXT_LINES)
        .iter()
        .filter_map(|group| {
            let (first, last) = (group.first()?, group.last()?);
            let old = first.old_range().start..last.old_range().end;
            let new = first.new_range().start..last.new_range().end;
            // Unified diffs number an empty side by the line before it.
            let start =
                |range: &std::ops::Range<usize>| range.start as u32 + u32::from(!range.is_empty());
            Some(Hunk {
                old_start: start(&old),
                old_lines: old.len() as u32,
                new_start: start(&new),
                new_lines: new.len() as u32,
                lines: group
                    .iter()
                    .flat_map(|op| diff.iter_changes(op))
                    .map(|change| {
                        let sign = match change.tag() {
                            ChangeTag::Equal => ' ',
                            ChangeTag::Delete => '-',
                            ChangeTag::Insert => '+',
                        };
                        let value = change.value();
                        format!("{sign}{}", value.strip_suffix('\n').unwrap_or(value))
                    })
                    .collect(),
            })
        })
        .collect()
}

/// Carries per-line labels from `before` to `after`: unchanged lines keep their label and
/// new lines get `label`.
pub fn carry_labels<T: Copy>(before: &str, after: &str, labels: &[T], label: T) -> Vec<T> {
    let diff = TextDiff::configure()
        .timeout(DIFF_DEADLINE)
        .diff_lines(before, after);
    diff.iter_all_changes()
        .filter_map(|change| match change.tag() {
            ChangeTag::Equal => Some(
                change
                    .old_index()
                    .and_then(|index| labels.get(index).copied())
                    .unwrap_or(label),
            ),
            ChangeTag::Insert => Some(label),
            ChangeTag::Delete => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_are_numbered_like_a_unified_diff() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let after = "a\nb\nc\nd\nE\nf\ng\nh\ni\n";
        assert_eq!(
            hunks(before, after),
            [Hunk {
                old_start: 2,
                old_lines: 7,
                new_start: 2,
                new_lines: 8,
                lines: [" b", " c", " d", "-e", "+E", " f", " g", " h", "+i"]
                    .map(str::to_owned)
                    .to_vec(),
            }]
        );
        let added = &hunks("", "x\ny\n")[0];
        assert_eq!((added.old_start, added.old_lines), (0, 0));
        assert_eq!((added.new_start, added.new_lines), (1, 2));
    }

    #[test]
    fn line_endings_alone_are_not_a_change() {
        assert_eq!(Content::new(b"a\r\nb\r\n"), Content::new(b"a\nb\n"));
    }

    #[test]
    fn binary_and_large_files_have_no_hunks() {
        let binary = Content::new(b"a\0b");
        let text = Content::new(b"a\n");
        assert_eq!(
            compare(Some(&text), Some(&binary)),
            (ChangeKind::Modified, Body::Opaque(Opaque::Binary))
        );
        let large = Content::new(&vec![b'a'; MAX_TEXT_BYTES + 1]);
        assert_eq!(large.data, Data::Opaque(Opaque::TooLarge));
        assert_eq!(compare(Some(&large), None).0, ChangeKind::Deleted);
    }

    #[test]
    fn labels_follow_lines_that_did_not_change() {
        assert_eq!(
            carry_labels("a\nb\nc\n", "a\nX\nb\nc\n", &[1, 1, 2], 9),
            [1, 9, 1, 2]
        );
        assert_eq!(carry_labels("a\nb\n", "b\n", &[1, 2], 9), [2]);
    }
}
