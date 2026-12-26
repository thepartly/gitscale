//! An own root: a child its root declares `recursive = false`, which is the
//! workspace of its own dependencies — in a root that groups repositories,
//! each a root of its own.

use crate::support::resolution::{repos, tag_commit, tagged};
use crate::support::worktrees::{branch, commit_in, git, gs, head, identity, ok, writable};
use crate::support::{edit, run_git_pub, CliOutput, TestEnv};
use gitscale::trust::ALLOW_ENV;
use std::path::{Path, PathBuf};

/// `lib` at v1.0.0 and v2.0.0; `app` pinning the first and `web` the second,
/// both as `imports/lib`; `plain`, with no config; and a root on topic `feat`
/// that groups all four, none of them recursive.
struct Group {
    env: TestEnv,
    lib: PathBuf,
    app: PathBuf,
    ws: PathBuf,
}

fn group(name: &str) -> Group {
    group_with(name, "")
}

/// [`group`], with `extra` at the top of `app`'s config.
fn group_with(name: &str, extra: &str) -> Group {
    let env = TestEnv::new(name);
    let lib = tagged(&env, "lib", &[("v1.0.0", ""), ("v2.0.0", "")]);
    let importing =
        |revision: &str| repos(&[("imports/lib", &lib, &format!(", revision = \"{revision}\""))]);
    let app = env.create_bare_repo(
        "app",
        "main",
        &[
            ("app.txt", "app"),
            (
                ".gitscale.toml",
                &format!("{}{}", extra, importing("v1.0.0")),
            ),
        ],
    );
    let web = env.create_bare_repo("web", "main", &[(".gitscale.toml", &importing("v2.0.0"))]);
    let plain = env.create_bare_repo("plain", "main", &[("p.txt", "p")]);
    let own = ", recursive = false";
    let root = env.create_bare_repo(
        "root",
        "main",
        &[(
            ".gitscale.toml",
            &repos(&[
                ("repos/app", &app, own),
                ("repos/web", &web, own),
                ("repos/lib", &lib, own),
                ("repos/plain", &plain, own),
            ]),
        )],
    );
    let ws = env.repos_remote.join("ws");
    run_git_pub(
        &env.repos_remote,
        &["clone", "-q", root.to_str().unwrap(), ws.to_str().unwrap()],
    );
    identity(&ws);
    ok(&gs(&ws, &["sync"]));
    ok(&gs(&ws, &["topic", "start", "feat"]));
    Group { env, lib, app, ws }
}

impl Group {
    fn dir(&self, dir: &str) -> PathBuf {
        self.ws.join(dir)
    }

    fn join(&self, dirs: &[&str]) {
        let mut args = vec!["topic", "join"];
        args.extend_from_slice(dirs);
        ok(&gs(&self.ws, &args));
    }
}

/// `gitscale hook run` for `hook` in `dir`, as a shim runs it — with
/// `--child` — or as a repository's own committed copy of the hook does.
fn hook_in(dir: &Path, hook: &str, as_child: bool) -> CliOutput {
    hook_with(dir, hook, as_child, &[])
}

/// [`hook_in`], with `env` as git exports it.
fn hook_with(dir: &Path, hook: &str, as_child: bool, env: &[(&str, &str)]) -> CliOutput {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_gitscale"));
    cmd.args(["hook", "run", hook]);
    if as_child {
        cmd.arg("--child").arg(dir);
    }
    let out = cmd
        .arg("-C")
        .arg(dir)
        .env("GITSCALE_HOOK", hook)
        .env(ALLOW_ENV, "*")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    CliOutput {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        success: out.status.success(),
    }
}

/// Joining an own root places what it declares, at its own pins: two that
/// pin one library at different versions each get their own.
#[test]
fn normal_001_joining_places_its_dependencies_at_its_own_pins() {
    let g = group("own_join");
    assert!(!g.dir("repos/app/imports/lib").exists());
    g.join(&["repos/app", "repos/web"]);
    for (dir, tag) in [("repos/app", "v1.0.0"), ("repos/web", "v2.0.0")] {
        let lib = g.dir(dir).join("imports/lib");
        assert_eq!(head(&lib), tag_commit(&g.lib, tag), "{}", dir);
        assert_eq!(branch(&lib), None);
        assert!(!writable(&lib.join("README.md")));
        assert_eq!(branch(&g.dir(dir)).as_deref(), Some("feat"));
    }
}

