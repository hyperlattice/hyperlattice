# Screen-based agent detection

Status: the classifier, the rule files, and the server wiring are done and tested on Windows. See "Not done" for what is missing.

## What it does

For an agent that does not report its state through the OSC sequence, read the bottom of the pane's screen text and classify it as working, blocked, idle, or unknown, using a per-agent rule file (a manifest). It can also explain which rule matched. It is a port of Herdr's detection manifests and `agent explain`.

Code: `crates/mux/src/detect.rs` (pure; the only I/O is reading override files and `explain_file`). The server calls it from `crates/mux/src/server.rs` (`process_pane_output`, `detect_pane_locked`, `detect_pane_now`); the manifest set lives in `agents::AgentService`.
Rules: `crates/mux/detect/manifests/<agent>.json`, embedded with `include_str!`.
Fixtures: `crates/mux/detect/fixtures/<agent>/<state>.txt` (hand-written) and `real_<state>[_<variant>].txt` (captured from the real tool, scrubbed; see `SOURCE.md` next to them).
Tests: `crates/mux/tests/detect.rs`.

## Behaviour

- Only the bottom buffer is read: trailing blank lines are stripped, then the last `BOTTOM_BUFFER_LINES` (40) lines are kept. No-break spaces become spaces and lines are right-trimmed.
- Rules are tried as: all `blocked` rules in file order, then all `working` rules, then all `idle` rules. The first match wins and later rules are not evaluated.
- If nothing matches the state is `Unknown` with reason `no_rule_matched`. This differs from Herdr, which falls back to idle. `Unknown` converts to no `ProgramState`, so the caller decides what to show.
- Matchers work per line. A needle never spans two lines.
- Reason codes: `no_manifest` (skip), `empty_screen` (skip), `no_rule_matched` (fallback), `local_override_shadows_builtin`, `invalid_manifest`, `manifest_unverified` (warnings).

## Public API (`hl_mux::detect`)

```rust
pub const BOTTOM_BUFFER_LINES: usize = 40;

pub enum DetectedState { Working, Blocked(Option<ProgramBlockedKind>), Idle, Unknown }
impl DetectedState {
    pub fn program_state(self) -> Option<(ProgramState, Option<ProgramBlockedKind>)>;
    pub fn label(self) -> &'static str;
}

impl ManifestSet {
    pub fn builtin() -> Self;
    pub fn builtin_shared() -> &'static Self;
    pub fn with_overrides(dir: &Path) -> Self;
    pub fn agents(&self) -> impl Iterator<Item = &str>;
    pub fn manifest(&self, agent: &str) -> Option<&Manifest>;
    pub fn source(&self, agent: &str) -> Option<&ManifestSource>;
    pub fn warnings(&self) -> &[ManifestWarning];
    pub fn identify_agent(&self, command: &[String], title: Option<&str>) -> Option<&str>;
    pub fn detect(&self, agent: &str, screen_text: &str) -> DetectedState;
    pub fn classify(&self, agent: &str, screen_text: &str) -> Explanation;
    pub fn explain_file(&self, path: &Path, agent: &str) -> std::io::Result<Explanation>;
}

pub fn explain_file(path: &Path, agent: &str) -> std::io::Result<Explanation>; // builtin rules only
pub fn snapshot_from_screen(screen: &vt100::Screen) -> String;

pub const DETECT_RECORD_ID: &str = "@detect";
pub const OVERRIDE_DIR_NAME: &str = "agent-detection";
pub const DETECT_INTERVAL: Duration; // 200 ms
pub const IDLE_SETTLE: Duration;     // 150 ms
pub const IDLE_STREAK: u8 = 3;
pub const UNKNOWN_HOLD: Duration;    // 1.5 s
pub fn detected_activity(state: DetectedState) -> Option<PaneActivity>;
pub fn detected_record(agent: &str, state: DetectedState) -> Option<ProgramStatusRecord>;
impl ManifestSet { pub fn report(&self, override_dir: &Path) -> ManifestReport; }
impl ManifestReport { pub fn render_text(&self) -> String; }

pub enum DetectDecision { Skip, Run, Defer(Duration) }
impl PaneDetector { // Default
    pub fn name(&self) -> Option<&str>;
    pub fn agent(&self) -> Option<&str>;
    pub fn state(&self) -> DetectedState;
    pub fn record(&self) -> Option<ProgramStatusRecord>;
    pub fn set_registration(&mut self, name: Option<&str>, kind: Option<&str>);
    pub fn invalidate(&mut self);
    pub fn suspend(&mut self);
    pub fn on_output(&mut self, now: Instant, title_changed: bool, reported: bool) -> DetectDecision;
    pub fn timer_fired(&mut self) -> bool;
    pub fn run(&mut self, set: &ManifestSet, command: &[String], title: Option<&str>, now: Instant,
               quiet_for: Duration, snapshot: impl FnOnce() -> String) -> Option<Duration>;
    pub fn explain(&self, set: &ManifestSet, reported: bool, snapshot: &str) -> PaneDetection;
}

impl Explanation {
    pub fn matched_rule_id(&self) -> Option<&str>;
    pub fn has_reason(&self, code: &str) -> bool;
    pub fn render_text(&self, verbose: bool) -> String;
}
impl Manifest {
    pub fn from_json(text: &str) -> Result<Self, String>;
    pub fn validate(&self) -> Result<(), String>;
}
```

