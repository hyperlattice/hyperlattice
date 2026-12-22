# Hyperlattice

Hyperlattice is an experimental desktop app for working with coding agents across computers. Run Claude Code or Codex, review changes, and bring a teammate into the same thread.

## Get started

You need Git, Rust, Node.js 24.10 or newer, and the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform. From the repository root, run each command in order.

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

- **People** links your computers or invites a teammate. To share just one thread in a browser, choose **Share with guest** from the thread menu.
- **Live** shows cursors, clicks, and typing on linked desktops. Follow a teammate or Alt-click a message to point it out. Drafts stay private unless you enable sharing for that thread.
- **Shared skills and themes** lets you exchange color palettes and review skills before installing them. Check each file because agents can run scripts.

Only link people you trust. Teammates can see every thread in shared projects and run agents using your account. Those agents can edit files and may read files outside the project.

[Pair computers](docs/peers.md) · [Set up a loop](docs/loops.md) · [Host a relay](docs/hub.md) · [License](LICENSE)

Hyperlattice is an unofficial derivative of [T3 Code](https://github.com/pingdotgg/t3code). T3 Tools, Inc. does not make, endorse, or support it.
