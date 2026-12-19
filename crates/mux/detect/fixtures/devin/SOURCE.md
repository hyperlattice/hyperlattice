# devin fixtures

- Tool: Devin CLI (`devin`)
- Version: devin 3000.17.20 (5f23852263c1)
- Captured: 2026-12-19, Windows 11 (10.0.26300), `cmd.exe` pane 80x24 in the hl-mux server
- Scrubbed: paths, plan and usage numbers, session name
- This version reports its own state with OSC 7501 records (`root` idle/working/blocked/done with a detail such as `Thinking`), so the server uses the reports and screen detection is suspended while they exist. The screen results below come from `agent explain`.

| Fixture | Kind | State | Rule | Manifest v1 result |
| --- | --- | --- | --- | --- |
| real_blocked_permission.txt | real capture (command approval) | blocked (permission) | permission_prompt | unknown |
| real_working.txt | real capture | working | interrupt_hint | unknown |
| real_working_retry.txt | real capture (connection retry) | working | interrupt_hint | unknown |
| real_working_tool.txt | real capture (tool running) | working | interrupt_hint | unknown |
| real_idle.txt | real capture | idle | composer_placeholder | unknown |
| real_idle_startup.txt | real capture (`Starting session`) | idle | composer_placeholder | unknown |
| real_idle_after_turn.txt | real capture | idle | composer_placeholder | unknown |
| real_idle_after_deny.txt | real capture | idle | composer_placeholder | unknown |
| real_idle_exit_hint.txt | real capture (`Press Ctrl+C again to exit.`) | idle | composer_placeholder | unknown |
| real_unknown_exited.txt | real capture (back at the shell) | unknown | none | unknown |
| blocked_plan.txt | hand-written | | | |

Deleted: hand-written `working.txt` and `blocked.txt`; their layout and strings (`esc to interrupt`, `Allow once`/`Reject`) do not exist in the real tool.

Not observed live and still unverified: `login_prompt`, `plan_approval`. The idle rule needs the composer placeholder, so a composer with typed text is unknown. The working rule was written after the capture and checked against the files only; blocked and idle were also checked on the live screen with the version 2 manifest.
