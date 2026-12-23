use std::path::PathBuf;
use std::time::{Duration, Instant};

use hl_mux::detect::{
    BOTTOM_BUFFER_LINES, DETECT_RECORD_ID, DetectDecision, DetectedState, Explanation, IDLE_SETTLE,
    IDLE_STREAK, Manifest, ManifestSet, ManifestSource, PaneDetector, REASON_EMPTY_SCREEN,
    REASON_INVALID_MANIFEST, REASON_MANIFEST_UNVERIFIED, REASON_NO_MANIFEST,
    REASON_NO_RULE_MATCHED, REASON_OVERRIDE_SHADOWS_BUILTIN, UNKNOWN_HOLD, detected_activity,
    detected_record, explain_file, snapshot_from_screen,
};
use hl_mux::model::{ProgramBlockedKind, ProgramState};

const PERMISSION: DetectedState = DetectedState::Blocked(Some(ProgramBlockedKind::Permission));
const QUESTION: DetectedState = DetectedState::Blocked(Some(ProgramBlockedKind::Question));
const AUTH: DetectedState = DetectedState::Blocked(Some(ProgramBlockedKind::Auth));

const FIXTURES: &[(&str, &str, DetectedState, &str)] = &[
    (
        "claude",
        "working",
        DetectedState::Working,
        "interrupt_hint",
    ),
    ("claude", "blocked", PERMISSION, "permission_prompt"),
    ("claude", "blocked_plan", PERMISSION, "plan_approval"),
    ("claude", "blocked_question", QUESTION, "question_menu"),
    ("claude", "blocked_auth", AUTH, "login_prompt"),
    ("claude", "idle", DetectedState::Idle, "prompt_footer"),
    ("codex", "working", DetectedState::Working, "interrupt_hint"),
    ("codex", "blocked", PERMISSION, "approval_prompt"),
    ("codex", "blocked_plan", PERMISSION, "plan_approval"),
    ("codex", "blocked_auth", AUTH, "sign_in"),
    ("codex", "idle", DetectedState::Idle, "composer_footer"),
    ("gemini", "working", DetectedState::Working, "cancel_hint"),
    ("gemini", "blocked", PERMISSION, "confirmation_prompt"),
    ("gemini", "idle", DetectedState::Idle, "input_placeholder"),
    ("cursor", "working", DetectedState::Working, "stop_hint"),
    ("cursor", "blocked", PERMISSION, "command_approval"),
    ("cursor", "idle", DetectedState::Idle, "input_placeholder"),
    ("devin", "blocked_plan", PERMISSION, "plan_approval"),
    (
        "opencode",
        "working",
        DetectedState::Working,
        "interrupt_hint",
    ),
    ("opencode", "blocked", PERMISSION, "permission_prompt"),
    ("opencode", "idle", DetectedState::Idle, "command_footer"),
    ("copilot", "working", DetectedState::Working, "cancel_hint"),
    ("copilot", "blocked", PERMISSION, "permission_prompt"),
    ("amp", "working", DetectedState::Working, "cancel_hint"),
    ("pi", "working", DetectedState::Working, "interrupt_hint"),
    ("grok", "working", DetectedState::Working, "interrupt_hint"),
    ("droid", "working", DetectedState::Working, "stop_hint"),
];

const BUILTIN_AGENTS: &[&str] = &[
    "amp", "claude", "codex", "copilot", "cursor", "devin", "droid", "gemini", "grok", "opencode",
    "pi",
];

fn fixture(agent: &str, name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("detect")
        .join("fixtures")
        .join(agent)
        .join(format!("{name}.txt"))
}

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

fn manifest_json(agent: &str, version: u32, rules: &str) -> String {
    format!(
        r#"{{"agent":"{agent}","version":{version},"process_names":["{agent}"],"rules":[{rules}]}}"#
    )
}

fn rule(id: &str, state: &str, needle: &str) -> String {
    format!(
        r#"{{"id":"{id}","state":"{state}","region":"bottom","matcher":{{"contains":"{needle}"}}}}"#
    )
}

#[test]
fn detect_builtin_manifests_all_parse() {
    let set = ManifestSet::builtin();
    assert!(set.warnings().is_empty(), "{:?}", set.warnings());
    let mut agents: Vec<&str> = set.agents().collect();
    agents.sort_unstable();
    assert_eq!(agents, BUILTIN_AGENTS);
    for agent in BUILTIN_AGENTS {
        let manifest = set.manifest(agent).expect("manifest");
        assert!(!manifest.rules.is_empty(), "{agent} has no rules");
        assert!(
            !manifest.process_names.is_empty(),
            "{agent} has no process names"
        );
        assert_eq!(set.source(agent), Some(&ManifestSource::Builtin));
        let text = serde_json::to_string(manifest).expect("serialize");
        assert_eq!(&Manifest::from_json(&text).expect("round trip"), manifest);
    }
}

#[test]
fn detect_fixtures_match_expected_rules() {
    let set = ManifestSet::builtin();
    for (agent, name, state, rule_id) in FIXTURES {
        let explanation = set
            .explain_file(&fixture(agent, name), agent)
            .unwrap_or_else(|error| panic!("{agent}/{name}: {error}"));
        assert_eq!(explanation.state, *state, "{agent}/{name}");
        assert_eq!(
            explanation.matched_rule_id(),
            Some(*rule_id),
            "{agent}/{name}"
        );
        let matched = explanation.matched.as_ref().expect("matched");
        assert!(!matched.evidence.is_empty(), "{agent}/{name}");
        assert!(!matched.region_text.is_empty(), "{agent}/{name}");
        assert!(explanation.evaluated.last().expect("evaluated").matched);
        let text = std::fs::read_to_string(fixture(agent, name)).expect("fixture");
        assert_eq!(set.detect(agent, &text), *state, "{agent}/{name}");
    }
}