/// Inside an own root, the commands about dependencies are about its own.
#[test]
fn normal_002_inside_one_ls_sync_and_require_are_its_own() {
    let g = group("own_commands");
    g.join(&["repos/app", "repos/web"]);
    let app = g.dir("repos/app");
    let listed = gs(&app, &["ls"]);
    ok(&listed);
    assert!(listed.stdout.contains("imports/lib"), "{}", listed.stdout);
    assert!(!listed.stdout.contains("repos/"), "{}", listed.stdout);

    let config = std::fs::read_to_string(app.join(".gitscale.toml")).unwrap();
    edit(
        &app.join(".gitscale.toml"),
        &config.replace("v1.0.0", "v2.0.0"),
    );
    ok(&gs(&app, &["sync"]));
    assert_eq!(head(&app.join("imports/lib")), tag_commit(&g.lib, "v2.0.0"));

    let other = g.env.create_bare_repo("other", "main", &[("o.txt", "o")]);
    let before = std::fs::read_to_string(g.dir(".gitscale.toml")).unwrap();
    ok(&gs(
        &app,
        &["require", "imports/other", other.to_str().unwrap(), "main"],
    ));
    assert!(app.join("imports/other/o.txt").is_file());
    assert_eq!(
        std::fs::read_to_string(g.dir(".gitscale.toml")).unwrap(),
        before
    );
}

/// Topic commands and forwarded git commands are the outer root's, from
/// inside an own root and from inside one of its dependencies.
#[test]
fn normal_003_topic_and_git_commands_act_on_the_outer_root() {
    let g = group("own_outer");
    g.join(&["repos/app"]);
    for dir in ["repos/app", "repos/app/imports/lib"] {
        let at = g.dir(dir);
        let topic = gs(&at, &["topic"]);
        ok(&topic);
        assert_eq!(topic.stdout.trim(), "feat", "{}", dir);
        let status = gs(&at, &["status", "--short", "--branch"]);
        ok(&status);
        assert!(status.stdout.contains("repos/app"), "{}", status.stdout);
        let up = std::iter::repeat_n("..", dir.split('/').count())
            .collect::<Vec<_>>()
            .join("/");
        ok(&gs(&at, &["topic", "join", &format!("{}/repos/web", up)]));
        assert_eq!(branch(&g.dir("repos/web")).as_deref(), Some("feat"));
        ok(&gs(&g.ws, &["topic", "leave", "repos/web"]));
    }
}

/// A sync at the outer root places the dependencies of each own root on a
/// branch, or that has some, and none for one that is only checked out.
#[test]
fn normal_004_an_outer_sync_places_those_in_use_only() {
    let g = group("own_outer_sync");
    g.join(&["repos/app"]);
    std::fs::remove_dir_all(g.dir("repos/app/imports")).unwrap();
    ok(&gs(&g.ws, &["sync"]));
    assert!(g.dir("repos/app/imports/lib/VERSION").is_file());
    assert!(!g.dir("repos/web/imports").exists());

    // Detached, at a commit that pins another version: it follows.
    let app = g.dir("repos/app");
    let config = std::fs::read_to_string(app.join(".gitscale.toml")).unwrap();
    ok(&gs(&g.ws, &["topic", "leave", "repos/app"]));
    g.env.push_commit(
        &g.app,
        "main",
        ".gitscale.toml",
        &config.replace("v1.0.0", "v2.0.0"),
    );
    ok(&gs(&g.ws, &["sync"]));
    assert_eq!(branch(&app), None);
    assert_eq!(head(&app.join("imports/lib")), tag_commit(&g.lib, "v2.0.0"));
}

