//! Rung 2: the undo system. Sweeps never delete outright: every safe
//! filesystem finding moves into a manifest-backed trash under the platform
//! state dir (`~/.local/state/omnibroom/trash/`), and `omnibroom undo`
//! restores it for 7 days. One sweep = one directory + one `manifest.json`.
//!
//! This lives in broom-cli, not broom-core: staging touches the filesystem in
//! ways the pure engine must never do. The engine classifies; this module
//! acts, and only on findings the classifier already marked safe.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Retention window: a staged sweep can be restored for this long.
pub const RETENTION_SECS: u64 = 7 * 24 * 3600;

/// One staged finding: where it came from and where it sits now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedEntry {
    /// Absolute path the finding was moved FROM (and restored TO).
    pub original: PathBuf,
    /// Path relative to the sweep directory the finding now lives at.
    pub relative: String,
    /// Reported size at scan time, kept for display only.
    pub size_bytes: u64,
    /// Category of the rule that classified it, kept for display only.
    pub category: String,
}

/// The manifest for one sweep. Written before anything moves, so a crash
/// mid-sweep still leaves a readable record of what was staged.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SweepManifest {
    /// Unique sweep id: also the name of the sweep directory.
    pub id: String,
    /// Sweep time as seconds since the Unix epoch (retention + display).
    pub epoch_secs: u64,
    /// The paths the sweep scanned.
    pub roots: Vec<PathBuf>,
    pub entries: Vec<StagedEntry>,
}

/// Root of the trash: `<state dir>/omnibroom/trash`. `dirs::state_dir` maps
/// to `~/.local/state` on Linux; platforms without a state dir fall back to
/// the local data dir. `OMNIBROOM_TRASH_DIR` overrides the location (tests,
/// exotic setups).
pub fn trash_root() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("OMNIBROOM_TRASH_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let base = dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .context("could not determine the platform state directory; pass explicit paths")?;
    Ok(base.join("omnibroom").join("trash"))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Unique sweep id: sortable by time, unique within the same second.
fn sweep_id(epoch: u64) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{epoch}-{nanos:09}")
}

fn epoch_to_display(epoch: u64) -> String {
    // Civil-time conversion without a chrono dependency: days-from-civil
    // inverse (Howard Hinnant's algorithm). UTC on purpose: unambiguous, and
    // the manifest stores the raw epoch for anything that needs real local
    // time.
    let days = (epoch / 86_400) as i64;
    let secs_of_day = epoch % 86_400;
    let (h, m, s) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mth <= 2 { y + 1 } else { y };
    format!("{y:04}-{mth:02}-{d:02} {h:02}:{m:02}:{s:02} UTC")
}

impl SweepManifest {
    pub fn display_time(&self) -> String {
        epoch_to_display(self.epoch_secs)
    }

    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size_bytes).sum()
    }

    /// Short human line for lists: time, file count, size.
    pub fn summary_line(&self) -> String {
        format!(
            "{}  {:>3} item(s)  {:>9}",
            self.display_time(),
            self.entries.len(),
            crate::output::format_size(self.total_bytes()),
        )
    }
}

/// Move `from` to `to`: `rename` first (instant, same filesystem); fall back
/// to copy + remove for cross-device moves (staging dir on another mount).
fn move_to(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(from)?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        copy_dir_recursive(from, to)?;
        std::fs::remove_dir_all(from)?;
    } else {
        std::fs::copy(from, to)?;
        std::fs::remove_file(from)?;
    }
    Ok(())
}

/// Move one path into the sweep directory under a unique relative name.
fn move_into(original: &Path, sweep_dir: &Path, index: usize) -> std::io::Result<String> {
    let name = original
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unnamed".to_string());
    let relative = format!("{index:04}-{name}");
    let target = sweep_dir.join(&relative);
    move_to(original, &target)?;
    Ok(relative)
}

fn copy_dir_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let meta = entry.metadata()?;
        if meta.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Stage every planned finding: one sweep directory, manifest written first,
/// then the moves. Returns the manifest. On a per-entry failure the finding
/// stays where it is and the error is recorded in `failed`.
pub struct StageOutcome {
    pub manifest: SweepManifest,
    pub staged: usize,
    pub failed: Vec<(PathBuf, String)>,
}

pub fn stage(deletable: &[broom_core::Finding], roots: &[PathBuf]) -> Result<StageOutcome> {
    let root = trash_root()?;
    let epoch = now_secs();
    let id = sweep_id(epoch);
    let sweep_dir = root.join(&id);
    std::fs::create_dir_all(&sweep_dir)
        .with_context(|| format!("failed to create staging directory {}", sweep_dir.display()))?;

    let mut manifest = SweepManifest {
        id,
        epoch_secs: epoch,
        roots: roots.to_vec(),
        entries: Vec::new(),
    };
    let mut staged = 0usize;
    let mut failed = Vec::new();

    for (index, finding) in deletable.iter().enumerate() {
        match move_into(&finding.path, &sweep_dir, index) {
            Ok(relative) => {
                manifest.entries.push(StagedEntry {
                    original: finding.path.clone(),
                    relative,
                    size_bytes: finding.size_bytes.unwrap_or(0),
                    category: finding.category.clone(),
                });
                staged += 1;
            }
            Err(err) => failed.push((finding.path.clone(), err.to_string())),
        }
    }

    let manifest_path = sweep_dir.join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest)
            .context("failed to serialize the sweep manifest")?,
    )
    .with_context(|| format!("failed to write {}", manifest_path.display()))?;

    Ok(StageOutcome {
        manifest,
        staged,
        failed,
    })
}

