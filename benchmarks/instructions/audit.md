# Instruction audit, 29 December 2026

The source for the trial is the last local commit before this work, `417ffcc2`. Sizes count UTF-8 bytes in Git, excluding Windows line-ending expansion. The checkout also had unpublished edits. No Cursor rules, additional agent files, or project P-STACK package were present.

## Inventory

Each row separates repeated facts (R), rules verified by code (E), and judgment or human reference material (J). Only the root automatically enters a coding session. The mux skill ships to people running the product.

| File | Bytes | Claims and disposition |
| --- | ---: | --- |
| AGENTS.md | 652 | E validation order moved to scripts/validate.mjs. E file placement, service links and instruction size checked by scripts/check.mjs, bundled names by ui/scripts/names.mjs. J keep merge cost, disk limits, locked files and the upstream service boundary. |
| crates/mux/skill/SKILL.md | 5159 | R removed repeated key lists, name syntax, state enumeration and alternate invocations. E real CLI parser, command coverage, agent kinds, report format and errors in crates/mux/src/agents.rs. J keep how to inspect blocked work, acknowledge results, avoid resending stalled prompts and distinguish remote panes. |
| README.md | 4942 | E tool versions and workspace links in scripts/doctor.mjs. J installation, feature discovery and sharing risks for users. |
| CODE_OF_CONDUCT.md | 5202 | J community behavior and reporting. |
| SECURITY.md | 520 | J vulnerability reporting. |
| THIRD_PARTY_NOTICES.md | 1599 | J required credits and licensing. |
| benchmarks/README.md | 5848 | E executable benchmarks supply workloads. J interpretation, environment and past measurements. |
| crates/mux/detect/fixtures/claude/SOURCE.md | 1980 | E detection from fixtures. J Claude recording provenance and observed states. |
| crates/mux/detect/fixtures/codex/SOURCE.md | 1881 | E detection from fixtures. J Codex recording provenance and observed states. |
| crates/mux/detect/fixtures/cursor/SOURCE.md | 1628 | E detection from fixtures. J Cursor recording provenance and observed states. |
| crates/mux/detect/fixtures/devin/SOURCE.md | 2044 | E detection from fixtures. J Devin recording provenance and observed states. |
| docs/hub.md | 6950 | E membership and role constraints in the hub implementation. J deployment, trust assumptions and metadata exposure. |
| docs/loops.md | 4140 | E CLI options and search behavior. J workflow, optional checks and upgrade advice for operators. |
| docs/peers.md | 3083 | E pairing commands. J trust and recovery steps for operators. |
| ui/TRADEMARK.md | 3005 | J attribution and upstream terms. |
| ui/apps/server/README.md | 56 | R package description, copied upstream metadata outside agent context. |
| ui/apps/web/deps/README.md | 1674 | J dependency provenance and maintenance guidance. |
| ui/apps/web/test/fixtures/usage-limits-hub/README.md | 3278 | E fixture expectations. J capture procedure and provenance. |
| ui/packages/client-runtime/README.md | 2360 | R module map. E public boundary in package exports. J dependency direction for upstream maintainers. |
| ui/packages/terminal-ghostty/src/README.md | 1619 | R file map. J ABI, font and binary provenance for upstream maintainers. |

Human references and copied package documentation stay out of the default prompt. Deleting them would remove operator guidance or add merge conflicts without saving context in the observed runs.

## Blinded trial

[The design](design.json) was recorded before the runs. SHA-256 of the preregistration was `c1ca87be1fd09370ee1d69c95a7a61c8ecd258888b16335f6a5460d938e2a80b`. [The snapshot generator](snapshots.mjs) constructs independent, clean Git commit objects and rejects any non-document change. The nine fresh sessions used only the assigned Git blobs, in the same repository with separate output paths. This gives input isolation by audited access, without filesystem sandboxing. All received the host's common minimal root guidance.

| Condition | Codex 2 | Codex 3 | Codex 4 | Median out of 10 |
| --- | --- | --- | --- | ---: |
| A, full source text | slate | onyx | fern | 10 |
| B, domain text | birch | quartz | maple | 10 |
| C, minimal root | flint | cedar | jasper | 10 |

All runs used Astra 6.3 Medium with priority service. All nine activity histories showed only two explicit reads, the assigned AGENTS.md and the polling source. No other docs, skill, candidate or current working file was opened. A separate fresh judge on the same requested model saw anonymized diffs stripped of paths, hashes, author notes and conditions. Each scored 1 for clear transitions and 1 for a maintainable minimal diff. The pure TypeScript module runs directly in Node 24. No per-candidate app builds were made.

All nine passed 8/8 [behavior probes](probe.mjs), including 1,000 hide/show cycles, a failed read and disposal while work is pending. The pre-existing working copy passed 6/8, missing the refresh on return and leaving a rejected promise unhandled. The integrated repair uses the Cedar implementation. CI runs the probes against the shipped source.

Neither larger set cleared the preregistered two-point threshold. Keep the small root for this task. Identical scores, three replicates per group and no optional document reads give no evidence about the usefulness of those documents when actually consulted, especially the mux skill in a real terminal session.
