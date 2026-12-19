# cursor fixtures

- Tool: Cursor Agent CLI (`cursor-agent`)
- Version: 2026.12.04-3564be9 for every `real_*` file except `real_idle_v2026_12_15.txt` (2026.12.15-99da7c2; the tool updated itself during the capture session)
- Captured: 2026-12-19, Windows 11 (10.0.26300), `cmd.exe` pane 80x24 in the hl-mux server
- Scrubbed: paths, context percentage, session ids
- No OSC status reports: state comes from screen detection only.

| Fixture | Kind | State | Rule | Manifest v1 result |
| --- | --- | --- | --- | --- |
| real_blocked_trust.txt | real capture | blocked (question) | workspace_trust | unknown |
| real_blocked_approval.txt | real capture | blocked (permission) | command_approval | correct |
| real_blocked_skip_feedback.txt | real capture (after Esc on the approval prompt) | blocked (question) | skip_feedback | wrong: working |
| real_working.txt | real capture | working | stop_hint | correct |
| real_working_tool.txt | real capture | working | stop_hint | correct |
| real_idle.txt | real capture (trust dialog remains above the composer) | idle | input_placeholder | correct |
| real_idle_after_turn.txt | real capture | idle | input_placeholder | correct |
| real_idle_exit_hint.txt | real capture (`Press Ctrl+C again to exit`) | idle | input_placeholder | correct |
| real_idle_v2026_12_15.txt | real capture | idle | input_placeholder | correct |
| real_unknown_exited.txt | real capture (back at the shell) | unknown | none | wrong: idle |
| working.txt, idle.txt, blocked.txt | hand-written | | | |

All five rules were seen matching the live screen with the version 2 manifest loaded as an override.
