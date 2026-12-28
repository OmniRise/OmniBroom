//! `omnibroom interactive`: an arrow-key menu over the same engines the
//! flags drive. The menu is a surface, not a new brain: every action calls
//! the exact code path the equivalent flags call, so the two can never drift.
//!
//! Terminal handling is deliberately small: raw mode + alternate screen via
//! crossterm, plain redraws. No TUI framework. broom-core stays untouched.

use std::path::PathBuf;

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

use crate::args::{ScanArgs, SweepArgs};
use crate::commands;
use crate::output;

const MENU: [&str; 6] = [
    "Scan a path",
    "Sweep (dry run unless you confirm)",
    "Why? explain one path",
    "Undo: restore a past sweep",
    "Rule packs: the 16 rules",
    "Quit",
];

/// Restores the terminal (cooked mode, main screen) on every exit path,
/// including panics and Ctrl-C inside the menu.
struct TerminalGuard;

impl TerminalGuard {
    fn new() -> Result<Self> {
        enable_raw_mode()?;
        crossterm::execute!(std::io::stdout(), EnterAlternateScreen)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = crossterm::execute!(std::io::stdout(), LeaveAlternateScreen);
    }
}

fn to_normal_screen() {
    let _ = disable_raw_mode();
    let _ = crossterm::execute!(std::io::stdout(), LeaveAlternateScreen);
}

fn to_menu_screen() -> Result<()> {
    enable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), EnterAlternateScreen)?;
    Ok(())
}

pub fn run() -> Result<()> {
    let _guard = TerminalGuard::new()?;
    let mut sel = 0usize;
    loop {
        draw_menu(sel)?;
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    anyhow::bail!("interrupted");
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Down | KeyCode::Char('j') => sel = (sel + 1).min(MENU.len() - 1),
                    KeyCode::Up | KeyCode::Char('k') => sel = sel.saturating_sub(1),
                    KeyCode::Enter => {
                        to_normal_screen();
                        let result = run_action(sel);
                        if let Err(err) = result {
                            println!("\x1b[2merror: {err}\x1b[0m");
                            pause()?;
                        }
                        to_menu_screen()?;
                    }
                    _ => {}
                }
            }
            // Resize falls through: the loop redraws from the top.
            Event::Resize(_, _) => {}
            _ => {}
        }
    }
}

/// Menu redraw inside the alternate screen. Raw mode disables the
/// terminal's `\n` -> `\r\n` translation, so every newline must be a
/// explicit `\r\n`: a bare `\n` keeps the cursor column and staircases
/// every line after the first.
fn draw_menu(sel: usize) -> Result<()> {
    let mut out = String::new();
    out.push_str("\x1b[H\x1b[2J");
    out.push_str("\x1b[1mOmniBroom\x1b[0m \x1b[2m- know what is safe to delete.\x1b[0m\r\n\r\n");
    for (i, item) in MENU.iter().enumerate() {
        if i == sel {
            out.push_str(&format!("\x1b[7m > {item}\x1b[0m\r\n"));
        } else {
            out.push_str(&format!("   {item}\r\n"));
        }
    }
    out.push_str("\r\n\x1b[2m↑/↓ move · Enter select · q quit\x1b[0m");
    print!("{out}");
    use std::io::Write;
    std::io::stdout().flush()?;
    Ok(())
}

/// Show a full-screen action result, then wait for Enter to return.
fn pause() -> Result<()> {
    println!();
    print!("\x1b[2mPress Enter to return to the menu...\x1b[0m");
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(())
}

/// Path prompt on the normal screen. Empty input = home directory.
fn prompt_path(what: &str) -> Result<PathBuf> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    print!("{what} (default {}): ", home.display());
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let trimmed = line.trim();
    Ok(if trimmed.is_empty() {
        home
    } else {
        PathBuf::from(trimmed)
    })
}

fn run_action(sel: usize) -> Result<()> {
    match sel {
        0 => action_scan(),
        1 => action_sweep(),
        2 => action_why(),
        3 => commands::undo::run(),
        4 => action_rules(),
        _ => Ok(()),
    }
}

fn action_scan() -> Result<()> {
    let path = prompt_path("Path to scan")?;
    let args = ScanArgs {
        paths: vec![path],
        json: false,
        no_facts: false,
        max_depth: None,
        top: None,
        all: false,
        sort: Default::default(),
        group_by: None,
    };
    commands::scan::run(args)?;
    pause()
}

fn action_sweep() -> Result<()> {
    let path = prompt_path("Path to sweep")?;
    println!("\x1b[2mSweep is a dry run unless you type y at the confirm.\x1b[0m");
    let args = SweepArgs {
        paths: vec![path],
        yes: false,
        no_facts: false,
        max_depth: None,
        top: None,
        all: false,
    };
    commands::sweep::run(args.clone())?;
    // The dry run just printed; offer the stage step explicitly so the
    // menu keeps the two-step confirm visible.
    print!("Stage these findings for undo? [y/N] ");
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let confirmed = matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    if confirmed {
        commands::sweep::run(SweepArgs {
            yes: true,
            ..args.clone()
        })?;
    }
    pause()
}

fn action_why() -> Result<()> {
    let path = prompt_path("Path to explain")?;
    commands::why::run(path)?;
    pause()
}

fn action_rules() -> Result<()> {
    let registry = broom_rules::builtin_registry()
        .map_err(|e| anyhow::anyhow!("built-in rule packs failed to compile: {e}"))?;
    println!(
        "\x1b[1mRule packs\x1b[0m \x1b[2m- {} rules in {} packs, compiled at startup\x1b[0m\n",
        registry.rule_count(),
        registry.pack_ids().len()
    );
    let color = output::colors_enabled();
    for (pack, id, verdict, reason) in registry.rule_overview() {
        let dot = match verdict {
            broom_core::Verdict::Safe => "\x1b[38;2;61;150;116m● safe\x1b[0m",
            broom_core::Verdict::Risky => "\x1b[38;2;182;123;40m● risky\x1b[0m",
            broom_core::Verdict::Never => "\x1b[38;2;195;77;80m● never\x1b[0m",
        };
        let _ = color; // verdict glyphs carry the meaning even without color
        println!("  {dot}  \x1b[1m{id}\x1b[0m \x1b[2m[{pack}]\x1b[0m");
        println!("      \x1b[2m{reason}\x1b[0m");
    }
    pause()
}
