//! Putting each checkout where resolution says it goes.
//!
//! On a developer machine every git checkout is a worktree of the root's
//! store for its repository (see [`crate::store`]): detached at the commit
//! resolution selected and read-only, or — on the workspace's topic — on the
//! topic branch and writable. In CI it is a depth-1 copy of exactly that
//! commit, from the per-user cache when there is one, and detached and
//! read-only likewise: what a workspace builds and what a pipeline builds are
//! the same files.
//!
//! A checkout arrives in the form [`Slot::arrival`] gives it — its sources,
//! or the image of its release — and moves between them when that changes.
//! An artefact at a revision that is no release, or of a release with no
//! image, fails the checkout.
//!
//! Nothing is moved that could lose anything: uncommitted changes, or commits
//! no branch, tag or remote holds, fail the entry and leave it where it is.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::artefact::{Artefacts, Pulled};
use crate::config::RepoEntry;
use crate::prefer::Form;
use crate::resolution::Slot;
use crate::store::{Sources, Worktree};

/// Where a git checkout goes.
#[derive(Debug, Clone)]
enum Target {
    /// Detached at a commit, read-only.
    Detached(String),
    /// On a topic branch, writable: the store's own when `developed`, else
    /// one made to track the remote's.
    Branch {
        name: String,
        commit: String,
        developed: bool,
    },
}

impl Target {
    fn commit(&self) -> &str {
        match self {
            Target::Detached(commit) => commit,
            Target::Branch { commit, .. } => commit,
        }
    }
}

/// One command's means of placing checkouts.
pub struct Placer<'a> {
    pub config_root: &'a Path,
    pub sources: &'a Sources,
    pub artefacts: &'a Artefacts,
    pub verbose: bool,
    /// Fetch each store before placing from it. Off, a store is fetched
    /// only when it lacks the commit to place.
    pub fetch: bool,
    /// Replace an artefact even when that loses work placed inside it.
    pub force: bool,
}