`detect` is the cheap path for the server (no explanation is built). `classify` returns the full `Explanation`: `agent`, `state`, `manifest_source` (`Builtin` or `File(path)`), `manifest_version`, `shadowed_builtin_version`, `matched` (`rule_id`, `state`, `region`, `region_text`, `evidence` lines), `evaluated` (`rule_id`, `state`, `region`, `matcher` as JSON text, `matched`), `reasons` (`kind`, `code`, `detail`), `snapshot_lines`. `Explanation` and its parts derive `Serialize`/`Deserialize` with no skipped or flattened fields.

`snapshot_from_screen` returns up to 40 visible rows ending at the last non-blank row. It reads visible rows, so the screen must be at scrollback offset 0 (the mux server never changes it today).

`identify_agent` checks the command first: program base name without `.exe/.cmd/.bat/.ps1/.js`, then `env`/`exec` prefixes, `sh -c "..."` style wrappers, and `node`/`npx`/`bunx`/`pnpm`-style runners (only the first non-flag argument, matched by base name or by package name in the path). The title is used only when the command is empty or a bare shell: a `cmd.exe`-style title `<shell> - <command line>` whose command resolves to an agent, a `title_prefixes` entry, or the first word of the title if it equals a process name and has no path separator. A shell whose title is just a directory named like an agent (`codex`) is identified as that agent; the screen rules then return `Unknown`.

## Server wiring

Each pane has a `detect::PaneDetector` inside its `PaneCore`. It holds the registered agent name and kind, the identified agent id, the held state, and the rate-limit bookkeeping. `on_output` decides whether to classify now (`Run`), later (`Defer`, the caller starts a timer), or not at all (`Skip`). `run` identifies if needed, classifies, and returns a delay when it wants one more timer run.

Identity. Checked on the pane's first output, when its title changes, when a name or kind is registered or cleared on it, and on `reload-manifests`; not otherwise. Order: the pane's command (`identify_agent(command, None)`), then the kind registered by `agent start` if a manifest with that id exists, then the title. An identity that came from the title is kept after the title changes for as long as a rule keeps matching; once the screen has matched nothing for `UNKNOWN_HOLD` it is dropped.

When classification runs. Only for a running pane that is identified as an agent and has no OSC 7501 records.