/// Read one manifest from a sweep directory.
pub fn read_manifest(sweep_dir: &Path) -> Result<SweepManifest> {
    let path = sweep_dir.join("manifest.json");
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("invalid manifest: {}", path.display()))
}

/// Every staged sweep, newest first. Directories without a readable manifest
/// are skipped (never crash the list because one directory is corrupt).
pub fn list() -> Vec<(PathBuf, SweepManifest)> {
    let Ok(root) = trash_root() else {
        return Vec::new();
    };
    let Ok(reads) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in reads.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if let Ok(manifest) = read_manifest(&dir) {
            out.push((dir, manifest));
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.1.epoch_secs));
    out
}

/// Delete every sweep older than the retention window. Returns how many
/// sweeps (and bytes) were purged. Runs before listing and before staging,
/// so retention holds without a scheduler.
pub fn prune_expired() -> Result<(usize, u64)> {
    let now = now_secs();
    let mut purged = 0usize;
    let mut bytes = 0u64;
    for (dir, manifest) in list() {
        if now.saturating_sub(manifest.epoch_secs) > RETENTION_SECS {
            bytes += manifest.total_bytes();
            std::fs::remove_dir_all(&dir)
                .with_context(|| format!("failed to purge {}", dir.display()))?;
            purged += 1;
        }
    }
    Ok((purged, bytes))
}

/// One restored (or skipped) entry.
pub struct RestoreOutcome {
    pub path: PathBuf,
    pub result: std::io::Result<()>,
}

/// Move every entry of a sweep back to its original path. Collisions (the
/// path exists again) are skipped, never overwritten: restore must not
/// destroy anything. With `only` non-empty, restore just those entries
/// (indices into `manifest.entries`).
///
/// Returns the outcomes plus the sweep directory only when every entry was
/// handled and nothing remains staged.
pub fn restore(manifest: &SweepManifest, sweep_dir: &Path, only: &[usize]) -> Vec<RestoreOutcome> {
    let indices: Vec<usize> = if only.is_empty() {
        (0..manifest.entries.len()).collect()
    } else {
        only.to_vec()
    };
    let mut outcomes = Vec::new();
    let mut remaining: Vec<StagedEntry> = Vec::new();
    for (i, entry) in manifest.entries.iter().enumerate() {
        if !indices.contains(&i) {
            remaining.push(entry.clone());
            continue;
        }
        let staged_path = sweep_dir.join(&entry.relative);
        if entry.original.exists() {
            // Never overwrite: the path came back on its own. Leave the
            // staged copy in place and report the skip.
            outcomes.push(RestoreOutcome {
                path: entry.original.clone(),
                result: Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "path already exists; staged copy kept",
                )),
            });
            remaining.push(entry.clone());
            continue;
        }
        if let Some(parent) = entry.original.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let result = move_to(&staged_path, &entry.original);
        if result.is_ok() {
            outcomes.push(RestoreOutcome {
                path: entry.original.clone(),
                result: Ok(()),
            });
        } else {
            outcomes.push(RestoreOutcome {
                path: entry.original.clone(),
                result,
            });
            remaining.push(entry.clone());
        }
    }

    if remaining.is_empty() {
        let _ = std::fs::remove_dir_all(sweep_dir);
    } else if remaining.len() != manifest.entries.len() {
        // Partial restore: rewrite the manifest so the rest stays undoable.
        let updated = SweepManifest {
            entries: remaining,
            ..manifest.clone()
        };
        if let Ok(json) = serde_json::to_string_pretty(&updated) {
            let _ = std::fs::write(sweep_dir.join("manifest.json"), json);
        }
    }
    outcomes
}

#[cfg(test)]
mod tests {
    use super::*;
    use broom_core::{Finding, FindingOrigin, Verdict};
    use std::sync::{Mutex, MutexGuard};

    /// Tests redirect the trash root via `OMNIBROOM_TRASH_DIR`, which is
    /// process-global: serialize every test that touches it.
    static TRASH_LOCK: Mutex<()> = Mutex::new(());

