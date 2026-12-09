//! Small safe wrappers around macOS process-information syscalls.

#![deny(unsafe_code)]

#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod imp {
    use std::ffi::OsStr;
    use std::mem::{MaybeUninit, size_of};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    fn pidinfo<T>(pid: u32, flavor: libc::c_int) -> Option<T> {
        let pid = i32::try_from(pid).ok()?;
        let mut value = MaybeUninit::<T>::uninit();
        let size = size_of::<T>() as libc::c_int;
        // SAFETY: `value` is valid writable storage for `size` bytes, as required
        // by proc_pidinfo. The kernel ABI writes a plain-old-data structure.
        let written =
            unsafe { libc::proc_pidinfo(pid, flavor, 0, value.as_mut_ptr().cast(), size) };
        if written != size {
            return None;
        }
        // SAFETY: proc_pidinfo reported that it initialized the complete structure.
        Some(unsafe { value.assume_init() })
    }

    pub fn process_cwd(pid: u32) -> Option<PathBuf> {
        let info: libc::proc_vnodepathinfo = pidinfo(pid, libc::PROC_PIDVNODEPATHINFO)?;
        let bytes: Vec<u8> = info
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .take_while(|byte| **byte != 0)
            .map(|byte| *byte as u8)
            .collect();
        if bytes.is_empty() || bytes.first() != Some(&b'/') {
            return None;
        }
        Some(PathBuf::from(OsStr::from_bytes(&bytes).to_os_string()))
    }

    pub fn process_rss_bytes(pid: u32) -> Option<u64> {
        let info: libc::proc_taskinfo = pidinfo(pid, libc::PROC_PIDTASKINFO)?;
        Some(info.pti_resident_size)
    }
}

#[cfg(target_os = "macos")]
pub use imp::{process_cwd, process_rss_bytes};

#[cfg(not(target_os = "macos"))]
pub fn process_cwd(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn process_rss_bytes(_pid: u32) -> Option<u64> {
    None
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn current_process_cwd_is_reported() {
        let expected = std::env::current_dir()
            .and_then(|path| path.canonicalize())
            .unwrap();
        assert_eq!(super::process_cwd(std::process::id()), Some(expected));
    }

    #[test]
    fn current_process_rss_is_reported() {
        let direct = super::process_rss_bytes(std::process::id()).unwrap();
        assert!(direct > 0);
        let output = std::process::Command::new("/bin/ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .unwrap();
        let ps = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            * 1024;
        let difference = direct.abs_diff(ps);
        assert!(
            difference <= 1024 * 1024,
            "direct RSS {direct} differs from ps RSS {ps} by {difference}"
        );
    }
}
