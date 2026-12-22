fn main() {
    // Naming the commands lets the capabilities decide which page may call which one.
    const COMMANDS: &[&str] = &["open_workspace", "open_link", "take_link", "links"];
    let manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("cannot build the app's resources");
}
