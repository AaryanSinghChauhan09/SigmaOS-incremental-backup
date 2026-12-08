#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-incremental-backup: manifest-driven incremental snapshots.
//!
//! Store layout:
//! ```text
//! <store>/snapshots/<ts>/
//!     files/<relpath>     — only NEW/CHANGED file payloads
//!     MANIFEST.tsv        — every file: relpath \t size \t mtime \t origin-snap
//! <store>/latest         — name of newest snapshot
//! ```
//!
//! Unchanged files are not copied — the manifest points at the ancestor
//! snapshot that holds their data, so each snapshot only stores deltas.
//! Change detection uses size+mtime (rsync-style quick check).
//!
//! Env overrides: `SIGMAOS_INC_NOW` (timestamp), `SIGMAOS_INC_STORE`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Default store dir (env-overridable).
pub fn default_store() -> PathBuf {
    std::env::var("SIGMAOS_INC_STORE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".local/share/sigmaos/incremental-backup"))
                .unwrap_or_else(|_| PathBuf::from("/tmp/sigmaos-inc-backup"))
        })
}

/// `snapshots` subdir of a store.
pub fn snapshots_dir(store: &Path) -> PathBuf {
    store.join("snapshots")
}

/// `latest` pointer file.
pub fn latest_path(store: &Path) -> PathBuf {
    store.join("latest")
}

// ---------- timestamp ----------

/// Snapshot timestamp `YYYYMMDD-HHMMSS` (env-overridable).
pub fn timestamp() -> String {
    if let Ok(t) = std::env::var("SIGMAOS_INC_NOW") {
        return t;
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    civil(secs)
}

fn civil(secs: u64) -> String {
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };
    format!("{yr:04}{mo:02}{d:02}-{h:02}{m:02}{s:02}")
}

// ---------- filesystem scan ----------

/// One scanned file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Path relative to the source root, `/`-separated.
    pub relpath: String,
    /// Size in bytes.
    pub size: u64,
    /// mtime as `secs.nanos` since epoch.
    pub mtime: String,
}

fn mtime_string(md: &fs::Metadata) -> String {
    match md.modified() {
        Ok(t) => match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => format!("{}.{:09}", d.as_secs(), d.subsec_nanos()),
            Err(_) => "0.000000000".to_string(),
        },
        Err(_) => "0.000000000".to_string(),
    }
}

/// Recursively scan `src` for regular files. `excludes` are substring
/// matches against the relative path (e.g. `.git`, `node_modules`).
pub fn scan(src: &Path, excludes: &[String]) -> io::Result<Vec<FileEntry>> {
    let mut out = Vec::new();
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir)?.flatten() {
            let p = e.path();
            let ft = match e.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_dir() {
                stack.push(p);
                continue;
            }
            if !ft.is_file() {
                continue; // skip symlinks/devices
            }
            let rel = match p.strip_prefix(src) {
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            };
            if excludes.iter().any(|ex| rel.contains(ex.as_str())) {
                continue;
            }
            let md = match fs::metadata(&p) {
                Ok(m) => m,
                Err(_) => continue,
            };
            out.push(FileEntry {
                relpath: rel,
                size: md.len(),
                mtime: mtime_string(&md),
            });
        }
    }
    out.sort_by(|a, b| a.relpath.cmp(&b.relpath));
    Ok(out)
}

// ---------- manifest ----------

/// A manifest row: file + which snapshot holds its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestRow {
    /// Relative path.
    pub relpath: String,
    /// File size.
    pub size: u64,
    /// mtime string.
    pub mtime: String,
    /// Snapshot dir name containing the payload (`-` never used).
    pub origin: String,
}

/// Parse MANIFEST.tsv (`relpath \t size \t mtime \t origin`).
pub fn parse_manifest(text: &str) -> Vec<ManifestRow> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let relpath = it.next()?.to_string();
            let size = it.next()?.parse().ok()?;
            let mtime = it.next()?.to_string();
            let origin = it.next().unwrap_or("").to_string();
            Some(ManifestRow {
                relpath,
                size,
                mtime,
                origin,
            })
        })
        .collect()
}

/// Render manifest rows to TSV.
pub fn render_manifest(rows: &[ManifestRow]) -> String {
    let mut s = String::new();
    for r in rows {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            r.relpath, r.size, r.mtime, r.origin
        ));
    }
    s
}