impl Placer<'_> {
    /// Put `slot`'s checkout where resolution says, cloning it first when it
    /// is not there. The message says what it holds now.
    pub fn place(&self, slot: &Slot) -> Result<String> {
        let entry = slot.entry();
        let name = slot.directory.as_str();
        let Some(commit) = slot.commit.clone() else {
            bail!(
                "{} has no revision to check out{}",
                name,
                slot.unresolved
                    .as_ref()
                    .map(|r| format!(": {}", r))
                    .unwrap_or_default()
            );
        };
        if slot.form() == Form::Artefact {
            return self.place_artefact(slot, &entry, &commit);
        }
        if crate::prefer::on_disk(self.config_root, name) == Some(Form::Artefact) {
            // The image installed here: the sources take its place.
            crate::artefact::uninstall(self.config_root, name, self.force)?;
        }
        let target = match &slot.topic {
            Some(topic) if self.sources.own_root => Target::Detached(topic.commit.clone()),
            Some(topic) => Target::Branch {
                name: topic.branch.clone(),
                commit: topic.commit.clone(),
                developed: topic.developed,
            },
            None => Target::Detached(commit),
        };
        let placed = self.place_source(&entry, &target)?;
        // A branch or a tag that has it may go from the remote, and the commit
        // would then pass for somebody's work.
        if let (true, Target::Detached(commit)) = (self.sources.own_root, &target) {
            crate::git::mark_placed(&self.config_root.join(name), commit)?;
        }
        Ok(placed)
    }

    /// The checkout of `slot` as a link to the one `beside`. A checkout in the
    /// way goes, unless it holds work and `force` does not say so.
    pub fn link(&self, slot: &Slot, beside: &crate::config::Beside, force: bool) -> Result<String> {
        let name = slot.directory.as_str();
        let root = self
            .config_root
            .canonicalize()
            .unwrap_or_else(|_| self.config_root.to_path_buf());
        let dest = root.join(name);
        let parent = dest.parent().unwrap_or(&root);
        let target = crate::resolve::relative_path(parent, &beside.path);
        let said = format!("{} → {}", name, beside.name);
        if dest.is_symlink() {
            if std::fs::read_link(&dest)? == target {
                return Ok(said);
            }
            if dest.exists() && !crate::ledger::is_link(self.config_root, name) {
                bail!(
                    "a link gitscale did not make is in the way of one to {}; remove it, or set \
                     override = true on this entry",
                    beside.name
                );
            }
            std::fs::remove_file(&dest)?;
        } else if crate::prefer::on_disk(self.config_root, name) == Some(Form::Artefact) {
            crate::artefact::uninstall(self.config_root, name, force)?;
        } else if crate::git::is_checkout(&dest) {
            if let (false, Some(work)) = (force, work_to_lose(self.config_root, name, &[])) {
                bail!(
                    "not replaced by a link to {}: {}; commit and push it, or git scale sync --force to \
                     discard it",
                    beside.name,
                    work
                );
            }
            let store = self
                .sources
                .stores
                .as_ref()
                .map(|stores| stores.repo_path(&crate::ci::remote_url(&slot.url)))
                .filter(|store| crate::store::is_worktree_of(store, &dest));
            if store.is_none() && !force {
                bail!(
                    "not replaced by a link to {}: it is a clone gitscale did not make; remove \
                     it, or use git scale sync --force to",
                    beside.name
                );
            }
            remove_checkout(&dest, store.as_deref())?;
        }
        if dest.is_dir() && crate::artefact::is_empty_dir(&dest) {
            std::fs::remove_dir(&dest)?;
        }
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
        // Before it is there: an interrupted placement must not leave one that
        // passes for somebody else's.
        crate::ledger::record_link(self.config_root, name)?;
        std::os::unix::fs::symlink(&target, &dest)
            .with_context(|| format!("cannot link {}", dest.display()))?;
        Ok(said)
    }

    /// The image of the release — or the build — resolution chose, in place
    /// of any sources.
    fn place_artefact(&self, slot: &Slot, entry: &RepoEntry, commit: &str) -> Result<String> {
        let dest = self.config_root.join(&entry.directory);
        let name = entry.directory.as_str();
        if crate::artefact::image_tag(&entry.revision).is_none() {
            match &slot.chosen {
                Some(chosen) => bail!(
                    "taken as an artefact, but {} asks for {}, which is not a release",
                    chosen.by,
                    entry.revision
                ),
                None => bail!(
                    "taken as an artefact, but nothing asks for a release of it: it follows \
                     its default branch"
                ),
            }
        }
        if crate::git::is_checkout(&dest) {
            // Asked before the sources go, so a missing image leaves them.
            self.artefacts.check_image(entry)?;
            self.remove_source(entry, &dest)?;
        }
        Ok(
            match self.artefacts.pull(entry, &dest, commit, self.force)? {
                Pulled::Updated(tag) => format!("{} (artefact {})", name, tag),
                Pulled::Current(tag) => format!("{} (artefact {}, up to date)", name, tag),
            },
        )
    }

    /// A source checkout replaced by its artefact — its form changed, or it
    /// left the topic — taken away so the image can go in its place. Refused
    /// while it holds work.
    fn remove_source(&self, entry: &RepoEntry, dest: &Path) -> Result<()> {
        if let Some(work) = work_to_lose(self.config_root, &entry.directory, &[]) {
            bail!(
                "not replaced by its artefact: {}; commit and push it, or discard it, then pull \
                 again",
                work
            );
        }
        let stores = self.sources.stores.as_ref();
        let store = stores.map(|stores| stores.repo_path(&crate::git::remote_url(entry)));
        remove_checkout(dest, store.as_deref())
    }

    /// A git checkout at `target`.
    fn place_source(&self, entry: &RepoEntry, target: &Target) -> Result<String> {
        let dest = self.config_root.join(&entry.directory);
        let name = entry.directory.as_str();
        if dest.exists() && !crate::git::is_checkout(&dest) && !crate::artefact::is_empty_dir(&dest)
        {
            bail!(
                "{} exists but holds no git repository; `git scale clean -fd {}` removes it",
                dest.display(),
                name
            );
        }
        let mut notes = Vec::new();
        match &self.sources.stores {
            Some(stores) => {
                let url = crate::git::remote_url(entry);
                let store = if self.fetch {
                    stores.update(&url)?
                } else {
                    stores.ready(&url, target.commit())?
                };
                if crate::git::is_checkout(&dest) {
                    match crate::store::identify(&store, &dest) {
                        Worktree::Ours => {}
                        Worktree::Repaired => notes.push("repaired after a move".to_string()),
                        Worktree::Foreign => bail!(
                            "not a gitscale worktree; move your changes out, delete it and run \
                             git scale sync"
                        ),
                    }
                } else {
                    crate::store::add_worktree(&store, &dest, target.commit())?;
                    if matches!(target, Target::Detached(_)) {
                        crate::git::apply_readonly(&dest)?;
                    }
                }
                move_to(&dest, target)?;
            }
            None => {
                let commit = target.commit();
                if crate::git::is_checkout(&dest) {
                    self.ci_refresh(entry, &dest, commit)?;
                } else {
                    self.ci_clone(entry, &dest, commit)?;
                }
                crate::git::apply_readonly(&dest)?;
            }
        }
        if let Target::Branch { name: branch, .. } = target {
            notes.insert(0, format!("on {}", branch));
        }
        Ok(if notes.is_empty() {
            name.to_string()
        } else {
            format!("{} ({})", name, notes.join(", "))
        })
    }

    /// CI: a new checkout of `commit` at depth 1 — a local clone of the
    /// cache's snapshot pin when there is a cache, otherwise one commit
    /// fetched from the remote.
    fn ci_clone(&self, entry: &RepoEntry, dest: &Path, commit: &str) -> Result<()> {
        let progress = if self.verbose {
            "--progress"
        } else {
            "--quiet"
        };
        if let Some(cache) = &self.sources.cache {
            if let Some(pinned) = cache.pin(&crate::git::remote_url(entry), commit)? {
                let from = pinned.entry.to_string_lossy().to_string();
                let dest_str = dest.to_string_lossy().to_string();
                if dest.is_dir() {
                    std::fs::remove_dir(dest)
                        .with_context(|| format!("cannot remove {}", dest.display()))?;
                }
                crate::git::run_git(
                    &[
                        "clone",
                        // Without this the job clones every other pin too.
                        "--single-branch",
                        "--branch",
                        &pinned.reference,
                        "--no-checkout",
                        progress,
                        &from,
                        &dest_str,
                    ],
                    None,
                    true,
                )?;
                // `origin` names the cache entry; the checkout's remote has to
                // be the real one, for anything run in it by hand.
                crate::git::reconcile_remote(entry, self.config_root)?;
                crate::git::run_git(
                    &["checkout", "--quiet", "--detach", &pinned.sha],
                    Some(dest),
                    true,
                )?;
                crate::git::run_git(&["branch", "-D", &pinned.reference], Some(dest), false)?;
                return Ok(());
            }
        }
        std::fs::create_dir_all(dest)
            .with_context(|| format!("cannot create {}", dest.display()))?;
        crate::git::run_git(&["init", "--quiet"], Some(dest), true)?;
        crate::git::run_git(
            &["remote", "add", "origin", &crate::git::remote_url(entry)],
            Some(dest),
            true,
        )?;
        fetch_commit(entry, dest, commit)?;
        crate::git::run_git(
            &["checkout", "--quiet", "--detach", commit],
            Some(dest),
            true,
        )?;
        Ok(())
    }

    /// CI: an existing checkout moved to `commit`, fetched at depth 1. A CI
    /// checkout holds nobody's work, so the move is forced.
    fn ci_refresh(&self, entry: &RepoEntry, dest: &Path, commit: &str) -> Result<()> {
        if crate::git::resolve_ref(dest, "HEAD").as_deref() == Some(commit) {
            return Ok(());
        }
        crate::git::ensure_ci_remote(entry, dest)?;
        let have = crate::git::ref_exists(dest, &format!("{}^{{commit}}", commit));
        if !have {
            let pinned = match &self.sources.cache {
                Some(cache) => cache.pin(&crate::git::remote_url(entry), commit)?,
                None => None,
            };
            match pinned {
                Some(pinned) => {
                    let from = pinned.entry.to_string_lossy().to_string();
                    crate::git::run_git(
                        &["fetch", "--depth", "1", "--quiet", &from, &pinned.reference],
                        Some(dest),
                        true,
                    )?;
                }
                None => fetch_commit(entry, dest, commit)?,
            }
        }
        crate::git::restore_writable(dest)?;
        crate::git::run_git(
            &["checkout", "--quiet", "-f", "--detach", commit],
            Some(dest),
            true,
        )?;
        Ok(())
    }
}

