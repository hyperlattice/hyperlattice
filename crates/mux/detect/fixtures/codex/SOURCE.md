# codex fixtures

- Tool: OpenAI Codex CLI (`codex`), npm package `@openai/codex`
- Version: codex-cli 0.179.0
- Captured: 2026-12-19, Windows 11 (10.0.26300), `cmd.exe` pane 80x24 in the hl-mux server
- Scrubbed: paths, usage numbers, session ids, clock times
- This version reports its own state with OSC 7501 records (`startup/trust` blocked, `root` idle/working/blocked/done), so the server uses the reports and screen detection is suspended while they exist. The screen results below come from `agent explain`, which still classifies the current screen.

| Fixture | Kind | State | Rule | Manifest v1 result |
| --- | --- | --- | --- | --- |
| real_blocked_trust.txt | real capture | blocked (permission) | trust_folder | unknown |
| real_blocked_approval.txt | real capture (escalated command approval) | blocked (permission) | approval_prompt | correct |
| real_working.txt | real capture | working | interrupt_hint | correct |
| real_working_footer_hint.txt | real capture (last frame of a turn, hint only in the footer) | working | interrupt_hint | correct |
| real_idle.txt | real capture | idle | composer_footer | correct |
| real_idle_notice_recap.txt | real capture (promotional menu above the composer) | idle | composer_footer | correct |
| real_idle_after_turn.txt | real capture | idle | composer_footer | correct |
| real_idle_after_deny.txt | real capture | idle | composer_footer | correct |
| real_unknown_exited.txt | real capture (back at the shell) | unknown | none | unknown |
| working.txt, idle.txt, blocked.txt, blocked_plan.txt, blocked_auth.txt | hand-written | | | |

Not observed live, rules unchanged from version 1 and still unverified: `sign_in`, `plan_approval`, and the edit, permission, input and network variants of `approval_prompt`. `trust_folder` was written from the capture and checked against the file only, not against a live screen.