- On output: at most once per `DETECT_INTERVAL` (200 ms) per pane, inside `process_pane_output`. Output that arrives sooner arms one timer for the rest of the interval, so the last screen is classified within 200 ms after output stops.
- Timer runs: one timer per pane at a time. Besides the trailing run, a timer is armed `IDLE_SETTLE` (150 ms) after an idle reading that is not yet accepted, and at the end of `UNKNOWN_HOLD`.
- Also once when a registration changes and once per pane on `reload-manifests`.

Held state.

- Working and blocked are accepted at once.
- Idle is accepted when the pane has had no output for `IDLE_SETTLE` (150 ms), or after `IDLE_STREAK` (3) idle readings in a row, so a half-drawn frame does not end a `wait`.
- Unknown is accepted only after the screen has matched nothing for `UNKNOWN_HOLD` (1.5 s); the previous state is held until then. After that the pane uses output timing again.
- If the pane has OSC records, the held state is cleared and nothing is classified. After the records are cleared, classification resumes with the next output.

Outputs. The held state feeds `pane_activity_with_record` (after OSC records, before output timing), so `PaneInfo.activity`, `PaneActivityInfo.activity`, `pane_activity_changed` events, `agents::agent_state`, `agent wait`, `agent prompt --wait`, `agent start` readiness, and blocked reports all see it. `program_records` shows one synthetic record with id `@detect` when there are no OSC records (details in `mux-agents.md`). The `pane_idle` event is unchanged and still means "no output for the idle timeout".

Cost for panes that are not agents. Per output chunk: one check that the pane has OSC records and one call to `PaneDetector::on_output`, which returns `Skip` after two field tests. No snapshot, no rule matching, no lock other than the pane lock already held, no timer. The manifest set is touched only on the first output and on a title change (`identify_agent`, no screen read). This was shown by a unit test that counts snapshots and by reading the code path; `on_output` took about 35 ns per call in a debug test build, including the test's own assertion. No end-to-end throughput benchmark was run before and after, because that needs the old build.

## Commands

- `hyperlattice mux agent explain <target> [--json] [--verbose]`: `AgentRequest::Explain`. The server classifies the pane's current screen (not the held state) and returns `AgentExplanation { agent, source, detection }`. `detection.held` is the state the server is holding; `detection.reported` says OSC records exist; `detection.explanation` is the `Explanation` for the current screen. If the pane is not identified, the explanation is for the registered kind, or for `unknown`, and carries `no_manifest` when there is no such manifest.
- `hyperlattice mux agent explain --file PATH --agent LABEL [--json] [--verbose]`: local, no server. Uses the builtin manifests plus the override directory of the mux root the CLI was given.
- `hyperlattice mux agent manifests [--json]` and `hyperlattice mux agent reload-manifests [--json]`: `AgentRequest::Manifests` / `ReloadManifests`, both return `ManifestReport`.

## Manifest format

One JSON file per agent. Unknown fields are rejected. The example shows every feature; it is not a copy of the builtin `claude.json`.

```json
{
  "agent": "claude",
  "version": 1,
  "label": "Claude Code",
  "process_names": ["claude", "claude-code"],
  "package_names": ["@anthropic-ai/claude-code"],
  "title_prefixes": ["Claude Code"],
  "unverified": false,
  "rules": [
    {
      "id": "permission_prompt",
      "state": "blocked",
      "kind": "permission",
      "region": { "last_lines": 20 },
      "case_insensitive": true,
      "matcher": {
        "all_of": [
          { "contains": "Do you want to" },
          { "any_of": [ { "contains": "1. Yes" }, { "contains": "Esc to cancel" } ] }
        ]
      }
    },
    {
      "id": "interrupt_hint",
      "state": "working",
      "region": { "last_lines": 10 },
      "matcher": { "contains": "esc to interrupt", "case_insensitive": true }
    },
    {
      "id": "prompt_footer",
      "state": "idle",
      "region": "last_line",
      "matcher": { "not": { "starts_with": "$" } }
    }
  ]
}
```

