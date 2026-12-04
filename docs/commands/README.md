# Slash command documentation

A dependency-free documentation site for Hyperlattice's built-in slash commands.

Open `index.html` directly in a browser, or serve the directory locally:

```sh
python3 -m http.server 8000 --directory docs/commands
```

Then visit `http://localhost:8000`.

## Structure

- `index.html` — documentation page and guide content
- `styles.css` — visual design
- `app.js` — rendering, search, copy links, and filtering
- `commands.js` — command reference data

The site is static and does not require a build step or external assets.

## Keeping the reference accurate

Run the consistency check after changing slash commands or documentation data:

```sh
python3 scripts/check_command_docs.py
```

The check compares `commands.js` with the canonical command and alias tables in `crates/tui/src/composer/mod.rs`.
