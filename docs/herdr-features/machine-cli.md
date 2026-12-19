# `hyperlattice machine` (saved machines CLI)

Port of Herdr's "Saved SSH machines" CLI. A machine is an entry in the existing
`hosts.json` registry plus an optional label and enabled flag. There is no second
host store: `hyperlattice hosts ...` and `hyperlattice machine ...` see the same
hosts.

Code: `crates/tui/src/machine.rs`. Tests: unit tests in that file and
`crates/tui/tests/machine.rs`.

## Selectors

`<selector>` is a machine name (the `hosts.json` name, exact match) or a label
(exact, case-sensitive, must match exactly one machine). The name is tried first.
Errors: `unknown machine: <selector>`, `ambiguous machine label "<selector>":
matches a, b; use the machine name instead`.

## Commands

Mutating commands print `<action> <name>` or `<action> <name> (<label>)` as text.
With `--json` they print one object on one line:

```json
{"name":"workbox","label":"Build machine","endpoint":"ssh://roy@workbox:2222","transport":"ssh","enabled":true,"action":"added"}
```

`action` is `added`, `renamed`, `enabled`, `disabled`, `removed`, or `reconnected`.
`transport` is `ssh` (ssh:// endpoint), `tailscale` (tcp:// with Tailscale auth or
a Tailscale-looking address), or `tcp`.

| Command | Example | Notes |
| --- | --- | --- |
| `machine add <target> [--label L] [--name N] [--tailscale] [--no-verify] [--timeout 15s] [--json]` | `hyperlattice machine add roy@workbox:2222 --label "Build machine"` | `<target>` is a bare SSH target (stored as `ssh://<target>`) or an `ssh://`/`tcp://` endpoint as accepted by `hosts add`. Name defaults to the target's host part (`workbox`); label defaults to the name. Runs the reachability check first (SSH hosts may autostart the remote mux server) and saves nothing on failure unless `--no-verify`. `tcp://` requires `--tailscale`. JSON: change object, `action: "added"`. |
| `machine list [--json]` (alias `ls`) | `hyperlattice machine list --json` | JSON: array of `{name, label, endpoint, transport, enabled}`, sorted by name. Text: tab-separated `LABEL NAME ENDPOINT TRANSPORT ENABLED`. |
| `machine status [<selector>] [--json] [--timeout 5s]` | `hyperlattice machine status "Build machine" --json` | Fresh noninteractive check of one or all machines (disabled ones included), run concurrently. Always exits 0 when the selector is valid, whatever the states. JSON: array (also for one machine) of the list fields plus `state`, `reachable` (true only for `online`), `error` (string or null), `version`, `sessions`, `panes`, `rtt_ms` (null unless online). |
| `machine reconnect <selector> [--timeout 15s] [--json]` | `hyperlattice machine reconnect workbox` | Enabled machines only. For ssh:// runs `ssh -T <target> exit` with the terminal attached so SSH can prompt, then the normal mux check, then `hosts::refresh_topology_caches`. Fails (non-zero exit) unless the machine ends up `online`. Does not start or install anything remotely. JSON: one status object plus `action: "reconnected"` and `cache_refreshed: bool`. |
| `machine rename <selector> --label <new> [--json]` | `hyperlattice machine rename workbox --label Lab` | Label is trimmed, 1-64 characters, no control characters, must not equal another machine's label or name. Renaming to the machine's own name clears the stored label. |
| `machine disable <selector> [--json]` | `hyperlattice machine disable Lab` | Keeps the host, sets `enabled: false`. |
| `machine enable <selector> [--json]` | `hyperlattice machine enable Lab` | |
| `machine remove <selector> [--json]` | `hyperlattice machine remove Lab` | Removes the host from `hosts.json` and its entry from `machines.json`. |

## Storage

- Hosts: `<config>/hosts.json`, unchanged format, written only through
  `hosts::add_host` / `hosts::remove_host`. `RemoteHost` has no new fields
  (struct literals exist in `daemon.rs` and `remote_shell.rs`).
- Machine state: `<config>/machines.json`, keyed by host name. Only non-default
  values are stored; a missing entry means label = name, enabled = true. Entries
  whose host no longer exists are ignored and dropped on the next write.

```json
{
  "version": 1,
  "machines": {
    "workbox": { "label": "Build machine", "enabled": false }
  }
}
```

No credentials are stored here. Writes are temp-file-plus-rename; there is no
cross-process lock.

## API for other features

```rust
pub fn resolve_machine(paths: &Paths, selector: &str) -> Result<RemoteHost>
```

