#![forbid(unsafe_code)]
//! SigmaOS-incremental-backup — CLI over manifest-driven snapshots.
//!
//! Commands:
//!   run <src> [store] [--exclude PAT]...   incremental backup
//!   list [store]                           list snapshots
//!   info <store> <snap>                    snapshot summary
//!   restore <store> <snap> <dest>          restore snapshot
//!   verify <store> <snap>                  verify payloads
//!   prune <store> <snap>                   delete snapshot + unique payloads
//!
//! `store` defaults to $SIGMAOS_INC_STORE or
//! ~/.local/share/sigmaos/incremental-backup.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use incremental_backup::{
    default_store, info, list_snapshots, load_manifest, prune, restore, run_backup, verify,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-inc-backup: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-inc-backup <run|list|info|restore|verify|prune> ...");
    ExitCode::from(2)
}

fn store_arg(arg: Option<&String>) -> PathBuf {
    arg.map(PathBuf::from).unwrap_or_else(default_store)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "run" => {
            let Some(src) = args.get(1) else {
                return usage();
            };
            // store is args[2] unless it starts with --
            let store = if args.get(2).is_some_and(|s| !s.starts_with("--")) {
                PathBuf::from(&args[2])
            } else {
                default_store()
            };
            let excludes: Vec<String> = args
                .iter()
                .skip(2)
                .filter_map(|a| a.strip_prefix("--exclude="))
                .map(|s| s.to_string())
                .chain(
                    args.windows(2)
                        .filter(|w| w[0] == "--exclude")
                        .filter_map(|w| w.get(1).cloned()),
                )
                .collect();
            match run_backup(Path::new(src), &store, &excludes) {
                Ok(snap) => {
                    println!("{snap}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("backup failed: {e}")),
            }
        }
        "list" => {
            let store = store_arg(args.get(1));
            match list_snapshots(&store) {
                Ok(snaps) => {
                    for s in snaps {
                        println!("{s}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("cannot list: {e}")),
            }
        }
        "info" => {
            let (Some(store), Some(snap)) = (args.get(1), args.get(2)) else {
                return usage();
            };
            match info(Path::new(store), snap) {
                Ok(i) => {
                    println!(
                        "{}: {} files, {} payload bytes",
                        i.name, i.files, i.payload_bytes
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("info failed: {e}")),
            }
        }
        "restore" => {
            let (Some(store), Some(snap), Some(dest)) = (args.get(1), args.get(2), args.get(3))
            else {
                return usage();
            };
            match restore(Path::new(store), snap, Path::new(dest)) {
                Ok(n) => {
                    println!("restored {n} files -> {dest}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("restore failed: {e}")),
            }
        }
        "verify" => {
            let (Some(store), Some(snap)) = (args.get(1), args.get(2)) else {
                return usage();
            };
            match verify(Path::new(store), snap) {
                Ok((ok, bad)) => {
                    println!("{ok} ok, {bad} missing/corrupt");
                    if bad == 0 {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    }
                }
                Err(e) => fail(format!("verify failed: {e}")),
            }
        }
        "prune" => {
            let (Some(store), Some(snap)) = (args.get(1), args.get(2)) else {
                return usage();
            };
            match prune(Path::new(store), snap) {
                Ok(freed) => {
                    println!("pruned {snap}, ~{freed} bytes freed");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("prune failed: {e}")),
            }
        }
        "manifest" => {
            // debug: dump a snapshot manifest
            let (Some(store), Some(snap)) = (args.get(1), args.get(2)) else {
                return usage();
            };
            match load_manifest(Path::new(store), snap) {
                Ok(rows) => {
                    for r in rows {
                        println!("{}\t{}\t{}\t{}", r.relpath, r.size, r.mtime, r.origin);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("cannot load manifest: {e}")),
            }
        }
        _ => usage(),
    }
}
