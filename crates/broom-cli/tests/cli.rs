//! CLI-layer tests: sweep policy (the safety core), output rendering
//! snapshots, and the facts-provider contract. Deletion only ever touches
//! safe filesystem findings; this file pins that against regressions.

use std::path::PathBuf;
use std::sync::Arc;

use broom_core::{
    Engine, FactsContext, FactsProvider, Finding, FindingOrigin, ScanReport, Summary, Verdict,
    WalkConfig,
};
use broom_rules::builtin_registry;
use tempfile::TempDir;

use broom_cli::commands::sweep::plan;
use broom_cli::output;
use broom_cli::output::{GroupKey, SortKey, TableView};

/// Fixture root: the home state dir, chosen over the system temp dir for
/// two verified environment traps. (1) The `system.tmp-live` glob is
/// `/tmp/*`, and globset's `*` crosses separators, so EVERY path under /tmp
/// matches and turns fixtures never. (2) A repo-local fixture dir inherits
/// the checkout's .git through the ancestor walk, flipping node_modules to
/// risky. The home dir is writable on CI, and gitless in practice.
fn fixture_tempdir() -> TempDir {
    let base = dirs::home_dir()
        .expect("home dir must resolve")
        .join(".local/state/omnibroom-test-fixtures");
    std::fs::create_dir_all(&base).unwrap();
    TempDir::new_in(&base).unwrap()
}

fn finding(path: &str, verdict: Verdict, origin: FindingOrigin, size: Option<u64>) -> Finding {
    Finding {
        path: PathBuf::from(path),
        verdict,
        category: "test".to_string(),
        reason: "test reason".to_string(),
        rule_id: "test.rule".to_string(),
        size_bytes: size,
        origin,
    }
}

fn report_with(findings: Vec<Finding>) -> ScanReport {
    let mut report = ScanReport {
        roots: vec![PathBuf::from("/fixture")],
        findings,
        warnings: vec![],
        entries_visited: 0,
        summary: Summary::default(),
    };
    report.summary.findings = report.findings.len();
    report
}

#[test]
fn dry_run_plan_splits_by_policy() {
    let report = report_with(vec![
        finding(
            "/fixture/node_modules",
            Verdict::Safe,
            FindingOrigin::Filesystem,
            Some(100),
        ),
        finding(
            "docker://image/x",
            Verdict::Safe,
            FindingOrigin::Facts("docker".into()),
            Some(50),
        ),
        finding(
            "/fixture/volume-data",
            Verdict::Risky,
            FindingOrigin::Filesystem,
            Some(900),
        ),
        finding(
            "/var/log/journal",
            Verdict::Never,
            FindingOrigin::Facts("journalctl".into()),
            Some(700),
        ),
    ]);
    let plan = plan(&report);

    // Only safe filesystem findings are deletable. Ever.
    assert_eq!(plan.deletable.len(), 1);
    assert_eq!(
        plan.deletable[0].path,
        PathBuf::from("/fixture/node_modules")
    );
    assert_eq!(plan.provider_managed.len(), 1);
    assert_eq!(plan.risky, 1);
    assert_eq!(plan.never, 1);
    assert_eq!(plan.risky_bytes, 900);
    assert_eq!(plan.never_bytes, 700);
}

#[test]
fn staging_moves_only_deletable_paths() {
    let dir = fixture_tempdir();
    let victim = dir.path().join("node_modules");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("a.js"), vec![0u8; 64]).unwrap();
    let survivor_wal = dir.path().join("keep.wal");
    std::fs::write(&survivor_wal, b"wal").unwrap();

    let report = report_with(vec![
        finding(
            victim.to_str().unwrap(),
            Verdict::Safe,
            FindingOrigin::Filesystem,
            Some(64),
        ),
        finding(
            survivor_wal.to_str().unwrap(),
            Verdict::Never,
            FindingOrigin::Filesystem,
            Some(3),
        ),
    ]);
    let plan = plan(&report);
    assert_eq!(plan.deletable.len(), 1, "never findings are not deletable");

    // Stage into an isolated trash dir: integration tests are process-scoped
    // under cargo-nextest, so the env override races with nothing.
    let trash = fixture_tempdir();
    unsafe {
        std::env::set_var("OMNIBROOM_TRASH_DIR", trash.path());
    }
    let roots = vec![dir.path().to_path_buf()];
    let outcome = broom_cli::staging::stage(&plan.deletable, &roots).unwrap();
    assert_eq!(outcome.staged, 1);
    assert!(!victim.exists(), "safe directory was moved to staging");
    assert!(survivor_wal.exists(), "never file untouched");

    // The manifest records the original path, and restore puts it back.
    assert_eq!(outcome.manifest.entries.len(), 1);
    assert_eq!(outcome.manifest.entries[0].original, victim);
    let sweep_dir = trash.path().join(&outcome.manifest.id);
    let restored = broom_cli::staging::restore(&outcome.manifest, &sweep_dir, &[]);
    assert_eq!(restored.len(), 1);
    assert!(restored[0].result.is_ok(), "{:?}", restored[0].result);
    assert!(victim.exists(), "restore brings the finding back");
    assert!(!sweep_dir.exists(), "fully restored sweep dir is removed");
}

