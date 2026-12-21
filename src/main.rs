//! mcctl-rs — fast Rust/ratatui TUI for the Minecraft server manager.
mod agents;
mod app;
mod backups;
mod config;
mod core;
mod crash;
mod dialog;
mod icons;
mod import;
mod install;
mod mods;
mod monitoring;
mod schedule;
mod server_update;
mod themes;
mod update;
mod world;

use config::Config;
use crossterm::cursor::Show;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io::stdout;

struct TerminalGuard;
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, DisableMouseCapture, Show);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("mcctl-rs {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "mcctl-rs — clickable Minecraft server manager TUI\n\n\
                  Usage: mcctl-rs [--version] [--help]\n\n\
                  Keys: 1-9/0/s views, Ctrl+T theme, Ctrl+S save, Ctrl+C quit.\n\
                  Uses ~/.config/mcctl/config.json (shared with the Python CLI)."
        );
        return Ok(());
    }

    enable_raw_mode()?;
    let mut out = stdout();
    if let Err(e) = execute!(out, EnterAlternateScreen, EnableMouseCapture) {
        let _ = disable_raw_mode();
        return Err(e.into());
    }
    // Restores the terminal on normal exit and on early `?` returns.
    let _guard = TerminalGuard;
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, DisableMouseCapture, Show);
        default_hook(info);
    }));
    let backend = CrosstermBackend::new(out);
    // Avoid Terminal::clear() here: ratatui 0.30 queries the cursor position,
    // which can time out in some terminals/PTYs. The first draw fills the screen.
    let terminal = Terminal::new(backend)?;

    let cfg = Config::load();
    let app = app::App::new(cfg);
    let result = app::run(app, terminal);
    // `_guard` performs the terminal cleanup as it drops.
    result?;
    Ok(())
}
