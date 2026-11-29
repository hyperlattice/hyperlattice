use std::io;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Paths {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl Paths {
    pub fn resolve(config: Option<PathBuf>, data: Option<PathBuf>) -> io::Result<Self> {
        let paths = Self {
            config: config
                .or_else(|| base("XDG_CONFIG_HOME", ".config"))
                .ok_or_else(no_home)?,
            data: data
                .or_else(|| base("XDG_DATA_HOME", ".local/share"))
                .ok_or_else(no_home)?,
        };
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
