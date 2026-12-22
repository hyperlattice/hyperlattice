# The hub

A hub lets machines that can't reach each other directly talk through a server that can't read what they say. It also tells them who is online. You can run one yourself: it is one process and one folder.

**Nobody has audited this.** It combines well-known parts (Ed25519 signatures, the Noise protocol, XChaCha20-Poly1305) from maintained libraries, but no outside expert has checked the combination or the code. Its tests have been written and compiled, but not yet run.

## How it works

**Machines.** On its first start, each daemon makes two key pairs, one for signing and one for encryption, and keeps them in `identity` in its private folder. The machine's ID is computed from the public keys, so another machine can't claim it.

**Organizations.** An organization is a list of signed changes: created, invited, joined, role changed, removed. Each change names the one before it by its hash. Every member keeps the whole list and checks every signature itself. The organization's ID is the hash of the first change, so the ID alone fixes who founded it. The hub stores the list and passes it on. It can't add to it, because it has no key that the list accepts.

**Invitations.** An admin's machine makes a new key pair for each invitation and signs the public half into the list. The private half goes into the link, after the `#`:

```
wss://hub.example.com/#<organization ID, invitation key, name key>
```

The joining machine signs its entry with both the invitation key and its own. The part after the `#` is never sent to the hub or written to a log. An invitation works once, for 24 hours, and stops working if the admin who made it is demoted or removed. The link starts with `wss://` so that a browser won't open it: a web page can read what comes after the `#`.

Send the link through something you trust, such as an encrypted chat. Whoever opens it first gets in.

**Streams.** To talk to another member, a machine opens a second connection to the hub, and the hub joins it to one from the other machine. The two then run a Noise handshake (`Noise_KK_25519_ChaChaPoly_SHA256`) using the encryption keys in the member list. It is tied to the organization and to both machine IDs, and makes new keys every time. If either side isn't the machine in the list, the handshake fails and nothing is sent. There is no unencrypted mode. Each stream has its own connection, so a slow one holds up only itself.

**Roles.** Viewer, Participant, Editor and Admin belong to a person and cover all of their machines. The role in the organization is the most a person can have in any loop. An organization always keeps at least one admin.

## What the hub can see

- Each organization's ID, how many people and machines it has, their machine IDs and public keys, which machines belong to the same person, and everyone's role.
- When each change to the list was made, and by which machine.
- Which machines are online, their network addresses, which ones talk to each other, when, and how much.

## What the hub can't see

- Diffs, thread titles, digests, messages, claims, or anything else sent between members.
- The names of the organization, people and machines. They are encrypted with a name key that only the invitation links carry.
- Invitation secrets, or any machine's private keys.

## What a malicious hub can still do

- **Refuse service.** It can drop, delay or cut any connection, and lie about who is online.
- **Hold back the newest changes.** A machine never goes back to a shorter list than the one it has seen, and refuses one that doesn't continue its own. A hub can still hide a new change, such as a removal, from a machine. To limit that, two members compare lists directly, inside the encrypted stream, each time they connect, and the one with the newer list passes on what is missing. The hidden change therefore lasts only until the machine talks to any member that knows about it. A machine that talks to nobody else won't find out.
- **Show different lists to different members.** This needs two valid changes signed at the same position. The members notice when they connect to each other, and refuse to talk.
- **Accept an expired invitation.** The time limit is checked by the hub, because a machine that was offline can't tell when an entry was really made. This only helps someone who also has the link.

Removing a member doesn't take back what their machine already received. They also keep the name key, so they could read names in the list if a hub gave it to them. A removed machine's streams end as soon as the other side sees the removal.

A member's own machine can always pass on what it is allowed to see. Encryption doesn't help against a member.

## Running one

```
hyperlattice hub serve --listen 127.0.0.1:47420 --data /srv/hyperlattice-hub
```

At first start it prints a setup token and saves it as `setup-token` in the data folder. Creating an organization needs this token. To let anyone who can reach the hub create one, add `--anyone-can-create`.

The hub doesn't do TLS itself. Put a reverse proxy in front of it that does, and that passes WebSockets through. With Caddy:

```
hub.example.com {
    reverse_proxy 127.0.0.1:47420
}
```

Machines connect to `wss://hub.example.com`. They accept an unencrypted `ws://` address only for `localhost` and for private network addresses, for trying it out.

Things to know:

- **Back up** `hub.db`, but don't restore an old copy: members refuse a list that is shorter than the one they have. If that happens, create a new organization.
- **Keep the folder private.** On Linux and macOS the hub does this itself. On Windows, choose a folder that other users can't open.
- **Limits.** Up to 1,000 organizations with 100 machines each, and 4,096 connections in total, of which one organization can use 2,048 and one machine 256. A machine can send 4 MiB per second and an organization 16 MiB per second. Beyond that the hub slows it down.
- **Many connections from one address** look the same to the hub, because they all come from the proxy. Limit them in the proxy.
- **Logs** say when the hub starts and stops, when an organization is created, and what went wrong. They don't contain contents, names, links or tokens.

## Using it

```
hyperlattice hub create wss://hub.example.com "Acme"   # asks for the setup token
hyperlattice hub invite --role editor                  # prints a link for one person
hyperlattice hub invite --my-machine                   # prints a link for another machine of yours
hyperlattice hub join                                  # asks for the link
hyperlattice hub members
hyperlattice hub role Ana admin
hyperlattice hub remove Ana
hyperlattice hub leave
```

`join` also takes the link as an argument, but then it stays in your shell's history. It is better to paste it when asked, or to pipe it in.

Joining an organization shares nothing by itself. Sharing is still off until you turn it on for a worktree.
