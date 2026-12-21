use std::path::Path;

fn main() {
    // The shell embeds the built frontend. A placeholder lets the workspace compile before
    // anyone has run `npm run build`.
    let page = Path::new("../dist/index.html");
    if !page.exists() {
        std::fs::create_dir_all("../dist").expect("cannot create apps/desktop/dist");
        std::fs::write(page, "Run `npm run build` in apps/desktop first.")
            .expect("cannot write apps/desktop/dist/index.html");
    }
    tauri_build::build();
}
