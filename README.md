# Hyperlattice

Hyperlattice is an experimental desktop app for working with coding agents across computers. Run Claude Code or Codex, review changes, and bring a teammate into the same thread.

## Get started

For a desktop release, choose the Windows setup executable or the macOS disk image for your processor. These installers include Node.js and the built interface. They are unsigned, so your operating system may warn before opening them. Install and sign in to your coding agent separately.

### Build from source

Build the desktop app from source. You need Git, Rust 1.95 or newer, Node.js 24.10 or newer with npm, [Claude Code](https://code.claude.com/docs/en/setup) or [Codex](https://github.com/openai/codex) installed and signed in, and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform.

Run `node scripts/doctor.mjs` from the repository root before the first build or after moving a checkout. It checks the build tools and looks for UI packages linked to another checkout. It makes no changes. Check your platform prerequisites and agent sign-in separately.

Once the checks pass, run each command in order. The first build downloads a lot and can take well over half an hour.

```sh
cd ui
npx --yes pnpm@12.26.0 install
npx --yes pnpm@12.26.0 run build
cd ..
cargo build --release -p hyperlattice -p hyperlattice-desktop --bin hyperlattice --bin hyperlattice-desktop
./target/release/hyperlattice-desktop
```

Choose an agent under **Settings → Providers**, open a project, and start a thread.

## Work together

To bring in a teammate, both of you need the app running:

1. Click **+** next to **People**, choose what they see and which AI they can use, and create a link. Send it privately. It works once, for 24 hours.
2. They click **+**, choose **I have a link**, paste it and connect.
3. They click your name to see the threads you share. To change what they see, click their name, then **Share projects**.

- **People** links your computers or invites a teammate. For a single browser guest, choose **Share with guest** from a thread menu. A one-use link gives access for 30 minutes from creation, including command output. Approve each proposed message, or choose **Stop sharing** to end access early.
- **Summary & save** opens a local recap of a teammate’s thread. Save the recap or the loaded conversation as text. Load older history first if the recap says it is partial. Copies remain on your device after sharing stops.
- **Profile pictures** appear beside your name on linked computers. Right-click your own entry in **People**, choose **Edit your profile**, then add, change or remove your picture. Hyperlattice shares a small square thumbnail and keeps the original file on your computer.
- **Team** shows which agents need attention and where teammates may be editing the same files. Filter by person, project, branch, title or agent. Overlap warnings cover a limited set of recent threads, so check with your teammate before editing.
- **Hand off to…** in a thread's menu prepares an editable brief. Remove anything private before sending it. The recipient can choose **Continue in my project** to prepare a draft. Sharing a brief alone does not grant access to the thread.
- **Suggest a message** lets a teammate who can only watch send the owner a proposed prompt. The owner reviews it before sending it to an agent.
- **Messages** lets you chat with the people you link, with threads and links to your agents' threads. Messages wait until the other person is online.
- **Live** shows cursors, clicks, and typing on linked desktops. Follow a teammate or Alt-click a message to point it out. Drafts stay private unless you enable sharing for that thread.
- **AI sharing** is chosen per person. The model picker shows whose usage each choice draws on. Without one, someone only watches the threads you share: they can't start, change or stop anything. Agents can look up what the others are changing.
- **Apps** lists installed tools such as Capy, Claude Desktop, Cursor, VS Code and JetBrains IDEs. Click **+** next to **Apps** to choose one or add a web address. Command-line tools such as Claude Code and Codex CLI open in a separate terminal. Detection uses standard installation locations and commands on your path. A custom installation may be missed.
- **Default ADE** in **Apps** opens local threads in your chosen development environment. Compatible sessions open directly. Choose **View thread** to return to the conversation. The app menu also offers aspect ratios and an expanded view.
- **Terminal** opens a shell in the thread. On narrow screens, switch sessions from the drawer. Focus its resize handle and use the arrow keys, Home or End to change height.
- **Shared whiteboard** in **Live** lets teammates draw, point and undo their own strokes. Copy a drawing to paste into an agent message or save a PNG before everyone leaves. The board holds recent strokes in memory while the group is connected.
- **Settings → Appearance** offers **Theme from image** with light and dark previews processed locally. Backgrounds can fit an entire picture, GIF or video or fill the window.
- **Shared skills and themes** lets you exchange color palettes and review skills before installing them. Check each file because agents can run scripts.

Only link people you trust. In each project you share, a teammate sees new threads only, unless you also show the old ones, and you can hide single threads. What they see is not redacted, so don't share threads that contain secrets. They can run your agents only if you turn that on for them, one AI at a time. Those agents run on your computer with your account, can edit files and may read files outside the project. Many personal plans do not allow others to use them, so check your provider's terms first.

A name is only what its owner typed. Send links over a channel where you know who is on the other end. **Pause sharing** and **Disconnect** stop what others are running on your computer. Neither undoes changes that were already made, or takes back what someone has already read.

[Pair computers from the command line (older, separate)](docs/peers.md) · [Set up a loop](docs/loops.md) · [Host a relay](docs/hub.md) · [License](LICENSE)

Hyperlattice is an unofficial derivative of [T3 Code](https://github.com/pingdotgg/t3code). T3 Tools, Inc. does not make, endorse, or support it.
