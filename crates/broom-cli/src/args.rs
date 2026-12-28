use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::output::{GroupKey, SortKey};

#[derive(Debug, Parser)]
#[command(
    name = "omnibroom",
    version,
    about = "OmniBroom: know what is safe to delete, what is risky, and what to never touch."
)]
pub struct Cli {
    /// Optional so that a bare `omnibroom` opens the interactive menu;
    /// `omnibroom help` and `-h` still print the full reference.
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Classify findings under paths: size, category, verdict, reason.
    Scan(ScanArgs),
    /// Stage safe findings for undo. Dry run by default; staging needs --yes.
    Sweep(SweepArgs),
    /// Explain the verdict for one path: which rules claim it, and why.
    Why {
        /// The path to explain.
        path: PathBuf,
    },
    /// List past sweeps (staged by `sweep --yes`) and restore one.
    Undo,
    /// Arrow-key menu over scan, sweep, why, and undo (default with no subcommand).
    Interactive,
}

#[derive(Debug, Args, Clone)]
pub struct ScanArgs {
    /// Paths to scan. Defaults to the home directory.
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    /// Emit findings as JSON instead of a table.
    #[arg(long)]
    pub json: bool,

    /// Skip system facts providers (docker, journalctl, git).
    #[arg(long)]
    pub no_facts: bool,

    /// Maximum directory depth to walk. Default: no limit.
    #[arg(long, value_name = "N")]
    pub max_depth: Option<usize>,

    /// Show only the N rows that sort first (default: 25).
    #[arg(long, value_name = "N")]
    pub top: Option<usize>,

    /// Show every finding, overriding --top.
    #[arg(long)]
    pub all: bool,

    /// Table sort order. Default: size, biggest first.
    #[arg(long, value_enum, default_value_t = SortKey::Size)]
    pub sort: SortKey,

    /// Group rows into labelled sections.
    #[arg(long, value_enum)]
    pub group_by: Option<GroupKey>,
}

#[derive(Debug, Args, Clone)]
pub struct SweepArgs {
    /// Paths to sweep. Defaults to the home directory.
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    /// Actually delete. Without it, sweep is a dry run that deletes nothing.
    #[arg(long)]
    pub yes: bool,

    /// Skip system facts providers (docker, journalctl, git).
    #[arg(long)]
    pub no_facts: bool,

    /// Maximum directory depth to walk. Default: no limit.
    #[arg(long, value_name = "N")]
    pub max_depth: Option<usize>,

    /// Show only the N rows that sort first (default: 25).
    #[arg(long, value_name = "N")]
    pub top: Option<usize>,

    /// Show every finding, overriding --top.
    #[arg(long)]
    pub all: bool,
}
