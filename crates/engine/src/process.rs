use std::ffi::OsStr;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut command = tokio::process::Command::new(program);
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        tokio::process::Command::new(program)
    }
}

pub fn blocking_command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new(program);
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new(program)
    }
}