/// Path to a snapshot's manifest.
pub fn manifest_path(store: &Path, snap: &str) -> PathBuf {
    snapshots_dir(store).join(snap).join("MANIFEST.tsv")
}

/// Path to a snapshot's payload dir.
pub fn payload_dir(store: &Path, snap: &str) -> PathBuf {
    snapshots_dir(store).join(snap).join("files")
}

/// Load a snapshot manifest.
pub fn load_manifest(store: &Path, snap: &str) -> io::Result<Vec<ManifestRow>> {
    Ok(parse_manifest(&fs::read_to_string(manifest_path(
        store, snap,
    ))?))
}

// ---------- snapshot management ----------

/// List snapshot names sorted lexically (= chronologically).
pub fn list_snapshots(store: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    match fs::read_dir(snapshots_dir(store)) {
        Ok(entries) => {
            for e in entries.flatten() {
                if e.path().join("MANIFEST.tsv").exists() {
                    if let Some(n) = e.file_name().to_str() {
                        names.push(n.to_string());
                    }
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    names.sort();
    Ok(names)
}

/// Name of the newest snapshot, if any.
pub fn latest_snapshot(store: &Path) -> io::Result<Option<String>> {
    let snaps = list_snapshots(store)?;
    Ok(snaps.last().cloned())
}

/// Copy `src_file` into the snapshot payload at `relpath`.
fn store_payload(store: &Path, snap: &str, src_root: &Path, relpath: &str) -> io::Result<()> {
    let src = src_root.join(relpath);
    let dst = payload_dir(store, snap).join(relpath);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&src, &dst)?;
    Ok(())
}

/// Reject relpaths that escape the tree.
fn safe_relpath(rel: &str) -> bool {
    !rel.is_empty() && !rel.starts_with('/') && !rel.split('/').any(|c| c == ".." || c.is_empty())
}

/// Run an incremental backup of `src` into `store`.
///
/// First run = full snapshot (all files stored). Later runs store only
/// new/changed files; the manifest carries forward origin refs.
/// Returns the new snapshot name.
pub fn run_backup(src: &Path, store: &Path, excludes: &[String]) -> io::Result<String> {
    let entries = scan(src, excludes)?;
    let prev = latest_snapshot(store)?;
    let prev_rows: Vec<ManifestRow> = match &prev {
        Some(name) => load_manifest(store, name)?,
        None => Vec::new(),
    };
    // index prev by relpath
    let prev_map: std::collections::HashMap<&str, &ManifestRow> =
        prev_rows.iter().map(|r| (r.relpath.as_str(), r)).collect();

    let snap = timestamp();
    let snap_dir = snapshots_dir(store).join(&snap);
    if snap_dir.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("snapshot {snap} already exists"),
        ));
    }
    fs::create_dir_all(payload_dir(store, &snap))?;

    let mut rows = Vec::with_capacity(entries.len());
    let mut stored = 0usize;
    for e in &entries {
        let unchanged = prev_map
            .get(e.relpath.as_str())
            .is_some_and(|p| p.size == e.size && p.mtime == e.mtime);
        if unchanged {
            let p = prev_map[e.relpath.as_str()];
            rows.push(ManifestRow {
                relpath: e.relpath.clone(),
                size: e.size,
                mtime: e.mtime.clone(),
                origin: p.origin.clone(),
            });
        } else {
            store_payload(store, &snap, src, &e.relpath)?;
            stored += 1;
            rows.push(ManifestRow {
                relpath: e.relpath.clone(),
                size: e.size,
                mtime: e.mtime.clone(),
                origin: snap.clone(),
            });
        }
    }
    fs::write(manifest_path(store, &snap), render_manifest(&rows))?;
    fs::write(latest_path(store), format!("{snap}\n"))?;
    eprintln!(
        "snapshot {snap}: {} files, {} stored, {} unchanged",
        entries.len(),
        stored,
        entries.len() - stored
    );
    Ok(snap)
}

/// Resolve where a file's payload lives for a given snapshot.
pub fn payload_path(store: &Path, snap: &str, relpath: &str) -> Option<PathBuf> {
    if !safe_relpath(relpath) {
        return None;
    }
    // walk the snapshot chain backwards via manifests
    let mut cur = snap.to_string();
    for _ in 0..1024 {
        let rows = load_manifest(store, &cur).ok()?;
        let row = rows.iter().find(|r| r.relpath == relpath)?;
        let candidate = payload_dir(store, &row.origin).join(relpath);
        if candidate.exists() {
            return Some(candidate);
        }
        // origin may itself reference an older snap? No — origin is the
        // snap that stored the bytes; if missing, keep walking is wrong.
        // Fall through: try older snapshots only if origin == cur failed.
        if row.origin == cur {
            return None;
        }
        cur = row.origin.clone();
    }
    None
}

