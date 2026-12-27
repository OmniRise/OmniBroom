//! `omnibroom sweep`: dry run by default; `--yes` stages every safe finding
//! into the undo trash (never deletes). `omnibroom undo` restores.

use anyhow::Result;

use broom_core::{Finding, FindingOrigin, ScanReport, Verdict};

use crate::args::SweepArgs;
use crate::output::{self, TableView};
use crate::staging;

/// What a sweep would do, split by policy.
#[derive(Debug, Default)]
pub struct SweepPlan {
    /// Safe filesystem findings: the only things ever deleted.
    pub deletable: Vec<Finding>,
    /// Safe findings that need a provider command (docker etc.): reported,
    /// not deleted.
    pub provider_managed: Vec<Finding>,
    /// Risky findings: shown, never touched.
    pub risky: usize,
    /// Never findings: shown, never touched.
    pub never: usize,
    pub risky_bytes: u64,
    pub never_bytes: u64,
}

pub fn plan(report: &ScanReport) -> SweepPlan {
    let mut plan = SweepPlan::default();
    for finding in &report.findings {
        match finding.verdict {
            Verdict::Safe => match finding.origin {
                FindingOrigin::Filesystem => plan.deletable.push(finding.clone()),
                FindingOrigin::Facts(_) => plan.provider_managed.push(finding.clone()),
            },
            Verdict::Risky => {
                plan.risky += 1;
                plan.risky_bytes += finding.size_bytes.unwrap_or(0);
            }
            Verdict::Never => {
                plan.never += 1;
                plan.never_bytes += finding.size_bytes.unwrap_or(0);
            }
        }
    }
    plan
}

/// Sweep verdict rows for the shared byte-share bars: safe = what this sweep
/// would stage, risky/never = what the policy holds back.
pub fn verdict_rows(plan: &SweepPlan) -> Vec<(&'static str, usize, u64, String)> {
    vec![
        (
            "safe",
            plan.deletable.len(),
            plan.deletable.iter().filter_map(|f| f.size_bytes).sum(),
            output::format_size(plan.deletable.iter().filter_map(|f| f.size_bytes).sum()),
        ),
        (
            "risky",
            plan.risky,
            plan.risky_bytes,
            output::format_size(plan.risky_bytes),
        ),
        (
            "never",
            plan.never,
            plan.never_bytes,
            format!("{} locked", output::format_size(plan.never_bytes)),
        ),
    ]
}

pub fn run(args: SweepArgs) -> Result<()> {
    let report = super::scan_for_sweep(&args)?;
    let plan = plan(&report);
    let view = TableView {
        color: output::colors_enabled(),
        top: if args.all {
            None
        } else {
            Some(args.top.unwrap_or(25))
        },
        sort: output::SortKey::Size,
        group: output::GroupKey::None,
    };

    print_plan_header(&plan, &view);
    print!(
        "{}",
        output::render_verdict_bars(&verdict_rows(&plan), view.color)
    );

    let deletable_bytes: u64 = plan.deletable.iter().filter_map(|f| f.size_bytes).sum();

    if !args.yes {
        println!(
            "DRY RUN: nothing was moved. Re-run with --yes to stage the {} safe finding(s) above ({}); an `undo` brings them back for 7 days.",
            plan.deletable.len(),
            output::format_size(deletable_bytes),
        );
        if !plan.provider_managed.is_empty() {
            println!(
                "{} safe finding(s) are managed by their provider (docker, git) and are reported, not deleted, in v1.",
                plan.provider_managed.len()
            );
        }
        return Ok(());
    }

    if plan.deletable.is_empty() {
        println!("Nothing to stage: no safe filesystem findings.");
        return Ok(());
    }

    // Retention holds without a scheduler: expired sweeps go before a new
    // one lands.
    if let Ok((purged, _)) = staging::prune_expired() {
        if purged > 0 {
            println!("Purged {purged} expired sweep(s) past the 7-day retention window.");
        }
    }

    let outcome = staging::stage(&plan.deletable, &report.roots)?;

    for (path, err) in &outcome.failed {
        eprintln!("failed to stage {}: {err}", path.display());
    }

    println!(
        "Staged {} finding(s), {} held back for undo. Nothing is gone: restore with",
        outcome.staged,
        output::format_size(outcome.manifest.total_bytes()),
    );
    println!("  omnibroom undo");
    if !outcome.failed.is_empty() {
        println!(
            "{} finding(s) could not be staged; see errors above.",
            outcome.failed.len()
        );
    }
    if !plan.provider_managed.is_empty() {
        println!(
            "{} provider-managed safe finding(s) (docker, git) were not touched: v1 sweep does not run provider commands.",
            plan.provider_managed.len()
        );
    }
    Ok(())
}

/// Header: table of deletable items, then counts for everything held back.
fn print_plan_header(plan: &SweepPlan, view: &TableView) {
    if plan.deletable.is_empty() && plan.provider_managed.is_empty() {
        println!("No safe findings under the given paths.");
        return;
    }
    if !plan.deletable.is_empty() {
        println!("Safe to delete:");
        let (table, hidden_count, hidden_bytes) =
            output::render_findings_view(&plan.deletable, view);
        print!("{table}");
        if hidden_count > 0 {
            print!("{}", output::more_line(hidden_count, hidden_bytes));
        }
        println!();
    }
    if !plan.provider_managed.is_empty() {
        println!("Safe but provider-managed (reported, not deleted in v1):");
        let (table, _, _) = output::render_findings_view(&plan.provider_managed, view);
        print!("{table}");
        println!();
    }
}
