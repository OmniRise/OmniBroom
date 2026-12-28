//! Arrow-key list picker shared by `undo` and the interactive menu. Plain
//! redraws, no screen-scraping: print, erase below, print again.

use std::io::IsTerminal;
use std::io::Write;

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

/// Interactive selection from `items` (indices 0..n). Returns the chosen
/// index, or None on quit (q, Esc, Ctrl-C). Requires a tty stdin: callers
/// must fall back to a plain printed list otherwise.
pub fn pick(items: &[String], header: &str, hint: &str) -> Result<Option<usize>> {
    if !std::io::stdin().is_terminal() || items.is_empty() {
        return Ok(None);
    }
    enable_raw_mode()?;
    let choice = pick_loop(items, header, hint);
    disable_raw_mode()?;
    println!();
    choice
}

fn pick_loop(items: &[String], header: &str, hint: &str) -> Result<Option<usize>> {
    let mut stdout = std::io::stdout();
    let mut sel = 0usize;
    draw(&mut stdout, items, header, hint, sel)?;
    loop {
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Char('q') | KeyCode::Esc | KeyCode::Char('c')
                    if key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    // The Ctrl-C arm only fires for the chord; bare 'c' is
                    // ignored so mid-word typing never quits.
                    erase_below(&mut stdout)?;
                    return Ok(None);
                }
                KeyCode::Esc => {
                    erase_below(&mut stdout)?;
                    return Ok(None);
                }
                KeyCode::Char('q') => {
                    erase_below(&mut stdout)?;
                    return Ok(None);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    sel = (sel + 1).min(items.len() - 1);
                    draw(&mut stdout, items, header, hint, sel)?;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    sel = sel.saturating_sub(1);
                    draw(&mut stdout, items, header, hint, sel)?;
                }
                KeyCode::Enter => {
                    erase_below(&mut stdout)?;
                    return Ok(Some(sel));
                }
                _ => {}
            },
            // Resize falls through: the loop redraws from the top.
            crossterm::event::Event::Resize(_, _) => {
                draw(&mut stdout, items, header, hint, sel)?;
            }
            _ => {}
        }
    }
}

/// Repaint the list: cursor to column 0, erase everything below, print.
/// Raw mode has no `\n` -> `\r\n` translation, so newlines are explicit
/// `\r\n`; a bare `\n` would keep the column and staircase the rows.
fn draw(
    stdout: &mut impl Write,
    items: &[String],
    header: &str,
    hint: &str,
    sel: usize,
) -> Result<()> {
    write!(stdout, "\r\x1b[J")?;
    write!(stdout, "{header}\r\n")?;
    for (i, item) in items.iter().enumerate() {
        if i == sel {
            write!(stdout, "\x1b[7m > {item}\x1b[0m\r\n")?;
        } else {
            write!(stdout, "   {item}\r\n")?;
        }
    }
    write!(stdout, "\x1b[2m{hint}\x1b[0m")?;
    stdout.flush()?;
    Ok(())
}

/// Erase the picker from the screen so results print in its place.
fn erase_below(stdout: &mut impl Write) -> Result<()> {
    write!(stdout, "\r\x1b[J")?;
    stdout.flush()?;
    Ok(())
}
