//! An own root: a child its root declares `recursive = false`, which is the
//! workspace of its own dependencies — in a root that groups repositories,
//! each a root of its own.

use crate::support::resolution::{repos, tag_commit, tagged};
use crate::support::worktrees::{branch, commit_in, git, git_ok, gs, head, identity, ok, writable};
use crate::support::{edit, run_git_pub, CliOutput, TestEnv};
use gitscale::trust::ALLOW_ENV;
use std::path::{Path, PathBuf};

/// `lib` at v1.0.0 and v2.0.0; `app` pinning the first and `web` the second,
/// both as `imports/lib`; `plain`, with no config; and a root on topic `feat`
/// that groups all four, none of them recursive.
struct Group {
    env: TestEnv,
    lib: PathBuf,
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
    Group { env, lib, ws }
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
        &g.env.repos_remote.join("app.git"),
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
}

/// Joining a library links it into every own root that depends on it, joined
/// before or after it and whatever each pins, so an edit in it shows in all
/// at once. Leaving it puts each back at its own pin.
#[test]
fn normal_017_a_library_joined_beside_is_linked_into_its_dependants() {
    let g = group("own_link");
    g.join(&["repos/app"]);
    let app = g.dir("repos/app/imports/lib");
    let web = g.dir("repos/web/imports/lib");
    assert!(!app.is_symlink());
    g.join(&["repos/lib"]);
    assert_eq!(
        std::fs::read_link(&app).unwrap(),
        PathBuf::from("../../lib")
    );
    g.join(&["repos/web"]);
    assert!(web.is_symlink());

    // Not committed, and then committed and not pushed.
    edit(&g.dir("repos/lib/README.md"), "changed");
    for lib in [&app, &web] {
        assert_eq!(
            std::fs::read_to_string(lib.join("README.md")).unwrap(),
            "changed"
        );
    }
    commit_in(&g.dir("repos/lib"), "README.md", "committed");
    ok(&gs(&g.ws, &["sync"]));
    for dir in ["repos/app", "repos/web"] {
        let at = g.dir(dir);
        ok(&gs(&at, &["sync"]));
        assert!(at.join("imports/lib").is_symlink());
        assert_eq!(git(&at, &["status", "--porcelain"]), "");
        let listed = gs(&at, &["ls"]);
        ok(&listed);
        assert!(
            listed.stdout.contains("linked to repos/lib"),
            "{}",
            listed.stdout
        );
        let explained = gs(&at, &["explain", "imports/lib"]);
        ok(&explained);
        assert!(
            explained.stdout.contains("linked  repos/lib"),
            "{}",
            explained.stdout
        );
        ok(&gs(&at, &["hash", "imports/lib"]));
    }

    run_git_pub(&g.dir("repos/lib"), &["reset", "-q", "--hard", "HEAD~1"]);
    ok(&gs(&g.ws, &["topic", "leave", "repos/lib"]));
    for (lib, tag) in [(&app, "v1.0.0"), (&web, "v2.0.0")] {
        assert!(!lib.is_symlink());
        assert_eq!(head(lib), tag_commit(&g.lib, tag));
        assert!(!writable(&lib.join("README.md")));
    }
}