- `agent`: lowercase letters, digits, `-`, `_`. `version`: 1 or greater. Rule ids must be unique.
- `state`: `blocked`, `working`, `idle`. `kind` (`permission`, `question`, `auth`) is allowed only on blocked rules.
- `region`: `"bottom"` (whole 40-line buffer), `"last_line"` (last non-empty line), `{"last_lines": N}` (from the Nth-last non-empty line to the end).
- `matcher`: exactly one of `contains`, `starts_with` (line with leading spaces ignored), `ends_with`, `any_of`, `all_of`, `not`. `case_insensitive` may sit next to a text matcher; the rule-level `case_insensitive` is the default for its text matchers. There is no regex.
- `unverified: true` adds a `manifest_unverified` warning to every explanation. The flag is per manifest and there is no per-rule note field; which rules of a verified manifest were seen live is recorded in the fixture directory's `SOURCE.md`.

## Overrides

`ManifestSet::with_overrides(dir)` loads every `*.json` in `dir`. The file must be named `<agent>.json`. A valid file replaces the builtin manifest for that agent (explanations then carry `shadowed_builtin_version` and the `local_override_shadows_builtin` warning) or adds a new agent. An invalid file is ignored, the builtin stays active, and the problem is listed in `warnings()` and in explanations for that agent as `invalid_manifest`. A missing directory is not an error.

The server loads `<mux root>/agent-detection/<agent>.json` (`agents::override_dir(root)`, directory name `detect::OVERRIDE_DIR_NAME`). The mux root is the directory that also holds `server.json` and `sessions/`, the one passed as `--root` to the mux server. Files are read at server start and on `agent reload-manifests`; there is no file watching. The directory is not created by the server.

## Built-in agents

Checked against the real tools on 2026-12-19 (Windows 11, `cmd.exe` pane 80x24 driven through `hyperlattice mux agent`). "Live" means the state was seen on the real tool's screen and the listed rule classified it. Captures are the `real_*.txt` fixtures; each fixture directory has a `SOURCE.md` with the tool version and, per fixture, what manifest version 1 said.

### claude (manifest version 2, Claude Code 2.1.352; two captures from 2.1.353)

| State | Rule | Verified live | Version 1 result |
| --- | --- | --- | --- |
| blocked, folder trust dialog | `trust_dialog` | yes, also with version 2 loaded | unknown |
| blocked, one-time settings notice (`enter to confirm · esc to close`) | `confirm_dialog` | yes | unknown |
| blocked, question menu | `question_menu` | yes | correct |
| blocked, tool permission prompt | `permission_prompt` | no (auto mode ran the command without asking) | not observed |
| blocked, plan approval | `plan_approval` | no | not observed |
| blocked, login | `login_prompt` | no | not observed |
| working | `interrupt_hint` | yes | correct |
| idle | `prompt_footer` | yes, also with version 2 loaded | correct |
| idle, changelog notice in the footer for about 5 s after start | `input_box` | yes, also with version 2 loaded | unknown |

### codex (manifest version 2, codex-cli 0.179.0)

Codex 0.179.0 reports its own state with OSC 7501 records (`startup/trust`, `root`), so screen detection is suspended for it most of the time. Screen results are from `agent explain`.

| State | Rule | Verified live | Version 1 result |
| --- | --- | --- | --- |
| blocked, folder trust | `trust_folder` | captured live, rule checked against the capture only | unknown |
| blocked, command approval | `approval_prompt` | yes | correct |
| blocked, edit / permission / input / network approvals | `approval_prompt` | no | not observed |
| blocked, plan approval | `plan_approval` | no | not observed |
| blocked, sign in | `sign_in` | no | not observed |
| working | `interrupt_hint` | yes | correct |
| idle | `composer_footer` | yes | correct |

### devin (manifest version 2, Devin CLI 3000.17.20)

Devin CLI also reports its own state with OSC 7501 records (`root`, with a detail text).

