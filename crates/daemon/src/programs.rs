//! The coding apps with windows of their own: which are on this computer, and which are open.

use reqwest::Url;
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub struct Program {
    pub id: &'static str,
    pub name: &'static str,
    /// Its package from the Microsoft Store or an installer like it, the app in that, and
    /// what that app runs.
    package: Option<(&'static str, &'static str, &'static str)>,
    /// Where Windows installers put it, in one of the folders for programs.
    windows: &'static [&'static str],
    macos: &'static [&'static str],
    /// Commands. Those of command-line agents must not be here.
    linux: &'static [&'static str],
    /// How it is asked for a new thread. Only ways that its makers document, or have in public
    /// source code: Cursor's link needs a text to start with, and the others have none.
    new: Option<New>,
    /// What comes before the ID of a thread in the link that opens it.
    threads: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum New {
    /// A link, and what it calls the folder to work in.
    Link(&'static str, Option<&'static str>),
    /// `code chat`.
    CodeChat,
}

const fn program(
    id: &'static str,
    name: &'static str,
    windows: &'static [&'static str],
    macos: &'static [&'static str],
    linux: &'static [&'static str],
) -> Program {
    Program {
        id,
        name,
        package: None,
        windows,
        macos,
        linux,
        new: None,
        threads: None,
    }
}

pub const PROGRAMS: &[Program] = &[
    Program {
        package: Some(("Claude_pzs8sxrjxfjjc", "Claude", "claude.exe")),
        // https://support.claude.com/en/articles/14729294-open-claude-desktop-with-a-link
        new: Some(New::Link("claude://code/new", Some("folder"))),
        ..program(
            "claude",
            "Claude",
            &["AnthropicClaude/claude.exe"],
            &["Claude"],
            &[],
        )
    },
    Program {
        package: Some(("OpenAI.Codex_2p2nqsd0c76g0", "App", "ChatGPT.exe")),
        // https://learn.chatgpt.com/docs/reference/commands
        new: Some(New::Link("codex://threads/new", Some("path"))),
        threads: Some("codex://threads/"),
        ..program("codex", "Codex", &[], &["Codex"], &[])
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
];

/// Where a program is on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    Package(&'static str, &'static str),
    /// Its executable, or its bundle on macOS.
    File(PathBuf),
}

/// A program that is on this computer.
#[derive(Clone, Debug)]
pub struct Found {
    pub id: &'static str,
    pub name: &'static str,
    place: Place,
}

/// Whether a process may be one of the programs, or Orca or T3 Code. To open all of them just
/// to see where they are would take many times longer.
#[cfg(windows)]
fn matters(name: &str) -> bool {
    let name = name.to_lowercase();
    let file = |path: &str| path.rsplit('/').next().unwrap_or(path).to_lowercase() == name;
    name == "orca.exe"
        || name.starts_with("t3 code")
        || PROGRAMS.iter().any(|program| {
            program.windows.iter().any(|path| file(path))
                || program.package.is_some_and(|(.., main)| file(main))
        })
}

/// What the programs that are open were started from. May list others too.
#[cfg(windows)]
pub fn running() -> Vec<PathBuf> {
    use winsafe::{HPROCESSLIST, co};
    let Ok(mut list) = HPROCESSLIST::CreateToolhelp32Snapshot(co::TH32CS::SNAPPROCESS, None) else {
        return Vec::new();
    };
    list.iter_processes()
        .map_while(Result::ok)
        .filter(|process| matters(&process.szExeFile()))
        .filter_map(|process| executable(process.th32ProcessID))
        .collect()
}

/// What a process was started from.
#[cfg(windows)]
pub fn executable(process: u32) -> Option<PathBuf> {
    use winsafe::{HPROCESS, co};
    HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, process)
        .and_then(|process| process.QueryFullProcessImageName(co::PROCESS_NAME::WIN32))
        .ok()
        .map(PathBuf::from)
}

#[cfg(not(windows))]
pub fn running() -> Vec<PathBuf> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Ok(mut system) = System::new() else {
        return Vec::new();
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
    );
    system
        .processes()
        .values()
        .filter_map(|process| process.exe().map(Path::to_owned))
        .collect()
}

