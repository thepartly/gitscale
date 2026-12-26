//! The checkouts gitscale manages in a workspace, kept so it can tell which
//! directories are its own once nothing asks for them any more.
//!
//! A checkout stops being needed when its entry is removed or renamed in the
//! root config, or when no repository asks for an implicit dependency any
//! more. The config alone cannot say what used to be there; this record can.
//! `clone` and `pull` write down every checkout of the workspace that is on
//! disk — so a workspace made before the record existed is covered from its
//! first pull — and `sync` removes the ones resolution no longer wants.
//!
//! It lives beside the artefact install records: in the workspace's git
//! directory, per worktree, or `.gitscale/` beside a config that is not the
//! top of a repository. Never inside a checkout.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::RepoEntry;

const FILE: &str = "checkouts.json";

/// What a recorded checkout is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recorded {
    Git,
    Artefact,
    /// In an own root: a link to a checkout beside it.
    Link,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Ledger {
    /// By directory, relative to the config.
    checkouts: BTreeMap<String, Recorded>,
}

fn path(config_root: &Path) -> PathBuf {
    file(config_root, FILE)
}

fn file(config_root: &Path, name: &str) -> PathBuf {
    let in_git = if crate::git::is_repo_root(config_root) {
        crate::git::git_path(config_root, &format!("gitscale/{}", name))
    } else {
        None
    };
    in_git.unwrap_or_else(|| config_root.join(".gitscale").join(name))
}

fn load(config_root: &Path) -> Ledger {
    fs::read(path(config_root))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(config_root: &Path, ledger: &Ledger) -> Result<()> {
    let file = path(config_root);
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let partial = file.with_extension("partial");
    fs::write(&partial, serde_json::to_vec_pretty(ledger)?)
        .with_context(|| format!("cannot write {}", partial.display()))?;
    fs::rename(&partial, &file).with_context(|| format!("cannot write {}", file.display()))
}

/// What is at `directory` now, if it is a checkout gitscale could have made:
/// a git checkout of its own, an installed artefact, or a link. A link is
/// recorded only by [`record_link`]: any other is somebody else's. Nothing,
/// when a link leads there: it is in the tree that points at.
fn found(config_root: &Path, entry_dir: &str) -> Option<Recorded> {
    let through_link = Path::new(entry_dir)
        .ancestors()
        .skip(1)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| config_root.join(dir).is_symlink());
    if through_link {
        return None;
    }
    let dest = config_root.join(entry_dir);
    if dest.is_symlink() {
        return Some(Recorded::Link);
    }
    if crate::git::is_checkout(&dest) {
        return Some(Recorded::Git);
    }
    crate::artefact::installed(config_root, entry_dir).map(|_| Recorded::Artefact)
}

/// Record every checkout of `entries` that is on disk now.
pub fn record(config_root: &Path, entries: &[RepoEntry]) -> Result<()> {
    let mut ledger = load(config_root);
    let before = ledger.checkouts.len();
    let mut changed = false;
    for entry in entries {
        let found = found(config_root, &entry.directory);
        if let Some(kind) = found.filter(|kind| *kind != Recorded::Link) {
            if ledger.checkouts.insert(entry.directory.clone(), kind) != Some(kind) {
                changed = true;
            }
        }
    }
    if changed || ledger.checkouts.len() != before {
        save(config_root, &ledger)?;
    }
    Ok(())
}

/// Recorded checkouts no entry of `entries` is any more, that are still on
/// disk as what was recorded — and that hold no checkout still wanted inside
/// them.
pub fn left_behind(config_root: &Path, entries: &[RepoEntry]) -> Vec<(String, Recorded)> {
    let ledger = load(config_root);
    ledger
        .checkouts
        .into_iter()
        .filter(|(dir, kind)| {
            !entries
                .iter()
                .any(|e| e.directory == *dir || Path::new(&e.directory).starts_with(Path::new(dir)))
                && found(config_root, dir) == Some(*kind)
        })
        .collect()
}

