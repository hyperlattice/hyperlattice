use std::path::PathBuf;

#[tokio::main(flavor = "current_thread")]
async fn main() -> eyre::Result<()> {
    let mut root = None::<PathBuf>;
    let mut scrollback = hl_mux::model::DEFAULT_SCROLLBACK;
    let mut scrollback_budget = None::<usize>;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--root" {
            root = args.next().map(PathBuf::from);
        } else if arg == "--scrollback" {
            if let Some(value) = args.next() {
                scrollback = value
                    .to_string_lossy()
                    .parse()
                    .map_err(|_| eyre::eyre!("invalid --scrollback"))?;
            }
        } else if arg == "--scrollback-budget" {
            if let Some(value) = args.next() {
                scrollback_budget = Some(
                    value
                        .to_string_lossy()
                        .parse()
                        .map_err(|_| eyre::eyre!("invalid --scrollback-budget"))?,
                );
            }
        } else {
            return Err(eyre::eyre!(
                "unknown mux server argument: {}",
                arg.to_string_lossy()
            ));
        }
    }
    let root = root.ok_or_else(|| eyre::eyre!("missing --root"))?;
    match scrollback_budget {
        Some(budget) => hl_mux::server::run_server_with_budget(root, scrollback, budget).await,
        None => hl_mux::server::run_server(root, scrollback).await,
    }
}
