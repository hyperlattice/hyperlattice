use super::{New, Program, program};

const fn terminal(id: &'static str, name: &'static str, command: &'static str) -> Program {
    Program {
        command: Some(command),
        ..program(id, name, &[], &[], &[])
    }
}

// Toolbox uses an unversioned directory. Standalone installers include a version in its name.
macro_rules! jetbrains {
    ($id:literal, $name:literal, $command:literal) => {
        program(
            $id,
            $name,
            &[
                concat!($name, "/bin/", $command, "64.exe"),
                concat!("JetBrains/", $name, "*/bin/", $command, "64.exe"),
            ],
            &[$name],
            &[$command, concat!($command, ".sh")],
        )
    };
}

pub const PROGRAMS: &[Program] = &[
    Program {
        package: Some(("Claude_pzs8sxrjxfjjc", "Claude", "claude.exe")),
        // https://support.claude.com/en/articles/14729294-open-claude-desktop-with-a-link
        new: Some(New::Link("claude://code/new", Some("folder"))),
        ..program(
            "claude",
            "Claude Desktop",
            &["AnthropicClaude/claude.exe", "Claude/Claude.exe"],
            &["Claude"],
            &[],
        )
    },
    terminal("claude-code", "Claude Code", "claude"),
    program(
        "capy",
        "Capy",
        &["Capy/Capy.exe", "capy-desktop/Capy.exe"],
        &["Capy"],
        &["capy", "capy-desktop"],
    ),
    Program {
        package: Some(("OpenAI.Codex_2p2nqsd0c76g0", "App", "ChatGPT.exe")),
        // https://learn.chatgpt.com/docs/reference/commands
        new: Some(New::Link("codex://threads/new", Some("path"))),
        threads: Some("codex://threads/"),
        ..program("codex", "Codex", &[], &["Codex"], &[])
    },
    terminal("codex-cli", "Codex CLI", "codex"),
    Program {
        package: Some((
            "OpenAI.ChatGPT-Desktop_2p2nqsd0c76g0",
            "ChatGPT",
            "ChatGPT.exe",
        )),
        ..program("chatgpt", "ChatGPT", &[], &["ChatGPT"], &[])
    },
    program(
        "cursor",
        "Cursor",
        &["cursor/Cursor.exe"],
        &["Cursor"],
        &["cursor"],
    ),
    // It was called Windsurf.
    program(
        "devin",
        "Devin",
        &["Devin/Devin.exe", "Windsurf/Windsurf.exe"],
        &["Devin", "Windsurf"],
        &["devin-desktop", "windsurf"],
    ),
    Program {
        // https://code.visualstudio.com/docs/configure/command-line
        new: Some(New::CodeChat),
        ..program(
            "vscode",
            "VS Code",
            &["Microsoft VS Code/Code.exe"],
            &["Visual Studio Code"],
            &["code"],
        )
    },
    Program {
        // `open_listener.rs` in its source code.
        new: Some(New::Link("zed://agent", None)),
        ..program("zed", "Zed", &["Zed/Zed.exe"], &["Zed"], &["zed"])
    },
    program(
        "antigravity",
        "Antigravity",
        &["Antigravity/Antigravity.exe"],
        &["Antigravity"],
        &["antigravity"],
    ),
    program("kiro", "Kiro", &["Kiro/Kiro.exe"], &["Kiro"], &["kiro"]),
    program("trae", "Trae", &["Trae/Trae.exe"], &["Trae"], &["trae"]),
    program(
        "opencode",
        "OpenCode Desktop",
        &["OpenCode/OpenCode.exe", "OpenCode/OpenCode Desktop.exe"],
        &["OpenCode"],
        &["opencode-desktop"],
    ),
    program(
        "goose",
        "Goose Desktop",
        &["Goose/Goose.exe"],
        &["Goose"],
        &["goose-desktop"],
    ),
    program(
        "conductor",
        "Conductor",
        &["Conductor/Conductor.exe"],
        &["Conductor"],
        &[],
    ),
    program(
        "replit",
        "Replit",
        &["Replit/Replit.exe"],
        &["Replit"],
        &["replit"],
    ),
    program(
        "warp",
        "Warp",
        &["Warp/Warp.exe", "Warp/WarpTerminal.exe"],
        &["Warp"],
        &["warp-terminal"],
    ),
    program(
        "vscode-insiders",
        "VS Code Insiders",
        &["Microsoft VS Code Insiders/Code - Insiders.exe"],
        &["Visual Studio Code - Insiders"],
        &["code-insiders"],
    ),
    program(
        "vscodium",
        "VSCodium",
        &["VSCodium/VSCodium.exe"],
        &["VSCodium"],
        &["codium"],
    ),
    program(
        "visual-studio",
        "Visual Studio",
        &["Microsoft Visual Studio/*/*/Common7/IDE/devenv.exe"],
        &["Visual Studio"],
        &[],
    ),
    program(
        "notepad-plus-plus",
        "Notepad++",
        &["Notepad++/notepad++.exe"],
        &[],
        &[],
    ),
    program(
        "sublime",
        "Sublime Text",
        &[
            "Sublime Text/sublime_text.exe",
            "Sublime Text 3/sublime_text.exe",
        ],
        &["Sublime Text"],
        &["subl", "sublime_text"],
    ),
    program(
        "android-studio",
        "Android Studio",
        &[
            "Android/Android Studio/bin/studio64.exe",
            "Android Studio/bin/studio64.exe",
        ],
        &["Android Studio"],
        &["android-studio", "studio.sh"],
    ),
    program("xcode", "Xcode", &[], &["Xcode"], &[]),
    program(
        "eclipse",
        "Eclipse",
        &["eclipse/eclipse.exe"],
        &["Eclipse"],
        &["eclipse"],
    ),
    program(
        "netbeans",
        "Apache NetBeans",
        &["NetBeans*/netbeans/bin/netbeans64.exe"],
        &["Apache NetBeans"],
        &["netbeans"],
    ),
    program(
        "jupyterlab",
        "JupyterLab Desktop",
        &["JupyterLab/JupyterLab.exe"],
        &["JupyterLab"],
        &["jupyterlab-desktop"],
    ),
    program(
        "rstudio",
        "RStudio",
        &["RStudio/rstudio.exe", "RStudio/bin/rstudio.exe"],
        &["RStudio"],
        &["rstudio"],
    ),
    program("kate", "Kate", &["Kate/bin/kate.exe"], &["Kate"], &["kate"]),
    program("bbedit", "BBEdit", &[], &["BBEdit"], &[]),
    jetbrains!("idea", "IntelliJ IDEA", "idea"),
    jetbrains!("pycharm", "PyCharm", "pycharm"),
    jetbrains!("webstorm", "WebStorm", "webstorm"),
    jetbrains!("phpstorm", "PhpStorm", "phpstorm"),
    jetbrains!("clion", "CLion", "clion"),
    jetbrains!("goland", "GoLand", "goland"),
    jetbrains!("rubymine", "RubyMine", "rubymine"),
    jetbrains!("rustrover", "RustRover", "rustrover"),
    jetbrains!("datagrip", "DataGrip", "datagrip"),
    jetbrains!("dataspell", "DataSpell", "dataspell"),
    program(
        "rider",
        "Rider",
        &[
            "Rider/bin/rider64.exe",
            "JetBrains/JetBrains Rider*/bin/rider64.exe",
            "JetBrains/Rider*/bin/rider64.exe",
        ],
        &["Rider", "JetBrains Rider"],
        &["rider", "rider.sh"],
    ),
    program(
        "air",
        "JetBrains Air",
        &["Air/bin/air.exe", "JetBrains/Air*/bin/air.exe"],
        &["Air", "JetBrains Air"],
        &["air-launcher"],
    ),
    terminal("gemini-cli", "Gemini CLI", "gemini"),
    terminal("copilot-cli", "GitHub Copilot CLI", "copilot"),
    terminal("cursor-agent", "Cursor Agent", "cursor-agent"),
    terminal("opencode-cli", "OpenCode CLI", "opencode"),
    terminal("goose-cli", "Goose CLI", "goose"),
    terminal("kiro-cli", "Kiro CLI", "kiro-cli"),
    terminal("aider", "Aider", "aider"),
    terminal("amp", "Amp", "amp"),
    terminal("droid", "Factory Droid", "droid"),
    terminal("pi", "Pi", "pi"),
    terminal("grok-cli", "Grok CLI", "grok"),
    terminal("cline", "Cline CLI", "cline"),
    terminal("kilo", "Kilo CLI", "kilo"),
    terminal("nvim", "Neovim", "nvim"),
    terminal("vim", "Vim", "vim"),
    terminal("nano", "Nano", "nano"),
    terminal("emacs", "Emacs", "emacs"),
    terminal("helix", "Helix", "hx"),
    terminal("jupyter-lab", "JupyterLab", "jupyter-lab"),
    terminal("jupyter-notebook", "Jupyter Notebook", "jupyter-notebook"),
];
