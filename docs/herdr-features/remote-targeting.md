# Remote targeting: `--machine`

Port of Herdr's global `--machine <label-or-id>` prefix. It routes one
`hyperlattice mux` API command to a saved machine instead of the local mux
server.

```
hyperlattice --machine "Build machine" mux agent list
hyperlattice --machine workbox mux pane ls --json
hyperlattice --machine "Build machine" mux agent prompt reviewer "review this change"
hyperlattice --machine workbox mux server status --json
```

The flag is a clap global on the top-level args, so `hyperlattice mux --machine
workbox ls` parses too. Without the flag nothing changes.

## Selector

Resolved by `machine::resolve_machine`: an exact host name from `hosts.json`,
or a unique, case-sensitive label from `machines.json`. Disabled machines are
rejected. Arbitrary SSH host names that are not saved are rejected.

## Forwarded and not forwarded

Derived from `hl_mux::cli::MuxCommand` (`machine::unforwarded_mux_command`).

| Command | With `--machine` |
| --- | --- |
| `mux new`, `ls`, `inspect`, `kill`, `rename` | forwarded |
| `mux run`, `split`, `swap`, `focus`, `zoom`, `layout`, `resize`, `viewport` | forwarded |
| `mux send`, `send-key`, `broadcast`, `paste`, `copy`, `capture`, `cwd` | forwarded |
| `mux wait`, `wait-event`, `events`, `automation ...`, `ping` | forwarded |
| `mux window ...`, `mux pane ...`, `mux agent ...` | forwarded |
| `mux attach` | forwarded (the saved-host path already supports remote attach and reconnect) |
| `mux server status`, `mux server stop` | forwarded (API requests to the remote server) |
| `mux server run`, `start`, `stdio-proxy` | error: they run a server on this machine |
| `mux server connect-info` | error: it reads the local server file |
| `machine`, `hosts`, `nodes`, `daemon`, `handoff`, every other top-level command, and launching the TUI | error |

Herdr does not forward interactive attach; here it is allowed because the
existing transport handles it.

## Errors

All exit non-zero and never fall back to the local server.

| Case | Message |
| --- | --- |
| Unknown selector | `unknown machine: <selector>` |
| Label used by several machines | `ambiguous machine label "<label>": matches a, b; use the machine name instead` |
| Disabled machine | ``machine <name> is disabled; run `hyperlattice machine enable <name>` first`` |
| With `mux --server`, `--token` or `--host` | `--machine cannot be combined with --server, --token; ...` |
| Not-forwarded mux command | ``--machine does not forward `mux server start`; ...`` |
| Non-mux command | ``--machine only applies to `hyperlattice mux` commands that talk to a mux server`` |
| `mux agent start` without `--report-to` or `--no-report` while `$HL_MUX_PANE` is set | ``--machine with `mux agent start` needs an explicit --report-to or --no-report: ...`` |
| SSH machine while `$HYPERLATTICE_MUX_TOKEN` is set | `$HYPERLATTICE_MUX_TOKEN is set locally and would be sent to machine <name> ...` |
| Machine unreachable | `machine "<label>" (<name>) is offline: <probe error>` then `command error: <original error>`; the state is `offline`, `auth_failed` or `error` |

The unreachable case works like this: the command runs first. Only if it fails,
`machine.rs` runs the same check as `machine status` (`check_host`, 5 s, no
autostart, plus a batch-mode `ssh` login check for SSH machines, classified by
`machine::classify_failure`). If the machine is not online the error is
replaced by the labelled one above. If the machine is online the original
command error (for example an unknown agent) is returned unchanged. A
successful command costs no extra connection.

## Local context

- `--server`, `--token`, `--host` are rejected, and the machine's endpoint is
  always set explicitly, so `$HYPERLATTICE_MUX_ENDPOINT` is never used.
