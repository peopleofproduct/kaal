use clap::Parser;

use kaal::cli::{Cli, Command};
use kaal::commands;

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        None | Some(Command::Ui) => commands::open().and_then(|(_r, sh)| {
            // Ctrl+C inside the TUI is handled as a key event.
            kaal::tui::run(&sh)
        }),
        Some(Command::Watch) => {
            let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = shutdown.clone();
            ctrlc::set_handler(move || flag.store(true, std::sync::atomic::Ordering::SeqCst))
                .expect("failed to set Ctrl+C handler");
            commands::open()
                .and_then(|(_r, sh)| kaal::watcher::Watcher::new().run(&sh, shutdown))
        }
        Some(Command::Rewind(args)) => commands::rewind(&args),
        Some(Command::Handoff { to, clipboard }) => commands::handoff_cmd(&to, clipboard),
        Some(Command::Blame { file }) => commands::blame_cmd(&file),
        Some(Command::Gc { keep_days }) => commands::gc_cmd(keep_days),
        Some(Command::Run { cmd }) => commands::run_cmd(&cmd).map(|code| {
            if code != 0 {
                std::process::exit(code);
            }
        }),
    };

    if let Err(e) = result {
        eprintln!("kaal: error: {e}");
        std::process::exit(1);
    }
}
