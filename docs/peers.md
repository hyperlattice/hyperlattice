# Pair two machines from the command line

This is the older system for the `hyperlattice` command. It is separate from **People** in the desktop app, which needs no Tailscale or SSH. A machine paired here does not appear there, and its sharing levels do not apply there.

Start the daemon on each machine with `hyperlattice daemon start`. Both machines need the same protocol version. Keep Tailscale running with its command on PATH, or use an existing SSH login that works without a password prompt. Ordinary LAN and public addresses are refused.

1. Run `hyperlattice peer invite` on the first machine. Send the one-time code privately. It expires in ten minutes and a new invitation replaces it.
2. On the other machine, run `hyperlattice peer join 100.64.0.7:47410` with the address from the invitation. Paste the code at the prompt. An existing saved machine also works as `hyperlattice peer join machine:laptop`. This uses its address with the daemon's default port and leaves mux credentials alone.
3. For SSH, use `hyperlattice peer join ssh://user@host`. If the SSH or daemon ports differ from the defaults, use `ssh://user@host:22/47410`. Hyperlattice opens a second tunnel for the return stream.
4. Check `hyperlattice peer list`. The desktop lists paired machines, including offline ones. Reconnection is automatic.
5. In Settings, choose a sharing level for each worktree. Off is the default. Loop limits access to machines in a shared loop for that repository. Org includes every directly paired machine and the members of the connected organization. Pause suspends outgoing worktree data and loop updates.

Inviting and joining enable incoming peer connections. Each direction has its own token. A machine can request shared diffs and revisions but cannot use the connection to run commands or write files. Filtering and redaction reduce the chance of sharing secrets but can miss them. Review files and titles before sharing.

To revoke a direct pairing use `hyperlattice peer unpair <machine-id>` with the ID from the list. Do this on both machines before pairing again. Cached data on another machine cannot be erased remotely. Membership in a shared hub is independent of direct pairing.

## Join a chat live

A paired machine sees the threads of the worktrees you share, but not their chats. To let others into one:

1. Share the thread's worktree in Settings.
2. Open the thread and choose **Share live**, then **Let others join**.

Others can now select the thread under your machine and read the chat as it happens. You see their initials at the top of the thread. They get messages, the agent's thoughts, commands and the names of shared files. Your daemon leaves out what commands print, what files contain and the names of files you don't share. It also removes strings that look like keys, which doesn't catch everything.

What they write appears in your thread with **Send to agent** and **Decline**. The agent gets it only after you choose **Send to agent**. **Stop sharing**, pausing, or turning off sharing for the worktree ends their access at once.
