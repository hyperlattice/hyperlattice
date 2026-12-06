use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl Paths {
    pub fn select(
        config: Option<PathBuf>,
        data: Option<PathBuf>,
        home: Option<PathBuf>,
    ) -> io::Result<Self> {
        if let Some(home) = &home
            && !home.is_absolute()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--home must be an absolute path",
            ));
        }
        let config_env = if config.is_none() {
            env_path("HYPERLATTICE_CONFIG_DIR")?
        } else {
            None
        };
        let data_env = if data.is_none() {
            env_path("HYPERLATTICE_DATA_DIR")?
        } else {
            None
        };
        let needs_home =
            (config.is_none() && config_env.is_none()) || (data.is_none() && data_env.is_none());
        let home = if needs_home {
            match home {
                Some(home) => Some(home),
                None => env_path("HYPERLATTICE_HOME")?,
            }
        } else {
            None
        };
        let paths = Self {
            config: choose(
                config,
                config_env,
                home.clone(),
                base("XDG_CONFIG_HOME", ".config"),
            )
            .ok_or_else(no_home)?,
            data: choose(data, data_env, home, base("XDG_DATA_HOME", ".local/share"))
                .ok_or_else(no_home)?,
        };
        Ok(paths)
    }

    pub fn resolve(
        config: Option<PathBuf>,
        data: Option<PathBuf>,
        home: Option<PathBuf>,
    ) -> io::Result<Self> {
        let paths = Self::select(config, data, home)?;
        std::fs::create_dir_all(&paths.config)?;
        std::fs::create_dir_all(&paths.data)?;
        Ok(paths)
    }

    pub fn keybindings(&self) -> PathBuf {
        self.config.join("keybindings.toml")
    }

    pub fn prefs(&self) -> PathBuf {
        self.data.join("prefs.toml")
    }

    pub fn prompt_history(&self) -> PathBuf {
        self.data.join("prompt-history.jsonl")
    }
}

pub fn is_system_dir(path: &Path) -> bool {
    if path.parent().is_none() {
        return true;
    }
    let roots: Vec<PathBuf> = if cfg!(windows) {
        [
            "SystemRoot",
            "windir",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect()
    } else {
        [
            "/bin", "/sbin", "/usr", "/etc", "/System", "/Library", "/proc", "/dev",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    };
    let lower = |path: &Path| path.to_string_lossy().to_lowercase().replace('/', "\\");
    let path = lower(path);
    roots.iter().map(|root| lower(root)).any(|root| {
        !root.is_empty()
            && (path == root || path.starts_with(&format!("{}\\", root.trim_end_matches('\\'))))
    })
}

pub fn launch_dir(cwd: Option<PathBuf>) -> Launch {
    match cwd {
        Some(cwd) if cwd.is_dir() && !is_system_dir(&cwd) => Launch::Workspace(cwd),
        rejected => Launch::Home {
            rejected,
            home: dirs::home_dir(),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    Workspace(PathBuf),
    Home {
        rejected: Option<PathBuf>,
        home: Option<PathBuf>,
    },
}

impl Launch {
    pub fn dir(&self) -> Option<&Path> {
        match self {
            Self::Workspace(dir) => Some(dir),
            Self::Home { home, .. } => home.as_deref(),
        }
    }
}

pub fn display(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(home) = dirs::home_dir() {
        let home = home.to_string_lossy();
        if let (Some(head), Some(rest)) = (text.get(..home.len()), text.get(home.len()..))
            && head.eq_ignore_ascii_case(&home)
            && rest.chars().next().is_none_or(|c| c == '\\' || c == '/')
        {
            return format!("~{rest}");
        }
    }
    text.into_owned()
}

fn choose(
    explicit: Option<PathBuf>,
    environment: Option<PathBuf>,
    home: Option<PathBuf>,
    default: Option<PathBuf>,
) -> Option<PathBuf> {
    explicit.or(environment).or(home).or(default)
}

fn env_path(name: &str) -> io::Result<Option<PathBuf>> {
    let Some(path) = std::env::var_os(name).map(PathBuf::from) else {
        return Ok(None);
    };
    if path.is_absolute() {
        Ok(Some(path))
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must be an absolute path"),
        ))
    }
}

fn base(xdg_variable: &str, home_relative: &str) -> Option<PathBuf> {
    let root = if cfg!(windows) {
        dirs::data_dir()
    } else {
        std::env::var_os(xdg_variable)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| dirs::home_dir().map(|home| home.join(home_relative)))
    };
    root.map(|root| root.join("hyperlattice"))
}

fn no_home() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "cannot find a home directory. Pass --config-dir and --data-dir.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_directory_is_never_the_workspace() {
        let system = if cfg!(windows) {
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32")
        } else {
            PathBuf::from("/usr/bin")
        };
        assert!(is_system_dir(&system));
        assert!(matches!(
            launch_dir(Some(system.clone())),
            Launch::Home { rejected: Some(path), .. } if path == system
        ));
        let root = system.ancestors().last().unwrap().to_owned();
        assert!(is_system_dir(&root));
        let project = tempfile::tempdir().unwrap();
        assert_eq!(
            launch_dir(Some(project.path().to_owned())),
            Launch::Workspace(project.path().to_owned())
        );
    }

    #[test]
    fn path_overrides_keep_their_precedence() {
        let explicit = PathBuf::from("/explicit");
        let environment = PathBuf::from("/environment");
        let home = PathBuf::from("/home");
        let default = PathBuf::from("/default");
        assert_eq!(
            choose(
                Some(explicit.clone()),
                Some(environment.clone()),
                Some(home.clone()),
                Some(default.clone())
            ),
            Some(explicit)
        );
        assert_eq!(
            choose(
                None,
                Some(environment.clone()),
                Some(home.clone()),
                Some(default.clone())
            ),
            Some(environment)
        );
        assert_eq!(
            choose(None, None, Some(home.clone()), Some(default.clone())),
            Some(home)
        );
        assert_eq!(
            choose(None, None, None, Some(default.clone())),
            Some(default)
        );
    }

    #[test]
    fn paths_under_home_start_with_a_tilde() {
        let home = dirs::home_dir().unwrap();
        let shown = display(&home.join("code").join("api"));
        assert!(shown.starts_with('~') && shown.ends_with("api"));
        assert_eq!(display(&home), "~");
    }
}
