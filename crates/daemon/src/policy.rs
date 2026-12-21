//! Which files the daemon must never read into its log.
//!
//! The deny list applies when a change is observed, before anything is stored, so a denied
//! file has no history that a later bug could leak. Git-ignored files are excluded
//! separately, because `git status` never reports them.

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// Matched against repo-relative paths, ignoring case. People can add entries but not
/// remove these.
pub const BUILT_IN: &[&str] = &[
    "**/.env",
    "**/.env.*",
    "**/*.env",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/*.jks",
    "**/*.keystore",
    "**/*.kdbx",
    "**/*.ppk",
    "**/secrets/**",
    "**/.secrets/**",
    "**/.ssh/**",
    "**/id_rsa*",
    "**/id_dsa*",
    "**/id_ecdsa*",
    "**/id_ed25519*",
    "**/.aws/**",
    "**/.azure/**",
    "**/.gcloud/**",
    "**/gcloud/**/credentials*",
    "**/.kube/**",
    "**/.docker/config.json",
    "**/.netrc",
    "**/_netrc",
    "**/.npmrc",
    "**/.pypirc",
    "**/.git-credentials",
    "**/credentials.json",
    "**/service-account*.json",
    "**/.git/**",
];

#[derive(Clone, Debug)]
pub struct DenyList(GlobSet);

impl DenyList {
    /// Builds the list from the built-in entries plus the person's own.
    pub fn new<S: AsRef<str>>(extra: &[S]) -> Result<Self, globset::Error> {
        let mut set = GlobSetBuilder::new();
        let mut add = |pattern: &str| -> Result<(), globset::Error> {
            set.add(
                GlobBuilder::new(pattern)
                    .case_insensitive(true)
                    .literal_separator(true)
                    .build()?,
            );
            Ok(())
        };
        for pattern in BUILT_IN {
            add(pattern)?;
        }
        for pattern in extra {
            let pattern = pattern.as_ref().trim().replace('\\', "/");
            let pattern = pattern.trim_start_matches("./");
            // Read entries the way .gitignore does: a bare name matches at any depth, and a
            // folder covers what is inside it.
            let folder = pattern.ends_with('/');
            let pattern = pattern.trim_matches('/');
            if pattern.is_empty() {
                continue;
            }
            let anchored = if pattern.contains('/') && !pattern.starts_with("**/") {
                pattern.to_owned()
            } else {
                format!("**/{}", pattern.trim_start_matches("**/"))
            };
            if !folder {
                add(&anchored)?;
            }
            add(&format!("{anchored}/**"))?;
        }
        Ok(Self(set.build()?))
    }

    pub fn denies(&self, path: &str) -> bool {
        self.0.is_match(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_entries_cover_credentials_at_any_depth() {
        let deny = DenyList::new::<&str>(&[]).unwrap();
        for path in [
            ".env",
            ".ENV",
            "apps/web/.env.local",
            "prod.env",
            "certs/server.PEM",
            "deploy/key.key",
            "secrets/token.txt",
            "a/b/secrets/deep/token.txt",
            ".ssh/config",
            "home/.aws/credentials",
            "id_ed25519",
            "id_ed25519.pub",
            ".npmrc",
        ] {
            assert!(deny.denies(path), "{path} should be denied");
        }
        for path in [
            "src/main.rs",
            "src/environment.rs",
            "docs/secrets.md",
            "src/keys.rs",
            "envoy.yaml",
        ] {
            assert!(!deny.denies(path), "{path} should be allowed");
        }
    }

    #[test]
    fn extra_entries_read_like_gitignore() {
        let deny = DenyList::new(&["internal/", "notes.txt", "docs/private", "*.sqlite"]).unwrap();
        for path in [
            "internal/a.rs",
            "x/internal/b/c.rs",
            "deep/notes.txt",
            "docs/private/a.md",
            "db/app.sqlite",
        ] {
            assert!(deny.denies(path), "{path} should be denied");
        }
        assert!(!deny.denies("internal"));
        assert!(!deny.denies("other/docs/private.md"));
        assert!(deny.denies(".env"), "built-in entries always stay");
    }
}