/// A dependency follows the remote's branch of the same name as its own
/// root's, detached as in CI, and goes back to its pin with that branch.
#[test]
fn normal_005_a_dependency_follows_the_remotes_branch_detached() {
    let g = group("own_follow");
    g.join(&["repos/app"]);
    let lib = g.dir("repos/app/imports/lib");
    run_git_pub(&g.lib, &["branch", "feat", "main"]);
    let tip = g.env.push_commit(&g.lib, "feat", "new.txt", "new");
    ok(&gs(&g.dir("repos/app"), &["sync"]));
    assert_eq!(head(&lib), tip);
    assert_eq!(branch(&lib), None);
    assert!(!writable(&lib.join("new.txt")));

    // Rewritten, then deleted: no ref holds the commit it is at.
    run_git_pub(&g.lib, &["branch", "-f", "feat", "main"]);
    let rewritten = g.env.push_commit(&g.lib, "feat", "new.txt", "rewritten");
    ok(&gs(&g.dir("repos/app"), &["sync"]));
    assert_eq!(head(&lib), rewritten);
    run_git_pub(&g.lib, &["branch", "-D", "feat"]);
    ok(&gs(&g.dir("repos/app"), &["sync"]));
    assert_eq!(head(&lib), tag_commit(&g.lib, "v1.0.0"));

    // A commit somebody made on top is work, and stays.
    run_git_pub(&g.lib, &["branch", "feat", "main"]);
    g.env.push_commit(&g.lib, "feat", "new.txt", "again");
    ok(&gs(&g.dir("repos/app"), &["sync"]));
    let mine = commit_in(&lib, "mine.txt", "mine");
    run_git_pub(&g.lib, &["branch", "-D", "feat"]);
    assert!(!gs(&g.dir("repos/app"), &["sync"]).success);
    assert_eq!(head(&lib), mine);
}

/// A hook in an own root places it alone, whichever way it is called: its
/// siblings stay, and so does the branch it was switched to.
#[test]
fn normal_006_a_hook_places_its_own_root_alone() {
    for as_child in [true, false] {
        let g = group(if as_child { "own_shim" } else { "own_copy" });
        g.join(&["repos/app", "repos/web"]);
        let app = g.dir("repos/app");
        run_git_pub(&app, &["switch", "-q", "-c", "stacked"]);
        run_git_pub(&g.dir("repos/web"), &["switch", "-q", "-c", "elsewhere"]);
        std::fs::remove_dir_all(app.join("imports")).unwrap();
        std::fs::remove_dir_all(g.dir("repos/web/imports")).unwrap();
        let out = hook_in(&app, "post-checkout", as_child);
        ok(&out);
        assert!(!out.stderr.contains("not the topic"), "{}", out.stderr);
        assert!(app.join("imports/lib/VERSION").is_file());
        assert!(!g.dir("repos/web/imports").exists());
        assert_eq!(branch(&app).as_deref(), Some("stacked"));
        assert_eq!(branch(&g.dir("repos/web")).as_deref(), Some("elsewhere"));
    }
}

/// After an outer sync an own root's working tree is clean, and an outer
/// clean keeps what it placed for itself.
#[test]
fn edge_007_its_dependencies_stay_out_of_status_and_clean() {
    let g = group("own_clean");
    g.join(&["repos/app"]);
    ok(&gs(&g.ws, &["sync"]));
    let app = g.dir("repos/app");
    assert_eq!(git(&app, &["status", "--porcelain"]), "");
    std::fs::write(app.join("junk.txt"), "junk").unwrap();
    ok(&gs(&g.ws, &["clean", "-fdx"]));
    assert!(!app.join("junk.txt").exists());
    assert!(app.join("imports/lib/VERSION").is_file());
}