pub fn known(id: &str) -> Option<&'static Program> {
    PROGRAMS.iter().find(|program| program.id == id)
}

/// Finds a program on this computer, given its ID.
pub fn find(id: &str) -> Option<Found> {
    let program = known(id)?;
    let place = program
        .package
        .filter(|(family, ..)| has_package(family))
        .map(|(family, app, _)| Place::Package(family, app))
        .or_else(|| {
            candidates(program)
                .into_iter()
                .find(|file| file.exists())
                .map(Place::File)
        })?;
    Some(Found {
        id: program.id,
        name: program.name,
        place,
    })
}

fn candidates(program: &Program) -> Vec<PathBuf> {
    let (folders, names): (Vec<PathBuf>, Vec<String>) = if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let folders = local
            .iter()
            .flat_map(|local| [local.join("Programs"), local.clone()])
            .chain(std::env::var_os("ProgramFiles").map(PathBuf::from));
        (folders.collect(), owned(program.windows))
    } else if cfg!(target_os = "macos") {
        let own = hl_engine::home_dir().map(|home| home.join("Applications"));
        let bundles = program.macos.iter().map(|name| format!("{name}.app"));
        (
            [PathBuf::from("/Applications")]
                .into_iter()
                .chain(own)
                .collect(),
            bundles.collect(),
        )
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        (std::env::split_paths(&path).collect(), owned(program.linux))
    };
    names
        .iter()
        .flat_map(|name| folders.iter().map(move |folder| folder.join(name)))
        .collect()
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Whether a folder's name is that of a package, such as `Claude_1.2.0.0_x64__pzs8sxrjxfjjc`.
fn is_package(folder: &str, family: &str) -> bool {
    let folder = folder.to_ascii_lowercase();
    let family = family.to_ascii_lowercase();
    family.split_once('_').is_some_and(|(name, publisher)| {
        folder.split('_').next() == Some(name) && folder.rsplit('_').next() == Some(publisher)
    })
}

#[cfg(windows)]
fn has_package(family: &str) -> bool {
    use winsafe::{HKEY, co};
    /// The packages of this user.
    const PACKAGES: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    let Ok(packages) =
        HKEY::CURRENT_USER.RegOpenKeyEx(Some(PACKAGES), co::REG_OPTION::default(), co::KEY::READ)
    else {
        return false;
    };
    packages
        .RegEnumKeyEx()
        .is_ok_and(|mut names| names.any(|name| name.is_ok_and(|name| is_package(&name, family))))
}

#[cfg(not(windows))]
fn has_package(_: &str) -> bool {
    false
}

/// Whether a file is in a folder. Windows ignores the case of both.
fn inside(file: &Path, folder: &Path) -> bool {
    if cfg!(windows) {
        let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        lower(file).starts_with(lower(folder))
    } else {
        file.starts_with(folder)
    }
}