const REAL_FIXTURES: &[(&str, &str, DetectedState, Option<&str>)] = &[
    (
        "claude",
        "real_blocked_trust",
        QUESTION,
        Some("trust_dialog"),
    ),
    (
        "claude",
        "real_blocked_trust_home_repo",
        QUESTION,
        Some("trust_dialog"),
    ),
    (
        "claude",
        "real_blocked_notice_autocompact",
        QUESTION,
        Some("confirm_dialog"),
    ),
    (
        "claude",
        "real_blocked_question",
        QUESTION,
        Some("question_menu"),
    ),
    (
        "claude",
        "real_working",
        DetectedState::Working,
        Some("interrupt_hint"),
    ),
    (
        "claude",
        "real_working_tool",
        DetectedState::Working,
        Some("interrupt_hint"),
    ),
    (
        "claude",
        "real_idle",
        DetectedState::Idle,
        Some("prompt_footer"),
    ),
    (
        "claude",
        "real_idle_after_turn",
        DetectedState::Idle,
        Some("prompt_footer"),
    ),
    (
        "claude",
        "real_idle_startup_notice",
        DetectedState::Idle,
        Some("input_box"),
    ),
    (
        "claude",
        "real_unknown_exit_hint",
        DetectedState::Unknown,
        None,
    ),
    (
        "claude",
        "real_unknown_exited",
        DetectedState::Unknown,
        None,
    ),
    (
        "codex",
        "real_blocked_trust",
        PERMISSION,
        Some("trust_folder"),
    ),
    (
        "codex",
        "real_blocked_approval",
        PERMISSION,
        Some("approval_prompt"),
    ),
    (
        "codex",
        "real_working",
        DetectedState::Working,
        Some("interrupt_hint"),
    ),
    (
        "codex",
        "real_working_footer_hint",
        DetectedState::Working,
        Some("interrupt_hint"),
    ),
    (
        "codex",
        "real_idle",
        DetectedState::Idle,
        Some("composer_footer"),
    ),
    (
        "codex",
        "real_idle_notice_recap",
        DetectedState::Idle,
        Some("composer_footer"),
    ),
    (
        "codex",
        "real_idle_after_turn",
        DetectedState::Idle,
        Some("composer_footer"),
    ),
    (
        "codex",
        "real_idle_after_deny",
        DetectedState::Idle,
        Some("composer_footer"),
    ),
    ("codex", "real_unknown_exited", DetectedState::Unknown, None),
    (
        "devin",
        "real_blocked_permission",
        PERMISSION,
        Some("permission_prompt"),
    ),
    (
        "devin",
        "real_working",
        DetectedState::Working,
        Some("interrupt_hint"),
    ),
    (
        "devin",
        "real_working_retry",
        DetectedState::Working,
        Some("interrupt_hint"),
    ),
    (
        "devin",
        "real_working_tool",
        DetectedState::Working,
        Some("interrupt_hint"),
    ),
    (
        "devin",
        "real_idle",
        DetectedState::Idle,
        Some("composer_placeholder"),
    ),
    (
        "devin",
        "real_idle_startup",
        DetectedState::Idle,
        Some("composer_placeholder"),
    ),
    (
        "devin",
        "real_idle_after_turn",
        DetectedState::Idle,
        Some("composer_placeholder"),
    ),
    (
        "devin",
        "real_idle_after_deny",
        DetectedState::Idle,
        Some("composer_placeholder"),
    ),
    (
        "devin",
        "real_idle_exit_hint",
        DetectedState::Idle,
        Some("composer_placeholder"),
    ),
    ("devin", "real_unknown_exited", DetectedState::Unknown, None),
    (
        "cursor",
        "real_blocked_trust",
        QUESTION,
        Some("workspace_trust"),
    ),
    (
        "cursor",
        "real_blocked_approval",
        PERMISSION,
        Some("command_approval"),
    ),
    (
        "cursor",
        "real_blocked_skip_feedback",
        QUESTION,
        Some("skip_feedback"),
    ),
    (
        "cursor",
        "real_working",
        DetectedState::Working,
        Some("stop_hint"),
    ),
    (
        "cursor",
        "real_working_tool",
        DetectedState::Working,
        Some("stop_hint"),
    ),
    (
        "cursor",
        "real_idle",
        DetectedState::Idle,
        Some("input_placeholder"),
    ),
    (
        "cursor",
        "real_idle_after_turn",
        DetectedState::Idle,
        Some("input_placeholder"),
    ),
    (
        "cursor",
        "real_idle_exit_hint",
        DetectedState::Idle,
        Some("input_placeholder"),
    ),
    (
        "cursor",
        "real_idle_v2026_12_15",
        DetectedState::Idle,
        Some("input_placeholder"),
    ),
    (
        "cursor",
        "real_unknown_exited",
        DetectedState::Unknown,
        None,
    ),
];

#[test]
fn detect_real_captures_match_expected_rules() {
    let set = ManifestSet::builtin();
    for (agent, name, state, rule_id) in REAL_FIXTURES {
        let explanation = set
            .explain_file(&fixture(agent, name), agent)
            .unwrap_or_else(|error| panic!("{agent}/{name}: {error}"));
        assert_eq!(explanation.state, *state, "{agent}/{name}");
        assert_eq!(explanation.matched_rule_id(), *rule_id, "{agent}/{name}");
        assert_eq!(
            explanation.has_reason(REASON_NO_RULE_MATCHED),
            rule_id.is_none(),
            "{agent}/{name}"
        );
        assert!(
            !explanation.has_reason(REASON_MANIFEST_UNVERIFIED),
            "{agent}/{name}"
        );
    }
}