/// Restore snapshot `snap` into `dest`.
pub fn restore(store: &Path, snap: &str, dest: &Path) -> io::Result<usize> {
    let rows = load_manifest(store, snap)?;
    fs::create_dir_all(dest)?;
    let mut n = 0;
    for r in &rows {
        let Some(payload) = payload_path(store, snap, &r.relpath) else {
            return Err(io::Error::other(format!(
                "missing payload for {}",
                r.relpath
            )));
        };
        let out = dest.join(&r.relpath);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&payload, &out)?;
        n += 1;
    }
    Ok(n)
}

/// Verify a snapshot: every manifest row resolves to an existing payload
/// of the right size.
pub fn verify(store: &Path, snap: &str) -> io::Result<(usize, usize)> {
    let rows = load_manifest(store, snap)?;
    let mut ok = 0;
    let mut bad = 0;
    for r in &rows {
        match payload_path(store, snap, &r.relpath) {
            Some(p) if fs::metadata(&p).map(|m| m.len() == r.size).unwrap_or(false) => ok += 1,
            _ => bad += 1,
        }
    }
    Ok((ok, bad))
}

/// Delete a snapshot and any payloads no other snapshot references.
/// Returns bytes freed estimate (not exact for shared refs — we only
/// delete payloads unique to this snap).
pub fn prune(store: &Path, snap: &str) -> io::Result<usize> {
    let snaps = list_snapshots(store)?;
    if !snaps.iter().any(|s| s == snap) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "snapshot not found",
        ));
    }
    // collect relpaths+origins referenced by OTHER snapshots
    let mut still_used: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    for other in &snaps {
        if other == snap {
            continue;
        }
        if let Ok(rows) = load_manifest(store, other) {
            for r in rows {
                still_used.insert((r.relpath.clone(), r.origin.clone()));
            }
        }
    }
    let rows = load_manifest(store, snap)?;
    let mut freed = 0usize;
    for r in &rows {
        if still_used.contains(&(r.relpath.clone(), r.origin.clone())) {
            continue;
        }
        let p = payload_dir(store, &r.origin).join(&r.relpath);
        if p.exists() {
            freed += fs::metadata(&p).map(|m| m.len() as usize).unwrap_or(0);
            let _ = fs::remove_file(&p);
        }
    }
    // remove manifest + empty dirs of this snap
    let snap_dir = snapshots_dir(store).join(snap);
    let _ = fs::remove_file(manifest_path(store, snap));
    // remove now-empty payload dirs bottom-up
    fn clean_empty(dir: &Path) {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    clean_empty(&p);
                }
            }
        }
        let _ = fs::remove_dir(dir);
    }
    clean_empty(&snap_dir.join("files"));
    let _ = fs::remove_dir(&snap_dir);
    // fix latest pointer if it pointed at pruned snap
    if fs::read_to_string(latest_path(store))
        .map(|s| s.trim() == snap)
        .unwrap_or(false)
    {
        if let Some(newest) = list_snapshots(store)?.last().cloned() {
            fs::write(latest_path(store), format!("{newest}\n"))?;
        } else {
            let _ = fs::remove_file(latest_path(store));
        }
    }
    Ok(freed)
}

/// Info about a snapshot.
#[derive(Debug)]
pub struct SnapInfo {
    /// Snapshot name.
    pub name: String,
    /// File count in manifest.
    pub files: usize,
    /// Payload bytes stored in this snapshot dir.
    pub payload_bytes: u64,
}