/// `leave` and `finish` ignore what a build wrote over a detached
/// dependency, and refuse uncommitted changes in one that is on a branch.
#[test]
fn edge_008_work_in_a_dependency_is_kept() {
    let g = group("own_leave");
    g.join(&["repos/app"]);
    let lib = g.dir("repos/app/imports/lib");
    edit(&lib.join("README.md"), "built");
    run_git_pub(&lib, &["switch", "-q", "-c", "mine"]);
    for command in [
        &["topic", "leave", "repos/app"][..],
        &["topic", "finish", "--force"][..],
    ] {
        let out = gs(&g.ws, command);
        assert!(!out.success, "{:?}: {}", command, out.stdout);
        assert!(
            out.stderr.contains("repos/app/imports/lib"),
            "{}",
            out.stderr
        );
    }
    assert_eq!(branch(&g.dir("repos/app")).as_deref(), Some("feat"));

    run_git_pub(&lib, &["switch", "-q", "--detach"]);
    ok(&gs(&g.ws, &["topic", "leave", "repos/app"]));
    assert_eq!(branch(&g.dir("repos/app")), None);
}

/// A joined own root without a config, or one whose dependencies cannot be
/// placed, is joined all the same.
#[test]
fn edge_009_a_join_stands_without_the_dependencies() {
    let g = group("own_join_fails");
    std::fs::rename(&g.lib, g.lib.with_extension("away")).unwrap();
    let out = gs(&g.ws, &["topic", "join", "repos/plain", "repos/app"]);
    ok(&out);
    assert!(
        out.stderr
            .contains("the dependencies of repos/app are not placed")
            && out.stderr.contains("git scale sync in repos/app"),
        "{}",
        out.stderr
    );
    assert_eq!(branch(&g.dir("repos/app")).as_deref(), Some("feat"));

    // At the outer root the same failure is the sync's, after the rest.
    let out = gs(&g.ws, &["sync", "repos/app"]);
    assert!(!out.success);
    std::fs::rename(g.lib.with_extension("away"), &g.lib).unwrap();
    ok(&gs(&g.ws, &["sync", "repos/app"]));
    assert!(g.dir("repos/app/imports/lib/VERSION").is_file());
}

/// Without a config there is nothing to place, and nothing outside it is
/// touched: a sync says so, and a hook is silent.
#[test]
fn edge_010_one_without_a_config_declares_nothing() {
    let g = group("own_plain");
    g.join(&["repos/plain", "repos/app"]);
    let plain = g.dir("repos/plain");
    std::fs::remove_dir_all(g.dir("repos/app/imports")).unwrap();
    let out = gs(&plain, &["sync"]);
    ok(&out);
    assert!(
        out.stdout.contains("declares no dependencies"),
        "{}",
        out.stdout
    );
    let out = hook_in(&plain, "post-checkout", true);
    ok(&out);
    assert_eq!(out.stdout, "");
    assert!(!g.dir("repos/app/imports").exists());
}

/// The `post_sync` of an own root runs in it, when its dependencies are
/// placed.
#[test]
fn normal_011_its_post_sync_runs_in_it() {
    let g = group_with(
        "own_post_sync",
        "[hooks]\npost_sync = \"cp imports/lib/VERSION synced\"\n\n",
    );
    assert!(!g.dir("repos/app/synced").exists());
    g.join(&["repos/app"]);
    assert!(g.dir("repos/app/synced").is_file());
    assert!(!g.dir("synced").exists());
}

/// Two worktrees of the outer root have a checkout of the own root each, on
/// branches of their own, with dependencies of their own.
#[test]
fn edge_012_each_worktree_of_the_outer_root_has_its_own_dependencies() {
    let g = group("own_worktrees");
    g.join(&["repos/app"]);
    let two = g.env.repos_remote.join("two");
    ok(&gs(
        &g.ws,
        &[
            "topic",
            "start",
            "other",
            "--worktree",
            "--dir",
            two.to_str().unwrap(),
        ],
    ));
    ok(&gs(&two, &["topic", "join", "repos/app"]));
    let app = two.join("repos/app");
    let config = std::fs::read_to_string(app.join(".gitscale.toml")).unwrap();
    edit(
        &app.join(".gitscale.toml"),
        &config.replace("v1.0.0", "v2.0.0"),
    );
    ok(&gs(&app, &["sync"]));
    assert_eq!(head(&app.join("imports/lib")), tag_commit(&g.lib, "v2.0.0"));
    assert_eq!(
        head(&g.dir("repos/app/imports/lib")),
        tag_commit(&g.lib, "v1.0.0")
    );
    for at in [&g.ws, &two] {
        let status = git(&at.join("repos/app"), &["status", "--porcelain"]);
        assert!(!status.contains("imports"), "{}", status);
    }

    run_git_pub(&app, &["checkout", "-q", ".gitscale.toml"]);
    ok(&gs(&two, &["topic", "finish", "--force"]));
    assert!(!two.exists());
    let _ = &g.app;
}