impl Found {
    /// Whether a process with this executable is the program itself, not one of its helpers.
    pub fn owns(&self, executable: &Path) -> bool {
        let name = |path: Option<&Path>| {
            path.and_then(Path::file_name)
                .map(|name| name.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        let folder = executable.parent();
        match &self.place {
            Place::Package(family, _) => {
                name(folder) == "app" && is_package(&name(folder.and_then(Path::parent)), family)
            }
            Place::File(bundle) if cfg!(target_os = "macos") => {
                inside(executable, &bundle.join("Contents/MacOS"))
            }
            // Some installers keep each version in a folder of its own.
            Place::File(file) if cfg!(windows) => {
                name(Some(executable)) == name(Some(file))
                    && file.parent().is_some_and(|home| inside(executable, home))
            }
            Place::File(file) => name(Some(executable)) == name(Some(file)),
        }
    }

    /// Starts the program, or brings it up if it is open.
    pub fn start(&self) -> Result<(), String> {
        let command = match &self.place {
            // With Explorer's help it does not become a child of this program, whose
            // environment and rights it must not get.
            Place::Package(family, app) => {
                let mut command = std::process::Command::new("explorer.exe");
                command.arg(format!(r"shell:AppsFolder\{family}!{app}"));
                command
            }
            Place::File(file) if cfg!(windows) => {
                let mut command = std::process::Command::new("explorer.exe");
                command.arg(file.to_string_lossy().replace('/', r"\"));
                command
            }
            Place::File(bundle) if cfg!(target_os = "macos") => {
                let mut command = std::process::Command::new("open");
                command.arg(bundle);
                command
            }
            Place::File(file) => std::process::Command::new(file),
        };
        self.run(command)
    }

    fn run(&self, mut command: std::process::Command) -> Result<(), String> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("{} did not start: {error}", self.name))?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    /// VS Code's command-line program. The other one ignores `chat`.
    fn code(&self) -> Option<PathBuf> {
        let Place::File(file) = &self.place else {
            return None;
        };
        let program = if cfg!(windows) {
            file.parent()?.join("bin/code.cmd")
        } else if cfg!(target_os = "macos") {
            file.join("Contents/Resources/app/bin/code")
        } else {
            file.clone()
        };
        program.is_file().then_some(program)
    }

    /// Whether it can be asked for a new thread.
    pub fn starts(&self) -> bool {
        match known(self.id).and_then(|program| program.new) {
            Some(New::Link(..)) => true,
            Some(New::CodeChat) => self.code().is_some(),
            None => false,
        }
    }

    /// Asks it for a new thread, in a folder if it can be told one. Starts it if it isn't open.
    /// Nothing is sent: the user writes the first message there.
    pub fn new_thread(&self, folder: Option<&str>) -> Result<(), String> {
        match known(self.id).and_then(|program| program.new) {
            Some(New::Link(link, parameter)) => {
                self.follow(&with_folder(link, parameter.zip(folder))?)
            }
            Some(New::CodeChat) => {
                let program = self.code().ok_or("VS Code's `code` command is missing.")?;
                self.run(code_chat(&program, folder))
            }
            None => Err(format!("{} can't be asked for a new thread.", self.name)),
        }
    }

    /// Whether it can be asked for one of its threads.
    pub fn has_threads(&self) -> bool {
        known(self.id).is_some_and(|program| program.threads.is_some())
    }

    /// Opens one of its threads, if it has links to them.
    pub fn open_thread(&self, thread: &str) -> Result<(), String> {
        let link = known(self.id).and_then(|program| program.threads);
        self.follow(&link.map_or_else(
            || Err(format!("{} can't be asked for a thread.", self.name)),
            |link| thread_link(link, thread),
        )?)
    }

    /// Opens a link to it, the way the system does for a click.
    fn follow(&self, link: &Url) -> Result<(), String> {
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("rundll32");
            command.arg("url.dll,FileProtocolHandler");
            command
        } else if cfg!(target_os = "macos") {
            std::process::Command::new("open")
        } else {
            std::process::Command::new("xdg-open")
        };
        command.arg(link.as_str());
        self.run(command)
    }
}

/// `code chat` works in the folder that it is started in, unless it is told to reuse a window.
fn code_chat(program: &Path, folder: Option<&str>) -> std::process::Command {
    let mut command = hl_engine::process::blocking_command(program);
    command.arg("chat");
    if let Some(folder) = folder {
        command.current_dir(folder);
    } else {
        command.arg("--reuse-window");
    }
    command
}

fn with_folder(link: &str, folder: Option<(&str, &str)>) -> Result<Url, String> {
    let mut link = Url::parse(link).map_err(|error| error.to_string())?;
    if let Some((name, folder)) = folder {
        link.query_pairs_mut().append_pair(name, folder);
        // Not every program reads a plus sign as a space.
        let query = link.query().map(|query| query.replace('+', "%20"));
        link.set_query(query.as_deref());
    }
    Ok(link)
}

fn thread_link(link: &str, thread: &str) -> Result<Url, String> {
    // It comes from the interface, and must not lead to another part of the program.
    let valid = thread.len() > 8 && thread.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !valid {
        return Err("This is not a thread.".into());
    }
    Url::parse(&format!("{link}{thread}")).map_err(|error| error.to_string())
}

#[cfg(test)]
impl Found {
    pub fn fake(id: &str, file: &str) -> Self {
        let program = known(id).unwrap();
        Self {
            id: program.id,
            name: program.name,
            place: Place::File(file.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_programs_for_threads_with_their_own_links() {
        let link = |folder| {
            with_folder("codex://threads/new", folder)
                .unwrap()
                .to_string()
        };
        assert_eq!(link(None), "codex://threads/new");
        assert_eq!(
            link(Some(("path", r"C:\My work\a+b&c"))),
            "codex://threads/new?path=C%3A%5CMy%20work%5Ca%2Bb%26c"
        );
        let id = "01a2a673-2697-7000-8000-000000000000";
        let open = |thread| thread_link("codex://threads/", thread);
        assert_eq!(open(id).unwrap().as_str(), format!("codex://threads/{id}"));
        for other in ["", "new?prompt=x", "../settings/x", "deadbeef/..", "abc"] {
            assert!(open(other).is_err(), "{other}");
        }
    }

    #[test]
    fn asks_vs_code_for_a_thread_in_the_folder() {
        let ask = |folder| {
            let command = code_chat(Path::new("code"), folder);
            let args: Vec<_> = command.get_args().map(ToOwned::to_owned).collect();
            (args, command.get_current_dir().map(Path::to_owned))
        };
        assert_eq!(
            ask(Some("/my work")),
            (vec!["chat".into()], Some("/my work".into()))
        );
        assert_eq!(
            ask(None),
            (vec!["chat".into(), "--reuse-window".into()], None)
        );
    }

    #[test]
    fn only_some_programs_can_be_asked() {
        let starts = |id| Found::fake(id, "/apps/x").starts();
        assert!(starts("codex") && starts("claude") && starts("zed"));
        // This one has no `code` command beside it.
        assert!(!starts("vscode"));
        assert!(!starts("cursor") && !starts("devin"));
        let threads = |id| Found::fake(id, "/apps/x").has_threads();
        assert!(threads("codex") && !threads("claude"));
        let cursor = Found::fake("cursor", "/apps/x");
        assert!(cursor.new_thread(None).is_err());
        assert!(cursor.open_thread("01a2a673-2697").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn knows_a_program_by_where_it_is() {
        let packaged = |id| {
            let program = known(id).unwrap();
            let (family, app, _) = program.package.unwrap();
            Found {
                id: program.id,
                name: program.name,
                place: Place::Package(family, app),
            }
        };
        let codex = packaged("codex");
        let folder = r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1218.6710.0_x64__2p2nqsd0c76g0";
        let owns = |found: &Found, file: &str| found.owns(Path::new(file));
        assert!(owns(&codex, &format!(r"{folder}\app\ChatGPT.exe")));
        for other in [
            format!(r"{folder}\app\resources\codex.exe"),
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT_1.0.0.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe".into(),
            r"C:\Program Files\WindowsApps\OpenAI.Codex_1.0.0.0_x64__0000000000000\app\ChatGPT.exe".into(),
            r"C:\Tools\ChatGPT.exe".into(),
        ] {
            assert!(!owns(&codex, &other), "{other}");
        }
        assert!(!owns(
            &packaged("claude"),
            r"C:\npm\node_modules\@anthropic-ai\claude-code\bin\claude.exe"
        ));

        let claude = Found::fake("claude", r"C:\Local\AnthropicClaude/claude.exe");
        assert!(owns(
            &claude,
            r"c:\local\AnthropicClaude\app-1.2.3\claude.exe"
        ));
        let code = Found::fake("vscode", r"C:\Programs\Microsoft VS Code\Code.exe");
        assert!(owns(&code, r"C:\Programs\Microsoft VS Code\Code.exe"));
        assert!(!owns(
            &code,
            r"C:\Programs\Microsoft VS Code Insiders\Code.exe"
        ));
        assert!(!owns(&code, r"C:\Programs\Microsoft VS Code\bin\pet.exe"));
    }

    #[cfg(windows)]
    #[test]
    fn looks_only_at_processes_that_matter() {
        for name in ["ChatGPT.exe", "Code.exe", "Orca.exe", "T3 Code (Beta).exe"] {
            assert!(matters(name), "{name}");
        }
        assert!(!matters("svchost.exe"));
        let own = std::env::current_exe().unwrap();
        assert_eq!(executable(std::process::id()), Some(own));
    }
}
