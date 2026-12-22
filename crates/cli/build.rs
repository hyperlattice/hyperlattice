fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").ok().as_deref() == Some("msvc") {
        // The generated clap command is large enough to overflow the default
        // 1 MiB Windows main thread while parsing help and completions.
        println!("cargo:rustc-link-arg=/STACK:16777216");
    }
}
