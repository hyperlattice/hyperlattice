# Multiplayer product checks

## Design principles

- Keep control local. A board can be live without sending it to an agent. A teammate can save the conversation they can already read, with a warning that their copy survives revocation.
- Show input immediately. Render local ink before the network round trip, replay pending edits on the server’s ordered events and replace them with an authoritative snapshot on reconnect. Drop stale pointers under backpressure. Keep pen edits ordered.
- Preserve the task on small screens. A narrow terminal shows one session at a time. Users can return from their preferred development environment to the original thread or bypass it with Alt-click. Keep extra controls inside their relevant views.
- Make boundaries visible. Show the guest deadline, whether a recap is partial, and when a board is disconnected. A failed refresh must leave a way to recover.

## Project goals and evidence

| User outcome | Check | Scope |
| --- | --- | --- |
| Draw with another person without leaking the previous audience’s board | Room tests cover two authors, hidden viewers, revocation, late join and invalid points | Local simulated connections |
| Change window shape without losing the task | App tests exercise portrait fit, expansion, zoom and return. Terminal layout probes cover the 560 px breakpoint and keyboard limits | Browser and pure layout tests |
| Stop access when promised | Guest command tests exercise first use, reuse, submission and rejection at exactly 30 minutes | Server state transition |
| Avoid background polling and overlapping reads | [Polling probes](instructions/probe.mjs) require exactly one trailing refresh after 1,000 visibility cycles | Deterministic timers |
| Launch with less work | Defer palette, file picker and content search until requested. Measure time to first usable thread separately from import count | Static graph only |
| Reduce release work | Share one server and web bundle across three desktop builds, retain per-platform staging and installed-runtime tests | Workflow design, pending hosted timing |

## Empirical research

[Pi Roam canvas](https://github.com/earendil-works/pi/tree/d5c6ac060b2949b62a0ff274da7e27fb10ed0cbb/apps/roam/plugins/canvas) separates saved items from [live view presence](https://github.com/earendil-works/pi/blob/d5c6ac060b2949b62a0ff274da7e27fb10ed0cbb/apps/roam/plugins/canvas/here.ts). Hyperlattice keeps recent strokes for the connected audience only. Permanent boards, agent-authored shapes and viewport following remain gaps. A local PNG is an explicit handoff.

[T3 Code’s shared thread settings](https://github.com/pingdotgg/t3code/blob/719f2f4c3106b4d95e5f69d989e7c1aca9195b03/apps/web/src/components/settings/SharedThreadsSettings.tsx) expose active links by machine. Hyperlattice shows an end time and a stop control in each thread. A complete cross-device list needs a permission-scoped server query that includes unloaded threads. A list built from the visible sidebar would miss active links.

[Instruction trial](instructions/audit.md) records the nine independent repairs and the limits of the result.