#[test]
fn detect_every_real_capture_is_listed() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("detect")
        .join("fixtures");
    let mut found = 0;
    for agent in std::fs::read_dir(&root).expect("fixtures") {
        let agent = agent.expect("entry");
        let agent_name = agent.file_name().to_string_lossy().into_owned();
        for file in std::fs::read_dir(agent.path()).expect("agent fixtures") {
            let file = file.expect("entry").file_name();
            let file = file.to_string_lossy();
            let Some(name) = file.strip_suffix(".txt") else {
                continue;
            };
            if !name.starts_with("real_") {
                continue;
            }
            found += 1;
            assert!(
                REAL_FIXTURES
                    .iter()
                    .any(|(agent, fixture, ..)| *agent == agent_name && *fixture == name),
                "{agent_name}/{name} has no expectation"
            );
        }
    }
    assert_eq!(found, REAL_FIXTURES.len());
}

#[test]
fn detect_identifies_real_agent_titles() {
    let set = ManifestSet::builtin();
    let cmd = args(&["cmd.exe"]);
    let cases: &[(&str, Option<&str>)] = &[
        ("Claude Code", Some("claude")),
        ("✳ Claude Code", Some("claude")),
        ("✳ Echo hl-detect-test command", None),
        ("devin: project", Some("devin")),
        ("devin: Run Shell Command to Echo Test Text", Some("devin")),
        ("Cursor Agent", Some("cursor")),
        ("⠹ project", None),
        (r"C:\WINDOWS\system32\cmd.exe", None),
        (r"C:\WINDOWS\system32\cmd.exe - claude", Some("claude")),
        (r"C:\WINDOWS\system32\cmd.exe - devin", Some("devin")),
        (
            r"C:\WINDOWS\system32\cmd.exe - cursor-agent",
            Some("cursor"),
        ),
        (
            r#"C:\WINDOWS\system32\cmd.exe  - "node"   "C:\Users\user\AppData\Roaming\npm\\node_modules\@openai\codex\bin\codex.js" "#,
            Some("codex"),
        ),
        (r"C:\WINDOWS\system32\cmd.exe - agy", None),
        (r"C:\WINDOWS\system32\cmd.exe - type claude.md", None),
        ("notes - claude", None),
    ];
    for (title, expected) in cases {
        assert_eq!(
            set.identify_agent(&cmd, Some(title)),
            *expected,
            "{title:?}"
        );
    }
}

#[test]
fn detect_verified_manifests_are_version_two() {
    let set = ManifestSet::builtin();
    for agent in ["claude", "codex", "devin", "cursor"] {
        let manifest = set.manifest(agent).expect("manifest");
        assert_eq!(manifest.version, 2, "{agent}");
        assert!(!manifest.unverified, "{agent}");
    }
}

#[test]
fn detect_every_builtin_agent_has_a_fixture() {
    for agent in BUILTIN_AGENTS {
        assert!(FIXTURES.iter().any(|(name, ..)| name == agent), "{agent}");
    }
}

#[test]
fn detect_unmatched_screen_is_unknown_with_reason() {
    let explanation = explain_file(&fixture("claude", "unknown"), "claude").expect("fixture");
    assert_eq!(explanation.state, DetectedState::Unknown);
    assert!(explanation.matched.is_none());
    assert!(explanation.has_reason(REASON_NO_RULE_MATCHED));
    assert_eq!(explanation.evaluated.len(), 9);
    assert!(explanation.evaluated.iter().all(|rule| !rule.matched));
    assert_eq!(explanation.state.program_state(), None);
}

#[test]
fn detect_unknown_agent_and_empty_screen_are_skipped() {
    let set = ManifestSet::builtin();
    let missing = set.classify("nonesuch", "esc to interrupt");
    assert_eq!(missing.state, DetectedState::Unknown);
    assert!(missing.has_reason(REASON_NO_MANIFEST));
    assert!(missing.manifest_source.is_none());
    let empty = set.classify("claude", "\n   \n\n");
    assert_eq!(empty.state, DetectedState::Unknown);
    assert!(empty.has_reason(REASON_EMPTY_SCREEN));
    assert!(empty.evaluated.is_empty());
}

#[test]
fn detect_state_converts_to_program_state() {
    assert_eq!(
        DetectedState::Working.program_state(),
        Some((ProgramState::Working, None))
    );
    assert_eq!(
        PERMISSION.program_state(),
        Some((ProgramState::Blocked, Some(ProgramBlockedKind::Permission)))
    );
    assert_eq!(
        DetectedState::Idle.program_state(),
        Some((ProgramState::Idle, None))
    );
}

