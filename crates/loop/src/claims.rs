//! File globs: what a claim covers, and whether two claims meet.
//!
//! Globs are relative to the repository. `*` stays within one folder and `**` does not. A
//! plain path also covers everything below it, so `src/auth` claims the folder.

use crate::state::{Refused, is_safe_path};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

const MAX_GLOB: usize = 256;
const WILD: [char; 5] = ['*', '?', '[', '{', '\\'];

/// The patterns a glob stands for: itself, and what is below it.
fn expand(glob: &str) -> [String; 2] {
    let glob = glob.trim_end_matches('/');
    [glob.to_owned(), format!("{glob}/**")]
}

fn build(glob: &str) -> Result<globset::Glob, globset::Error> {
    GlobBuilder::new(glob).literal_separator(true).build()
}

pub fn check_glob(glob: &str) -> Result<(), Refused> {
    let plain = glob.trim_end_matches('/');
    if glob.len() > MAX_GLOB {
        return Err(Refused::Malformed("a claimed path is too long"));
    }
    if !is_safe_path(plain) || build(plain).is_err() {
        return Err(Refused::Malformed(
            "a claimed path must be relative to the repository, such as `src/auth/**`",
        ));
    }
    Ok(())
}

/// Matches every path the globs cover. Globs that are not valid cover nothing.
pub fn covers(globs: &[String]) -> GlobSet {
    let mut set = GlobSetBuilder::new();
    for glob in globs.iter().flat_map(|glob| expand(glob)) {
        if let Ok(glob) = build(&glob) {
            set.add(glob);
        }
    }
    set.build().unwrap_or_default()
}

/// The text before the first wildcard of each glob. A path that starts with none of them is
/// not covered, which is much cheaper to find out than with `covers`.
pub(crate) fn starts(globs: &[String]) -> Vec<&str> {
    let start = |glob: &'_ str| glob.find(WILD).unwrap_or(glob.len());
    globs
        .iter()
        .map(|glob| glob.trim_end_matches('/'))
        .map(|glob| &glob[..start(glob)])
        .collect()
}

pub(crate) fn may_cover(starts: &[&str], path: &str) -> bool {
    starts.iter().any(|start| path.starts_with(start))
}

/// Whether some path could be covered by both. This compares one folder name at a time and
/// calls it a match when it cannot tell, so it may report an overlap that no real file has.
/// It never misses one.
pub fn overlap(a: &[String], b: &[String]) -> bool {
    a.iter()
        .any(|a| b.iter().any(|b| expand(a).iter().any(|a| meet_any(a, b))))
}

fn meet_any(a: &str, b: &str) -> bool {
    expand(b).iter().any(|b| meet(a, b))
}

/// Whether every `/` is a folder boundary. Inside braces, or in a class such as `[!/]`, it is
/// not, and splitting there leaves a class that is never closed.
fn splits_into_names(glob: &str) -> bool {
    !glob.contains(['{', '\\'])
        && (!glob.contains('[') || glob.split('/').all(|part| build(part).is_ok()))
}

fn meet(a: &str, b: &str) -> bool {
    if !splits_into_names(a) || !splits_into_names(b) {
        let literal = |glob: &str| glob.split(WILD).next().unwrap_or_default().to_owned();
        let (a, b) = (literal(a), literal(b));
        return a.starts_with(&b) || b.starts_with(&a);
    }
    let a: Vec<&str> = a.split('/').collect();
    let b: Vec<&str> = b.split('/').collect();
    // `below[j]` says whether the rest of `a` after this part and `b[j..]` can match one path.
    let mut below: Vec<bool> = (0..=b.len())
        .map(|j| b[j..].iter().all(|part| *part == "**"))
        .collect();
    for part in a.iter().rev() {
        let mut row = vec![false; b.len() + 1];
        for j in (0..=b.len()).rev() {
            let other = b.get(j).copied();
            row[j] = match (*part, other) {
                ("**", Some(_)) => below[j] || row[j + 1],
                ("**", None) => below[j],
                (_, Some("**")) => row[j + 1] || below[j],
                (part, Some(other)) => parts_meet(part, other) && below[j + 1],
                (_, None) => false,
            };
        }
        below = row;
    }
    below[0]
}