- `mux agent start` defaults `--report-to` from `$HL_MUX_PANE` inside
  `crates/mux/src/agents.rs`. That is a local pane ID. The workspace forbids
  `unsafe`, so the variable cannot be removed in-process; instead the command
  is refused unless `--report-to` is given or the variable is unset.
- `connect_mux` in `crates/mux/src/cli.rs` falls back to
  `$HYPERLATTICE_MUX_TOKEN` when the connection has no token. For an SSH
  machine that would replace the SSH-negotiated token, so it is refused. For a
  tcp machine saved without a token the variable is still used; that is the
  existing saved-host behaviour (`hosts::remote_host_token`).

## How the connection is made

No new transport. `main.rs`, in the `CliCommand::Mux` arm, calls
`machine::run_mux_on_machine(&paths, selector, command, connection)`, which:

1. `machine::mux_connection_for_machine`: rejects conflicting flags and
   not-forwarded commands, calls `resolve_machine`, then builds the connection
   with `hosts::connection_args(&host)`. This is the same translation that
   `hyperlattice mux --host NAME` uses.
2. Calls `hl_mux::cli::run_mux(paths.data.join("mux"), command, connection)`.
   With `server` set, `connect_mux` uses `MuxClient::connect` for `tcp://`
   (token or Tailscale whois) and `MuxClient::connect_ssh` /
   `connect_ssh_existing` for `ssh://`. The local mux root is not read or
   started.
3. On failure, classifies as described above.

`main()` rejects `--machine` with any non-mux command right after argument
parsing.

## Verification

- Unit tests in `crates/tui/src/machine.rs` (`machine_mux_target_*`): name and
  label resolution, the resulting `ConnectionArgs` equal to
  `hosts::connection_args`, unknown / ambiguous / disabled errors, flag
  conflicts, the forwarded / not-forwarded classification, and the
  `$HL_MUX_PANE` / `$HYPERLATTICE_MUX_TOKEN` checks.
- CLI tests in `crates/tui/tests/machine.rs` (`machine_flag_*`), running the
  real binary with `--home <tempdir>`:
  - unknown, wrong-case and disabled selectors, `--machine x machine list`,
    `--machine x hosts ls`, `mux server start`, `--host` and `--server/--token`
    conflicts, `$HL_MUX_PANE` with `agent start`; no local `mux/server.json`
    appears.
  - a saved machine on a closed loopback port fails with the label and
    `offline`/`error`, without creating a local server file.
  - end to end: a real `mux server run` in one temp home, saved in a second
    temp home with `hosts add --token` and labelled with `machine rename`;
    `--machine <label> mux agent list`, `mux server status --json` (pid and
    endpoint match the first home's server), `mux ls --json`, a command error
    that stays unlabelled, `mux server stop`, and then the labelled
    offline/error failure once the server is gone.

## Known gaps

- SSH and Tailscale machines were not exercised end to end; only loopback tcp
  with a token. They use the same `connection_args` + `run_mux` path as
  `mux --host`.
- For `ssh://` machines `run_mux` connects with autostart for most commands, so
  a missing remote mux server is started. Herdr's bridge never starts a server.
  Changing that needs a `crates/mux` change.
- `mux agent start` under `--machine` inside a local mux pane requires
  `--report-to`; there is no way to say "no report pane" without a
  `crates/mux` change.
- `$HYPERLATTICE_MUX_TOKEN` is still used for tcp machines saved without a
  token.
- A failure in the middle of a long command (`attach`, `events`, `wait`) is
  only relabelled if the follow-up probe also fails.
- If `mux server status` connects but the status request then fails, `run_mux`
  prints a line about the local server file.
- Only saved `hosts.json` machines are selectable; `nodes.toml` nodes and
  Tailscale-discovered peers are not (same as the `machine` CLI).
- One machine per command; no combined listings. No shell completion of
  machine labels.
- The TUI does not use this flag; selecting a machine in the TUI does not
  retarget CLI commands.