#[test]
fn detect_blocked_beats_working_beats_idle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rules = [
        rule("idle_rule", "idle", "IDLE"),
        rule("working_rule", "working", "WORK"),
        rule("blocked_rule", "blocked", "BLOCK"),
        rule("second_blocked", "blocked", "WORK"),
    ]
    .join(",");
    std::fs::write(
        dir.path().join("probe.json"),
        manifest_json("probe", 1, &rules),
    )
    .expect("write");
    let set = ManifestSet::with_overrides(dir.path());
    assert!(set.warnings().is_empty(), "{:?}", set.warnings());

    let all = set.classify("probe", "IDLE\nBLOCK\n");
    assert_eq!(all.state, DetectedState::Blocked(None));
    assert_eq!(all.matched_rule_id(), Some("blocked_rule"));
    assert_eq!(all.evaluated.len(), 1);

    let working = set.classify("probe", "IDLE WORK");
    assert_eq!(working.matched_rule_id(), Some("second_blocked"));
    let order: Vec<&str> = working
        .evaluated
        .iter()
        .map(|rule| rule.rule_id.as_str())
        .collect();
    assert_eq!(order, ["blocked_rule", "second_blocked"]);

    let idle = set.classify("probe", "IDLE");
    assert_eq!(idle.state, DetectedState::Idle);
    assert_eq!(idle.evaluated.len(), 4);

    let builtin = ManifestSet::builtin();
    let mixed = "esc to interrupt\nDo you want to proceed?\n 1. Yes\n ? for shortcuts";
    assert_eq!(builtin.detect("claude", mixed), PERMISSION);
    let busy = "esc to interrupt\n ? for shortcuts";
    assert_eq!(builtin.detect("claude", busy), DetectedState::Working);
}

#[test]
fn detect_override_shadows_builtin_and_adds_agents() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("claude.json");
    let rules = rule("custom_busy", "working", "CRUNCHING");
    std::fs::write(&path, manifest_json("claude", 7, &rules)).expect("write");
    std::fs::write(
        dir.path().join("homegrown.json"),
        manifest_json("homegrown", 1, &rule("busy", "working", "busy")),
    )
    .expect("write");
    std::fs::write(dir.path().join("notes.txt"), "ignored").expect("write");

    let set = ManifestSet::with_overrides(dir.path());
    assert!(set.warnings().is_empty(), "{:?}", set.warnings());
    let source = ManifestSource::File(path.to_string_lossy().into_owned());
    assert_eq!(set.source("claude"), Some(&source));

    let explanation = set.classify("claude", "CRUNCHING");
    assert_eq!(explanation.state, DetectedState::Working);
    assert_eq!(explanation.matched_rule_id(), Some("custom_busy"));
    assert_eq!(explanation.manifest_source, Some(source));
    assert_eq!(explanation.manifest_version, Some(7));
    assert_eq!(explanation.shadowed_builtin_version, Some(2));
    assert!(explanation.has_reason(REASON_OVERRIDE_SHADOWS_BUILTIN));
    assert!(explanation.render_text(false).contains("shadows: builtin"));

    let shadowed = set.classify("claude", "esc to interrupt");
    assert_eq!(shadowed.state, DetectedState::Unknown);

    let added = set.classify("homegrown", "busy");
    assert_eq!(added.state, DetectedState::Working);
    assert_eq!(added.shadowed_builtin_version, None);
    assert!(!added.has_reason(REASON_OVERRIDE_SHADOWS_BUILTIN));
    assert_eq!(
        set.identify_agent(&args(&["homegrown"]), None),
        Some("homegrown")
    );

    assert_eq!(set.source("codex"), Some(&ManifestSource::Builtin));
    let missing = ManifestSet::with_overrides(&dir.path().join("absent"));
    assert_eq!(missing.agents().count(), BUILTIN_AGENTS.len());
}

#[test]
fn detect_invalid_override_warns_and_keeps_builtin() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("claude.json"), "{ not json").expect("write");
    std::fs::write(
        dir.path().join("codex.json"),
        manifest_json("gemini", 3, &rule("busy", "working", "busy")),
    )
    .expect("write");
    std::fs::write(
        dir.path().join("pi.json"),
        r#"{"agent":"pi","version":1,"rules":[{"id":"a","state":"working","region":"bottom","matcher":{"contains":"x","any_of":[]}}]}"#,
    )
    .expect("write");
    std::fs::write(
        dir.path().join("amp.json"),
        r#"{"agent":"amp","version":1,"rules":[],"surprise":true}"#,
    )
    .expect("write");

    let set = ManifestSet::with_overrides(dir.path());
    assert_eq!(set.warnings().len(), 4, "{:?}", set.warnings());
    for agent in ["claude", "codex", "pi", "amp", "gemini"] {
        assert_eq!(set.source(agent), Some(&ManifestSource::Builtin), "{agent}");
    }

    let explanation = set.classify("claude", "esc to interrupt");
    assert_eq!(explanation.state, DetectedState::Working);
    assert_eq!(explanation.manifest_source, Some(ManifestSource::Builtin));
    assert!(explanation.has_reason(REASON_INVALID_MANIFEST));
    assert!(
        explanation
            .render_text(false)
            .contains("warning: invalid_manifest")
    );
    assert!(
        !set.classify("gemini", "x")
            .has_reason(REASON_INVALID_MANIFEST)
    );
    assert!(
        set.classify("codex", "x")
            .has_reason(REASON_INVALID_MANIFEST)
    );
}

#[test]
fn detect_manifest_validation_rejects_bad_rules() {
    let duplicate = [rule("same", "idle", "a"), rule("same", "working", "b")].join(",");
    assert!(Manifest::from_json(&manifest_json("x", 1, &duplicate)).is_err());
    assert!(Manifest::from_json(&manifest_json("x", 0, "")).is_err());
    assert!(Manifest::from_json(&manifest_json("Bad Id", 1, "")).is_err());
    let kind_on_idle =
        r#"{"id":"a","state":"idle","kind":"auth","region":"bottom","matcher":{"contains":"x"}}"#;
    assert!(Manifest::from_json(&manifest_json("x", 1, kind_on_idle)).is_err());
    let zero_lines =
        r#"{"id":"a","state":"idle","region":{"last_lines":0},"matcher":{"contains":"x"}}"#;
    assert!(Manifest::from_json(&manifest_json("x", 1, zero_lines)).is_err());
    let empty_text = r#"{"id":"a","state":"idle","region":"bottom","matcher":{"contains":" "}}"#;
    assert!(Manifest::from_json(&manifest_json("x", 1, empty_text)).is_err());
    let flag_on_group = r#"{"id":"a","state":"idle","region":"bottom","matcher":{"any_of":[{"contains":"x"}],"case_insensitive":true}}"#;
    assert!(Manifest::from_json(&manifest_json("x", 1, flag_on_group)).is_err());
}

