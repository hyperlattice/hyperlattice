//! Other systems don't let a program place the windows of another one.

use crate::apps::Area;
use hl_daemon::programs::Found;
use tauri::WebviewWindow;

pub const AVAILABLE: bool = false;

pub enum Release {
    Behind,
    Front,
}

pub fn find(_: &Found) -> Option<isize> {
    None
}

pub fn attach(_: &WebviewWindow) -> tauri::Result<()> {
    Ok(())
}

pub fn dock(_: &Found, _: isize, _: Option<Area>) -> Result<(), String> {
    Err("Windows can't be shown here.".into())
}

pub fn place(_: &str, _: Option<Area>) -> Result<bool, String> {
    Ok(false)
}

pub fn docked() -> Vec<String> {
    Vec::new()
}

pub fn release(_: &str, _: Release) -> bool {
    false
}

pub fn hide_all() {}

pub fn release_all() {}