/// Bring `commit` into the checkout at `dest` at depth 1: by its SHA, and —
/// for a remote that will not serve a bare commit — by the revision that
/// names it.
fn fetch_commit(entry: &RepoEntry, dest: &Path, commit: &str) -> Result<()> {
    let fetch = |what: &str| {
        crate::git::run_git(
            &["fetch", "--depth", "1", "--quiet", "origin", what],
            Some(dest),
            false,
        )
        .is_ok_and(|o| o.status.success())
    };
    let have = || crate::git::ref_exists(dest, &format!("{}^{{commit}}", commit));
    if fetch(commit) && have() {
        return Ok(());
    }
    if !entry.revision.is_empty()
        && !crate::git::is_full_sha(&entry.revision)
        && fetch(&entry.revision)
        && have()
    {
        return Ok(());
    }
    bail!(
        "cannot fetch {} of {}",
        crate::git::short_sha(commit),
        entry.repo_url
    )
}

/// Move the worktree at `dest` to `target`, if it is not there already.
fn move_to(dest: &Path, target: &Target) -> Result<()> {
    let branch = crate::git::current_branch(dest);
    let head = crate::git::resolve_ref(dest, "HEAD");
    match target {
        Target::Detached(commit) => {
            if branch.is_none() && head.as_deref() == Some(commit.as_str()) {
                return Ok(());
            }
            // Off a branch: its commits stay on it, so nothing is lost there;
            // a detached HEAD's own commits are checked.
            crate::git::ensure_switchable(dest, None, false)?;
            crate::git::restore_writable(dest)?;
            let moved = crate::git::move_checkout(dest, &["--detach", commit]);
            crate::git::apply_readonly(dest)?;
            moved
        }
        Target::Branch {
            name, developed, ..
        } => {
            if branch.as_deref() != Some(name.as_str()) {
                // Onto the topic: uncommitted edits come along, as with
                // `git checkout`, which refuses one that conflicts.
                crate::git::ensure_switchable(dest, None, true)?;
                crate::git::restore_writable(dest)?;
                if *developed {
                    crate::git::move_checkout(dest, &[name])?;
                } else {
                    let tracking = format!("origin/{}", name);
                    crate::git::move_checkout(dest, &["-b", name, "--track", &tracking])?;
                }
            }
            crate::git::fast_forward(dest)
        }
    }
}

