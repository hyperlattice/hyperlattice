use std::borrow::Cow;
use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::model::{PaneActivity, ProgramBlockedKind, ProgramState, ProgramStatusRecord};

pub const BOTTOM_BUFFER_LINES: usize = 40;
pub const DETECT_RECORD_ID: &str = "@detect";
pub const OVERRIDE_DIR_NAME: &str = "agent-detection";
pub const DETECT_INTERVAL: Duration = Duration::from_millis(200);
pub const IDLE_SETTLE: Duration = Duration::from_millis(150);
pub const IDLE_STREAK: u8 = 3;
pub const UNKNOWN_HOLD: Duration = Duration::from_millis(1_500);

pub const REASON_NO_MANIFEST: &str = "no_manifest";
pub const REASON_EMPTY_SCREEN: &str = "empty_screen";
pub const REASON_NO_RULE_MATCHED: &str = "no_rule_matched";
pub const REASON_OVERRIDE_SHADOWS_BUILTIN: &str = "local_override_shadows_builtin";
pub const REASON_INVALID_MANIFEST: &str = "invalid_manifest";
pub const REASON_MANIFEST_UNVERIFIED: &str = "manifest_unverified";

const BUILTIN_MANIFESTS: &[(&str, &str)] = &[
    ("amp", include_str!("../detect/manifests/amp.json")),
    ("claude", include_str!("../detect/manifests/claude.json")),
    ("codex", include_str!("../detect/manifests/codex.json")),
    ("copilot", include_str!("../detect/manifests/copilot.json")),
    ("cursor", include_str!("../detect/manifests/cursor.json")),
    ("devin", include_str!("../detect/manifests/devin.json")),
    ("droid", include_str!("../detect/manifests/droid.json")),
    ("gemini", include_str!("../detect/manifests/gemini.json")),
    ("grok", include_str!("../detect/manifests/grok.json")),
    (
        "opencode",
        include_str!("../detect/manifests/opencode.json"),
    ),
    ("pi", include_str!("../detect/manifests/pi.json")),
];

const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "tcsh",
    "csh",
    "nu",
    "elvish",
    "xonsh",
    "pwsh",
    "powershell",
    "cmd",
];
const SHELL_COMMAND_FLAGS: &[&str] = &["-c", "-lc", "-ic", "-lic", "/c", "/k", "-command"];
const RUNTIMES: &[&str] = &[
    "node", "nodejs", "bun", "deno", "tsx", "npx", "bunx", "pnpm", "yarn", "npm",
];
const RUNTIME_SUBCOMMANDS: &[&str] = &["run", "x", "dlx", "exec"];
const PROGRAM_EXTENSIONS: &[&str] = &[".exe", ".cmd", ".bat", ".ps1", ".js", ".mjs", ".cjs"];
const MAX_WRAPPER_DEPTH: u8 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectedState {
    Working,
    Blocked(Option<ProgramBlockedKind>),
    Idle,
    #[default]
    Unknown,
}