/// Whether one folder or file name could match both patterns.
fn parts_meet(a: &str, b: &str) -> bool {
    match (a.contains(WILD), b.contains(WILD)) {
        (false, false) => a == b,
        (true, false) => matches(a, b),
        (false, true) => matches(b, a),
        (true, true) => {
            // The text before the first wildcard and after the last must agree. What is in
            // between is not compared.
            let ends = |glob: &str| {
                let first = glob.split(WILD).next().unwrap_or_default().to_owned();
                let last = glob
                    .rsplit(['*', '?', ']'])
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                (first, last)
            };
            let ((a_first, a_last), (b_first, b_last)) = (ends(a), ends(b));
            (a_first.starts_with(&b_first) || b_first.starts_with(&a_first))
                && (a_last.ends_with(&b_last) || b_last.ends_with(&a_last))
        }
    }
}

fn matches(glob: &str, name: &str) -> bool {
    build(glob).is_ok_and(|glob| glob.compile_matcher().is_match(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meets(a: &str, b: &str) -> bool {
        let answer = overlap(&[a.into()], &[b.into()]);
        assert_eq!(answer, overlap(&[b.into()], &[a.into()]), "{a} and {b}");
        answer
    }

    #[test]
    fn a_claim_covers_files_and_folders() {
        let set = covers(&["src/auth".into(), "docs/*.md".into()]);
        for path in [
            "src/auth",
            "src/auth/a.rs",
            "src/auth/deep/b.rs",
            "docs/a.md",
        ] {
            assert!(set.is_match(path), "{path}");
        }
        for path in ["src/authority.rs", "docs/deep/a.md", "lib/src/auth/a.rs"] {
            assert!(!set.is_match(path), "{path}");
        }
    }

    #[test]
    fn overlapping_globs_are_found() {
        for (a, b) in [
            ("src/auth/**", "src/auth/session.rs"),
            ("src/auth", "src/auth/session.rs"),
            ("src/**/session.rs", "src/auth/**"),
            ("**/*.rs", "src/auth/*"),
            ("src/*/mod.rs", "src/auth/mod.rs"),
            ("**", "a"),
            ("src/{auth,user}/**", "src/user/a.rs"),
            ("a*c", "ab*"),
            ("[!/]", "a"),
            ("src/[a/]b/**", "src/ab/c.rs"),
        ] {
            assert!(meets(a, b), "{a} and {b}");
        }
        for (a, b) in [
            ("src/auth/**", "src/user/**"),
            ("src/*.rs", "src/*.ts"),
            ("src/auth/a.rs", "src/auth/b.rs"),
            ("docs/{a,b}.md", "src/a.md"),
        ] {
            assert!(!meets(a, b), "{a} and {b}");
        }
    }

    /// Whatever two globs both match, `overlap` must report.
    #[test]
    fn no_overlap_is_missed() {
        let parts = ["a", "b", "*", "**", "a*", "*b", "?"];
        let paths = ["a", "b", "ab", "a/a", "a/b", "b/ab", "a/b/ab", "ab/a/b"];
        let mut globs: Vec<String> = parts.map(str::to_owned).to_vec();
        for first in parts {
            for second in parts {
                globs.push(format!("{first}/{second}"));
            }
        }
        for a in &globs {
            for b in &globs {
                let (left, right) = (
                    covers(std::slice::from_ref(a)),
                    covers(std::slice::from_ref(b)),
                );
                if paths
                    .iter()
                    .any(|path| left.is_match(path) && right.is_match(path))
                {
                    assert!(meets(a, b), "{a} and {b}");
                }
            }
        }
    }
}
