//! `omnibroom undo`: list past sweeps, restore one. The command half of the
//! undo rung; the staging itself lives in `crate::staging`.

use anyhow::Result;
use std::io::IsTerminal;

use crate::output;
use crate::picker;
use crate::staging;

pub fn run() -> Result<()> {
    // Retention holds without a scheduler: expired sweeps go first.
    let (purged, purged_bytes) = staging::prune_expired()?;
    if purged > 0 {
        println!(
            "Purged {purged} expired sweep(s) past the 7-day retention window ({}).",
            output::format_size(purged_bytes)
        );
    }

    let sweeps = staging::list();
    if sweeps.is_empty() {
        println!("Nothing staged: no sweeps in the last 7 days.");
        println!("`omnibroom sweep --yes` stages findings here instead of deleting them.");
        return Ok(());
    }

    if !std::io::stdin().is_terminal() {
        // Piped or scripted: print the list, restore nothing.
        println!("Staged sweeps (newest first):");
        for (_, manifest) in &sweeps {
            println!("  {}  {}", manifest.summary_line(), roots_line(manifest));
        }
        println!("Run `omnibroom undo` in a terminal to pick one and restore it.");
        return Ok(());
    }

    let items: Vec<String> = sweeps
        .iter()
        .map(|(_, m)| format!("{}  {}", m.summary_line(), roots_line(m)))
        .collect();
    let header = "Staged sweeps - Enter restores, q cancels:";
    let Some(choice) = picker::pick(&items, header, "↑/↓ move · Enter restore · q cancel")?
    else {
        println!("Cancelled; nothing restored.");
        return Ok(());
    };

    let (sweep_dir, manifest) = {
        let mut sweeps = sweeps;
        sweeps.swap_remove(choice)
    };
    println!(
        "Restoring {} item(s) from sweep {}...",
        manifest.entries.len(),
        manifest.id
    );
    let outcomes = staging::restore(&manifest, &sweep_dir, &[]);
    let mut restored = 0usize;
    let mut bytes = 0u64;
    let mut skipped = 0usize;
    for outcome in &outcomes {
        match &outcome.result {
            Ok(()) => {
                restored += 1;
                if let Some(entry) = manifest.entries.iter().find(|e| e.original == outcome.path) {
                    bytes += entry.size_bytes;
                }
            }
            Err(err) => {
                skipped += 1;
                println!(
                    "  skipped {} ({err})",
                    output::shorten_path(&outcome.path, dirs::home_dir().as_deref())
                );
            }
        }
    }
    println!(
        "Restored {} item(s) ({}).{}",
        restored,
        output::format_size(bytes),
        if skipped > 0 {
            format!(" {skipped} skipped; their staged copies stay until the 7 days run out.")
        } else {
            String::new()
        }
    );
    Ok(())
}

/// First scanned root, shortened for the list line.
fn roots_line(manifest: &staging::SweepManifest) -> String {
    match manifest.roots.first() {
        Some(root) => format!(
            "from {}",
            output::shorten_path(root, dirs::home_dir().as_deref())
        ),
        None => String::new(),
    }
}