| State | Rule | Verified live | Version 1 result |
| --- | --- | --- | --- |
| blocked, command approval | `permission_prompt` | yes, with version 2 loaded | unknown |
| blocked, plan approval | `plan_approval` | no | not observed |
| blocked, login | `login_prompt` | no | not observed |
| working | `interrupt_hint` | captured live, rule checked against the captures only | unknown |
| idle | `composer_placeholder` | yes, with version 2 loaded | unknown (version 1 had no idle rule) |

### cursor (manifest version 2, Cursor Agent 2026.12.04-3564be9; one capture from 2026.12.15-99da7c2)

No OSC reports; everything below went through the screen path.

| State | Rule | Verified live | Version 1 result |
| --- | --- | --- | --- |
| blocked, workspace trust | `workspace_trust` | captured live, rule checked against the capture only | unknown |
| blocked, command approval | `command_approval` | yes, with version 2 loaded | correct |
| blocked, "tell the agent what to do instead" after Esc on the approval | `skip_feedback` | yes, with version 2 loaded | wrong: working |
| working | `stop_hint` | yes, with version 2 loaded | correct |
| idle | `input_placeholder` | yes, with version 2 loaded | correct |
| back at the shell after exit | none (unknown) | capture only | wrong: idle |

### Not checked

| Agent | Why |
| --- | --- |
| gemini, opencode | not installed; manifests from memory, marked `unverified` |
| copilot | only the VS Code launcher shim is installed, it prints "GitHub Copilot CLI was not found"; marked `unverified` |
| amp, pi, grok, droid | not installed; working rule only; marked `unverified` |
| agy (Antigravity CLI 1.5.10) | installed, but there is no manifest and no `agent start` kind for it; it was started once, showed a folder trust dialog, and was quit without answering |

### Identification of the real tools

Pane command is `cmd.exe` in every case, so identity comes from the kind given to `agent start` or from the title.

| Agent | Titles seen | Hand-launched (typed into the shell) |
| --- | --- | --- |
| claude | `Claude Code`, `✳ Claude Code`, then a task summary such as `✳ Echo hl-detect-test command` | identified from the title (version 1 already did) |
| codex | `C:\WINDOWS\system32\cmd.exe  - "node"   "...\node_modules\@openai\codex\bin\codex.js"`, then the folder name with a spinner prefix | version 1: not identified, but listed with `app` codex because of its OSC reports. Now the `cmd.exe` title form is parsed |
| devin | `C:\WINDOWS\system32\cmd.exe - devin` for about 3 s, then `devin: <folder>` or `devin: <session title>` | version 1: not identified. Fixed with `title_prefixes: ["devin:"]`, seen live |
| cursor | `C:\WINDOWS\system32\cmd.exe - cursor-agent` for about 7 s, then `Cursor Agent` | version 1: not identified. Fixed with `title_prefixes: ["Cursor Agent"]`, seen live |

`identify_title` now also reads the title form that `cmd.exe` sets while a command runs, `<shell title> - <command line>`, when the part before ` - ` names a shell. The command line is resolved like a pane command. This is covered by a unit test only; it was not run against the live tools because the server binary was not rebuilt.

### Timing seen with the real tools

- Claude, screen path: `prompt --wait` saw working about 300 ms after the prompt and returned blocked or idle within one capture interval (about 250 ms) of the screen change. No flapping in 21 consecutive working captures or while text streamed; `esc to interrupt` is in the footer in every working frame.
- Cursor, screen path: same result over 19 working captures. `prompt --wait --until blocked` returned about 400 ms after the approval prompt appeared.
- Claude prints `ctrl+c again to exit` for about 1 s after the first Ctrl+C; that frame matches nothing and the held idle state covers it.
- Claude's first idle frames after start show a changelog footer instead of the mode footer; version 1 reported unknown for about 5 s.
- With version 1, `agent start` returned success with state working (output timing) while Claude and Cursor were showing their trust dialogs, because the dialog matched nothing. With version 2 `agent start` fails with `agent_not_ready` in under 1 s and `agent wait --until blocked` returns at the same moment (seen with Claude).
- `agent start` for Cursor returned ready after the 2 s silence rule while the tool was still loading; its UI appeared about 7 s later.
- Codex and Devin end a turn in the reported state `done`, not `idle`. `prompt --wait --until idle` on them times out; wait for `done`.
- Codex showed its trust dialog about a second after the first composer screen, so `agent start` had already returned idle.
- 80 columns wrap the Claude and Codex footers onto two lines. The rules still matched; narrower panes were not tried.