/// A commit made on a detached dependency, which no branch holds, stops
/// `leave` and `finish`; so does one in a clone made by hand in its place.
#[test]
fn edge_013_commits_in_a_dependency_are_kept() {
    let g = group("own_commits");
    g.join(&["repos/app"]);
    let lib = g.dir("repos/app/imports/lib");
    let refused = || {
        for command in [
            &["topic", "leave", "repos/app"][..],
            &["topic", "finish", "--force"][..],
        ] {
            let out = gs(&g.ws, command);
            assert!(!out.success, "{:?}: {}", command, out.stdout);
            assert!(
                out.stderr.contains("repos/app/imports/lib"),
                "{}",
                out.stderr
            );
        }
    };
    commit_in(&lib, "README.md", "mine");
    refused();

    std::fs::remove_dir_all(&lib).unwrap();
    run_git_pub(
        &g.dir("repos/app"),
        &[
            "clone",
            "-q",
            g.lib.to_str().unwrap(),
            lib.to_str().unwrap(),
        ],
    );
    identity(&lib);
    commit_in(&lib, "README.md", "mine");
    refused();
    assert!(lib.join("README.md").is_file());
}

/// An own root the root's config drops is kept while a dependency placed in
/// it, which git does not show, has changes.
#[test]
fn edge_014_a_dropped_one_with_work_inside_is_kept() {
    let g = group("own_dropped");
    g.join(&["repos/app"]);
    ok(&gs(&g.ws, &["topic", "leave", "repos/app"]));
    let lib = g.dir("repos/app/imports/lib");
    edit(&lib.join("README.md"), "mine");
    let path = g.ws.join(".gitscale.toml");
    let kept: Vec<String> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|l| !l.contains("repos/app"))
        .map(str::to_string)
        .collect();
    std::fs::write(&path, kept.join("\n") + "\n").unwrap();
    assert!(!gs(&g.ws, &["sync"]).success);
    assert_eq!(
        std::fs::read_to_string(lib.join("README.md")).unwrap(),
        "mine"
    );
}

/// A child that was recursive and no longer is: the links its root planted in
/// it give way to checkouts of its own.
#[test]
fn edge_015_the_links_of_a_recursive_one_give_way() {
    let g = group("own_flipped");
    let path = g.ws.join(".gitscale.toml");
    let own = std::fs::read_to_string(&path).unwrap();
    let recursive: Vec<String> = own
        .lines()
        .filter(|l| !l.contains("repos/lib") && !l.contains("repos/web"))
        .map(|l| l.replace(", recursive = false", ""))
        .collect();
    std::fs::write(
        &path,
        format!("[resolve]\nallow = [\"*\"]\n\n{}\n", recursive.join("\n")),
    )
    .unwrap();
    ok(&gs(&g.ws, &["sync"]));
    let lib = g.dir("repos/app/imports/lib");
    assert!(lib.is_symlink());
    std::fs::write(&path, &own).unwrap();
    g.join(&["repos/app"]);
    ok(&gs(&g.ws, &["sync"]));
    assert!(!lib.is_symlink());
    assert_eq!(head(&lib), tag_commit(&g.lib, "v1.0.0"));
}

