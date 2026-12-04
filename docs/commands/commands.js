// Reference data for the slash-command documentation.
window.HYPERLATTICE_COMMAND_CATEGORIES = [
  {
    "id": "sessions",
    "title": "Sessions",
    "description": "Create, navigate, branch, summarize, and control chats."
  },
  {
    "id": "review",
    "title": "Review & verification",
    "description": "Run reviews, verification gates, and focused bug hunts."
  },
  {
    "id": "git",
    "title": "Git & worktrees",
    "description": "Inspect changes and manage branches, commits, pull requests, and worktrees."
  },
  {
    "id": "composer",
    "title": "Composer & agents",
    "description": "Tune model behavior and shape prompts before sending them."
  },
  {
    "id": "transcript",
    "title": "Transcript",
    "description": "Search, copy, and control how conversation history is rendered."
  },
  {
    "id": "workspace",
    "title": "Workspace & inspection",
    "description": "Inspect project context, agent capabilities, and workspace settings."
  },
  {
    "id": "layout",
    "title": "Layout & terminals",
    "description": "Arrange panes, sidebars, grids, and shell terminals."
  },
  {
    "id": "organization",
    "title": "Organization",
    "description": "Rename, tag, archive, export, and maintain sessions."
  },
  {
    "id": "accounts",
    "title": "Accounts & settings",
    "description": "Manage accounts, usage, preferences, and application controls."
  }
];

