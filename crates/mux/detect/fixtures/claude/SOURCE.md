# claude fixtures

- Tool: Claude Code (`claude`), npm package `@anthropic-ai/claude-code`
- Version: 2.1.352 for every `real_*` file except `real_idle_startup_notice.txt` and `real_unknown_exited.txt` (2.1.353; the tool updated itself during the capture session)
- Captured: 2026-12-19, Windows 11 (10.0.26300), `cmd.exe` pane 80x24 in the hl-mux server, Claude in its default auto permission mode
- Scrubbed: paths, plan name, session ids, clock times

| Fixture | Kind | State | Rule | Manifest v1 result |
| --- | --- | --- | --- | --- |
| real_blocked_trust.txt | real capture | blocked (question) | trust_dialog | unknown |
| real_blocked_trust_home_repo.txt | real capture (folder inside a repository at the home directory) | blocked (question) | trust_dialog | unknown |
| real_blocked_notice_autocompact.txt | real capture (one-time settings notice) | blocked (question) | confirm_dialog | unknown |
| real_blocked_question.txt | real capture (AskUserQuestion menu) | blocked (question) | question_menu | correct |
| real_working.txt | real capture | working | interrupt_hint | correct |
| real_working_tool.txt | real capture (Bash tool running) | working | interrupt_hint | correct |
| real_idle.txt | real capture | idle | prompt_footer | correct |
| real_idle_after_turn.txt | real capture | idle | prompt_footer | correct |
| real_idle_startup_notice.txt | real capture (footer shows a changelog notice for about 5 s after start) | idle | input_box | unknown |
| real_unknown_exit_hint.txt | real capture (`ctrl+c again to exit`, about 1 s) | unknown | none | unknown |
| real_unknown_exited.txt | real capture (back at the shell) | unknown | none | unknown |
| working.txt, idle.txt, blocked.txt, blocked_plan.txt, blocked_question.txt, blocked_auth.txt, unknown.txt | hand-written | | | |

Not observed live, rules unchanged from version 1 and still unverified: `permission_prompt` (auto mode ran the test command without asking), `plan_approval`, `login_prompt`.
