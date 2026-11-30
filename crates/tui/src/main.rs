use clap::{Parser, Subcommand, ValueEnum};
use color_eyre::{
    Result,
    eyre::{bail, eyre},
};
use hl_core::AccountSlot;
use hl_engine::accounts;
use hl_engine::fake::{self, FakeOptions};
use hl_engine::live::{self, LiveOptions};
use hyperlattice::paths::{Launch, Paths, launch_dir};
use hyperlattice::runtime;
use std::io::{IsTerminal, stdin, stdout};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum EngineKind {
    #[value(alias = "live-usage")]
    Live,
    Fake,
}

#[derive(Debug, Parser)]
#[command(
    name = "hyperlattice",
    version,
    about = "Interactive terminal for coding agents"
)]
struct Args {
    #[arg(long, value_enum, default_value_t = EngineKind::Live)]
    engine: EngineKind,
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    #[command(about = "Connect a usage account in your browser")]
    Login {
        #[arg(value_parser = parse_slot)]
        account: AccountSlot,
    },
}

fn parse_slot(value: &str) -> Result<AccountSlot, &'static str> {
    AccountSlot::ALL
        .into_iter()
        .find(|slot| slot.slug() == value)
        .ok_or("choose codex-main, codex-alt, devin-main, or devin-alt")
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    let args = Args::parse();
    let adopt_defaults = args.data_dir.is_none();
    if let Some(CliCommand::Login { account }) = args.command {
        let paths = Paths::resolve(args.config_dir, args.data_dir)?;
        println!(
            "Complete sign-in for {} {} in your browser.",
            account.provider().name(),
            account.label()
        );
        let profiles = accounts::Profiles::load(paths.data.clone(), adopt_defaults);
        let link: accounts::Link = Box::new(|url| {
            println!(
                "If the browser did not open, or opened the wrong account, use this link:\n{url}\n"
            );
        });
        accounts::sign_in(&profiles, account, link)
            .await
            .map_err(|message| eyre!(message))?;
        println!("Connected. Open Hyperlattice or refresh usage with R.");
        return Ok(());
    }
    if !stdin().is_terminal() || !stdout().is_terminal() {
        bail!("Hyperlattice requires an interactive terminal. Run it directly from your shell.");
    }
    let paths = Paths::resolve(args.config_dir, args.data_dir)?;
    let (log_writer, _log_guard) = tracing_appender::non_blocking(
        tracing_appender::rolling::never(&paths.data, "hyperlattice.log"),
    );
    tracing_subscriber::fmt()
        .with_writer(log_writer)
        .with_ansi(false)
        .init();
    runtime::install_panic_hook();

    let launch = launch_dir(std::env::current_dir().ok());
    if let Launch::Home {
        home: Some(home), ..
    } = &launch
    {
        std::env::set_current_dir(home)?;
    }
    let workspace = launch.dir().map(PathBuf::from);
    let (engine, live) = match args.engine {
        EngineKind::Live => (
            live::spawn(LiveOptions {
                data: paths.data.clone(),
                adopt: adopt_defaults,
                workspace,
            }),
            true,
        ),
        EngineKind::Fake => (
            fake::spawn(FakeOptions {
                fixture_root: workspace,
                ..FakeOptions::default()
            }),
            false,
        ),
    };
    runtime::run(engine, paths, live, launch).await
}