/// Summarize a snapshot.
pub fn info(store: &Path, snap: &str) -> io::Result<SnapInfo> {
    let rows = load_manifest(store, snap)?;
    let mut bytes = 0u64;
    let dir = payload_dir(store, snap);
    let mut stack = vec![dir.clone()];
    while let Some(d) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&d) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(md) = fs::metadata(&p) {
                    bytes += md.len();
                }
            }
        }
    }
    Ok(SnapInfo {
        name: snap.to_string(),
        files: rows.len(),
        payload_bytes: bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Serializes tests mutating SIGMAOS_INC_NOW.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn tmpdir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("sigmaos-inc-test-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn manifest_roundtrip() {
        let rows = vec![
            ManifestRow {
                relpath: "a/b.txt".into(),
                size: 3,
                mtime: "1.0".into(),
                origin: "s1".into(),
            },
            ManifestRow {
                relpath: "c.txt".into(),
                size: 0,
                mtime: "2.5".into(),
                origin: "s2".into(),
            },
        ];
        let text = render_manifest(&rows);
        assert_eq!(parse_manifest(&text), rows);
    }

    #[test]
    fn safe_relpath_rejects_traversal() {
        assert!(safe_relpath("a/b/c.txt"));
        assert!(!safe_relpath("../x"));
        assert!(!safe_relpath("a/../b"));
        assert!(!safe_relpath("/abs"));
        assert!(!safe_relpath("a//b"));
    }

    #[test]
    fn incremental_e2e() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("e2e");
        let src = root.join("src");
        let store = root.join("store");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "one").unwrap();
        fs::write(src.join("sub/b.txt"), "two").unwrap();
        std::thread::sleep(Duration::from_millis(20));

        std::env::set_var("SIGMAOS_INC_NOW", "20240101-000000");
        let s1 = run_backup(&src, &store, &[]).unwrap();
        assert_eq!(s1, "20240101-000000");

        // modify one file, add another, delete one
        std::thread::sleep(Duration::from_millis(1100)); // mtime granularity
        fs::write(src.join("a.txt"), "one-changed").unwrap();
        fs::write(src.join("c.txt"), "three").unwrap();
        fs::remove_file(src.join("sub/b.txt")).unwrap();

        std::env::set_var("SIGMAOS_INC_NOW", "20240101-010000");
        let s2 = run_backup(&src, &store, &[]).unwrap();
        assert_eq!(s2, "20240101-010000");

        // s2 stored only a.txt + c.txt
        let info2 = info(&store, &s2).unwrap();
        assert_eq!(info2.files, 2);

        // restore s2 → full logical view
        let out = root.join("out");
        let n = restore(&store, &s2, &out).unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            fs::read_to_string(out.join("a.txt")).unwrap(),
            "one-changed"
        );
        assert_eq!(fs::read_to_string(out.join("c.txt")).unwrap(), "three");
        assert!(!out.join("sub/b.txt").exists());

        // restore s1 still works (point-in-time)
        let out1 = root.join("out1");
        restore(&store, &s1, &out1).unwrap();
        assert_eq!(fs::read_to_string(out1.join("a.txt")).unwrap(), "one");
        assert_eq!(fs::read_to_string(out1.join("sub/b.txt")).unwrap(), "two");

        // verify both
        let (ok, bad) = verify(&store, &s2).unwrap();
        assert_eq!((ok, bad), (2, 0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unchanged_files_reuse_origin() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("reuse");
        let src = root.join("src");
        let store = root.join("store");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("keep.txt"), "stable").unwrap();
        std::env::set_var("SIGMAOS_INC_NOW", "20240101-000000");
        run_backup(&src, &store, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(src.join("new.txt"), "new").unwrap();
        std::env::set_var("SIGMAOS_INC_NOW", "20240101-010000");
        let s2 = run_backup(&src, &store, &[]).unwrap();
        let rows = load_manifest(&store, &s2).unwrap();
        let keep = rows.iter().find(|r| r.relpath == "keep.txt").unwrap();
        assert_eq!(keep.origin, "20240101-000000"); // points at s1
        let new = rows.iter().find(|r| r.relpath == "new.txt").unwrap();
        assert_eq!(new.origin, s2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_frees_unique_payloads() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("prune");
        let src = root.join("src");
        let store = root.join("store");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), "aaa").unwrap();
        std::env::set_var("SIGMAOS_INC_NOW", "20240101-000000");
        let s1 = run_backup(&src, &store, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(src.join("a.txt"), "bbbb").unwrap(); // bigger payload
        std::env::set_var("SIGMAOS_INC_NOW", "20240101-010000");
        let s2 = run_backup(&src, &store, &[]).unwrap();

        // prune s2 → its unique payload freed; s1 still restores a.txt
        let freed = prune(&store, &s2).unwrap();
        assert!(freed >= 4);
        assert!(!snapshots_dir(&store).join(&s2).exists());
        let out = root.join("out");
        restore(&store, &s1, &out).unwrap();
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "aaa");
        assert_eq!(
            latest_snapshot(&store).unwrap().as_deref(),
            Some(s1.as_str())
        );
        let _ = fs::remove_dir_all(&root);
    }
}