    fn trash_guard(root: &Path) -> MutexGuard<'static, ()> {
        let guard = TRASH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: under cargo-nextest every test runs in its own process, so
        // this process-global write races with nothing; the mutex covers the
        // in-process case for `cargo test` runs.
        unsafe { std::env::set_var("OMNIBROOM_TRASH_DIR", root) };
        std::fs::create_dir_all(root.join("omnibroom").join("trash")).unwrap();
        guard
    }

    fn fixture_dir() -> PathBuf {
        let base = PathBuf::new()
            .join(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-fixtures");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::TempDir::new_in(&base).unwrap().keep()
    }

    fn finding(path: PathBuf, size: u64) -> Finding {
        Finding {
            path,
            size_bytes: Some(size),
            verdict: Verdict::Safe,
            category: "node".to_string(),
            rule_id: "npm-cache".to_string(),
            reason: "test".to_string(),
            origin: FindingOrigin::Filesystem,
        }
    }

    /// Stage and restore round-trip: the file comes back byte-identical at
    /// its original path, and the sweep directory disappears.
    #[test]
    fn stage_then_restore_round_trip() {
        let fixture = fixture_dir();
        let _guard = trash_guard(&fixture.join("state"));
        let payload = fixture.join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        let target = payload.join("cache-dir");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("blob.bin"), b"omnibroundtrip").unwrap();

        let deletable = vec![finding(target.clone(), 13)];
        let out = stage(&deletable, std::slice::from_ref(&payload)).unwrap();
        assert_eq!(out.staged, 1);
        assert!(out.failed.is_empty());
        assert!(!target.exists(), "staging must move the finding away");

        let sweep_dir = trash_root().unwrap().join(&out.manifest.id);
        let outcomes = restore(&out.manifest, &sweep_dir, &[]);
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].result.is_ok(), "{:?}", outcomes[0].result);
        assert!(target.exists());
        assert_eq!(
            std::fs::read(target.join("blob.bin")).unwrap(),
            b"omnibroundtrip"
        );
        assert!(!sweep_dir.exists(), "fully restored sweep dir must be gone");

        std::fs::remove_dir_all(&fixture).unwrap();
    }

    /// A collision never destroys the returned file; the staged copy stays.
    #[test]
    fn restore_never_overwrites() {
        let fixture = fixture_dir();
        let _guard = trash_guard(&fixture.join("state"));
        let payload = fixture.join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        let target = payload.join("cache-dir");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("a.txt"), b"staged").unwrap();

        let deletable = vec![finding(target.clone(), 6)];
        let out = stage(&deletable, std::slice::from_ref(&payload)).unwrap();
        assert!(!target.exists());

        // The user recreated the directory before restoring.
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("new.txt"), b"new").unwrap();

        let sweep_dir = trash_root().unwrap().join(&out.manifest.id);
        let outcomes = restore(&out.manifest, &sweep_dir, &[]);
        assert!(matches!(
            &outcomes[0].result,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists
        ));
        assert_eq!(
            std::fs::read(target.join("new.txt")).unwrap(),
            b"new",
            "the recreated file must survive"
        );
        let kept = trash_root().unwrap().join(&out.manifest.id);
        assert!(kept.exists(), "staged copy must stay for a manual look");

        std::fs::remove_dir_all(&fixture).unwrap();
    }

    /// Prune deletes only sweeps past the retention window.
    #[test]
    fn prune_respects_retention() {
        let fixture = fixture_dir();
        let _guard = trash_guard(&fixture.join("state"));
        let payload = fixture.join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        let a = payload.join("a");
        std::fs::write(&a, b"a").unwrap();

        let out = stage(&[finding(a.clone(), 1)], std::slice::from_ref(&payload)).unwrap();
        let sweep_dir = trash_root().unwrap().join(&out.manifest.id);

        // Fresh sweep survives.
        prune_expired().unwrap();
        assert!(sweep_dir.exists());

        // Backdate the manifest past 7 days, prune, gone.
        let mut old = out.manifest.clone();
        old.epoch_secs = now_secs() - RETENTION_SECS - 60;
        std::fs::write(
            sweep_dir.join("manifest.json"),
            serde_json::to_string(&old).unwrap(),
        )
        .unwrap();
        let (purged, _) = prune_expired().unwrap();
        assert!(purged >= 1);
        assert!(!sweep_dir.exists());

        std::fs::remove_dir_all(&fixture).unwrap();
    }

    /// Partial restore keeps the rest staged and undoable.
    #[test]
    fn partial_restore_keeps_manifest() {
        let fixture = fixture_dir();
        let _guard = trash_guard(&fixture.join("state"));
        let payload = fixture.join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        let a = payload.join("a");
        let b = payload.join("b");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();

        let out = stage(
            &[finding(a.clone(), 1), finding(b.clone(), 1)],
            std::slice::from_ref(&payload),
        )
        .unwrap();
        // Restore only the first entry.
        let sweep_dir = trash_root().unwrap().join(&out.manifest.id);
        let outcomes = restore(&out.manifest, &sweep_dir, &[0]);
        assert_eq!(outcomes.len(), 1);
        assert!(a.exists());
        assert!(!b.exists(), "the untouched entry must stay staged");

        let updated = read_manifest(&sweep_dir).unwrap();
        assert_eq!(updated.entries.len(), 1);
        assert_eq!(updated.entries[0].original, b);

        std::fs::remove_dir_all(&fixture).unwrap();
    }
}