## Verification

```
CARGO_TARGET_DIR=C:/Users/roylu/hyperlattice/target/lane-b cargo clippy -p hl-mux --all-targets -- -D warnings
CARGO_TARGET_DIR=C:/Users/roylu/hyperlattice/target/lane-b cargo test -p hl-mux --test detect
```

`crates/mux/tests/detect.rs` (27 tests) covers: every builtin manifest parses and round-trips, state and matched rule id for each of 27 hand-written fixtures and each of 40 real captures (`REAL_FIXTURES`, with a test that fails when a `real_*.txt` file has no expectation), the titles the real tools set, unknown and empty screens, blocked-before-working-before-idle order, override shadowing, invalid override warnings, manifest validation, matcher and region semantics, the 40-line limit, `identify_agent` from commands and titles, `snapshot_from_screen`, and text/JSON output. For the server side it covers: `detected_activity` and `detected_record` for every state, a non-agent pane being identified once and then skipped without a snapshot, the 200 ms rate limit and the trailing timer, idle settling, the unknown hold, suspension while OSC records exist, identity order (command, kind, title), and title identity being kept and dropped.

`crates/mux/tests/agents.rs` runs the wiring against a real server and real panes; see `mux-agents.md`. Only Windows (`cmd.exe` panes) was run; the `/bin/sh` variants of the stub scripts were written but not executed.

## Not done

- Detecting that an agent exited back to its shell. Not shipped because the available signals are not reliable: several manifests match nothing while idle, and titles change during normal use. A pane started with `agent start` keeps its kind, and its screen keeps being classified with that kind's rules, until the name is cleared or the pane ends.
- Foreground process detection. `identify_agent` only sees the pane's spawn command, the registered kind, and the title. An agent typed into a shell by hand is found only if it sets a title that a manifest recognises. There is no `HERDR_AGENT`-style hint.
- `Done` and `Error` states are never produced by screen detection.
- After OSC records are cleared, the pane uses output timing until its next output.
- Remote manifest updates (Herdr fetches them; not ported), and watching the override directory.
- Only claude, codex, devin, and cursor were checked against the real tools, and not every state: see the tables under "Built-in agents" for the rules that were never seen live (Claude tool permission prompt, plan approvals, login prompts, Codex approvals other than commands).
- Codex 0.179.0 and Devin CLI 3000.17.20 report state themselves, so their screen rules were only exercised through `agent explain`, not through `agent get` or `agent wait`.
- The Devin idle rule needs the composer placeholder; a composer with typed text is unknown. The Claude `input_box` rule matches any screen whose last four non-empty lines hold a `❯` line and a rule line, so a working frame that lost its `esc to interrupt` hint would read as idle.
- After exit, Devin leaves its `devin: ...` title in place, so a hand-launched Devin pane stays identified (state unknown) until the title changes. Cursor's last screen stays idle while only `Press Ctrl+C again to exit` is shown; the version 2 idle rule stops matching once the resume line is printed.
- The `cmd.exe` title parsing in `identify_title` has a unit test but was not run against a live pane.
- No manifest for agy (Antigravity CLI).
- All captures are 80x24 on Windows. Other sizes, other terminals, and non-English UI were not tried.
- No before/after throughput benchmark of the output path.