#[test]
fn sweeping_with_no_safe_findings_stages_nothing() {
    let report = report_with(vec![
        finding(
            "/fixture/a",
            Verdict::Risky,
            FindingOrigin::Filesystem,
            Some(1),
        ),
        finding(
            "/fixture/b",
            Verdict::Never,
            FindingOrigin::Filesystem,
            Some(1),
        ),
    ]);
    let plan = plan(&report);
    let trash = fixture_tempdir();
    unsafe {
        std::env::set_var("OMNIBROOM_TRASH_DIR", trash.path());
    }
    let outcome = broom_cli::staging::stage(&plan.deletable, &[]).unwrap();
    assert_eq!(outcome.staged, 0);
    assert!(outcome.manifest.entries.is_empty());
}

// ---------------------------------------------------------------------------
// Output snapshots: the verdict table and JSON shape users see.
// ---------------------------------------------------------------------------

fn sample_report() -> ScanReport {
    let mut report = report_with(vec![
        finding(
            "/home/u/.npm/_cacache",
            Verdict::Safe,
            FindingOrigin::Filesystem,
            Some(2_100_000),
        ),
        finding(
            "/home/u/proj/node_modules",
            Verdict::Risky,
            FindingOrigin::Filesystem,
            Some(350_000),
        ),
        finding(
            "/var/log/journal",
            Verdict::Never,
            FindingOrigin::Facts("journalctl".into()),
            Some(217_040_896),
        ),
        finding(
            "docker://volume/pg_data",
            Verdict::Risky,
            FindingOrigin::Facts("docker".into()),
            None,
        ),
    ]);
    report
        .warnings
        .push("docker CLI not found on PATH".to_string());
    report.entries_visited = 4321;
    // Mirror what the engine's summarize() would compute for these findings.
    report.summary.safe = 1;
    report.summary.reclaimable_bytes = 2_100_000;
    report.summary.risky = 2;
    report.summary.risky_bytes = 350_000;
    report.summary.never = 1;
    report.summary.never_bytes = 217_040_896;
    report
}

#[test]
fn scan_table_snapshot() {
    let rendered = output::render_scan_report(&sample_report(), &TableView::plain());
    insta::assert_snapshot!(rendered);
}

#[test]
fn scan_json_snapshot() {
    let json = output::render_json(&sample_report()).expect("json renders");
    insta::assert_snapshot!(json);
}

#[test]
fn why_snapshot() {
    let engine = Engine::new(
        builtin_registry().unwrap(),
        Vec::new(),
        WalkConfig::default(),
    );
    let dir = fixture_tempdir();
    let nm = dir.path().join("node_modules");
    std::fs::create_dir_all(&nm).unwrap();
    let report = engine.why(&nm);
    let rendered = output::render_why(&report, false);
    // The tempdir path differs per run: normalize before snapshotting.
    let normalized = rendered.replace(&dir.path().display().to_string(), "<TMP>");
    insta::assert_snapshot!(normalized);
}

#[test]
fn why_unclassified_snapshot() {
    let engine = Engine::new(
        builtin_registry().unwrap(),
        Vec::new(),
        WalkConfig::default(),
    );
    let dir = fixture_tempdir();
    let file = dir.path().join("readme.txt");
    std::fs::write(&file, b"hi").unwrap();
    let report = engine.why(&file);
    let rendered = output::render_why(&report, false);
    let normalized = rendered.replace(&dir.path().display().to_string(), "<TMP>");
    insta::assert_snapshot!(normalized);
}

// ---------------------------------------------------------------------------
// View behavior: limits, sorting, grouping, and the summary bar.
// ---------------------------------------------------------------------------

