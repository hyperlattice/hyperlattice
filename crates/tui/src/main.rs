use clap::{Parser, ValueEnum};
use color_eyre::Result;
use hl_engine::fake::{self, FakeOptions};
use hyperlattice::paths::Paths;
use hyperlattice::runtime;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum EngineKind {
    Fake,
}

#[derive(Debug, Parser)]
#[command(
    name = "hyperlattice",
    version,
    about = "Run Codex, Claude Code and Devin from one terminal window"
)]
struct Args {
    #[arg(long, value_enum, default_value_t = EngineKind::Fake)]
    engine: EngineKind,
    #[arg(long)]
    config_dir: Option<PathBuf>,
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    let args = Args::parse();
    let paths = Paths::resolve(args.config_dir, args.data_dir)?;
    let (log_writer, _log_guard) = tracing_appender::non_blocking(
        tracing_appender::rolling::never(&paths.data, "hyperlattice.log"),
    );
    tracing_subscriber::fmt()
        .with_writer(log_writer)
        .with_ansi(false)
        .init();
    runtime::install_panic_hook();

    let engine = match args.engine {
        EngineKind::Fake => fake::spawn(FakeOptions {
            fixture_root: Some(std::env::current_dir()?),
            ..FakeOptions::default()
        }),
    };
    runtime::run(engine, paths).await
}