window.HYPERLATTICE_COMMANDS = [
  {
    "name": "new",
    "syntax": "/new [title]",
    "category": "sessions",
    "description": "Start a new chat in the current project.",
    "details": "Hyperlattice asks which signed-in account to use. Text after the command becomes the initial chat title.",
    "examples": [
      "/new",
      "/new investigate login regression"
    ],
    "aliases": []
  },
  {
    "name": "clear",
    "syntax": "/clear [title]",
    "category": "sessions",
    "description": "Clear the active chat’s conversation history.",
    "details": "The conversation history is cleared, but the session and workspace remain open. Text after the command is used as a new title.",
    "examples": [],
    "aliases": []
  },
  {
    "name": "resume",
    "syntax": "/resume [query]",
    "category": "sessions",
    "description": "Search previous chats and reopen one.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "next",
    "syntax": "/next",
    "category": "sessions",
    "description": "Move to the next chat in the sidebar.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "next-waiting",
    "syntax": "/next-waiting",
    "category": "sessions",
    "description": "Jump to the next chat that needs input or review.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "inbox",
    "syntax": "/inbox",
    "category": "sessions",
    "description": "Open a searchable inbox of chats that need attention.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "prev",
    "syntax": "/prev",
    "category": "sessions",
    "description": "Move to the previous chat in the sidebar.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "tree",
    "syntax": "/tree",
    "category": "sessions",
    "description": "Inspect the conversation tree, branches, and checkpoints.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "fork",
    "syntax": "/fork",
    "category": "sessions",
    "description": "Fork the chat into a linked branch session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "clone",
    "syntax": "/clone",
    "category": "sessions",
    "description": "Duplicate the active chat into a new session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "side",
    "syntax": "/side [prompt]",
    "category": "sessions",
    "description": "Open a lightweight side chat linked to the current session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "compare",
    "syntax": "/compare [prompt]",
    "category": "sessions",
    "description": "Send one prompt to every signed-in account and compare replies.",
    "details": "Hyperlattice confirms before starting one chat per signed-in account; each account spends its own tokens.",
    "examples": [
      "/compare explain the retry loop"
    ],
    "aliases": []
  },
  {
    "name": "rewind",
    "syntax": "/rewind",
    "category": "sessions",
    "description": "Restore the conversation or branch from an earlier checkpoint.",
    "details": "Choose a checkpoint, then either edit and fork from that message or rewind the provider conversation.",
    "examples": [],
    "aliases": [
      "undo"
    ]
  },
  {
    "name": "compact",
    "syntax": "/compact [instructions]",
    "category": "sessions",
    "description": "Compact conversation context while preserving important state.",
    "details": "Optional instructions tell the agent what must be preserved in the compacted context.",
    "examples": [
      "/compact preserve the migration plan and open questions"
    ],
    "aliases": []
  },
  {
    "name": "recap",
    "syntax": "/recap",
    "category": "sessions",
    "description": "Ask the agent for a concise recap of decisions, changes, and next steps.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "retry",
    "syntax": "/retry",
    "category": "sessions",
    "description": "Send the most recent prompt again.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "review",
    "syntax": "/review [instructions]",
    "category": "review",
    "description": "Run an AI code review, either from a target picker or with custom instructions.",
    "details": "Without an argument, choose uncommitted changes, a base branch, a commit, or custom review instructions. Inline text is treated as custom review instructions.",
    "examples": [
      "/review",
      "/review focus on concurrency in the downloader"
    ],
    "aliases": []
  },
  {
    "name": "fix-review",
    "syntax": "/fix-review",
    "category": "review",
    "description": "Ask the agent to address the findings from the latest review.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "verify",
    "syntax": "/verify [auto|auto on|auto off]",
    "category": "review",
    "description": "Run the project verification gate, or control automatic verification.",
    "details": "Use /verify auto to toggle verification after editing turns, or /verify auto on and /verify auto off to set it explicitly.",
    "examples": [
      "/verify",
      "/verify auto on"
    ],
    "aliases": []
  },
  {
    "name": "fix-verify",
    "syntax": "/fix-verify",
    "category": "review",
    "description": "Ask the agent to repair the latest verification failure.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "bug-catcher",
    "syntax": "/bug-catcher [focus]",
    "category": "review",
    "description": "Hunt for concrete correctness bugs in the current changes.",
    "details": "",
    "examples": [
      "/bug-catcher focus on race conditions"
    ],
    "aliases": []
  },
  {
    "name": "goal",
    "syntax": "/goal [text|edit|pause|resume|clear]",
    "category": "sessions",
    "description": "Set, inspect, edit, pause, resume, or clear a persistent task goal.",
    "details": "A goal is repeated to the agent as persistent context. Use edit, pause, resume, or clear as the argument for goal maintenance.",
    "examples": [
      "/goal ship the beta without breaking existing shortcuts",
      "/goal pause",
      "/goal resume"
    ],
    "aliases": []
  },
  {
    "name": "pwd",
    "syntax": "/pwd",
    "category": "organization",
    "description": "Show the session working directory and copy it.",
    "details": "",
    "examples": [],
    "aliases": [
      "cwd"
    ]
  },
  {
    "name": "cd",
    "syntax": "/cd [path]",
    "category": "organization",
    "description": "Change the session working directory.",
    "details": "Relative paths resolve from the session’s current working directory. The session must be idle with no queued prompts.",
    "examples": [
      "/cd ~/src/project"
    ],
    "aliases": []
  },
  {
    "name": "copy-path",
    "syntax": "/copy-path",
    "category": "organization",
    "description": "Copy the session working directory path.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "init",
    "syntax": "/init",
    "category": "organization",
    "description": "Create or update AGENTS.md and CLAUDE.md for the repository.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "rename",
    "syntax": "/rename [title]",
    "category": "organization",
    "description": "Rename the active session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "tag",
    "syntax": "/tag [tag ...]",
    "category": "organization",
    "description": "Add or remove tags on the active session.",
    "details": "Separate multiple tags with spaces or commas. Prefix a tag with - to remove it or + to add it explicitly.",
    "examples": [
      "/tag billing urgent",
      "/tag -urgent"
    ],
    "aliases": []
  },
  {
    "name": "untag",
    "syntax": "/untag [tag ...]",
    "category": "organization",
    "description": "Remove a tag from the active session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "filter-tag",
    "syntax": "/filter-tag [tag|all]",
    "category": "organization",
    "description": "Show only chats with a selected tag.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "session",
    "syntax": "/session",
    "category": "sessions",
    "description": "Open session information, token usage, and cost details.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "archive",
    "syntax": "/archive",
    "category": "organization",
    "description": "Archive the active session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "unarchive",
    "syntax": "/unarchive",
    "category": "organization",
    "description": "Restore an archived session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "archive-read",
    "syntax": "/archive-read",
    "category": "organization",
    "description": "Archive read, idle chats after confirmation.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "delete",
    "syntax": "/delete",
    "category": "organization",
    "description": "Delete a session after confirmation.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "export",
    "syntax": "/export [path]",
    "category": "organization",
    "description": "Export the transcript as Markdown, HTML, or JSON Lines.",
    "details": "The file extension selects the format: .md, .html, or .jsonl. Omitting the path opens an export path prompt.",
    "examples": [
      "/export transcript.md",
      "/export transcript.html",
      "/export transcript.jsonl"
    ],
    "aliases": []
  },
  {
    "name": "import",
    "syntax": "/import [path]",
    "category": "organization",
    "description": "Import a JSONL session transcript.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "copy",
    "syntax": "/copy [pick|last]",
    "category": "transcript",
    "description": "Copy a response, code block, or the full transcript.",
    "details": "Use /copy pick to force the picker or /copy last to copy the latest assistant response directly.",
    "examples": [
      "/copy pick"
    ],
    "aliases": []
  },
  {
    "name": "copy-last",
    "syntax": "/copy-last",
    "category": "transcript",
    "description": "Copy the latest assistant response.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "verbose",
    "syntax": "/verbose",
    "category": "transcript",
    "description": "Expand or collapse all tool output in the transcript.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "thinking",
    "syntax": "/thinking",
    "category": "transcript",
    "description": "Show or hide assistant thinking blocks.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "raw",
    "syntax": "/raw [on|off]",
    "category": "transcript",
    "description": "Toggle raw plain-text scrollback for easier terminal selection.",
    "details": "Raw mode favors easy selection and copying over the richer transcript rendering. Use on or off to set it explicitly.",
    "examples": [
      "/raw on"
    ],
    "aliases": []
  },
  {
    "name": "clear-view",
    "syntax": "/clear-view",
    "category": "transcript",
    "description": "Clear the visible terminal view while keeping chat history.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "search",
    "syntax": "/search [text]",
    "category": "transcript",
    "description": "Search within the active transcript.",
    "details": "Search focuses the transcript and highlights matches; use transcript navigation keys to move between them.",
    "examples": [],
    "aliases": [
      "find"
    ]
  },
  {
    "name": "search-all",
    "syntax": "/search-all [text]",
    "category": "transcript",
    "description": "Search across all imported chats.",
    "details": "Global search scans imported transcript contents and opens matching chats.",
    "examples": [
      "/search-all oauth redirect"
    ],
    "aliases": [
      "grep"
    ]
  },
  {
    "name": "diff",
    "syntax": "/diff",
    "category": "review",
    "description": "Review Git or session changes in the active workspace.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "branch",
    "syntax": "/branch [branch]",
    "category": "git",
    "description": "Switch branches or create a branch from the interactive branch picker.",
    "details": "Without a branch name, Hyperlattice lists local branches and lets you create one.",
    "examples": [
      "/branch feature/docs"
    ],
    "aliases": []
  },
  {
    "name": "commit",
    "syntax": "/commit [message]",
    "category": "git",
    "description": "Commit staged changes with a message.",
    "details": "Only staged changes are committed. Omit the message to type it in the picker.",
    "examples": [
      "/commit add slash command docs"
    ],
    "aliases": []
  },
  {
    "name": "pull",
    "syntax": "/pull",
    "category": "git",
    "description": "Pull the current branch using fast-forward only.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "push",
    "syntax": "/push",
    "category": "git",
    "description": "Push the current branch.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "pr",
    "syntax": "/pr",
    "category": "git",
    "description": "Create a pull request for the current branch.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "worktree",
    "syntax": "/worktree",
    "category": "git",
    "description": "Start a session in an isolated Git worktree.",
    "details": "After choosing an account, enter a branch name or leave it blank to auto-name the worktree.",
    "examples": [],
    "aliases": []
  },
  {
    "name": "finish-worktree",
    "syntax": "/finish-worktree",
    "category": "git",
    "description": "Remove a clean, merged worktree after confirmation.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "model",
    "syntax": "/model [model] [--reasoning=<level>] [--speed=<fast|off>]",
    "category": "composer",
    "description": "Choose the model for the active session.",
    "details": "Inline arguments can set model, reasoning, and speed together; omit arguments to use the model picker.",
    "examples": [
      "/model gpt-5.2 --reasoning=high --speed=fast"
    ],
    "aliases": []
  },
  {
    "name": "scoped-models",
    "syntax": "/scoped-models",
    "category": "composer",
    "description": "Choose which models are included when cycling models.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "effort",
    "syntax": "/effort [level]",
    "category": "composer",
    "description": "Choose the reasoning or thinking level for the active session.",
    "details": "The available levels depend on the active provider and model.",
    "examples": [
      "/effort high"
    ],
    "aliases": [
      "reasoning"
    ]
  },
  {
    "name": "mode",
    "syntax": "/mode",
    "category": "composer",
    "description": "Choose the provider interaction mode.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "plan",
    "syntax": "/plan [prompt]",
    "category": "composer",
    "description": "Switch to plan mode, optionally submitting a planning prompt.",
    "details": "Any text after the command is submitted immediately after switching to plan mode.",
    "examples": [
      "/plan propose a migration strategy"
    ],
    "aliases": []
  },
  {
    "name": "fast",
    "syntax": "/fast",
    "category": "composer",
    "description": "Toggle fast mode for the active session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "vim",
    "syntax": "/vim",
    "category": "composer",
    "description": "Toggle Vim-style editing in the composer.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "statusline",
    "syntax": "/statusline [items|--clear|--reset]",
    "category": "composer",
    "description": "Customize the items shown in the composer command bar.",
    "details": "Available items include account, model, model-with-reasoning, effort, speed, fast, mode, permission, context, cost, tokens, five-hour-limit, weekly-limit, branch, cwd, and goal.",
    "examples": [
      "/statusline model effort context cost branch",
      "/statusline --reset"
    ],
    "aliases": []
  },
  {
    "name": "presets",
    "syntax": "/presets [slot]",
    "category": "composer",
    "description": "Manage saved prompt or command presets, or run one by slot number.",
    "details": "Use a numeric argument to run the preset in that slot; omit it to manage presets interactively.",
    "examples": [],
    "aliases": []
  },
  {
    "name": "save-template",
    "syntax": "/save-template [name]",
    "category": "composer",
    "description": "Save prompt text as a reusable template.",
    "details": "Type template text below the command with Alt+Enter, or save the current input / latest prompt when no inline body is present.",
    "examples": [
      "/save-template release-checklist"
    ],
    "aliases": []
  },
  {
    "name": "template",
    "syntax": "/template [name]",
    "category": "composer",
    "description": "Insert a saved prompt template into the composer.",
    "details": "",
    "examples": [
      "/template release-checklist"
    ],
    "aliases": [
      "templates"
    ]
  },
  {
    "name": "delete-template",
    "syntax": "/delete-template [name]",
    "category": "composer",
    "description": "Delete a saved prompt template.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "steer",
    "syntax": "/steer <prompt>",
    "category": "composer",
    "description": "Send guidance to the currently running turn.",
    "details": "Steering sends input into the active turn instead of waiting for the turn to finish.",
    "examples": [
      "/steer focus on the failing test first"
    ],
    "aliases": []
  },
  {
    "name": "queue",
    "syntax": "/queue <prompt>",
    "category": "composer",
    "description": "Queue a follow-up prompt behind the running turn.",
    "details": "Queued prompts run in order after the current turn. Slash commands inside queued prompts are expanded when dispatched.",
    "examples": [
      "/queue then update the docs"
    ],
    "aliases": []
  },
  {
    "name": "research",
    "syntax": "/research <topic>",
    "category": "composer",
    "description": "Request a rigorous research brief with math and diagrams where useful.",
    "details": "The generated prompt asks for key findings, evidence, trade-offs, open questions, and next steps.",
    "examples": [
      "/research terminal UI rendering benchmarks"
    ],
    "aliases": []
  },
  {
    "name": "mention",
    "syntax": "/mention [path]",
    "category": "composer",
    "description": "Mention a project file with the provider’s file-reference syntax.",
    "details": "File mentions require provider support. Omitting the path opens the project-file picker.",
    "examples": [
      "/mention src/main.rs"
    ],
    "aliases": []
  },
  {
    "name": "permissions",
    "syntax": "/permissions [mode]",
    "category": "composer",
    "description": "Choose the permission mode used by the active session.",
    "details": "The available modes depend on the provider, commonly including ask, auto, full-access, or bypass-style modes.",
    "examples": [
      "/permissions auto"
    ],
    "aliases": []
  },
  {
    "name": "pin",
    "syntax": "/pin",
    "category": "layout",
    "description": "Pin or unpin the active chat in the sidebar.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "filter",
    "syntax": "/filter [query]",
    "category": "layout",
    "description": "Filter the sidebar chat list.",
    "details": "The filter matches sidebar entries as you type. Omit the query to edit it interactively.",
    "examples": [
      "/filter hyperlattice"
    ],
    "aliases": []
  },
  {
    "name": "clear-filter",
    "syntax": "/clear-filter",
    "category": "layout",
    "description": "Clear sidebar text and tag filters.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "context",
    "syntax": "/context",
    "category": "workspace",
    "description": "Inspect context-window use, tokens, and estimated cost.",
    "details": "",
    "examples": [],
    "aliases": [
      "cost"
    ]
  },
  {
    "name": "mcp",
    "syntax": "/mcp",
    "category": "workspace",
    "description": "Inspect configured MCP servers and reconnect them.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "tasks",
    "syntax": "/tasks",
    "category": "workspace",
    "description": "Inspect subagents and background tasks.",
    "details": "",
    "examples": [],
    "aliases": [
      "agents",
      "ps",
      "subagents"
    ]
  },
  {
    "name": "stop",
    "syntax": "/stop",
    "category": "sessions",
    "description": "Cancel the running turn in the active chat.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "stop-all",
    "syntax": "/stop-all",
    "category": "layout",
    "description": "Stop all background shell terminals.",
    "details": "",
    "examples": [],
    "aliases": [
      "clean"
    ]
  },
  {
    "name": "skills",
    "syntax": "/skills",
    "category": "workspace",
    "description": "Browse and run workspace skills.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "memory",
    "syntax": "/memory",
    "category": "workspace",
    "description": "View and edit AGENTS.md and CLAUDE.md memory files.",
    "details": "",
    "examples": [],
    "aliases": [
      "memories"
    ]
  },
  {
    "name": "hooks",
    "syntax": "/hooks",
    "category": "workspace",
    "description": "View configured agent hooks.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "plugins",
    "syntax": "/plugins",
    "category": "workspace",
    "description": "View installed plugins.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "doctor",
    "syntax": "/doctor",
    "category": "workspace",
    "description": "Run environment diagnostics.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "scripts",
    "syntax": "/scripts",
    "category": "workspace",
    "description": "Run project commands and scripts.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "add-dir",
    "syntax": "/add-dir",
    "category": "workspace",
    "description": "Add another directory as a Hyperlattice project.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "editor",
    "syntax": "/editor",
    "category": "workspace",
    "description": "Open the active project in your configured editor.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "usage",
    "syntax": "/usage",
    "category": "accounts",
    "description": "Open accounts and usage.",
    "details": "",
    "examples": [],
    "aliases": [
      "status"
    ]
  },
  {
    "name": "refresh",
    "syntax": "/refresh",
    "category": "accounts",
    "description": "Refresh usage for every account.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "settings",
    "syntax": "/settings [accounts|providers|theme|keybindings|defaults]",
    "category": "accounts",
    "description": "Open settings, optionally on a specific page.",
    "details": "Valid page arguments are accounts, providers, theme, keybindings, and defaults.",
    "examples": [
      "/settings theme"
    ],
    "aliases": [
      "config",
      "keybindings",
      "keymap",
      "theme"
    ]
  },
  {
    "name": "account",
    "syntax": "/account [name-or-provider]",
    "category": "accounts",
    "description": "Switch the active session to another signed-in account.",
    "details": "Use a provider, account label, or partial account name. Use add or new to connect another account.",
    "examples": [
      "/account codex"
    ],
    "aliases": []
  },
  {
    "name": "accounts",
    "syntax": "/accounts",
    "category": "accounts",
    "description": "Open the account manager.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "login",
    "syntax": "/login [provider]",
    "category": "accounts",
    "description": "Add or connect an account.",
    "details": "Omit the provider to choose from signed-out slots and supported providers.",
    "examples": [],
    "aliases": [
      "add-account",
      "connect"
    ]
  },
  {
    "name": "logout",
    "syntax": "/logout",
    "category": "accounts",
    "description": "Sign out of the account used by the active session.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "reload",
    "syntax": "/reload",
    "category": "accounts",
    "description": "Reload keybindings, theme, and preferences.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "warnings",
    "syntax": "/warnings",
    "category": "accounts",
    "description": "Show recent warnings and errors.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "changelog",
    "syntax": "/changelog",
    "category": "accounts",
    "description": "Show the Hyperlattice version and feature summary.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "terminal",
    "syntax": "/terminal",
    "category": "layout",
    "description": "Open a regular shell terminal tab.",
    "details": "",
    "examples": [],
    "aliases": [
      "shell"
    ]
  },
  {
    "name": "chat",
    "syntax": "/chat",
    "category": "layout",
    "description": "Collapse or expand the side chat pane.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "grid",
    "syntax": "/grid [count]",
    "category": "layout",
    "description": "Arrange multiple chats in a grid on the right side.",
    "details": "Omit the count to type one interactively. Hyperlattice fits the grid columns to the available terminal width.",
    "examples": [
      "/grid 4"
    ],
    "aliases": [
      "orchestrate",
      "orchestrator"
    ]
  },
  {
    "name": "broadcast",
    "syntax": "/broadcast [command|on|off]",
    "category": "layout",
    "description": "Send one shell command to every terminal pane, or toggle synchronized typing.",
    "details": "With a command, Hyperlattice writes it to every shell pane. With on or off, it toggles synchronized typing instead.",
    "examples": [
      "/broadcast git status",
      "/broadcast off"
    ],
    "aliases": [
      "sync"
    ]
  },
  {
    "name": "spawn",
    "syntax": "/spawn [command]",
    "category": "layout",
    "description": "Open a new shell pane, optionally running a command.",
    "details": "The first whitespace-delimited token becomes the pane label. Omit the command to open an empty shell.",
    "examples": [
      "/spawn npm run dev"
    ],
    "aliases": []
  },
  {
    "name": "pane",
    "syntax": "/pane <number>",
    "category": "layout",
    "description": "Focus a terminal pane by number.",
    "details": "",
    "examples": [
      "/pane 2"
    ],
    "aliases": []
  },
  {
    "name": "pane-name",
    "syntax": "/pane-name [label]",
    "category": "layout",
    "description": "Label the active terminal pane.",
    "details": "",
    "examples": [
      "/pane-name backend"
    ],
    "aliases": []
  },
  {
    "name": "sidebar",
    "syntax": "/sidebar",
    "category": "layout",
    "description": "Show or hide the session sidebar.",
    "details": "",
    "examples": [],
    "aliases": [
      "sessions"
    ]
  },
  {
    "name": "group",
    "syntax": "/group",
    "category": "layout",
    "description": "Switch sidebar grouping between projects and accounts.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "help",
    "syntax": "/help",
    "category": "accounts",
    "description": "Show keyboard shortcuts.",
    "details": "",
    "examples": [],
    "aliases": [
      "hotkeys"
    ]
  },
  {
    "name": "commands",
    "syntax": "/commands",
    "category": "accounts",
    "description": "Open the command palette.",
    "details": "",
    "examples": [],
    "aliases": [
      "palette"
    ]
  },
  {
    "name": "cli",
    "syntax": "/cli",
    "category": "sessions",
    "description": "Continue the active chat in the provider’s native CLI.",
    "details": "",
    "examples": [],
    "aliases": []
  },
  {
    "name": "quit",
    "syntax": "/quit",
    "category": "accounts",
    "description": "Quit Hyperlattice.",
    "details": "",
    "examples": [],
    "aliases": [
      "exit"
    ]
  }
];