#[test]
fn top_limit_truncates_and_reports_what_is_hidden() {
    let report = sample_report();
    let view = TableView {
        color: false,
        top: Some(2),
        sort: SortKey::Size,
        group: GroupKey::None,
    };
    let (rendered, hidden_count, hidden_bytes) =
        output::render_findings_view(&report.findings, &view);
    assert_eq!(hidden_count, 2);
    // The unsized docker volume sorts last; only the node_modules hides.
    assert_eq!(hidden_bytes, 350_000);
    // The view stops at rows; the "more" note is the caller's line.
    assert!(!rendered.contains("not shown"));
    let full = output::render_scan_report(&report, &view);
    assert_eq!(
        full.matches("not shown").count(),
        1,
        "exactly one more-line"
    );
    assert!(full.contains("… and 2 more finding(s) (341.8 KiB) not shown"));
    assert!(full.contains("Re-run with --all"));
}

#[test]
fn sort_by_verdict_puts_danger_first() {
    let report = sample_report();
    let view = TableView {
        color: false,
        top: None,
        sort: SortKey::Verdict,
        group: GroupKey::None,
    };
    let (rendered, _, _) = output::render_findings_view(&report.findings, &view);
    let journal_pos = rendered.find("/var/log/journal").expect("journal row");
    let volume_pos = rendered.find("pg_data").expect("volume row");
    let cacache_pos = rendered.find("_cacache").expect("cache row");
    assert!(journal_pos < volume_pos, "never rows come before risky");
    assert!(volume_pos < cacache_pos, "risky rows come before safe");
}

#[test]
fn group_by_verdict_renders_labelled_sections() {
    let report = sample_report();
    let view = TableView {
        color: false,
        top: None,
        sort: SortKey::Size,
        group: GroupKey::Verdict,
    };
    let (rendered, hidden_count, _) = output::render_findings_view(&report.findings, &view);
    assert_eq!(hidden_count, 0);
    assert!(rendered.contains("── never · 1 finding(s) ──"));
    assert!(rendered.contains("── risky · 2 finding(s) ──"));
    assert!(rendered.contains("── safe · 1 finding(s) ──"));
}

#[test]
fn summary_bar_shares_bytes_across_verdicts() {
    let rendered = output::render_scan_report(&sample_report(), &TableView::plain());
    // Three labelled bars, block characters present, locked marker on never.
    assert!(rendered.contains("safe  "));
    assert!(rendered.contains("risky "));
    assert!(rendered.contains("never "));
    assert!(rendered.contains("█"));
    assert!(rendered.contains("locked"));
    // Bars always use the full width: each row has 24 block chars.
    for line in rendered.lines().filter(|l| {
        l.trim_start().starts_with("safe")
            || l.trim_start().starts_with("risky")
            || l.trim_start().starts_with("never")
    }) {
        let blocks = line.matches('█').count() + line.matches('░').count();
        assert_eq!(blocks, 24, "bar width must be exact: {line}");
    }
}

// ---------------------------------------------------------------------------
// Engine wiring with real rules, no facts: scan through the same entry point
// the CLI uses.
// ---------------------------------------------------------------------------

#[test]
fn cli_engine_scan_counts_safe_findings() {
    let dir = fixture_tempdir();
    let nm = dir.path().join("orphan_nm");
    std::fs::create_dir_all(nm.join("node_modules")).unwrap();
    std::fs::write(nm.join("node_modules/x.js"), vec![0u8; 10]).unwrap();
    let registry = builtin_registry().unwrap();
    let engine = Engine::new(registry, vec![], WalkConfig::default());
    let report = engine.scan(&[dir.path().to_path_buf()], None).unwrap();
    assert_eq!(report.summary.safe, 1);
    assert_eq!(report.summary.reclaimable_bytes, 10);
}

// ---------------------------------------------------------------------------
// Facts providers: the object-safety and no-panic contract. On a machine
// with docker absent or down, providers warn instead of failing; either way
// the trait boundary holds.
// ---------------------------------------------------------------------------

#[test]
fn facts_providers_are_send_sync_and_never_panic() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<broom_cli::facts::DockerFacts>();
    assert_send_sync::<broom_cli::facts::JournalctlFacts>();
    assert_send_sync::<broom_cli::facts::GitWorktreesFacts>();

    let providers: Vec<Arc<dyn FactsProvider>> = vec![
        Arc::new(broom_cli::facts::DockerFacts),
        Arc::new(broom_cli::facts::JournalctlFacts),
        Arc::new(broom_cli::facts::GitWorktreesFacts),
    ];
    let ctx = FactsContext::default();
    for provider in providers {
        let outcome = provider.collect(&ctx);
        // Contract: collect() returns, it never panics or aborts. Warnings
        // carry absence; facts carry observations.
        let _ = outcome.facts.len();
        let _ = outcome.warnings.len();
    }
}