/// Checkouts are placed at once, and each link is recorded as it is made.
static LINKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Record the link gitscale makes at `directory`.
pub fn record_link(config_root: &Path, directory: &str) -> Result<()> {
    let _linking = LINKING.lock().unwrap_or_else(|e| e.into_inner());
    let mut ledger = load(config_root);
    let before = ledger
        .checkouts
        .insert(directory.to_string(), Recorded::Link);
    if before != Some(Recorded::Link) {
        save(config_root, &ledger)?;
    }
    Ok(())
}

/// Whether the symlink at `directory` is one gitscale made.
pub fn is_link(config_root: &Path, directory: &str) -> bool {
    config_root.join(directory).is_symlink()
        && load(config_root).checkouts.get(directory) == Some(&Recorded::Link)
}

/// Whether gitscale made a link here to the checkout at `target`.
pub fn links_to(config_root: &Path, target: &Path) -> bool {
    let target = target.canonicalize().ok();
    load(config_root).checkouts.iter().any(|(dir, kind)| {
        let link = config_root.join(dir);
        *kind == Recorded::Link && link.is_symlink() && link.canonicalize().ok() == target
    })
}

/// Every checkout recorded, in any form.
pub fn checkouts(config_root: &Path) -> Vec<String> {
    load(config_root).checkouts.into_keys().collect()
}

/// Every git checkout recorded, whether or not it is still wanted.
pub fn git_checkouts(config_root: &Path) -> Vec<String> {
    load(config_root)
        .checkouts
        .into_iter()
        .filter(|(_, kind)| *kind == Recorded::Git)
        .map(|(dir, _)| dir)
        .collect()
}

/// Forget `directory`: removed, or found to be something else now.
pub fn forget(config_root: &Path, directory: &str) -> Result<()> {
    let mut ledger = load(config_root);
    if ledger.checkouts.remove(directory).is_some() {
        save(config_root, &ledger)?;
    }
    Ok(())
}

/// Drop what is recorded but no longer on disk as recorded, so the record
/// does not grow with every checkout a workspace ever had.
pub fn prune(config_root: &Path) -> Result<()> {
    let mut ledger = load(config_root);
    let before = ledger.checkouts.len();
    ledger
        .checkouts
        .retain(|dir, kind| found(config_root, dir) == Some(*kind));
    if ledger.checkouts.len() != before {
        save(config_root, &ledger)?;
    }
    Ok(())
}

/// The lazy repositories a command of one CI job named, by URL.
#[derive(Debug, Default, Serialize, Deserialize)]
struct NamedInJob {
    job: String,
    urls: std::collections::BTreeSet<String>,
}

const NAMED: &str = "named-in-job.json";

/// In CI, the lazy repositories an earlier command of this same job named,
/// by URL: a later command keeps them placed. A build directory reused from
/// another job carries none over, since that job's checkouts are nothing
/// this one asked for. Empty outside CI, and where the platform names no job.
pub fn named_in_job(config_root: &Path) -> Vec<String> {
    let Some(job) = crate::ci::job_id() else {
        return Vec::new();
    };
    fs::read(file(config_root, NAMED))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<NamedInJob>(&bytes).ok())
        .filter(|named| named.job == job)
        .map(|named| named.urls.into_iter().collect())
        .unwrap_or_default()
}

/// Record, in CI, that this job named the lazy repositories at `urls`.
pub fn record_named_in_job(config_root: &Path, urls: &[String]) -> Result<()> {
    let Some(job) = crate::ci::job_id() else {
        return Ok(());
    };
    let mut named = NamedInJob {
        job: job.clone(),
        urls: named_in_job(config_root).into_iter().collect(),
    };
    named
        .urls
        .extend(urls.iter().map(|u| crate::urls::normalize(u)));
    let path = file(config_root, NAMED);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    fs::write(&path, serde_json::to_vec_pretty(&named)?)
        .with_context(|| format!("cannot write {}", path.display()))
}