/// `override` keeps a dependency at its pin, and so does an own root on a
/// branch other than the library's.
#[test]
fn normal_018_an_override_or_another_branch_keeps_the_pin() {
    let g = group("own_link_pin");
    g.join(&["repos/app", "repos/web", "repos/lib"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(
        &path,
        &config.replace("\"v1.0.0\"", "\"v1.0.0\", override = true"),
    );
    ok(&gs(&app, &["sync"]));
    assert!(!app.join("imports/lib").is_symlink());
    assert_eq!(head(&app.join("imports/lib")), tag_commit(&g.lib, "v1.0.0"));

    let web = g.dir("repos/web");
    run_git_pub(&web, &["switch", "-q", "-c", "elsewhere"]);
    ok(&gs(&web, &["sync"]));
    assert!(!web.join("imports/lib").is_symlink());
    assert_eq!(head(&web.join("imports/lib")), tag_commit(&g.lib, "v2.0.0"));
}

/// A link is nobody's work: it stays through `clean`, and `leave` and
/// `finish` pass it by. An own root that leaves the topic loses it.
#[test]
fn edge_019_a_link_is_not_work_and_goes_with_the_topic() {
    let g = group("own_link_clean");
    g.join(&["repos/app", "repos/lib"]);
    let link = g.dir("repos/app/imports/lib");
    ok(&gs(&g.ws, &["clean", "-fdx"]));
    ok(&gs(&g.dir("repos/app"), &["clean", "-fdx"]));
    assert!(link.is_symlink());
    edit(&g.dir("repos/lib/README.md"), "changed");
    ok(&gs(&g.ws, &["topic", "leave", "repos/app"]));
    assert!(!link.is_symlink());
    assert_eq!(head(&link), tag_commit(&g.lib, "v1.0.0"));
    assert!(writable(&g.dir("repos/lib/README.md")));

    run_git_pub(&g.dir("repos/lib"), &["checkout", "-q", "README.md"]);
    g.join(&["repos/app"]);
    assert!(link.is_symlink());
    ok(&gs(&g.ws, &["topic", "finish", "--force"]));
    assert!(!link.is_symlink());
}

/// A checkout with changes in the link's place is kept and named; `--force`
/// replaces it.
#[test]
fn edge_020_changes_in_the_links_place_are_kept() {
    let g = group("own_link_dirty");
    g.join(&["repos/app"]);
    let lib = g.dir("repos/app/imports/lib");
    edit(&lib.join("README.md"), "mine");
    let out = gs(&g.ws, &["topic", "join", "repos/lib"]);
    ok(&out);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(
        said.contains("imports/lib: not replaced by a link to repos/lib"),
        "{}",
        said
    );
    assert_eq!(
        std::fs::read_to_string(lib.join("README.md")).unwrap(),
        "mine"
    );
    assert!(!gs(&g.dir("repos/app"), &["sync"]).success);
    ok(&gs(&g.dir("repos/app"), &["sync", "--force"]));
    assert!(lib.is_symlink());
}

/// A dependency taken out of the config while it is a link: the link goes,
/// and what it pointed at stays.
#[test]
fn edge_021_an_unrequired_link_goes_and_its_target_stays() {
    let g = group("own_link_unrequire");
    g.join(&["repos/app", "repos/lib"]);
    ok(&gs(&g.dir("repos/app"), &["unrequire", "imports/lib"]));
    assert!(!g.dir("repos/app/imports/lib").is_symlink());
    assert!(g.dir("repos/lib/README.md").is_file());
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

/// `git upgrade` in an own root, once the library it links to is released,
/// raises the pin and leaves the joined checkout on its branch.
#[test]
fn normal_022_an_upgrade_leaves_the_joined_library_alone() {
    let g = group("own_link_upgrade");
    g.join(&["repos/app", "repos/lib"]);
    let lib = g.dir("repos/lib");
    commit_in(&lib, "README.md", "better");
    run_git_pub(&lib, &["push", "-q", "-u", "origin", "feat"]);
    run_git_pub(&g.lib, &["update-ref", "refs/heads/main", "feat"]);
    run_git_pub(&g.lib, &["tag", "v1.1.0", "feat"]);

    let app = g.dir("repos/app");
    let out = gs(&app, &["upgrade"]);
    ok(&out);
    assert!(
        out.stdout.contains("git topic leave repos/lib"),
        "{}",
        out.stdout
    );
    let config = std::fs::read_to_string(app.join(".gitscale.toml")).unwrap();
    assert!(config.contains("v1.1.0"), "{}", config);
    assert_eq!(branch(&lib).as_deref(), Some("feat"));
    assert!(writable(&lib.join("README.md")));
    assert!(app.join("imports/lib").is_symlink());

    ok(&gs(&g.ws, &["topic", "leave", "repos/lib"]));
    assert_eq!(head(&app.join("imports/lib")), tag_commit(&g.lib, "v1.1.0"));
}

/// A dependency with another placed inside its directory is not linked: that
/// one would go in the joined checkout. It stays at its pin, though the joined
/// one is at a commit only it has.
#[test]
fn edge_023_one_that_holds_another_stays_at_its_pin() {
    let g = group("own_link_holds");
    g.join(&["repos/app", "repos/lib"]);
    commit_in(&g.dir("repos/lib"), "README.md", "not pushed");
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let plain = g.env.repos_remote.join("plain.git");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(
        &path,
        &format!(
            "{}\"imports/lib/inner\" = {{ url = \"{}\" }}\n",
            config,
            plain.display()
        ),
    );
    ok(&gs(&app, &["sync"]));
    let lib = app.join("imports/lib");
    assert!(!lib.is_symlink());
    assert_eq!(head(&lib), tag_commit(&g.lib, "v1.0.0"));
    assert!(lib.join("inner/p.txt").is_file());
    assert!(!g.dir("repos/lib/inner").exists());
}

/// What a build wrote over a dependency does not stop `finish` halfway, though
/// links beside it have to go and it cannot be moved to its pin.
#[test]
fn edge_031_a_build_in_a_dependency_does_not_stop_finish() {
    let g = group("own_finish_built");
    g.join(&["repos/app", "repos/lib"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let plain = g.env.repos_remote.join("plain.git");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(
        &path,
        &format!(
            "{}\"imports/plain\" = {{ url = \"{}\" }}\n",
            config,
            plain.display()
        ),
    );
    identity(&app);
    run_git_pub(&app, &["commit", "-q", "-am", "plain"]);
    ok(&gs(&app, &["sync"]));
    run_git_pub(&app, &["push", "-q", "-u", "origin", "feat"]);
    edit(&app.join("imports/plain/p.txt"), "built");
    let out = gs(&g.ws, &["topic", "finish", "--force"]);
    ok(&out);
    assert_eq!(branch(&g.ws).as_deref(), Some("main"));
    assert!(!app.join("imports/lib").is_symlink());
    assert!(!crate::support::worktrees::has_ref(
        &g.ws,
        "refs/heads/feat"
    ));
}

/// Work in a checkout placed inside the one a link would replace, which git
/// does not show there, keeps it: in an own root of its own, or an entry the
/// config no longer has.
#[test]
fn edge_038_work_nested_in_the_links_place_is_kept() {
    let g = group("own_link_nested_work");
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let plain = g.env.repos_remote.join("plain.git");
    edit(
        &path,
        &format!(
            "{}\"imports/lib/inner\" = {{ url = \"{}\" }}\n",
            config,
            plain.display()
        ),
    );
    ok(&gs(&app, &["sync"]));
    let inner = app.join("imports/lib/inner/p.txt");
    edit(&inner, "mine");
    edit(&path, &config);
    let out = gs(&g.ws, &["topic", "join", "repos/lib"]);
    assert!(out.stderr.contains("inner"), "{}{}", out.stdout, out.stderr);
    assert_eq!(std::fs::read_to_string(&inner).unwrap(), "mine");
}

/// A dependency once placed inside a directory that is now a link is in the
/// joined checkout's tree: a sync does not follow the link to remove it.
#[test]
fn edge_039_nothing_is_removed_through_a_link() {
    let g = group("own_link_through");
    let plain = g.env.repos_remote.join("plain.git");
    let nested = |dir: &str| repos(&[(dir, &plain, "")]);
    g.env
        .push_commit(&g.lib, "main", ".gitscale.toml", &nested("inner"));
    ok(&gs(&g.ws, &["sync"]));
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"v1.0.0\"", "\"v1.0.0\", recursive = false");
    edit(
        &path,
        &format!(
            "{}\"imports/lib/inner\" = {{ url = \"{}\" }}\n",
            config,
            plain.display()
        ),
    );
    ok(&gs(&app, &["sync"]));
    g.join(&["repos/lib"]);
    ok(&gs(&g.dir("repos/lib"), &["sync"]));
    let inner = g.dir("repos/lib/inner/p.txt");
    edit(&inner, "mine");
    edit(&path, &config);
    ok(&gs(&app, &["sync", "--force"]));
    assert!(app.join("imports/lib").is_symlink());
    assert_eq!(std::fs::read_to_string(&inner).unwrap(), "mine");
}

/// A checkout whose status git cannot read is not taken for one without work.
#[test]
fn edge_040_an_unreadable_checkout_is_not_replaced_by_a_link() {
    let g = group("own_link_unreadable");
    g.join(&["repos/app"]);
    let lib = g.dir("repos/app/imports/lib");
    edit(&lib.join("README.md"), "mine");
    let index = git(&lib, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(Path::new(index.trim()).join("index"), "broken").unwrap();
    let out = gs(&g.ws, &["topic", "join", "repos/lib"]);
    assert!(
        out.stderr.contains("cannot be read"),
        "{}{}",
        out.stdout,
        out.stderr
    );
    assert!(!lib.is_symlink());
    assert_eq!(
        std::fs::read_to_string(lib.join("README.md")).unwrap(),
        "mine"
    );
}

/// The library's remote branch outlives the first own root's upgrade while
/// another still builds from it, and goes with the last one's.
#[test]
fn normal_041_the_last_dependants_upgrade_deletes_the_branch() {
    let g = group("own_link_upgrade_two");
    let config = std::fs::read_to_string(g.dir("repos/app/.gitscale.toml")).unwrap();
    g.env.push_commit(
        &g.env.repos_remote.join("web.git"),
        "main",
        ".gitscale.toml",
        &config,
    );
    ok(&gs(&g.ws, &["sync"]));
    g.join(&["repos/app", "repos/web", "repos/lib"]);
    let lib = g.dir("repos/lib");
    commit_in(&lib, "README.md", "better");
    run_git_pub(&lib, &["push", "-q", "-u", "origin", "feat"]);
    run_git_pub(&g.lib, &["update-ref", "refs/heads/main", "feat"]);
    run_git_pub(&g.lib, &["tag", "v1.1.0", "feat"]);
    let there = || git_ok(&g.lib, &["rev-parse", "-q", "--verify", "refs/heads/feat"]);

    let app = g.dir("repos/app");
    identity(&app);
    let out = gs(&app, &["upgrade", "--commit"]);
    ok(&out);
    assert!(
        out.stdout
            .contains("origin/feat stays while repos/web still follows it")
            && out
                .stdout
                .contains("this repository — git push -u origin feat"),
        "{}",
        out.stdout
    );
    assert!(there());
    let out = gs(&g.dir("repos/web"), &["upgrade"]);
    ok(&out);
    assert!(out.stdout.contains("deleted origin/feat"), "{}", out.stdout);
    assert!(!there());

    // Done with, though the link stays until the library leaves.
    let out = gs(&app, &["upgrade"]);
    ok(&out);
    assert!(
        !out.stdout.contains("next to merge: imports/lib"),
        "{}",
        out.stdout
    );
}

/// A library goes before the own roots that depend on it, whatever their
/// names; two that depend on each other do not wait for ever.
#[test]
fn normal_042_git_runs_in_a_library_before_its_dependants() {
    let g = group("own_order");
    g.join(&["repos/app", "repos/lib"]);
    let order = |args: &[&str]| {
        let out = gs(&g.ws, args);
        ok(&out);
        let at = |name: &str| {
            out.stdout
                .find(name)
                .unwrap_or_else(|| panic!("{}: {}", name, out.stdout))
        };
        (at("repos/lib"), at("repos/app"))
    };
    let (lib, app) = order(&["log", "-1", "--format=%H"]);
    assert!(lib < app);
    edit(
        &g.dir("repos/lib/.gitscale.toml"),
        &repos(&[("deps/app", &g.env.repos_remote.join("app.git"), "")]),
    );
    order(&["log", "-1", "--format=%H", "--parallel=4"]);
}

/// When an own root's config does not read as the library leaves, the leave
/// says its dependencies are not placed.
#[test]
fn edge_043_a_leave_warns_of_a_dependant_it_cannot_read() {
    let g = group("own_link_bad_config");
    g.join(&["repos/app", "repos/lib"]);
    let path = g.dir("repos/app/.gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(&path, "[repos\n");
    let out = gs(&g.ws, &["topic", "leave", "repos/lib"]);
    assert!(
        out.stderr
            .contains("the dependencies of repos/app are not placed"),
        "{}{}",
        out.stdout,
        out.stderr
    );
    edit(&path, &config);
    ok(&gs(&g.ws, &["sync"]));
    assert!(!g.dir("repos/app/imports/lib").is_symlink());
}

/// A link a person put in the place of a dependency is theirs: it stays, and
/// the placement says how to go on.
#[test]
fn edge_044_a_persons_own_link_is_kept() {
    let g = group("own_link_theirs");
    g.join(&["repos/app"]);
    let lib = g.dir("repos/app/imports/lib");
    let theirs = g.env.repos_remote.join("theirs");
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::remove_dir_all(&lib).unwrap();
    std::os::unix::fs::symlink(&theirs, &lib).unwrap();
    let out = gs(&g.ws, &["topic", "join", "repos/lib"]);
    assert!(
        out.stderr.contains("override = true"),
        "{}{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(std::fs::read_link(&lib).unwrap(), theirs);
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

/// An own root in another major of the library does not hold its branch: no
/// upgrade of it would let go. It is named as the branch goes.
#[test]
fn edge_050_another_major_is_named_and_does_not_keep_the_branch() {
    let g = group("own_link_majors");
    g.join(&["repos/app", "repos/web", "repos/lib"]);
    let lib = g.dir("repos/lib");
    commit_in(&lib, "README.md", "better");
    run_git_pub(&lib, &["push", "-q", "-u", "origin", "feat"]);
    run_git_pub(&g.lib, &["update-ref", "refs/heads/main", "feat"]);
    run_git_pub(&g.lib, &["tag", "v2.1.0", "feat"]);
    let out = gs(&g.dir("repos/web"), &["upgrade"]);
    ok(&out);
    assert!(
        out.stdout.contains("deleted origin/feat")
            && out
                .stdout
                .contains("without origin/feat, repos/app goes back"),
        "{}",
        out.stdout
    );
}

/// Another topic's commits on a library do not hold a clean checkout of it
/// placed inside the one a link replaces.
#[test]
fn edge_051_another_topics_commits_do_not_keep_a_nested_checkout() {
    let g = group("own_link_other_topic");
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let plain = g.env.repos_remote.join("plain.git");
    edit(
        &path,
        &format!(
            "{}\"imports/lib/inner\" = {{ url = \"{}\" }}\n",
            config,
            plain.display()
        ),
    );
    ok(&gs(&app, &["sync"]));
    let inner = app.join("imports/lib/inner");
    run_git_pub(&inner, &["switch", "-q", "-c", "elsewhere"]);
    commit_in(&inner, "p.txt", "theirs");
    run_git_pub(&inner, &["switch", "-q", "--detach", "origin/main"]);
    edit(&path, &config);
    ok(&gs(&g.ws, &["topic", "join", "repos/lib"]));
    assert!(app.join("imports/lib").is_symlink());
}

/// A clone made by hand inside the checkout a link would replace goes with its
/// branches and its stash: work on either keeps it.
#[test]
fn edge_054_a_nested_clones_other_branches_are_work() {
    let g = group("own_link_nested_clone");
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let plain = g.env.repos_remote.join("plain.git");
    edit(
        &path,
        &format!(
            "{}\"imports/lib/inner\" = {{ url = \"{}\" }}\n",
            config,
            plain.display()
        ),
    );
    ok(&gs(&app, &["sync"]));
    let inner = app.join("imports/lib/inner");
    std::fs::remove_dir_all(&inner).unwrap();
    run_git_pub(
        &app,
        &[
            "clone",
            "-q",
            plain.to_str().unwrap(),
            inner.to_str().unwrap(),
        ],
    );
    identity(&inner);
    run_git_pub(&inner, &["switch", "-q", "-c", "mywork"]);
    let mine = commit_in(&inner, "p.txt", "mine");
    run_git_pub(&inner, &["switch", "-q", "main"]);
    edit(&path, &config);
    let out = gs(&g.ws, &["topic", "join", "repos/lib"]);
    assert!(out.stderr.contains("inner"), "{}{}", out.stdout, out.stderr);
    assert_eq!(git(&inner, &["rev-parse", "mywork"]), mine);
}

/// `sync` and `pull` leave an own root on the branch somebody put it on, with
/// a config or without, and say so. What it declares is still placed.
#[test]
fn normal_024_a_sync_leaves_an_own_root_on_its_branch() {
    let g = group("own_keeps_branch");
    g.join(&["repos/app", "repos/plain"]);
    run_git_pub(&g.ws, &["push", "-q", "-u", "origin", "feat"]);
    for dir in ["repos/app", "repos/plain"] {
        run_git_pub(&g.dir(dir), &["switch", "-q", "-c", "voice"]);
    }
    std::fs::remove_dir_all(g.dir("repos/app/imports")).unwrap();
    for args in [
        &["sync"][..],
        &["sync", "repos/app", "repos/plain"],
        &["pull"],
    ] {
        let out = gs(&g.ws, args);
        ok(&out);
        for dir in ["repos/app", "repos/plain"] {
            let said =
                format!("{dir} (left on voice, not the topic feat; git topic join {dir} moves it)");
            assert!(out.stdout.contains(&said), "{:?}: {}", args, out.stdout);
            assert_eq!(branch(&g.dir(dir)).as_deref(), Some("voice"));
        }
    }
    assert!(g.dir("repos/app/imports/lib/VERSION").is_file());
}

/// `join` puts an own root that was switched away back on the topic, and
/// refuses when its uncommitted changes conflict.
#[test]
fn normal_025_join_moves_it_back_to_the_topic() {
    let g = group("own_join_back");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    let again = gs(&g.ws, &["topic", "join", "repos/plain"]);
    ok(&again);
    assert!(again.stdout.contains("already on feat"), "{}", again.stdout);
    commit_in(&plain, "p.txt", "on feat");
    run_git_pub(&plain, &["switch", "-q", "-c", "voice", "HEAD~1"]);

    edit(&plain.join("p.txt"), "in the way");
    assert!(!gs(&g.ws, &["topic", "join", "repos/plain"]).success);
    assert_eq!(branch(&plain).as_deref(), Some("voice"));
    assert_eq!(
        std::fs::read_to_string(plain.join("p.txt")).unwrap(),
        "in the way"
    );

    run_git_pub(&plain, &["checkout", "-q", "p.txt"]);
    let back = gs(&g.ws, &["topic", "join", "repos/plain"]);
    ok(&back);
    assert!(!back.stdout.contains("already on"), "{}", back.stdout);
    assert_eq!(branch(&plain).as_deref(), Some("feat"));
}

/// Moving the root to another topic moves its own roots, however it is moved.
#[test]
fn normal_026_switching_the_root_moves_its_own_roots() {
    let g = group("own_switch");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    ok(&gs(&g.ws, &["topic", "start", "other", "--from", "main"]));
    g.join(&["repos/plain"]);
    let away = || run_git_pub(&plain, &["switch", "-q", "-C", "voice"]);

    away();
    ok(&gs(&g.ws, &["topic", "switch", "feat"]));
    assert_eq!(branch(&plain).as_deref(), Some("feat"));
    away();
    ok(&gs(&g.ws, &["switch", "other"]));
    assert_eq!(branch(&plain).as_deref(), Some("other"));
    away();
    run_git_pub(&g.ws, &["switch", "-q", "feat"]);
    ok(&hook_in(&g.ws, "post-checkout", false));
    assert_eq!(branch(&plain).as_deref(), Some("feat"));

    // A merge leaves the root where it is, and so its own roots.
    away();
    ok(&hook_in(&g.ws, "post-merge", false));
    assert_eq!(branch(&plain).as_deref(), Some("voice"));
}

/// Detached, nobody chose a branch for it: a sync puts it on the topic that
/// has one of it.
#[test]
fn edge_027_a_detached_one_still_joins_its_topic() {
    let g = group("own_detached");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    run_git_pub(&plain, &["switch", "-q", "--detach"]);
    ok(&gs(&g.ws, &["sync"]));
    assert_eq!(branch(&plain).as_deref(), Some("feat"));
}

/// `git switch` that stays on the branch, a rebase or a bisect does not move the
/// root, and so moves none of its own roots; nor does switching one of them.
#[test]
fn edge_028_what_leaves_the_root_in_place_moves_none() {
    let g = group("own_no_move");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    run_git_pub(&plain, &["switch", "-q", "-c", "voice"]);
    run_git_pub(&g.ws, &["switch", "-q", "feat"]);
    ok(&hook_in(&g.ws, "post-checkout", false));
    assert_eq!(branch(&plain).as_deref(), Some("voice"));

    run_git_pub(&g.ws, &["switch", "-q", "--detach"]);
    run_git_pub(&g.ws, &["switch", "-q", "feat"]);
    commit_in(&g.ws, "note.txt", "note");
    run_git_pub(
        &g.ws,
        &["rebase", "-q", "--apply", "--force-rebase", "HEAD~1"],
    );
    ok(&hook_in(&g.ws, "post-checkout", false));
    assert_eq!(branch(&plain).as_deref(), Some("voice"));

    run_git_pub(&g.ws, &["bisect", "start"]);
    run_git_pub(&g.ws, &["switch", "-q", "--detach", "HEAD~1"]);
    ok(&hook_in(&g.ws, "post-checkout", false));
    assert_eq!(branch(&plain).as_deref(), Some("voice"));
    run_git_pub(&g.ws, &["bisect", "reset"]);
    run_git_pub(&g.ws, &["switch", "-q", "feat"]);

    ok(&gs(&g.ws, &["topic", "join", "repos/plain"]));
    let out = gs(&g.ws, &["switch", "-c", "other", "--for", "repos/plain"]);
    ok(&out);
    assert_eq!(branch(&plain).as_deref(), Some("other"));
}

/// Leaving the topic deletes its branch, so it is refused while the branch
/// has commits that are not pushed, whatever branch the checkout is on.
#[test]
fn edge_029_leave_keeps_the_topics_commits_from_another_branch() {
    let g = group("own_leave_elsewhere");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    commit_in(&plain, "p.txt", "mine");
    let mine = head(&plain);
    run_git_pub(&plain, &["switch", "-q", "-c", "voice", "HEAD~1"]);
    let out = gs(&g.ws, &["topic", "leave", "repos/plain"]);
    assert!(!out.success, "{}", out.stdout);
    assert_eq!(git(&plain, &["rev-parse", "feat"]), mine);
    assert_eq!(branch(&plain).as_deref(), Some("voice"));
}

/// `git scale rebase` that stops at a conflict, and its `--continue`, leave
/// each own root on its branch, as the rebase leaves the root on its own.
#[test]
fn edge_045_a_forwarded_rebase_moves_none() {
    let g = group("own_forwarded_rebase");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    run_git_pub(&g.ws, &["branch", "up"]);
    commit_in(&g.ws, "note.txt", "ours");
    run_git_pub(&g.ws, &["switch", "-q", "up"]);
    commit_in(&g.ws, "note.txt", "theirs");
    run_git_pub(&g.ws, &["switch", "-q", "feat"]);
    run_git_pub(&plain, &["switch", "-q", "-c", "voice"]);

    let out = gs(&g.ws, &["rebase", "up", "--for", "."]);
    assert!(!out.success, "{}", out.stdout);
    assert_eq!(
        branch(&plain).as_deref(),
        Some("voice"),
        "{}{}",
        out.stdout,
        out.stderr
    );
    edit(&g.ws.join("note.txt"), "both");
    run_git_pub(&g.ws, &["add", "note.txt"]);
    run_git_pub(&g.ws, &["commit", "-q", "-m", "both"]);
    ok(&gs(&g.ws, &["rebase", "--continue", "--for", "."]));
    assert_eq!(branch(&g.ws).as_deref(), Some("feat"));
    assert_eq!(branch(&plain).as_deref(), Some("voice"));
}

/// An own root in the middle of a rebase is left there by a sync, by a move of
/// the root and by `join`: the rebase then ends with every commit.
#[test]
fn edge_046_one_in_the_middle_of_a_rebase_is_not_moved() {
    let g = group("own_midway");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    run_git_pub(&plain, &["switch", "-q", "-c", "voice"]);
    commit_in(&plain, "c.txt", "c");
    commit_in(&plain, "d.txt", "d");
    run_git_pub(
        &plain,
        &[
            "-c",
            "sequence.editor=sed -i 1s/pick/edit/",
            "rebase",
            "-q",
            "-i",
            "HEAD~2",
        ],
    );
    let out = gs(&g.ws, &["sync"]);
    ok(&out);
    assert!(out.stdout.contains("in the middle of"), "{}", out.stdout);
    let out = gs(&g.ws, &["topic", "join", "repos/plain"]);
    assert!(!out.success && out.stderr.contains("in the middle of"));
    gs(&g.ws, &["topic", "switch", "main"]);
    run_git_pub(&plain, &["rebase", "--continue"]);
    assert_eq!(branch(&plain).as_deref(), Some("voice"));
    assert!(plain.join("c.txt").is_file() && plain.join("d.txt").is_file());
}

/// One a switch of the root could not move says how to move it once it can
/// be, and so does a sync that then leaves it.
#[test]
fn edge_047_one_that_could_not_move_says_how_to() {
    let g = group("own_stuck");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    edit(&plain.join("p.txt"), "mine");
    let out = gs(&g.ws, &["topic", "switch", "main"]);
    let said = format!("{}{}", out.stdout, out.stderr);
    assert!(said.contains("git topic switch main moves it"), "{}", said);
    commit_in(&plain, "p.txt", "mine");
    run_git_pub(&plain, &["push", "-q", "origin", "feat"]);
    let out = gs(&g.ws, &["sync"]);
    ok(&out);
    assert!(
        out.stdout
            .contains("left on feat, not at its pin; git topic switch main moves it"),
        "{}",
        out.stdout
    );
    ok(&gs(&g.ws, &["topic", "switch", "main"]));
    assert_eq!(branch(&plain), None);
}

/// A dependency of an own root that is a root of its own too goes back to its
/// pin, as its others do.
#[test]
fn edge_048_a_dependency_that_is_an_own_root_goes_back_to_its_pin() {
    let g = group("own_nested_branch");
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(
        &path,
        &config.replace("\"v1.0.0\"", "\"v1.0.0\", recursive = false"),
    );
    let lib = app.join("imports/lib");
    run_git_pub(&lib, &["switch", "-q", "-c", "hack"]);
    ok(&gs(&g.ws, &["sync"]));
    assert_eq!(branch(&lib), None);
    assert_eq!(head(&lib), tag_commit(&g.lib, "v1.0.0"));
}

/// A dependency that is an own root too, in the middle of a rebase, is left
/// there; so are the dependencies of an own root in the middle of one.
#[test]
fn edge_052_a_rebase_further_in_is_left_alone() {
    let g = group("own_midway_inside");
    g.join(&["repos/app", "repos/lib"]);
    let app = g.dir("repos/app");
    let stop_at_first = |dir: &Path| {
        run_git_pub(
            dir,
            &[
                "-c",
                "sequence.editor=sed -i 1s/pick/edit/",
                "rebase",
                "-q",
                "-i",
                "HEAD~2",
            ],
        );
    };
    // Of its own: its link stays.
    commit_in(&app, "c.txt", "c");
    commit_in(&app, "d.txt", "d");
    stop_at_first(&app);
    ok(&gs(&g.ws, &["sync"]));
    assert!(!gs(&g.ws, &["topic", "join", "repos/app"]).success);
    assert!(app.join("imports/lib").is_symlink());
    run_git_pub(&app, &["rebase", "--continue"]);

    // Of a dependency's.
    ok(&gs(&g.ws, &["topic", "leave", "repos/lib"]));
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(
        &path,
        &config.replace("\"v1.0.0\"", "\"v1.0.0\", recursive = false"),
    );
    let lib = app.join("imports/lib");
    run_git_pub(&lib, &["switch", "-q", "-c", "voice"]);
    commit_in(&lib, "c.txt", "c");
    commit_in(&lib, "d.txt", "d");
    stop_at_first(&lib);
    ok(&gs(&g.ws, &["sync"]));
    run_git_pub(&lib, &["rebase", "--continue"]);
    assert!(lib.join("c.txt").is_file() && lib.join("d.txt").is_file());
    assert_eq!(branch(&lib).as_deref(), Some("voice"));
}

/// The command a skip names works where it was typed, the child itself
/// included.
#[test]
fn edge_053_the_way_back_is_named_from_inside_the_child() {
    let g = group("own_skip_path");
    g.join(&["repos/plain"]);
    let plain = g.dir("repos/plain");
    run_git_pub(&plain, &["switch", "-q", "-c", "voice"]);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gitscale"))
        .arg("pull")
        .current_dir(&plain)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("git topic join . moves it"), "{}", said);
}

/// An own root in a higher major than the release does not hold it either: it
/// is named as the branch goes.
#[test]
fn edge_055_a_higher_major_is_named_too() {
    let g = group("own_link_higher_major");
    g.join(&["repos/app", "repos/web", "repos/lib"]);
    let lib = g.dir("repos/lib");
    commit_in(&lib, "README.md", "better");
    run_git_pub(&lib, &["push", "-q", "-u", "origin", "feat"]);
    run_git_pub(&g.lib, &["update-ref", "refs/heads/main", "feat"]);
    run_git_pub(&g.lib, &["tag", "v1.1.0", "feat"]);
    let out = gs(&g.dir("repos/app"), &["upgrade"]);
    ok(&out);
    assert!(
        out.stdout.contains("deleted origin/feat")
            && out
                .stdout
                .contains("without origin/feat, repos/web goes back"),
        "{}",
        out.stdout
    );
}

/// Joining or leaving a library says which dependants it did not touch, for
/// being in the middle of a rebase, and what brings them up to date.
#[test]
fn edge_056_a_dependant_in_the_middle_of_a_rebase_is_named() {
    let g = group("own_midway_named");
    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    commit_in(&app, "c.txt", "c");
    commit_in(&app, "d.txt", "d");
    run_git_pub(
        &app,
        &[
            "-c",
            "sequence.editor=sed -i 1s/pick/edit/",
            "rebase",
            "-q",
            "-i",
            "HEAD~2",
        ],
    );
    let out = gs(&g.ws, &["topic", "join", "repos/lib"]);
    ok(&out);
    assert!(
        out.stderr.contains("dependencies of repos/app are left")
            && out.stderr.contains("git scale sync in repos/app"),
        "{}",
        out.stderr
    );
    assert!(!app.join("imports/lib").is_symlink());
    run_git_pub(&app, &["rebase", "--continue"]);
    ok(&gs(&app, &["sync"]));
    assert!(app.join("imports/lib").is_symlink());
}

/// A checkout nothing asks for any more is kept while one the root placed
/// inside it holds work, which its own status does not show.
#[test]
fn edge_057_work_inside_keeps_a_checkout_nothing_needs() {
    let g = group("own_stale_with_work");
    let path = g.ws.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let bare = g
        .env
        .create_bare_repo("inner", "main", &[("README.md", "inner")]);
    edit(
        &path,
        &format!(
            "{}\"repos/plain/inner\" = {{ url = \"{}\" }}\n",
            config,
            bare.display()
        ),
    );
    ok(&gs(&g.ws, &["sync"]));
    let inner = g.dir("repos/plain/inner");
    edit(&inner.join("README.md"), "mine");
    edit(&path, "[repos]\n");
    let out = gs(&g.ws, &["sync"]);
    assert!(!out.success, "{}", out.stdout);
    assert!(
        out.stdout
            .contains("repos/plain (no longer needed, but work not pushed in inner"),
        "{}",
        out.stdout
    );
    assert_eq!(
        std::fs::read_to_string(inner.join("README.md")).unwrap(),
        "mine"
    );
}

/// A rebase that set changes aside shows a clean status: the checkout is kept
/// for being in the middle of one.
#[test]
fn edge_058_changes_a_rebase_set_aside_keep_the_checkout() {
    let g = group("own_autostash");
    let path = g.ws.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let bare = g
        .env
        .create_bare_repo("inner", "main", &[("README.md", "inner")]);
    edit(
        &path,
        &format!(
            "{}\"repos/plain/inner\" = {{ url = \"{}\" }}\n",
            config,
            bare.display()
        ),
    );
    ok(&gs(&g.ws, &["sync"]));
    let inner = g.dir("repos/plain/inner");
    run_git_pub(&inner, &["switch", "-q", "-c", "mine"]);
    commit_in(&inner, "c.txt", "c");
    run_git_pub(&inner, &["push", "-q", "-u", "origin", "mine"]);
    edit(&inner.join("README.md"), "mine");
    run_git_pub(
        &inner,
        &[
            "-c",
            "sequence.editor=sed -i 1s/pick/edit/",
            "rebase",
            "-q",
            "-i",
            "--autostash",
            "HEAD~1",
        ],
    );
    assert_eq!(git(&inner, &["status", "--porcelain"]), "");
    edit(&path, "[repos]\n");
    let out = gs(&g.ws, &["sync"]);
    assert!(
        out.stdout
            .contains("a rebase or a merge is not finished in inner"),
        "{}",
        out.stdout
    );
    run_git_pub(&inner, &["rebase", "--continue"]);
    assert_eq!(
        std::fs::read_to_string(inner.join("README.md")).unwrap(),
        "mine"
    );
}

/// Two checkouts nothing needs, one inside the other and both clean, go in
/// one sync.
#[test]
fn edge_059_nested_checkouts_nothing_needs_go_together() {
    let g = group("own_stale_nested");
    let path = g.ws.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let bare = g
        .env
        .create_bare_repo("inner", "main", &[("README.md", "inner")]);
    edit(
        &path,
        &format!(
            "{}\"repos/plain/inner\" = {{ url = \"{}\" }}\n",
            config,
            bare.display()
        ),
    );
    ok(&gs(&g.ws, &["sync"]));
    edit(&path, "[repos]\n");
    ok(&gs(&g.ws, &["sync"]));
    assert!(!g.dir("repos/plain").exists());
}

/// A dependency of an own root may track symlinks to its own files, which are
/// under the hoist directory there, and a package manager links inside it: they
/// are not gitscale's, so placing it neither fails nor, with `--force`, deletes
/// them.
#[test]
fn edge_060_a_symlink_a_dependency_tracks_is_its_content() {
    let g = group("own_tracked_symlink");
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
    run_git_pub(&work, &["checkout", "-q", "-B", "linked", "v1.0.0"]);
    std::fs::create_dir_all(work.join("pkg/a")).unwrap();
    std::os::unix::fs::symlink("../../README.md", work.join("pkg/a/README.md")).unwrap();
    run_git_pub(&work, &["add", "-A"]);
    run_git_pub(&work, &["commit", "-q", "-m", "link"]);
    run_git_pub(&work, &["tag", "v1.0.1"]);
    run_git_pub(&work, &["push", "-q", "origin", "v1.0.1"]);

    g.join(&["repos/app"]);
    let app = g.dir("repos/app");
    let path = app.join(".gitscale.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    edit(&path, &config.replace("v1.0.0", "v1.0.1"));
    let link = app.join("imports/lib/pkg/a/README.md");
    ok(&gs(&app, &["sync"]));
    // What a package manager installs there, which no repository tracks.
    let lib = app.join("imports/lib");
    let installed = lib.join("node_modules/x");
    std::fs::create_dir_all(lib.join("node_modules/.store/x")).unwrap();
    std::os::unix::fs::symlink(".store/x", &installed).unwrap();
    for (dir, command) in [
        (&app, &["sync"][..]),
        (&g.ws, &["sync"][..]),
        (&g.ws, &["topic", "join", "repos/app"][..]),
        (&app, &["sync", "--force"][..]),
    ] {
        let out = gs(dir, command);
        ok(&out);
        assert!(
            !out.stdout.contains("orphan") && !out.stderr.contains("not placed"),
            "{}{}",
            out.stdout,
            out.stderr
        );
        assert!(link.is_symlink(), "{:?}", command);
        assert!(installed.is_symlink(), "{:?}", command);
    }
}

/// The store of a dependency the outer root has too starts from the files
/// that store holds, not from a download, and has none of its local branches.
/// Either outlives the other.
#[test]
fn edge_061_a_store_starts_from_the_outer_roots() {
    use std::os::unix::fs::MetadataExt;
    let g = group("own_seeded_store");
    ok(&gs(&g.ws, &["sync", "repos/lib"]));
    let repos = g.ws.join(".git/gitscale/repos");
    let store = |dir: &std::path::Path, name: &str| {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                let file = p.file_name().unwrap().to_string_lossy().to_string();
                file.contains(name) && file.ends_with(".git")
            })
            .unwrap()
    };
    let outer = store(&repos, "-lib-");
    run_git_pub(&outer, &["branch", "somebodys", "v1.0.0"]);
    run_git_pub(&outer, &["repack", "-q", "-a", "-d"]);
    let passing = ["tmp_pack_x", "pack-x.keep", "multi-pack-index.lock"];
    for name in passing {
        std::fs::write(outer.join("objects/pack").join(name), "").unwrap();
    }
    // Released since the outer root fetched.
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
    run_git_pub(&work, &["commit", "-q", "--allow-empty", "-m", "later"]);
    run_git_pub(&work, &["push", "-q", "origin", "HEAD:refs/heads/later"]);

    g.join(&["repos/app"]);
    let inner = store(&store(&repos, "-app-").join("gitscale/repos"), "-lib-");
    let pack = |store: &std::path::Path| {
        std::fs::read_dir(store.join("objects/pack"))
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.path().extension().is_some_and(|x| x == "pack"))
            .map(|e| e.metadata().unwrap().ino())
            .collect::<Vec<_>>()
    };
    let shared = pack(&outer);
    assert_eq!(shared.len(), 1);
    assert!(pack(&inner).contains(&shared[0]));
    for name in passing {
        assert!(!inner.join("objects/pack").join(name).exists(), "{}", name);
    }
    assert!(!crate::support::worktrees::has_ref(
        &inner,
        "refs/heads/somebodys"
    ));
    for name in ["refs/tags/v1.0.0", "refs/remotes/origin/later"] {
        assert!(crate::support::worktrees::has_ref(&inner, name), "{}", name);
    }
    assert_eq!(
        head(&g.dir("repos/app/imports/lib")),
        tag_commit(&g.lib, "v1.0.0")
    );

    std::fs::remove_dir_all(outer.join("objects")).unwrap();
    run_git_pub(&inner, &["fsck", "--full"]);
}
