//! The coding apps with windows of their own: which are on this computer, and which are open.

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
    }
}

pub const PROGRAMS: &[Program] = &[
    Program {
        package: Some(("Claude_pzs8sxrjxfjjc", "Claude", "claude.exe")),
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
    program(
        "vscode",
        "VS Code",
        &["Microsoft VS Code/Code.exe"],
        &["Visual Studio Code"],
        &["code"],
    ),
    program("zed", "Zed", &["Zed/Zed.exe"], &["Zed"], &["zed"]),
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
        let mut command = match &self.place {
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
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("{} did not start: {error}", self.name))?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }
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