/// Put the checkout at `dest`, detached at its pin, on a new branch `name`
/// at the commit it is at — what `git topic join` does — and make it
/// writable.
pub fn start_branch(dest: &Path, name: &str) -> Result<()> {
    crate::git::restore_writable(dest)?;
    crate::git::run_git(&["switch", "--quiet", "-c", name], Some(dest), true)
        .with_context(|| format!("cannot create branch {}", name))?;
    Ok(())
}

/// Carry the children on topic `from` to `to`, the branch the root was just
/// created on from it: each worktree of this root's stores on `from` (or
/// `from@v<major>`) gets the same branch of `to` at its current commit,
/// uncommitted edits included. Returns the checkouts carried.
pub fn carry(sources: &Sources, config_root: &Path, from: &str, to: &str) -> Vec<String> {
    let Some(stores) = &sources.stores else {
        return Vec::new();
    };
    let root = config_root
        .canonicalize()
        .unwrap_or_else(|_| config_root.to_path_buf());
    let mut carried = Vec::new();
    for store in stores.all() {
        for (path, branch) in worktrees(&store) {
            if !path.starts_with(&root) || path == root {
                continue;
            }
            let suffix = match branch.strip_prefix(from) {
                Some(rest) if rest.is_empty() || rest.starts_with("@v") => rest.to_string(),
                _ => continue,
            };
            let new = format!("{}{}", to, suffix);
            if crate::git::ref_exists(&store, &format!("refs/heads/{}", new)) {
                continue;
            }
            let switched =
                crate::git::run_git(&["switch", "--quiet", "-c", &new], Some(&path), true);
            if switched.is_ok() {
                carried.push(
                    path.strip_prefix(&root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    carried
}

/// Carry topic `from` to `to` in the stores themselves, for a topic started
/// from one the root is not on: each store with a branch `from` (or
/// `from@v<major>`) gets the same branch of `to` at the same commit, which
/// placement then puts its checkout on. Returns how many were made.
pub fn carry_branches(sources: &Sources, from: &str, to: &str) -> usize {
    let Some(stores) = &sources.stores else {
        return 0;
    };
    let mut made = 0;
    for store in stores.all() {
        let listed = crate::git::query(
            &store,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
        )
        .unwrap_or_default();
        for branch in listed.lines() {
            let suffix = match branch.strip_prefix(from) {
                Some(rest) if rest.is_empty() || rest.starts_with("@v") => rest,
                _ => continue,
            };
            let new = format!("{}{}", to, suffix);
            if crate::git::ref_exists(&store, &format!("refs/heads/{}", new)) {
                continue;
            }
            let made_one = crate::git::run_git(
                &[
                    "branch",
                    "--quiet",
                    "--no-track",
                    &new,
                    &format!("refs/heads/{}", branch),
                ],
                Some(&store),
                true,
            );
            if made_one.is_ok() {
                made += 1;
            }
        }
    }
    made
}

/// Each worktree of `store` that is on a branch: its path and the branch.
pub fn worktrees(store: &Path) -> Vec<(PathBuf, String)> {
    let Some(listing) = crate::git::query(store, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut path: Option<PathBuf> = None;
    for line in listing.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if let Some(branch) = line.strip_prefix("branch refs/heads/") {
            if let Some(p) = &path {
                found.push((
                    p.canonicalize().unwrap_or_else(|_| p.clone()),
                    branch.to_string(),
                ));
            }
        }
    }
    found
}

/// What `git topic leave` and promotion do to a joined checkout:
/// detached at `commit`, read-only again, its branch `branch` deleted from
/// the store. Refused while the checkout holds work nothing else has —
/// `planted` are the links gitscale put there, which are not. `released`
/// says a tag already holds the branch's content: commits no remote has are
/// then what a squash left behind, not work.
pub fn stop_branch(
    dest: &Path,
    branch: &str,
    commit: &str,
    planted: &[String],
    released: bool,
) -> Result<()> {
    let work = if released {
        crate::git::uncommitted(dest, planted).map(|n| {
            format!(
                "{} uncommitted",
                crate::cache::plural(n, "change", "changes")
            )
        })
    } else {
        // The branch that goes may not be the one the checkout is on.
        crate::git::local_work(dest, planted).or_else(|| {
            let ahead = crate::git::query(
                dest,
                &[
                    "rev-list",
                    "--count",
                    &format!("refs/heads/{}", branch),
                    "--not",
                    "--remotes",
                    "--tags",
                ],
            )?
            .trim()
            .parse::<usize>()
            .ok()?;
            (ahead > 0).then(|| {
                format!(
                    "{} not pushed on {}",
                    crate::cache::plural(ahead, "commit", "commits"),
                    branch
                )
            })
        })
    };
    if let Some(work) = work {
        bail!("it has {}; commit and push it, or discard it, first", work);
    }
    crate::git::restore_writable(dest)?;
    crate::git::run_git(
        &["checkout", "--quiet", "--detach", commit],
        Some(dest),
        true,
    )?;
    crate::git::apply_readonly(dest)?;
    // Everything on it is pushed, or released — checked above — so nothing
    // is lost however the branch was merged.
    crate::git::run_git(&["branch", "--quiet", "-D", branch], Some(dest), true)?;
    Ok(())
}

/// What deleting the checkout at `dest` would lose, or `None`: its own
/// changes, other than the `planted` links, or commits, and those of what is
/// placed in it, which git does not show.
fn work_to_lose(config_root: &Path, directory: &str, planted: &[String]) -> Option<String> {
    let dest = &config_root.join(directory);
    // A status git cannot read says nothing is safe to delete.
    if crate::git::porcelain(dest).is_none() {
        return Some("its git status cannot be read".to_string());
    }
    if let Some(work) = crate::git::local_work(dest, planted) {
        return Some(work);
    }
    if crate::git::unfinished(dest) {
        return Some("a rebase or a merge is not finished in it".to_string());
    }
    work_within(config_root, directory)
}

/// What taking away the directory at `directory` would lose of the checkouts
/// placed inside it, which its own status does not show, or `None`: those the
/// root placed there, and those the checkout there placed.
pub fn work_within(config_root: &Path, directory: &str) -> Option<String> {
    let dest = &config_root.join(directory);
    // Of every kind: one recorded as an artefact may be its sources by now.
    let nested = crate::ledger::checkouts(config_root)
        .into_iter()
        .filter_map(|dir| {
            let inside = Path::new(&dir).strip_prefix(directory).ok()?;
            (!inside.as_os_str().is_empty()).then(|| inside.to_string_lossy().into_owned())
        })
        .find(|inside| goes_with_work(dest, inside));
    // Asked of an artefact, git would answer for the repository around it.
    let placed = if crate::git::is_checkout(dest) {
        work_inside(dest)
    } else {
        Vec::new()
    };
    placed.into_iter().next().or(nested).map(|inner| {
        if crate::git::unfinished(&dest.join(&inner)) {
            format!("a rebase or a merge is not finished in {}", inner)
        } else {
            format!("work not pushed in {}", inner)
        }
    })
}

/// Whether there is a checkout at `directory` and taking it away would lose
/// work: a branch or a stash in its store stays there, and does not count.
pub fn goes_with_work(config_root: &Path, directory: &str) -> bool {
    let dest = config_root.join(directory);
    if !crate::git::is_checkout(&dest) || dest.is_symlink() {
        return false;
    }
    if in_store(&dest) {
        work_to_lose(config_root, directory, &[]).is_some()
    } else {
        crate::git::is_tree_modified(&dest)
    }
}

/// Whether the checkout at `dest` is a worktree of a store, which keeps its
/// branches and its stash when it goes; a clone's go with it.
fn in_store(dest: &Path) -> bool {
    crate::git::common_dir(dest)
        .map(|common| common.canonicalize().unwrap_or(common))
        .is_some_and(|common| crate::config::child_of(&common).is_some())
}

/// The dependencies placed in the checkout at `dest` that hold work deleting
/// them would lose, relative to it: commits made on a detached one,
/// uncommitted changes on a branch — whose commits stay in the store — and
/// anything of a clone's. What a build wrote over a detached one is nobody's
/// work. Asked of its own record, so one that was an own root when they were
/// placed, and no longer is, still counts.
pub fn work_inside(dest: &Path) -> Vec<String> {
    crate::ledger::git_checkouts(dest)
        .into_iter()
        .filter(|dir| {
            let inner = dest.join(dir);
            if !crate::git::is_checkout(&inner) || inner.is_symlink() {
                return false;
            }
            if !in_store(&inner) {
                return crate::git::is_tree_modified(&inner);
            }
            let lost = if crate::git::current_branch(&inner).is_some() {
                crate::git::may_have_changes(&inner, &[])
            } else {
                crate::git::porcelain(&inner).is_none() || crate::git::unpushed(&inner) > 0
            };
            lost || crate::git::unfinished(&inner) || !work_inside(&inner).is_empty()
        })
        .collect()
}

/// Where a checkout's own git directory records that it joined a topic from
/// nothing: a lazy repository `git topic join` placed. It goes with the
/// checkout.
const WOKEN: &str = "gitscale-woken";

/// Record that the checkout at `dest` joined the topic from nothing.
pub fn mark_woken(dest: &Path) -> Result<()> {
    let marker = crate::git::git_path(dest, WOKEN)
        .ok_or_else(|| anyhow::anyhow!("{} is not a git checkout", dest.display()))?;
    std::fs::write(&marker, "").with_context(|| format!("cannot write {}", marker.display()))
}

/// Whether the checkout at `dest` joined the topic from nothing, so leaving
/// it goes back to nothing.
pub fn was_woken(dest: &Path) -> bool {
    crate::git::is_checkout(dest)
        && crate::git::git_path(dest, WOKEN).is_some_and(|marker| marker.is_file())
}

/// What became of a lazy checkout asked to go.
#[derive(Debug, PartialEq, Eq)]
pub enum Dropped {
    Removed,
    /// Kept, and why: the work it holds.
    Kept(String),
    /// Nothing there, or a link.
    Absent,
}

/// Delete the checkout at `dest`, a worktree of `store` or a clone. Through
/// the store, or git refuses to check anything out there again.
fn remove_checkout(dest: &Path, store: Option<&Path>) -> Result<()> {
    crate::git::restore_writable(dest)?;
    let Some(store) = store else {
        return std::fs::remove_dir_all(dest)
            .with_context(|| format!("cannot remove {}", dest.display()));
    };
    let dest = dest.to_string_lossy();
    crate::git::run_git(&["worktree", "remove", "--force", &dest], Some(store), true)?;
    Ok(())
}

/// Take away the checkout of the lazy repository at `url`, at `directory`,
/// when that loses nothing: uncommitted changes, other than the `planted`
/// links, or commits no remote has keep a source checkout. An artefact's
/// image holds nothing of its own, and goes unless a checkout inside it does.
pub fn drop_lazy(
    config_root: &Path,
    directory: &str,
    url: &str,
    planted: &[String],
    stores: Option<&crate::store::Stores>,
) -> Result<Dropped> {
    let dest = config_root.join(directory);
    if dest.is_symlink() || dest.symlink_metadata().is_err() {
        return Ok(Dropped::Absent);
    }
    if !crate::git::is_checkout(&dest) {
        if crate::artefact::installed(config_root, directory).is_none() {
            return Ok(Dropped::Absent);
        }
        if let Some(work) = work_within(config_root, directory) {
            return Ok(Dropped::Kept(work));
        }
        crate::artefact::uninstall(config_root, directory, false)?;
        crate::ledger::forget(config_root, directory)?;
        return Ok(Dropped::Removed);
    }
    if let Some(work) = work_to_lose(config_root, directory, planted) {
        return Ok(Dropped::Kept(work));
    }
    let store = stores.map(|stores| stores.repo_path(&crate::ci::remote_url(url)));
    remove_checkout(&dest, store.as_deref())?;
    crate::ledger::forget(config_root, directory)?;
    Ok(Dropped::Removed)
}