fn probe_set(rules: &str) -> (tempfile::TempDir, ManifestSet) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("probe.json"),
        manifest_json("probe", 1, rules),
    )
    .expect("write");
    let set = ManifestSet::with_overrides(dir.path());
    assert!(set.warnings().is_empty(), "{:?}", set.warnings());
    (dir, set)
}

fn matched(explanation: &Explanation) -> Option<&str> {
    explanation.matched_rule_id()
}

#[test]
fn detect_matchers_and_regions() {
    let rules = [
        r#"{"id":"last_line","state":"blocked","region":"last_line","matcher":{"ends_with":"[y/n]"}}"#,
        r#"{"id":"starts","state":"blocked","region":{"last_lines":2},"matcher":{"starts_with":"Allow","case_insensitive":true}}"#,
        r#"{"id":"all_not","state":"working","region":{"last_lines":3},"case_insensitive":true,"matcher":{"all_of":[{"contains":"RUNNING"},{"not":{"contains":"finished"}}]}}"#,
        r#"{"id":"exact_case","state":"idle","region":"bottom","matcher":{"any_of":[{"contains":"Ready"},{"contains":"READY>","case_insensitive":false}]}}"#,
    ]
    .join(",");
    let (_dir, set) = probe_set(&rules);

    assert_eq!(
        matched(&set.classify("probe", "Overwrite? [y/n]  \n\n")),
        Some("last_line")
    );
    assert_eq!(
        matched(&set.classify("probe", "Overwrite? [y/n]\nmore")),
        None
    );

    assert_eq!(
        matched(&set.classify("probe", "   allow this?\n\nfooter")),
        Some("starts")
    );
    assert_eq!(matched(&set.classify("probe", "allow this?\na\n\nb")), None);
    assert_eq!(matched(&set.classify("probe", "please allow\nb")), None);

    let running = set.classify("probe", "old\nrunning tests\nstatus");
    assert_eq!(matched(&running), Some("all_not"));
    let evidence = &running.matched.as_ref().expect("matched").evidence;
    assert_eq!(evidence, &["running tests".to_string()]);
    assert_eq!(
        matched(&set.classify("probe", "running tests\nFinished")),
        None
    );

    assert_eq!(matched(&set.classify("probe", "Ready")), Some("exact_case"));
    assert_eq!(matched(&set.classify("probe", "ready> ")), None);
    assert_eq!(
        matched(&set.classify("probe", "READY> ")),
        Some("exact_case")
    );

    assert_eq!(
        matched(&set.classify("probe", "Allow\u{a0}this?")),
        Some("starts")
    );
}

#[test]
fn detect_reads_only_the_bottom_buffer() {
    let (_dir, set) = probe_set(&rule("marker", "working", "MARKER"));
    let filler = "line\n".repeat(BOTTOM_BUFFER_LINES - 1);
    let inside = set.classify("probe", &format!("MARKER\n{filler}\n\n\n"));
    assert_eq!(inside.state, DetectedState::Working);
    assert_eq!(inside.snapshot_lines, BOTTOM_BUFFER_LINES);
    let outside = set.classify("probe", &format!("MARKER\n{filler}line\n"));
    assert_eq!(outside.state, DetectedState::Unknown);
    assert_eq!(outside.snapshot_lines, BOTTOM_BUFFER_LINES);
}

