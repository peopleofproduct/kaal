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
        Some(Command::Watch { test_cmd, all_worktrees, daemon, stop }) => {
            if stop {
                commands::stop_cmd()
            } else if daemon {
                commands::daemon_cmd(test_cmd, all_worktrees)
            } else {
            let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = shutdown.clone();
            ctrlc::set_handler(move || flag.store(true, std::sync::atomic::Ordering::SeqCst))
                .expect("failed to set Ctrl+C handler");
            commands::open().and_then(|(_r, sh)| {
                let shadows = if all_worktrees {
                    commands::open_worktrees()?
                } else {
                    vec![sh]
                };
                let w = kaal::watcher::Watcher::new();
                let w = match test_cmd {
                    Some(c) => w.with_test_cmd(c),
                    None => w,
                };
                w.run(&shadows, shutdown)
            })
            }
        }
        Some(Command::Status) => commands::status_cmd(),
        Some(Command::Rewind(args)) => commands::rewind(&args),
        Some(Command::Handoff { to, clipboard, transcripts }) => {
            commands::handoff_cmd(&to, clipboard, transcripts)
        }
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
