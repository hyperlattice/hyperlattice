# Pair two machines

Start the daemon on each machine with `hyperlattice daemon start`. Both machines need the same protocol version. Keep Tailscale running with its command on PATH, or use an existing SSH login that works without a password prompt. Ordinary LAN and public addresses are refused.

1. Run `hyperlattice peer invite` on the first machine. Send the one-time code privately. It expires in ten minutes and a new invitation replaces it.
2. On the other machine, run `hyperlattice peer join 100.64.0.7:47410` with the address from the invitation. Paste the code at the prompt. An existing saved machine also works as `hyperlattice peer join machine:laptop`. This uses its address with the daemon's default port and leaves mux credentials alone.
3. For SSH, use `hyperlattice peer join ssh://user@host`. If the SSH or daemon ports differ from the defaults, use `ssh://user@host:22/47410`. Hyperlattice opens a second tunnel for the return stream.
4. Check `hyperlattice peer list`. The desktop lists paired machines, including offline ones. Reconnection is automatic.
5. In Settings, choose a sharing level for each worktree. Off is the default. Loop limits access to machines in a shared loop for that repository. Org includes every directly paired machine and the members of the connected organization. Pause suspends outgoing worktree data and loop updates.

Inviting and joining enable incoming peer connections. Each direction has its own token. A machine can request shared diffs and revisions but cannot use the connection to run commands or write files. Filtering and redaction reduce the chance of sharing secrets but can miss them. Review files and titles before sharing.

To revoke a direct pairing use `hyperlattice peer unpair <machine-id>` with the ID from the list. Do this on both machines before pairing again. Cached data on another machine cannot be erased remotely. Membership in a shared hub is independent of direct pairing.
