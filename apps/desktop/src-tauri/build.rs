fn main() {
    // Tauri puts the icon into the program but does not watch it.
    println!("cargo:rerun-if-changed=icons");
    // Naming the commands lets the capabilities decide which page may call which one.
    const COMMANDS: &[&str] = &[
        "open_workspace",
        "open_link",
        "take_link",
        "links",
        "window_control",
        "place_app",
        "open_app",
        "app_action",
        "app_pages",
        "forget_app",
    ];
    let manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("cannot build the app's resources");
}