impl DetectedState {
    pub fn program_state(self) -> Option<(ProgramState, Option<ProgramBlockedKind>)> {
        match self {
            Self::Working => Some((ProgramState::Working, None)),
            Self::Blocked(kind) => Some((ProgramState::Blocked, kind)),
            Self::Idle => Some((ProgramState::Idle, None)),
            Self::Unknown => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Blocked(None) => "blocked",
            Self::Blocked(Some(ProgramBlockedKind::Permission)) => "blocked (permission)",
            Self::Blocked(Some(ProgramBlockedKind::Question)) => "blocked (question)",
            Self::Blocked(Some(ProgramBlockedKind::Auth)) => "blocked (auth)",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleState {
    Blocked,
    Working,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    Bottom,
    LastLine,
    LastLines(usize),
}

impl Region {
    pub fn describe(self) -> String {
        match self {
            Self::Bottom => "bottom buffer".to_string(),
            Self::LastLine => "last non-empty line".to_string(),
            Self::LastLines(count) => format!("last {count} non-empty lines"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawMatcher", into = "RawMatcher")]
pub enum Matcher {
    Contains {
        text: String,
        case_insensitive: Option<bool>,
    },
    StartsWith {
        text: String,
        case_insensitive: Option<bool>,
    },
    EndsWith {
        text: String,
        case_insensitive: Option<bool>,
    },
    AnyOf(Vec<Matcher>),
    AllOf(Vec<Matcher>),
    Not(Box<Matcher>),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMatcher {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    starts_with: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ends_with: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    any_of: Option<Vec<Matcher>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    all_of: Option<Vec<Matcher>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not: Option<Box<Matcher>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    case_insensitive: Option<bool>,
}

fn leaf_text(text: String, key: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        Err(format!("{key} text must not be empty"))
    } else {
        Ok(text)
    }
}

impl TryFrom<RawMatcher> for Matcher {
    type Error = String;

    fn try_from(raw: RawMatcher) -> Result<Self, Self::Error> {
        let RawMatcher {
            contains,
            starts_with,
            ends_with,
            any_of,
            all_of,
            not,
            case_insensitive,
        } = raw;
        let set = [
            contains.is_some(),
            starts_with.is_some(),
            ends_with.is_some(),
            any_of.is_some(),
            all_of.is_some(),
            not.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count();
        if set != 1 {
            return Err(format!(
                "a matcher needs exactly one of contains, starts_with, ends_with, any_of, all_of, not; found {set}"
            ));
        }
        if let Some(value) = contains {
            return Ok(Self::Contains {
                text: leaf_text(value, "contains")?,
                case_insensitive,
            });
        }
        if let Some(value) = starts_with {
            return Ok(Self::StartsWith {
                text: leaf_text(value, "starts_with")?,
                case_insensitive,
            });
        }
        if let Some(value) = ends_with {
            return Ok(Self::EndsWith {
                text: leaf_text(value, "ends_with")?,
                case_insensitive,
            });
        }
        if case_insensitive.is_some() {
            return Err(
                "case_insensitive is only valid next to contains, starts_with, or ends_with"
                    .to_string(),
            );
        }
        if let Some(children) = any_of {
            if children.is_empty() {
                return Err("any_of must not be empty".to_string());
            }
            return Ok(Self::AnyOf(children));
        }
        if let Some(children) = all_of {
            if children.is_empty() {
                return Err("all_of must not be empty".to_string());
            }
            return Ok(Self::AllOf(children));
        }
        match not {
            Some(child) => Ok(Self::Not(child)),
            None => Err("empty matcher".to_string()),
        }
    }
}

impl From<Matcher> for RawMatcher {
    fn from(matcher: Matcher) -> Self {
        let mut raw = Self::default();
        match matcher {
            Matcher::Contains {
                text,
                case_insensitive,
            } => {
                raw.contains = Some(text);
                raw.case_insensitive = case_insensitive;
            }
            Matcher::StartsWith {
                text,
                case_insensitive,
            } => {
                raw.starts_with = Some(text);
                raw.case_insensitive = case_insensitive;
            }
            Matcher::EndsWith {
                text,
                case_insensitive,
            } => {
                raw.ends_with = Some(text);
                raw.case_insensitive = case_insensitive;
            }
            Matcher::AnyOf(children) => raw.any_of = Some(children),
            Matcher::AllOf(children) => raw.all_of = Some(children),
            Matcher::Not(child) => raw.not = Some(child),
        }
        raw
    }
}

#[derive(Clone, Copy)]
enum LeafKind {
    Contains,
    StartsWith,
    EndsWith,
}

struct RegionView<'a> {
    buffer: &'a Buffer,
    range: Range<usize>,
    default_case_insensitive: bool,
}

impl RegionView<'_> {
    fn leaf(
        &self,
        kind: LeafKind,
        text: &str,
        case_insensitive: Option<bool>,
        evidence: &mut Vec<usize>,
    ) -> bool {
        let insensitive = case_insensitive.unwrap_or(self.default_case_insensitive);
        let (needle, lines): (Cow<'_, str>, &[String]) = if insensitive {
            (Cow::Owned(text.to_lowercase()), &self.buffer.lower)
        } else {
            (Cow::Borrowed(text), &self.buffer.lines)
        };
        let needle = needle.as_ref();
        let found = self.range.clone().find(|&index| {
            let line = lines[index].as_str();
            match kind {
                LeafKind::Contains => line.contains(needle),
                LeafKind::StartsWith => line.trim_start().starts_with(needle.trim_start()),
                LeafKind::EndsWith => line.ends_with(needle.trim_end()),
            }
        });
        match found {
            Some(index) => {
                if !evidence.contains(&index) {
                    evidence.push(index);
                }
                true
            }
            None => false,
        }
    }
}

impl Matcher {
    fn eval(&self, view: &RegionView<'_>, evidence: &mut Vec<usize>) -> bool {
        match self {
            Self::Contains {
                text,
                case_insensitive,
            } => view.leaf(LeafKind::Contains, text, *case_insensitive, evidence),
            Self::StartsWith {
                text,
                case_insensitive,
            } => view.leaf(LeafKind::StartsWith, text, *case_insensitive, evidence),
            Self::EndsWith {
                text,
                case_insensitive,
            } => view.leaf(LeafKind::EndsWith, text, *case_insensitive, evidence),
            Self::AnyOf(children) => children.iter().any(|child| child.eval(view, evidence)),
            Self::AllOf(children) => {
                let mark = evidence.len();
                let matched = children.iter().all(|child| child.eval(view, evidence));
                if !matched {
                    evidence.truncate(mark);
                }
                matched
            }
            Self::Not(child) => {
                let mark = evidence.len();
                let matched = child.eval(view, evidence);
                evidence.truncate(mark);
                !matched
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub state: RuleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProgramBlockedKind>,
    pub region: Region,
    #[serde(default)]
    pub case_insensitive: bool,
    pub matcher: Matcher,
}

impl Rule {
    pub fn detected_state(&self) -> DetectedState {
        match self.state {
            RuleState::Blocked => DetectedState::Blocked(self.kind),
            RuleState::Working => DetectedState::Working,
            RuleState::Idle => DetectedState::Idle,
        }
    }

    fn eval(&self, buffer: &Buffer, evidence: &mut Vec<usize>) -> Option<Range<usize>> {
        evidence.clear();
        let range = buffer.region(self.region);
        let view = RegionView {
            buffer,
            range: range.clone(),
            default_case_insensitive: self.case_insensitive,
        };
        if self.matcher.eval(&view, evidence) {
            evidence.sort_unstable();
            Some(range)
        } else {
            evidence.clear();
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub agent: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub process_names: Vec<String>,
    #[serde(default)]
    pub package_names: Vec<String>,
    #[serde(default)]
    pub title_prefixes: Vec<String>,
    #[serde(default)]
    pub unverified: bool,
    pub rules: Vec<Rule>,
}

impl Manifest {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let manifest: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_agent_id(&self.agent) {
            return Err(format!(
                "agent id {:?} must be non-empty lowercase ASCII letters, digits, '-' or '_'",
                self.agent
            ));
        }
        if self.version == 0 {
            return Err("version must be 1 or greater".to_string());
        }
        for (index, rule) in self.rules.iter().enumerate() {
            if rule.id.trim().is_empty() {
                return Err(format!("rule {index} has an empty id"));
            }
            if self.rules[..index].iter().any(|other| other.id == rule.id) {
                return Err(format!("duplicate rule id {:?}", rule.id));
            }
            if rule.kind.is_some() && rule.state != RuleState::Blocked {
                return Err(format!(
                    "rule {:?} sets kind but its state is not blocked",
                    rule.id
                ));
            }
            if rule.region == Region::LastLines(0) {
                return Err(format!("rule {:?} uses last_lines 0", rule.id));
            }
        }
        Ok(())
    }

    fn ordered_rules(&self) -> impl Iterator<Item = &Rule> {
        [RuleState::Blocked, RuleState::Working, RuleState::Idle]
            .into_iter()
            .flat_map(move |state| self.rules.iter().filter(move |rule| rule.state == state))
    }
}

fn valid_agent_id(id: &str) -> bool {
    !id.is_empty()
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestSource {
    Builtin,
    File(String),
}

impl ManifestSource {
    pub fn describe(&self) -> &str {
        match self {
            Self::Builtin => "builtin",
            Self::File(path) => path,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestWarning {
    pub agent: Option<String>,
    pub source: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonKind {
    Fallback,
    Skip,
    Warning,
}

impl ReasonKind {
    fn label(self) -> &'static str {
        match self {
            Self::Fallback => "fallback",
            Self::Skip => "skip",
            Self::Warning => "warning",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reason {
    pub kind: ReasonKind,
    pub code: String,
    pub detail: String,
}

impl Reason {
    fn new(kind: ReasonKind, code: &str, detail: impl Into<String>) -> Self {
        Self {
            kind,
            code: code.to_string(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleMatch {
    pub rule_id: String,
    pub state: DetectedState,
    pub region: Region,
    pub region_text: String,
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleEvaluation {
    pub rule_id: String,
    pub state: DetectedState,
    pub region: Region,
    pub matcher: String,
    pub matched: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explanation {
    pub agent: String,
    pub state: DetectedState,
    pub manifest_source: Option<ManifestSource>,
    pub manifest_version: Option<u32>,
    pub shadowed_builtin_version: Option<u32>,
    pub matched: Option<RuleMatch>,
    pub evaluated: Vec<RuleEvaluation>,
    pub reasons: Vec<Reason>,
    pub snapshot_lines: usize,
}

impl Explanation {
    pub fn matched_rule_id(&self) -> Option<&str> {
        self.matched
            .as_ref()
            .map(|matched| matched.rule_id.as_str())
    }

    pub fn has_reason(&self, code: &str) -> bool {
        self.reasons.iter().any(|reason| reason.code == code)
    }

    pub fn render_text(&self, verbose: bool) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "agent: {}", self.agent);
        let _ = writeln!(out, "state: {}", self.state.label());
        match (&self.manifest_source, self.manifest_version) {
            (Some(source), Some(version)) => {
                let _ = writeln!(out, "manifest: {} (version {version})", source.describe());
            }
            _ => {
                let _ = writeln!(out, "manifest: none");
            }
        }
        if let Some(version) = self.shadowed_builtin_version {
            let _ = writeln!(out, "shadows: builtin (version {version})");
        }
        match &self.matched {
            Some(matched) => {
                let _ = writeln!(
                    out,
                    "matched rule: {} ({}, {})",
                    matched.rule_id,
                    matched.state.label(),
                    matched.region.describe()
                );
                for line in &matched.evidence {
                    let _ = writeln!(out, "  evidence: {}", line.trim());
                }
                if verbose {
                    let _ = writeln!(out, "  region text:");
                    for line in matched.region_text.lines() {
                        let _ = writeln!(out, "    | {line}");
                    }
                }
            }
            None => {
                let _ = writeln!(out, "matched rule: none");
            }
        }
        for reason in &self.reasons {
            let _ = writeln!(
                out,
                "{}: {}: {}",
                reason.kind.label(),
                reason.code,
                reason.detail
            );
        }
        if verbose {
            let _ = writeln!(out, "snapshot lines: {}", self.snapshot_lines);
            let _ = writeln!(out, "evaluated rules: {}", self.evaluated.len());
            for rule in &self.evaluated {
                let _ = writeln!(
                    out,
                    "  {} {} ({}, {})",
                    if rule.matched { "match" } else { "miss " },
                    rule.rule_id,
                    rule.state.label(),
                    rule.region.describe()
                );
                let _ = writeln!(out, "        matcher: {}", rule.matcher);
            }
        }
        out
    }
}

struct Buffer {
    lines: Vec<String>,
    lower: Vec<String>,
}

impl Buffer {
    fn new(screen_text: &str) -> Self {
        let mut lines: Vec<String> = screen_text
            .lines()
            .map(|line| line.replace('\u{a0}', " ").trim_end().to_string())
            .collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        if lines.len() > BOTTOM_BUFFER_LINES {
            lines.drain(..lines.len() - BOTTOM_BUFFER_LINES);
        }
        let lower = lines.iter().map(|line| line.to_lowercase()).collect();
        Self { lines, lower }
    }

    fn region(&self, region: Region) -> Range<usize> {
        let wanted = match region {
            Region::Bottom => return 0..self.lines.len(),
            Region::LastLine => 1,
            Region::LastLines(count) => count,
        };
        let mut start = self.lines.len();
        let mut seen = 0;
        for (index, line) in self.lines.iter().enumerate().rev() {
            if seen == wanted {
                break;
            }
            if !line.is_empty() {
                seen += 1;
                start = index;
            }
        }
        start..self.lines.len()
    }
}

#[derive(Clone, Debug)]
struct Entry {
    manifest: Manifest,
    source: ManifestSource,
    shadowed_builtin_version: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ManifestSet {
    entries: Vec<Entry>,
    warnings: Vec<ManifestWarning>,
}

enum Resolved<'a> {
    Agent(&'a str),
    Shell,
    Other,
}

impl ManifestSet {
    pub fn builtin() -> Self {
        let mut set = Self::default();
        for (name, text) in BUILTIN_MANIFESTS {
            let loaded = Manifest::from_json(text).and_then(|manifest| {
                if manifest.agent == *name {
                    Ok(manifest)
                } else {
                    Err(format!("manifest declares agent {:?}", manifest.agent))
                }
            });
            match loaded {
                Ok(manifest) => set.entries.push(Entry {
                    manifest,
                    source: ManifestSource::Builtin,
                    shadowed_builtin_version: None,
                }),
                Err(message) => set.warnings.push(ManifestWarning {
                    agent: Some((*name).to_string()),
                    source: format!("builtin:{name}"),
                    message,
                }),
            }
        }
        set
    }

    pub fn builtin_shared() -> &'static Self {
        static SHARED: OnceLock<ManifestSet> = OnceLock::new();
        SHARED.get_or_init(Self::builtin)
    }

    pub fn with_overrides(dir: &Path) -> Self {
        let mut set = Self::builtin();
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return set;
        };
        let mut paths: Vec<_> = read_dir
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
            })
            .collect();
        paths.sort();
        for path in paths {
            let source = path.to_string_lossy().into_owned();
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned());
            let loaded = std::fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| Manifest::from_json(&text))
                .and_then(|manifest| {
                    if stem.as_deref() == Some(manifest.agent.as_str()) {
                        Ok(manifest)
                    } else {
                        Err(format!(
                            "file name must be {}.json to match its agent id",
                            manifest.agent
                        ))
                    }
                });
            match loaded {
                Ok(manifest) => set.insert_override(manifest, source),
                Err(message) => set.warnings.push(ManifestWarning {
                    agent: stem,
                    source,
                    message,
                }),
            }
        }
        set
    }

    fn insert_override(&mut self, manifest: Manifest, source: String) {
        let source = ManifestSource::File(source);
        match self
            .entries
            .iter_mut()
            .find(|entry| entry.manifest.agent == manifest.agent)
        {
            Some(entry) => {
                let shadowed = match entry.source {
                    ManifestSource::Builtin => Some(entry.manifest.version),
                    ManifestSource::File(_) => entry.shadowed_builtin_version,
                };
                *entry = Entry {
                    manifest,
                    source,
                    shadowed_builtin_version: shadowed,
                };
            }
            None => self.entries.push(Entry {
                manifest,
                source,
                shadowed_builtin_version: None,
            }),
        }
    }

    pub fn agents(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .map(|entry| entry.manifest.agent.as_str())
    }

    pub fn manifest(&self, agent: &str) -> Option<&Manifest> {
        self.entry(agent).map(|entry| &entry.manifest)
    }

    pub fn source(&self, agent: &str) -> Option<&ManifestSource> {
        self.entry(agent).map(|entry| &entry.source)
    }

    pub fn warnings(&self) -> &[ManifestWarning] {
        &self.warnings
    }

    fn entry(&self, agent: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.manifest.agent == agent)
    }

    pub fn identify_agent(&self, command: &[String], title: Option<&str>) -> Option<&str> {
        let argv: Vec<&str> = command.iter().map(String::as_str).collect();
        match self.resolve_command(&argv, 0) {
            Resolved::Agent(agent) => Some(agent),
            Resolved::Other => None,
            Resolved::Shell => title.and_then(|title| self.identify_title(title)),
        }
    }

    fn agent_by_process(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| {
                entry
                    .manifest
                    .process_names
                    .iter()
                    .any(|process| process.eq_ignore_ascii_case(name))
            })
            .map(|entry| entry.manifest.agent.as_str())
    }

    fn agent_by_package(&self, arg: &str) -> Option<&str> {
        let normalized = arg.replace('\\', "/").to_lowercase();
        self.entries
            .iter()
            .find(|entry| {
                entry.manifest.package_names.iter().any(|package| {
                    let package = package.to_lowercase();
                    normalized == package
                        || normalized
                            .strip_prefix(package.as_str())
                            .is_some_and(|rest| rest.starts_with('@'))
                        || normalized.contains(&format!("/{package}/"))
                })
            })
            .map(|entry| entry.manifest.agent.as_str())
    }

    fn resolve_command(&self, argv: &[&str], depth: u8) -> Resolved<'_> {
        let Some((first, rest)) = argv.split_first() else {
            return Resolved::Shell;
        };
        if depth > MAX_WRAPPER_DEPTH {
            return Resolved::Other;
        }
        let name = program_name(first);
        if let Some(agent) = self.agent_by_process(&name) {
            return Resolved::Agent(agent);
        }
        if name == "env" || name == "exec" || is_env_assignment(first) {
            let skip = rest
                .iter()
                .take_while(|arg| arg.starts_with('-') || is_env_assignment(arg))
                .count();
            let rest = &rest[skip..];
            if rest.is_empty() {
                return Resolved::Other;
            }
            return self.resolve_command(rest, depth + 1);
        }
        if SHELLS.contains(&name.as_str()) {
            let script = rest
                .iter()
                .position(|arg| SHELL_COMMAND_FLAGS.contains(&arg.to_ascii_lowercase().as_str()))
                .map(|index| rest.get(index + 1).copied().unwrap_or_default());
            return match script {
                Some(script) => {
                    let tokens: Vec<&str> = script.split_whitespace().collect();
                    match self.resolve_command(&tokens, depth + 1) {
                        Resolved::Agent(agent) => Resolved::Agent(agent),
                        _ => Resolved::Other,
                    }
                }
                None => Resolved::Shell,
            };
        }
        if RUNTIMES.contains(&name.as_str()) {
            let target = rest
                .iter()
                .find(|arg| !arg.starts_with('-') && !RUNTIME_SUBCOMMANDS.contains(arg));
            return target
                .and_then(|target| {
                    self.agent_by_package(target)
                        .or_else(|| self.agent_by_process(&program_name(target)))
                })
                .map_or(Resolved::Other, Resolved::Agent);
        }
        Resolved::Other
    }

    fn identify_title(&self, title: &str) -> Option<&str> {
        if let Some((shell, command)) = title.split_once(" - ")
            && SHELLS.contains(&program_name(shell.trim()).as_str())
        {
            let tokens: Vec<&str> = command.split_whitespace().collect();
            if let Resolved::Agent(agent) = self.resolve_command(&tokens, 0) {
                return Some(agent);
            }
        }
        let lower = title
            .trim_start_matches(|ch: char| !ch.is_alphanumeric())
            .trim_end()
            .to_lowercase();
        // An elevated Windows console puts this before every title, translated on other systems.
        let lower = lower
            .strip_prefix("administrator:")
            .map_or(lower.as_str(), str::trim_start);
        let by_prefix = self.entries.iter().find(|entry| {
            entry.manifest.title_prefixes.iter().any(|prefix| {
                lower
                    .strip_prefix(prefix.to_lowercase().as_str())
                    .is_some_and(|rest| !rest.starts_with(|ch: char| ch.is_alphanumeric()))
            })
        });
        if let Some(entry) = by_prefix {
            return Some(entry.manifest.agent.as_str());
        }
        let token = lower.split_whitespace().next()?;
        if token.contains(['/', '\\']) {
            return None;
        }
        self.agent_by_process(token.strip_suffix(".exe").unwrap_or(token))
    }

    pub fn detect(&self, agent: &str, screen_text: &str) -> DetectedState {
        let Some(entry) = self.entry(agent) else {
            return DetectedState::Unknown;
        };
        let buffer = Buffer::new(screen_text);
        let mut evidence = Vec::new();
        entry
            .manifest
            .ordered_rules()
            .find(|rule| rule.eval(&buffer, &mut evidence).is_some())
            .map_or(DetectedState::Unknown, Rule::detected_state)
    }

    pub fn classify(&self, agent: &str, screen_text: &str) -> Explanation {
        let buffer = Buffer::new(screen_text);
        let mut explanation = Explanation {
            agent: agent.to_string(),
            state: DetectedState::Unknown,
            manifest_source: None,
            manifest_version: None,
            shadowed_builtin_version: None,
            matched: None,
            evaluated: Vec::new(),
            reasons: Vec::new(),
            snapshot_lines: buffer.lines.len(),
        };
        for warning in &self.warnings {
            if warning.agent.as_deref() == Some(agent) {
                explanation.reasons.push(Reason::new(
                    ReasonKind::Warning,
                    REASON_INVALID_MANIFEST,
                    format!("{}: {}", warning.source, warning.message),
                ));
            }
        }
        let Some(entry) = self.entry(agent) else {
            explanation.reasons.push(Reason::new(
                ReasonKind::Skip,
                REASON_NO_MANIFEST,
                format!("no detection manifest is loaded for agent {agent:?}"),
            ));
            return explanation;
        };
        explanation.manifest_source = Some(entry.source.clone());
        explanation.manifest_version = Some(entry.manifest.version);
        explanation.shadowed_builtin_version = entry.shadowed_builtin_version;
        if let Some(version) = entry.shadowed_builtin_version {
            explanation.reasons.push(Reason::new(
                ReasonKind::Warning,
                REASON_OVERRIDE_SHADOWS_BUILTIN,
                format!(
                    "{} replaces the builtin manifest (version {version})",
                    entry.source.describe()
                ),
            ));
        }
        if entry.manifest.unverified {
            explanation.reasons.push(Reason::new(
                ReasonKind::Warning,
                REASON_MANIFEST_UNVERIFIED,
                "these rules were not checked against the real tool",
            ));
        }
        if buffer.lines.is_empty() {
            explanation.reasons.push(Reason::new(
                ReasonKind::Skip,
                REASON_EMPTY_SCREEN,
                "the detection snapshot has no text",
            ));
            return explanation;
        }
        let mut evidence = Vec::new();
        for rule in entry.manifest.ordered_rules() {
            let range = rule.eval(&buffer, &mut evidence);
            explanation.evaluated.push(RuleEvaluation {
                rule_id: rule.id.clone(),
                state: rule.detected_state(),
                region: rule.region,
                matcher: serde_json::to_string(&rule.matcher).unwrap_or_default(),
                matched: range.is_some(),
            });
            if let Some(range) = range {
                explanation.state = rule.detected_state();
                explanation.matched = Some(RuleMatch {
                    rule_id: rule.id.clone(),
                    state: rule.detected_state(),
                    region: rule.region,
                    region_text: buffer.lines[range].join("\n"),
                    evidence: evidence
                        .iter()
                        .map(|&index| buffer.lines[index].clone())
                        .collect(),
                });
                return explanation;
            }
        }
        explanation.reasons.push(Reason::new(
            ReasonKind::Fallback,
            REASON_NO_RULE_MATCHED,
            format!(
                "none of the {} rules matched the last {} lines",
                explanation.evaluated.len(),
                explanation.snapshot_lines
            ),
        ));
        explanation
    }

    pub fn explain_file(&self, path: &Path, agent: &str) -> std::io::Result<Explanation> {
        let bytes = std::fs::read(path)?;
        Ok(self.classify(agent, &String::from_utf8_lossy(&bytes)))
    }
}

pub fn explain_file(path: &Path, agent: &str) -> std::io::Result<Explanation> {
    ManifestSet::builtin_shared().explain_file(path, agent)
}

pub fn snapshot_from_screen(screen: &vt100::Screen) -> String {
    let (rows, cols) = screen.size();
    let mut collected: Vec<String> = Vec::new();
    let mut line = String::new();
    for row in (0..rows).rev() {
        line.clear();
        screen.write_row_contents(&mut line, row, 0, cols);
        let trimmed = line.trim_end();
        if collected.is_empty() && trimmed.is_empty() {
            continue;
        }
        collected.push(trimmed.to_string());
        if collected.len() == BOTTOM_BUFFER_LINES {
            break;
        }
    }
    collected.reverse();
    collected.join("\n")
}

fn program_name(arg: &str) -> String {
    let base = arg
        .trim_matches(['"', '\''])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    for extension in PROGRAM_EXTENSIONS {
        if let Some(stem) = base.strip_suffix(extension)
            && !stem.is_empty()
        {
            return stem.to_string();
        }
    }
    base
}

fn is_env_assignment(arg: &str) -> bool {
    arg.split_once('=').is_some_and(|(key, _)| {
        !key.is_empty()
            && !key.starts_with(|ch: char| ch.is_ascii_digit())
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

pub fn detected_activity(state: DetectedState) -> Option<PaneActivity> {
    match state {
        DetectedState::Working => Some(PaneActivity::Working),
        DetectedState::Blocked(Some(ProgramBlockedKind::Permission)) => {
            Some(PaneActivity::WaitingForApproval)
        }
        DetectedState::Blocked(_) => Some(PaneActivity::WaitingForInput),
        DetectedState::Idle => Some(PaneActivity::Idle),
        DetectedState::Unknown => None,
    }
}

pub fn detected_record(agent: &str, state: DetectedState) -> Option<ProgramStatusRecord> {
    let (state, kind) = state.program_state()?;
    Some(ProgramStatusRecord {
        id: DETECT_RECORD_ID.to_string(),
        state,
        kind,
        progress: None,
        app: Some(agent.to_string()),
        title: None,
        message: None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestInfo {
    pub agent: String,
    pub label: Option<String>,
    pub source: ManifestSource,
    pub version: u32,
    pub shadowed_builtin_version: Option<u32>,
    pub unverified: bool,
    pub rules: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestReport {
    pub override_dir: String,
    pub agents: Vec<ManifestInfo>,
    pub warnings: Vec<ManifestWarning>,
}

impl ManifestReport {
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "override dir: {}", self.override_dir);
        for agent in &self.agents {
            let _ = write!(
                out,
                "{}  version {}  {} rules  {}",
                agent.agent,
                agent.version,
                agent.rules,
                agent.source.describe()
            );
            if let Some(version) = agent.shadowed_builtin_version {
                let _ = write!(out, "  (shadows builtin version {version})");
            }
            if agent.unverified {
                let _ = write!(out, "  unverified");
            }
            out.push('\n');
        }
        for warning in &self.warnings {
            let _ = writeln!(out, "warning: {}: {}", warning.source, warning.message);
        }
        out
    }
}

impl ManifestSet {
    pub fn report(&self, override_dir: &Path) -> ManifestReport {
        ManifestReport {
            override_dir: override_dir.to_string_lossy().into_owned(),
            agents: self
                .entries
                .iter()
                .map(|entry| ManifestInfo {
                    agent: entry.manifest.agent.clone(),
                    label: entry.manifest.label.clone(),
                    source: entry.source.clone(),
                    version: entry.manifest.version,
                    shadowed_builtin_version: entry.shadowed_builtin_version,
                    unverified: entry.manifest.unverified,
                    rules: entry.manifest.rules.len(),
                })
                .collect(),
            warnings: self.warnings.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneDetection {
    pub agent: Option<String>,
    pub held: DetectedState,
    pub reported: bool,
    pub explanation: Explanation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectDecision {
    Skip,
    Run,
    Defer(Duration),
}

#[derive(Debug, Default)]
pub struct PaneDetector {
    name: Option<Box<str>>,
    kind: Option<Box<str>>,
    agent: Option<Box<str>>,
    from_title: bool,
    title_lost: bool,
    identified: bool,
    state: DetectedState,
    last_run: Option<Instant>,
    unknown_since: Option<Instant>,
    idle_streak: u8,
    pending: bool,
    timer: bool,
}

impl PaneDetector {
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    pub fn state(&self) -> DetectedState {
        self.state
    }

    pub fn record(&self) -> Option<ProgramStatusRecord> {
        detected_record(self.agent.as_deref()?, self.state)
    }

    pub fn set_registration(&mut self, name: Option<&str>, kind: Option<&str>) {
        self.name = name.map(Into::into);
        self.kind = kind.map(Into::into);
        self.identified = false;
    }

    pub fn invalidate(&mut self) {
        self.identified = false;
    }

    pub fn suspend(&mut self) {
        self.state = DetectedState::Unknown;
        self.unknown_since = None;
        self.idle_streak = 0;
        self.pending = false;
    }

    pub fn on_output(
        &mut self,
        now: Instant,
        title_changed: bool,
        reported: bool,
    ) -> DetectDecision {
        if title_changed {
            self.identified = false;
        }
        if self.identified && self.agent.is_none() {
            return DetectDecision::Skip;
        }
        if reported {
            self.suspend();
            return DetectDecision::Skip;
        }
        self.pending = true;
        let since_last = self
            .last_run
            .map(|last| now.saturating_duration_since(last))
            .filter(|elapsed| *elapsed < DETECT_INTERVAL);
        match since_last {
            None => DetectDecision::Run,
            Some(elapsed) => self
                .arm(DETECT_INTERVAL - elapsed)
                .map_or(DetectDecision::Skip, DetectDecision::Defer),
        }
    }

    pub fn timer_fired(&mut self) -> bool {
        self.timer = false;
        self.pending
    }

    fn arm(&mut self, delay: Duration) -> Option<Duration> {
        if self.timer {
            return None;
        }
        self.timer = true;
        Some(delay)
    }

    fn drop_agent(&mut self) {
        self.agent = None;
        self.from_title = false;
        self.title_lost = false;
        self.suspend();
    }

    fn identify(&mut self, set: &ManifestSet, command: &[String], title: Option<&str>) {
        self.identified = true;
        let registered = self
            .kind
            .as_deref()
            .filter(|kind| set.manifest(kind).is_some());
        let (agent, from_title) = if let Some(agent) = set.identify_agent(command, None) {
            (Some(agent), false)
        } else if let Some(kind) = registered {
            (Some(kind), false)
        } else if let Some(agent) = set.identify_agent(command, title) {
            (Some(agent), true)
        } else {
            (None, false)
        };
        let Some(agent) = agent else {
            let keep = self.from_title
                && self.state != DetectedState::Unknown
                && self
                    .agent
                    .as_deref()
                    .is_some_and(|agent| set.manifest(agent).is_some());
            if keep {
                self.title_lost = true;
            } else {
                self.drop_agent();
            }
            return;
        };
        if self.agent.as_deref() != Some(agent) {
            let agent: Box<str> = agent.into();
            self.suspend();
            self.agent = Some(agent);
        }
        self.from_title = from_title;
        self.title_lost = false;
    }

    pub fn run(
        &mut self,
        set: &ManifestSet,
        command: &[String],
        title: Option<&str>,
        now: Instant,
        quiet_for: Duration,
        snapshot: impl FnOnce() -> String,
    ) -> Option<Duration> {
        self.pending = false;
        if !self.identified {
            self.identify(set, command, title);
        }
        let agent = self.agent.as_deref()?;
        self.last_run = Some(now);
        let seen = set.detect(agent, &snapshot());
        match seen {
            DetectedState::Working | DetectedState::Blocked(_) => {
                self.unknown_since = None;
                self.idle_streak = 0;
                self.state = seen;
                None
            }
            DetectedState::Idle => {
                self.unknown_since = None;
                self.idle_streak = self.idle_streak.saturating_add(1);
                if self.state == DetectedState::Idle
                    || quiet_for >= IDLE_SETTLE
                    || self.idle_streak >= IDLE_STREAK
                {
                    self.state = DetectedState::Idle;
                    return None;
                }
                self.pending = true;
                self.arm(IDLE_SETTLE)
            }
            DetectedState::Unknown => {
                self.idle_streak = 0;
                if self.state == DetectedState::Unknown {
                    if self.title_lost {
                        self.drop_agent();
                    }
                    return None;
                }
                let since = *self.unknown_since.get_or_insert(now);
                let held = now.saturating_duration_since(since);
                if held < UNKNOWN_HOLD {
                    self.pending = true;
                    return self.arm(UNKNOWN_HOLD - held);
                }
                if self.title_lost {
                    self.drop_agent();
                } else {
                    self.suspend();
                }
                None
            }
        }
    }

    pub fn explain(&self, set: &ManifestSet, reported: bool, snapshot: &str) -> PaneDetection {
        let label = self
            .agent
            .as_deref()
            .or(self.kind.as_deref())
            .unwrap_or("unknown");
        PaneDetection {
            agent: self.agent.as_deref().map(str::to_owned),
            held: self.state,
            reported,
            explanation: set.classify(label, snapshot),
        }
    }
}