#[test]
fn detect_identify_agent_from_command() {
    let set = ManifestSet::builtin();
    let cases: &[(&[&str], Option<&str>)] = &[
        (&["claude"], Some("claude")),
        (&["claude", "--resume"], Some("claude")),
        (&["/usr/local/bin/codex", "exec"], Some("codex")),
        (
            &[r"C:\Users\me\AppData\Roaming\npm\claude.cmd"],
            Some("claude"),
        ),
        (&[r"C:\Tools\Devin.EXE", "--continue"], Some("devin")),
        (&["cursor-agent"], Some("cursor")),
        (&["cursor", "."], None),
        (&["node", "/usr/local/bin/claude"], Some("claude")),
        (
            &[
                "node",
                "--no-warnings",
                "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            ],
            Some("claude"),
        ),
        (
            &[
                "node",
                r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js",
            ],
            Some("codex"),
        ),
        (&["npx", "-y", "@google/gemini-cli"], Some("gemini")),
        (&["npx", "@anthropic-ai/claude-code@latest"], Some("claude")),
        (&["pnpm", "dlx", "opencode-ai"], Some("opencode")),
        (&["bunx", "opencode"], Some("opencode")),
        (&["env", "FOO=1", "claude"], Some("claude")),
        (&["bash", "-lc", "exec codex --full-auto"], Some("codex")),
        (&["cmd.exe", "/c", "copilot"], Some("copilot")),
        (&["node", "server.js", "claude"], None),
        (&["node", "/srv/claude-proxy/index.js"], None),
        (&["npx", "vite"], None),
        (&["vim", "claude"], None),
        (&["cat", "codex.md"], None),
        (&["claude-monitor"], None),
        (&["bash", "-c", "echo claude"], None),
        (&["python", "pi.py"], None),
    ];
    for (command, expected) in cases {
        assert_eq!(
            set.identify_agent(&args(command), None),
            *expected,
            "{command:?}"
        );
    }
}

#[test]
fn detect_identify_agent_from_title() {
    let set = ManifestSet::builtin();
    let bash = args(&[r"C:\Program Files\Git\bin\bash.exe", "--login"]);
    let cases: &[(&str, Option<&str>)] = &[
        ("claude", Some("claude")),
        ("✳ Claude Code", Some("claude")),
        ("⠐ claude --resume", Some("claude")),
        ("codex.exe", Some("codex")),
        // What an elevated Windows console makes of `title Claude Code`.
        ("Administrator:  Claude Code", Some("claude")),
        ("Administrator: C:\\Windows\\system32\\cmd.exe", None),
        ("OpenCode", Some("opencode")),
        ("OpenCoder", None),
        ("~/src/claude", None),
        ("me@box: ~/codex", None),
        ("vim claude.md", None),
        ("", None),
    ];
    for (title, expected) in cases {
        assert_eq!(
            set.identify_agent(&bash, Some(title)),
            *expected,
            "{title:?}"
        );
        assert_eq!(set.identify_agent(&[], Some(title)), *expected, "{title:?}");
    }
    assert_eq!(set.identify_agent(&bash, None), None);
    assert_eq!(
        set.identify_agent(&args(&["vim", "notes"]), Some("claude")),
        None
    );
    assert_eq!(
        set.identify_agent(&args(&["codex"]), Some("claude")),
        Some("codex")
    );
}

#[test]
fn detect_snapshot_from_screen_takes_bottom_rows() {
    let mut parser = vt100::Parser::new(60, 40, 0);
    parser.process(b"header\r\n\r\n* Working (3s - esc to interrupt)\r\n\r\n> \r\n");
    let snapshot = snapshot_from_screen(parser.screen());
    assert_eq!(snapshot, "header\n\n* Working (3s - esc to interrupt)\n\n>");
    let set = ManifestSet::builtin();
    assert_eq!(set.detect("codex", &snapshot), DetectedState::Working);

    let mut tall = vt100::Parser::new(60, 40, 0);
    for index in 0..55 {
        tall.process(format!("row {index}\r\n").as_bytes());
    }
    let snapshot = snapshot_from_screen(tall.screen());
    assert_eq!(snapshot.lines().count(), BOTTOM_BUFFER_LINES);
    assert_eq!(snapshot.lines().next(), Some("row 15"));
    assert_eq!(snapshot.lines().last(), Some("row 54"));

    let blank = vt100::Parser::new(10, 20, 0);
    assert_eq!(snapshot_from_screen(blank.screen()), "");
}

#[test]
fn detect_explanation_renders_and_round_trips() {
    let set = ManifestSet::builtin();
    let blocked = set
        .explain_file(&fixture("claude", "blocked"), "claude")
        .expect("fixture");
    let brief = blocked.render_text(false);
    assert!(brief.contains("agent: claude"), "{brief}");
    assert!(brief.contains("state: blocked (permission)"), "{brief}");
    assert!(brief.contains("manifest: builtin (version 2)"), "{brief}");
    assert!(brief.contains("matched rule: permission_prompt"), "{brief}");
    assert!(
        brief.contains("evidence: │ Do you want to proceed?"),
        "{brief}"
    );
    assert!(!brief.contains("evaluated rules"), "{brief}");
    let verbose = blocked.render_text(true);
    assert!(verbose.contains("evaluated rules: 3"), "{verbose}");
    assert!(verbose.contains("miss  login_prompt"), "{verbose}");
    assert!(verbose.contains("match permission_prompt"), "{verbose}");
    assert!(
        verbose.contains(r#"{"contains":"Select login method:"}"#),
        "{verbose}"
    );
    assert!(verbose.contains("region text:"), "{verbose}");

    let json = serde_json::to_string(&blocked).expect("serialize");
    let back: Explanation = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back, blocked);

    let unknown = set.classify("gemini", "plain shell output");
    let text = unknown.render_text(false);
    assert!(text.contains("state: unknown"), "{text}");
    assert!(text.contains("matched rule: none"), "{text}");
    assert!(text.contains("fallback: no_rule_matched"), "{text}");
    assert!(unknown.has_reason(REASON_MANIFEST_UNVERIFIED));
    assert!(
        !set.classify("claude", "x")
            .has_reason(REASON_MANIFEST_UNVERIFIED)
    );
    assert!(explain_file(&fixture("claude", "absent"), "claude").is_err());
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

const IDLE_SCREEN: &str = include_str!("../detect/fixtures/claude/idle.txt");
const WORKING_SCREEN: &str = include_str!("../detect/fixtures/claude/working.txt");
const BLOCKED_SCREEN: &str = include_str!("../detect/fixtures/claude/blocked.txt");
const SHELL_SCREEN: &str = include_str!("../detect/fixtures/claude/unknown.txt");

fn run_screen(
    detector: &mut PaneDetector,
    command: &[String],
    title: Option<&str>,
    now: Instant,
    quiet: Duration,
    screen: &str,
) -> Option<Duration> {
    detector.run(
        ManifestSet::builtin_shared(),
        command,
        title,
        now,
        quiet,
        || screen.to_string(),
    )
}

#[test]
fn detected_states_map_to_pane_activity_and_a_reserved_record() {
    use hl_mux::model::PaneActivity;
    let cases = [
        (DetectedState::Working, Some(PaneActivity::Working)),
        (
            DetectedState::Blocked(Some(ProgramBlockedKind::Permission)),
            Some(PaneActivity::WaitingForApproval),
        ),
        (
            DetectedState::Blocked(Some(ProgramBlockedKind::Question)),
            Some(PaneActivity::WaitingForInput),
        ),
        (
            DetectedState::Blocked(Some(ProgramBlockedKind::Auth)),
            Some(PaneActivity::WaitingForInput),
        ),
        (
            DetectedState::Blocked(None),
            Some(PaneActivity::WaitingForInput),
        ),
        (DetectedState::Idle, Some(PaneActivity::Idle)),
        (DetectedState::Unknown, None),
    ];
    for (state, activity) in cases {
        assert_eq!(detected_activity(state), activity, "{state:?}");
    }
    assert_eq!(detected_record("claude", DetectedState::Unknown), None);
    let record = detected_record(
        "claude",
        DetectedState::Blocked(Some(ProgramBlockedKind::Question)),
    )
    .unwrap();
    assert_eq!(record.id, DETECT_RECORD_ID);
    assert_eq!(record.state, ProgramState::Blocked);
    assert_eq!(record.kind, Some(ProgramBlockedKind::Question));
    assert_eq!(record.app.as_deref(), Some("claude"));
    assert!(DETECT_RECORD_ID.contains('@'));
}

#[test]
fn panes_that_are_not_agents_are_identified_once_and_then_skipped() {
    let shell = argv(&["bash"]);
    let start = Instant::now();
    let mut detector = PaneDetector::default();
    assert_eq!(detector.on_output(start, false, false), DetectDecision::Run);
    let mut snapshots = 0;
    let recheck = detector.run(
        ManifestSet::builtin_shared(),
        &shell,
        Some("~/src"),
        start,
        Duration::ZERO,
        || {
            snapshots += 1;
            String::new()
        },
    );
    assert_eq!((recheck, snapshots), (None, 0));
    assert_eq!(detector.agent(), None);

    let calls = 1_000_000_u32;
    let timer = Instant::now();
    for step in 0..calls {
        let now = start + Duration::from_millis(u64::from(step));
        assert_eq!(detector.on_output(now, false, false), DetectDecision::Skip);
    }
    println!(
        "on_output for a non-agent pane: {:.1} ns per call",
        timer.elapsed().as_nanos() as f64 / f64::from(calls)
    );
    assert!(!detector.timer_fired());

    assert_eq!(detector.on_output(start, true, false), DetectDecision::Run);
    run_screen(
        &mut detector,
        &shell,
        Some("vim"),
        start,
        Duration::ZERO,
        "",
    );
    assert_eq!(
        detector.on_output(start, false, false),
        DetectDecision::Skip
    );
    assert_eq!(detector.record(), None);
}

#[test]
fn classification_is_rate_limited_per_pane() {
    let command = argv(&["claude"]);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut detector = PaneDetector::default();
    assert_eq!(detector.on_output(at(0), false, false), DetectDecision::Run);
    assert_eq!(
        run_screen(
            &mut detector,
            &command,
            None,
            at(0),
            Duration::ZERO,
            WORKING_SCREEN
        ),
        None
    );
    assert_eq!(detector.state(), DetectedState::Working);
    assert_eq!(detector.agent(), Some("claude"));

    assert_eq!(
        detector.on_output(at(50), false, false),
        DetectDecision::Defer(Duration::from_millis(150))
    );
    for ms in [60, 100, 199] {
        assert_eq!(
            detector.on_output(at(ms), false, false),
            DetectDecision::Skip
        );
    }
    assert_eq!(
        detector.on_output(at(200), false, false),
        DetectDecision::Run
    );
    run_screen(
        &mut detector,
        &command,
        None,
        at(200),
        Duration::ZERO,
        WORKING_SCREEN,
    );
    assert!(!detector.timer_fired(), "nothing is pending after a run");
    assert_eq!(
        detector.on_output(at(210), false, false),
        DetectDecision::Defer(Duration::from_millis(190))
    );
    assert!(
        detector.timer_fired(),
        "the trailing run sees the last output"
    );

    let runs = (0..2_000)
        .filter(|ms| {
            let run = detector.on_output(at(1_000 + ms), false, false) == DetectDecision::Run;
            if run {
                run_screen(
                    &mut detector,
                    &command,
                    None,
                    at(1_000 + ms),
                    Duration::ZERO,
                    WORKING_SCREEN,
                );
            }
            run
        })
        .count();
    assert_eq!(runs, 10);
}

#[test]
fn idle_waits_for_a_settled_screen_and_unknown_is_held_briefly() {
    let command = argv(&["claude"]);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let busy = Duration::ZERO;
    let mut detector = PaneDetector::default();
    run_screen(&mut detector, &command, None, at(0), busy, WORKING_SCREEN);

    assert_eq!(
        run_screen(&mut detector, &command, None, at(200), busy, IDLE_SCREEN),
        Some(IDLE_SETTLE)
    );
    assert_eq!(detector.state(), DetectedState::Working);
    assert!(detector.timer_fired());
    assert_eq!(
        run_screen(
            &mut detector,
            &command,
            None,
            at(350),
            IDLE_SETTLE,
            IDLE_SCREEN
        ),
        None
    );
    assert_eq!(detector.state(), DetectedState::Idle);

    run_screen(&mut detector, &command, None, at(400), busy, WORKING_SCREEN);
    for step in 0..u64::from(IDLE_STREAK) {
        assert_eq!(detector.state(), DetectedState::Working);
        run_screen(
            &mut detector,
            &command,
            None,
            at(600 + step * 200),
            busy,
            IDLE_SCREEN,
        );
    }
    assert_eq!(detector.state(), DetectedState::Idle);

    run_screen(
        &mut detector,
        &command,
        None,
        at(2_000),
        busy,
        BLOCKED_SCREEN,
    );
    assert_eq!(
        detector.state(),
        DetectedState::Blocked(Some(ProgramBlockedKind::Permission))
    );
    detector.timer_fired();
    assert_eq!(
        run_screen(&mut detector, &command, None, at(2_200), busy, SHELL_SCREEN),
        Some(UNKNOWN_HOLD)
    );
    assert_eq!(
        detector.state(),
        DetectedState::Blocked(Some(ProgramBlockedKind::Permission))
    );
    assert!(detector.record().is_some());
    run_screen(
        &mut detector,
        &command,
        None,
        at(2_400),
        busy,
        WORKING_SCREEN,
    );
    assert_eq!(detector.state(), DetectedState::Working);
    run_screen(&mut detector, &command, None, at(2_600), busy, SHELL_SCREEN);
    run_screen(&mut detector, &command, None, at(4_000), busy, SHELL_SCREEN);
    assert_eq!(detector.state(), DetectedState::Working);
    run_screen(&mut detector, &command, None, at(4_100), busy, SHELL_SCREEN);
    assert_eq!(detector.state(), DetectedState::Unknown);
    assert_eq!(detector.record(), None);
    assert_eq!(detector.agent(), Some("claude"));
}

#[test]
fn reported_status_suspends_screen_detection() {
    let command = argv(&["claude"]);
    let start = Instant::now();
    let mut detector = PaneDetector::default();
    run_screen(
        &mut detector,
        &command,
        None,
        start,
        Duration::ZERO,
        BLOCKED_SCREEN,
    );
    assert!(detector.record().is_some());
    let later = start + Duration::from_secs(1);
    assert_eq!(detector.on_output(later, false, true), DetectDecision::Skip);
    assert_eq!(detector.state(), DetectedState::Unknown);
    assert_eq!(detector.record(), None);
    assert_eq!(detector.on_output(later, false, false), DetectDecision::Run);
}

#[test]
fn identity_prefers_command_then_registered_kind_then_title() {
    let start = Instant::now();
    let quiet = Duration::from_secs(1);
    let shell = argv(&["cmd.exe"]);

    let mut detector = PaneDetector::default();
    detector.set_registration(Some("worker"), Some("claude"));
    run_screen(
        &mut detector,
        &shell,
        Some("Codex"),
        start,
        quiet,
        IDLE_SCREEN,
    );
    assert_eq!(detector.name(), Some("worker"));
    assert_eq!(detector.agent(), Some("claude"));
    assert_eq!(detector.state(), DetectedState::Idle);
    assert_eq!(detector.record().unwrap().app.as_deref(), Some("claude"));

    run_screen(
        &mut detector,
        &argv(&["codex"]),
        None,
        start,
        quiet,
        IDLE_SCREEN,
    );
    assert_eq!(
        detector.agent(),
        Some("claude"),
        "identity is not re-checked"
    );
    detector.invalidate();
    run_screen(
        &mut detector,
        &argv(&["codex"]),
        None,
        start,
        quiet,
        SHELL_SCREEN,
    );
    assert_eq!(detector.agent(), Some("codex"));
    assert_eq!(detector.state(), DetectedState::Unknown);

    detector.set_registration(Some("worker"), Some("kiro"));
    run_screen(&mut detector, &shell, None, start, quiet, IDLE_SCREEN);
    assert_eq!(detector.agent(), None, "kiro has no manifest");
    assert_eq!(detector.name(), Some("worker"));
    detector.set_registration(None, None);
    run_screen(
        &mut detector,
        &shell,
        Some("Claude Code"),
        start,
        quiet,
        IDLE_SCREEN,
    );
    assert_eq!(detector.name(), None);
    assert_eq!(detector.agent(), Some("claude"));
    assert_eq!(detector.state(), DetectedState::Idle);
}

#[test]
fn title_identity_is_kept_until_the_screen_stops_matching() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let quiet = Duration::from_secs(1);
    let shell = argv(&["bash"]);
    let mut detector = PaneDetector::default();
    run_screen(
        &mut detector,
        &shell,
        Some("Claude Code"),
        at(0),
        quiet,
        IDLE_SCREEN,
    );
    assert_eq!(detector.agent(), Some("claude"));

    assert_eq!(
        detector.on_output(at(300), true, false),
        DetectDecision::Run
    );
    run_screen(
        &mut detector,
        &shell,
        Some("fix the tests"),
        at(300),
        quiet,
        WORKING_SCREEN,
    );
    assert_eq!(detector.agent(), Some("claude"));
    assert_eq!(detector.state(), DetectedState::Working);

    run_screen(
        &mut detector,
        &shell,
        Some("fix the tests"),
        at(600),
        quiet,
        SHELL_SCREEN,
    );
    assert_eq!(detector.agent(), Some("claude"));
    run_screen(
        &mut detector,
        &shell,
        Some("fix the tests"),
        at(2_200),
        quiet,
        SHELL_SCREEN,
    );
    assert_eq!(detector.agent(), None);
    assert_eq!(detector.state(), DetectedState::Unknown);
    assert_eq!(
        detector.on_output(at(2_300), false, false),
        DetectDecision::Skip
    );

    let mut detector = PaneDetector::default();
    run_screen(
        &mut detector,
        &shell,
        Some("Claude Code"),
        at(0),
        quiet,
        SHELL_SCREEN,
    );
    assert_eq!(detector.agent(), Some("claude"));
    detector.on_output(at(300), true, false);
    run_screen(
        &mut detector,
        &shell,
        Some("~/src"),
        at(300),
        quiet,
        SHELL_SCREEN,
    );
    assert_eq!(detector.agent(), None);
}