Returns the enabled machine matching the selector. A disabled machine gives
`machine <name> is disabled; run \`hyperlattice machine enable <name>\` first`.
`--machine <label> mux ...` is built on it; see `remote-targeting.md`.

Also public in `hyperlattice::machine`: `MachineCommand`, `run`, `Machine`,
`MachineState`, `MachineStatus`, `AddMachine`, `list_machines`, `add_machine`,
`rename_machine`, `set_machine_enabled`, `remove_machine`, `check_machines`,
`reconnect_machine`, `classify_failure`, `MACHINES_FILE_NAME`.

## Status states

Exactly one of `online`, `auth_failed`, `error`, `offline`.

1. Mux probe: `hosts::connect_remote_host(host, autostart = false)` followed by
   `Request::ServerStatus`, under the timeout (same probe as `hosts status`).
   Success is `online`.
2. tcp:// failure: the probe error text (or `timed out after Ns`) goes through
   `classify_failure`.
3. ssh:// failure: the mux client discards SSH's stderr, so a second step runs
   `ssh -T -o BatchMode=yes -o ConnectTimeout=<timeout> [-p port] <target> exit`
   and classifies its stderr. If that SSH login succeeds, the state is `error`
   with `ssh login works but the remote mux server is unavailable: <probe error>`.

`classify_failure(&str) -> MachineState` is a pure, case-insensitive substring
match, auth checked first:

- `auth_failed`: permission denied, authentication failed, too many
  authentication failures, no supported authentication methods, host key
  verification failed, host identification has changed, mux "rejected the
  handshake", unauthorized.
- `offline`: connection refused / actively refused, timed out / timeout, DNS
  failures (could not resolve hostname, name or service not known, no such host,
  failed to lookup address, temporary failure in name resolution), no route to
  host, network/host unreachable, host is down.
- `error`: everything else.

## Changes in hosts.rs

Signatures unchanged: `load`, `read_host_session_cache`,
`refresh_topology_caches`, `add_host`, `remove_host`, `resolve`,
`connection_args`, `HostsCommand` (all variants), `RemoteHost`.

Behaviour added inside existing functions:

- `node_target_plan` (used by `nodes`, `hosts sessions`,
  `refresh_topology_caches`, `node_placement_targets`) skips registry hosts that
  are disabled in `machines.json`, and skips Tailscale-discovered peers with the
  same name or endpoint as a disabled machine.
- `remove_host` and `hosts remove` also drop the host's `machines.json` entry.

## Verification

Windows, `CARGO_TARGET_DIR=target/lane-b-tui`:

- `cargo test -p hyperlattice --lib machine`: 12 machine unit tests pass
  (selector resolution, ambiguity, label uniqueness, enable/disable storage round
  trip, removal cleanup, disabled machines excluded from
  `node_placement_targets`, failure classification, unreachable tcp status,
  verified add not saving).
- `cargo test -p hyperlattice --test machine`: 3 CLI tests pass (add
  `--no-verify`, list `--json`, rename, disable/enable, remove, unknown selector,
  verified add of an unreachable target, status `--json` on closed tcp and ssh
  ports, reconnect of a disabled machine).
- `cargo clippy -p hyperlattice --all-targets -- -D warnings`: clean.
- Manual: `machine status --json` against `ssh://127.0.0.1:1` and
  `tcp://127.0.0.1:1` returned `offline` for both in about 7 seconds.

## Known gaps

- Not tested against a reachable machine: the `online` path, `auth_failed` from a
  real SSH server, `machine add` with verification succeeding, and a successful
  `machine reconnect` (including the interactive SSH prompt) have no automated
  or manual coverage.
- `reconnect` authenticates interactively with a plain `ssh`, but the mux client
  always uses `BatchMode=yes`. A host that only accepts typed passwords still
  fails the mux check unless an agent or SSH control master carries the login.
- `reconnect` refreshes caches with `refresh_topology_caches`, which re-probes
  every enabled host with a 1 second timeout, not only the selected one.
- `hosts::resolve` (`mux --host`, `hosts status`, `hosts attach`) still resolves
  a disabled machine by name. Only background enumeration skips it.
- The TUI does not react live to enable/disable; it sees the change on its next
  topology refresh. Cached reports for a disabled host are not purged.
- `machine add` cannot store a tcp token; use `hosts add --token`, after which
  the host appears in `machine list`.
- Machines are `hosts.json` entries only. `nodes.toml` static nodes and
  Tailscale-discovered peers cannot be listed, labelled or disabled here.
- No Herdr remote-session selection, remote install/update, or opaque profile
  IDs; the host name is the ID.
- `hyperlattice --machine <label> mux ...` routing is implemented in
  `machine::run_mux_on_machine`; see `remote-targeting.md`.
