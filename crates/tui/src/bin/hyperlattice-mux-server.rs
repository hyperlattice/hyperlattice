use std::path::PathBuf;

#[tokio::main(flavor = "current_thread")]
async fn main() -> eyre::Result<()> {
    let mut root = None::<PathBuf>;
    let mut scrollback = hl_mux::model::DEFAULT_SCROLLBACK;
    let mut listen = hl_mux::server::ListenOptions::default();
    let mut event_journal = hl_mux::journal::EventJournalOptions::default();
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
        } else if arg == "--host" {
            if let Some(value) = args.next() {
                listen.host = value
                    .to_string_lossy()
                    .parse()
                    .map_err(|_| eyre::eyre!("invalid --host"))?;
            }
        } else if arg == "--port" {
            if let Some(value) = args.next() {
                listen.port = value
                    .to_string_lossy()
                    .parse()
                    .map_err(|_| eyre::eyre!("invalid --port"))?;
            }
        } else if arg == "--event-journal-events" {
            if let Some(value) = args.next() {
                event_journal.capacity_events =
                    hl_mux::journal::parse_nonzero_usize(&value.to_string_lossy())
                        .map_err(|error| eyre::eyre!(error))?;
            }
        } else if arg == "--event-journal-bytes" {
            if let Some(value) = args.next() {
                event_journal.capacity_bytes =
                    hl_mux::journal::parse_byte_size(&value.to_string_lossy())
                        .map_err(|error| eyre::eyre!(error))?;
            }
        } else {
            return Err(eyre::eyre!(
                "unknown mux server argument: {}",
                arg.to_string_lossy()
            ));
        }
    }
    let root = root.ok_or_else(|| eyre::eyre!("missing --root"))?;
    hl_mux::server::run_server_with_event_journal(root, scrollback, listen, event_journal).await
}
