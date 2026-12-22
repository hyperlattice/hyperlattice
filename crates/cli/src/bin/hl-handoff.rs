use clap::Parser;
use eyre::Result;

// Compile these small modules directly instead of linking the interactive TUI
// crate. This keeps the automation-oriented binary fast to start and small in memory.
#[path = "../handoff_cli.rs"]
mod handoff_cli;
#[allow(dead_code)]
#[path = "../paths.rs"]
mod paths;

use handoff_cli::HandoffCommand;
use paths::Paths;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "hl-handoff",
    version,
    about = "Create, transfer, inspect, and restore session handoff packages"
)]
struct Args {
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Use one absolute folder for config and data"
    )]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: HandoffCommand,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let paths = Paths::resolve(args.config_dir, args.data_dir, args.home)?;
    handoff_cli::run(&paths, args.command)
}