/// An own root whose dependencies cannot be placed fails the outer sync, and
/// the outer root's `post_sync` still runs.
#[test]
fn edge_016_post_sync_runs_when_only_an_own_root_failed() {
    let g = group("own_inner_failure");
    g.join(&["repos/app"]);
    let path = g.ws.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        format!("[hooks]\npost_sync = \"touch ran\"\n\n{}", config),
    )
    .unwrap();
    let app = g.dir("repos/app/.gitscale.toml");
    let config = std::fs::read_to_string(&app).unwrap();
    edit(&app, &config.replace("v1.0.0", "v9.9.9"));
    let out = gs(&g.ws, &["sync"]);
    assert!(!out.success, "{}", out.stdout);
    assert!(g.ws.join("ran").is_file(), "{}{}", out.stdout, out.stderr);
    // With why, not only which.
    assert!(
        out.stderr.contains("repos/app: its dependencies") && out.stderr.contains("v9.9.9"),
        "{}",
        out.stderr
    );
}

/// A dependency placed at a commit no branch or tag has any more holds nobody's
/// work, and stops neither `leave` nor `finish`.
#[test]
fn edge_030_a_pin_no_ref_holds_is_not_work() {
    let g = group("own_lost_pin");
    let work = g.env.repos_remote.join("lib-work");
    run_git_pub(
        &g.env.repos_remote,
        &[
            "clone",
            "-q",
            g.lib.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    identity(&work);
    run_git_pub(&work, &["switch", "-q", "-c", "try"]);
    let sha = commit_in(&work, "README.md", "try");
    run_git_pub(&work, &["push", "-q", "origin", "try"]);
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(&path, &config.replace("v1.0.0", &sha));
    ok(&gs(&app, &["sync"]));
    assert_eq!(head(&app.join("imports/lib")), sha);

    run_git_pub(&work, &["push", "-q", "origin", "--delete", "try"]);
    run_git_pub(&app, &["checkout", "-q", ".gitscale.toml"]);
    ok(&gs(&app, &["fetch"]));
    run_git_pub(
        &app.join("imports/lib"),
        &["fetch", "-q", "--prune", "origin"],
    );
    ok(&gs(&g.ws, &["topic", "leave", "repos/app"]));
    assert_eq!(head(&app.join("imports/lib")), tag_commit(&g.lib, "v1.0.0"));
}

/// Started by a git hook of the outer root, which exports `GIT_DIR`, the
/// `post_sync` of an own root still acts on its own repository.
#[test]
fn edge_035_its_post_sync_does_not_inherit_the_outer_git_dir() {
    let g = group_with(
        "own_post_sync_env",
        "[hooks]\npost_sync = \"git rev-parse --absolute-git-dir > at\"\n\n",
    );
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let own = git(&app, &["rev-parse", "--absolute-git-dir"]);
    let outer = git(&g.ws, &["rev-parse", "--absolute-git-dir"]);
    std::fs::remove_file(app.join("at")).unwrap();
    let out = hook_with(&g.ws, "post-merge", false, &[("GIT_DIR", outer.trim())]);
    ok(&out);
    let at = std::fs::read_to_string(app.join("at")).unwrap();
    assert_eq!(at.trim(), own.trim(), "{}{}", out.stdout, out.stderr);
}

/// A commit made on a detached dependency keeps its own root from being
/// replaced by an artefact, or dropped as lazy; so does one a level deeper.
#[test]
fn edge_036_an_own_root_with_work_inside_is_not_replaced() {
    let env = TestEnv::new("own_replaced");
    let lib = tagged(&env, "lib", &[("v1.0.0", "")]);
    let mid = tagged(
        &env,
        "mid",
        &[(
            "v1.0.0",
            &repos(&[("deps/lib", &lib, ", revision = \"v1.0.0\"")]),
        )],
    );
    let app = env.artefact_repo("app", &[("app.bin", "built")]);
    env.push_commit(
        &app,
        "main",
        ".gitscale.toml",
        &repos(&[(
            "imports/mid",
            &mid,
            ", revision = \"v1.0.0\", recursive = false",
        )]),
    );
    env.write_config(&format!(
        "{}{}",
        env.registries(),
        repos(&[("repos/app", &app, ", recursive = false")])
    ));
    ok(&env.run(&["sync"]));
    let at = env.playground.join("repos/app");
    ok(&gs(&at, &["sync"]));
    let mid = at.join("imports/mid");
    ok(&gs(&mid, &["sync"]));
    let deep = mid.join("deps/lib");
    let mine = commit_in(&deep, "README.md", "mine");

    env.write_config(&format!(
        "{}{}",
        env.registries(),
        repos(&[(
            "repos/app",
            &app,
            ", revision = \"v1.0.0\", recursive = false"
        )])
    ));
    ok(&env.run(&["prefer", "--artefact", "repos/app"]));
    let out = env.run(&["sync"]);
    assert!(!out.success, "{}", out.stdout);
    assert!(out.stderr.contains("imports/mid"), "{}", out.stderr);
    assert_eq!(head(&deep), mine);

    ok(&env.run(&["prefer", "--source", "repos/app"]));
    let out = env.run(&["prefer", "--lazy", "repos/app"]);
    assert!(deep.is_dir(), "{}{}", out.stdout, out.stderr);
    assert_eq!(head(&deep), mine);
}

/// Work placed while a child was an own root still stops `finish` once its
/// entry no longer says so, and the refusal names the way out.
#[test]
fn edge_037_work_inside_one_made_recursive_stops_finish() {
    let g = group("own_unflipped");
    let two = g.env.repos_remote.join("two");
    ok(&gs(
        &g.ws,
        &[
            "topic",
            "start",
            "other",
            "--worktree",
            "--dir",
            two.to_str().unwrap(),
        ],
    ));
    ok(&gs(&two, &["topic", "join", "repos/app"]));
    let lib = two.join("repos/app/imports/lib");
    let mine = commit_in(&lib, "README.md", "mine");
    let path = two.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let flipped: Vec<String> = config
        .lines()
        .map(|l| {
            if l.contains("repos/app") {
                l.replace(", recursive = false", "")
            } else {
                l.to_string()
            }
        })
        .collect();
    commit_in(&two, ".gitscale.toml", &(flipped.join("\n") + "\n"));
    let out = gs(&two, &["topic", "finish", "--force"]);
    assert!(!out.success, "{}", out.stdout);
    assert!(
        out.stderr
            .contains("not pushed in repos/app/imports/lib: push it from a branch"),
        "{}",
        out.stderr
    );
    assert_eq!(head(&lib), mine);
}

/// A dependency whose status git cannot read may hold work: it stops `finish`,
/// and keeps a checkout nothing asks for any more.
#[test]
fn edge_049_an_unreadable_dependency_counts_as_work() {
    let g = group("own_unreadable");
    g.join(&["repos/app", "repos/plain"]);
    let lib = g.dir("repos/app/imports/lib");
    let spoil = |dir: &Path| {
        let at = git(dir, &["rev-parse", "--absolute-git-dir"]);
        let index = Path::new(at.trim()).join("index");
        let was = std::fs::read(&index).unwrap();
        std::fs::write(&index, "broken").unwrap();
        (index, was)
    };
    run_git_pub(&lib, &["switch", "-q", "-c", "mine"]);
    edit(&lib.join("README.md"), "mine");
    for (dir, name) in [
        (&lib, "repos/app/imports/lib"),
        (&g.dir("repos/plain"), "repos/plain"),
    ] {
        let (index, was) = spoil(dir);
        let out = gs(&g.ws, &["topic", "finish", "--force"]);
        assert!(!out.success, "{}", out.stdout);
        assert!(out.stderr.contains(name), "{}", out.stderr);
        assert!(!out.stderr.contains("stash"), "{}", out.stderr);
        std::fs::write(index, was).unwrap();
        if dir == &lib {
            run_git_pub(dir, &["checkout", "-q", "README.md"]);
            run_git_pub(dir, &["switch", "-q", "--detach"]);
        }
    }

    edit(&lib.join("README.md"), "mine");
    spoil(&lib);
    let app = g.dir("repos/app");
    edit(&app.join(".gitscale.toml"), "");
    assert!(!gs(&app, &["sync"]).success);
    assert_eq!(
        std::fs::read_to_string(lib.join("README.md")).unwrap(),
        "mine"
    );
}
