# 2.3 Recursive dependencies

- [The idea](#the-idea)
- [Worked example](#worked-example)
- [How a revision is chosen](#how-a-revision-is-chosen)
  - [Requests and checkouts](#requests-and-checkouts)
  - [Comparing two requests](#comparing-two-requests)
  - [Only selected revisions ask for more](#only-selected-revisions-ask-for-more)
- [Overrides](#overrides)
- [Implicit dependencies](#implicit-dependencies)
  - [Where they go](#where-they-go)
  - [Source or artefact](#source-or-artefact)
  - [The allowlist](#the-allowlist)
- [Two majors of one repository](#two-majors-of-one-repository)
  - [singleton](#singleton)
- [Errors](#errors)
- [Deduplication by symlink](#deduplication-by-symlink)
- [Turning it off: `recursive = false`](#turning-it-off-recursive--false)
- [Unlinked checkouts](#unlinked-checkouts)
- [Orphaned symlinks](#orphaned-symlinks)
- [When resolution asks the remotes](#when-resolution-asks-the-remotes)

## The idea

A repository in the workspace can carry its own `.gitscale.toml`, declaring its
own dependencies. GitScale reads those configs and resolves them as one graph,
but it never creates a nested copy. Every repository is checked out **once**
per major version, and a dependant that wants it at some path of its own gets a
symlink.

- **Every dependant has a say.** The root, its dependencies and theirs each
  make a *request* for what they need. The highest request wins.
- **Hoisting.** All checkouts live in the workspace, so there is one place that
  says which revision of anything is in play — and `git explain` says how it
  got there.
- **Version coherence.** Two dependants cannot silently end up with two
  revisions of one major, because there is only one checkout of it.

![One checkout of D, at the highest revision anyone asked for](images/resolution-diamond.svg)

## Worked example

Root `.gitscale.toml`:

```toml
[repos]
"imports/b" = { url = "git@github.com:org/b.git", revision = "v2.1.0" }
"imports/c" = { url = "git@github.com:org/c.git", revision = "v0.9.0" }
"imports/d" = { url = "git@github.com:org/d.git", revision = "v1.2.0" }
```

`b`'s `.gitscale.toml` at `v2.1.0`:

```toml
[repos]
"libs/d" = { url = "git@github.com:org/d.git", revision = "v1.3.1" }
```

`c`'s at `v0.9.0`:

```toml
[repos]
"vendor/d" = { url = "git@github.com:org/d.git", revision = "v1.5.0" }
```

After placement, `imports/d` is at `v1.5.0`, the highest of the three
requests, and `b` and `c` reach it through links:

```
workspace/
  .gitscale.toml
  imports/
    b/libs/d    → ../../d   (symlink)
    c/vendor/d  → ../../d   (symlink)
    d/                      (the only checkout, at v1.5.0)
```

```
    REPO        PATH   AS         REF       EXPECTED   STATUS   RESOLUTION
✔   imports/d   -      source     3f2a9c1   v1.5.0     ok       raised from v1.2.0 by imports/c, 3 requests
hint: git explain <dir> lists every request behind a revision
```

Each link is created relative to its own directory, so the workspace can be
moved or copied without breaking them.

## How a revision is chosen

### Requests and checkouts

Every entry in every config read is a request: who asked, the path it came by
(`root → imports/b@v2.1.0`), and the revision. The root's own entries are
requests like any other — so the root can raise a dependency, but not lower it
without an [override](#overrides).

Requests land in checkouts — *slots* — keyed by two things:

- **The repository**, by URL, normalised so that SSH and HTTPS spellings of one
  repository are the same.
- **Its major**: the semver or calendar major, or for semver `0.x` the minor,
  as Cargo has it. A branch or a commit has no
  major: it joins the checkout its repository's versions are in, and is an
  error when those are two majors.

How the workspace takes the checkout — its sources, or its
[artefact](artefacts.md#choosing-how-a-checkout-arrives) — is no part of the
key: every request for a repository is one request.

An entry with no revision asks for nothing, and follows whatever the others
ask for. In the root's config it still chooses where the checkout goes; in a
dependency's it only names the link inside
that dependency. When nobody asks for anything, the checkout follows the
remote's default branch.

### Comparing two requests

| Request 1 | Request 2 | Result |
|---|---|---|
| semver | semver, same major | The higher version, spelt as its own tag (`1.2.4` stays `1.2.4`) |
| calendar version | calendar version, same major | The higher version |
| same revision, or the same commit | | Equal |
| anything else | | **Position**: the request from the repository above the other wins |

*Position* is what decides when two requests are not versions of one kind —
a branch against a tag, a commit, semver against a calendar version. Repository P is *above*
Q — dominates it — when every path from the root to Q passes through P: Q is in
the workspace only because P needs it. The root is above everything, so a root
entry at `main` wins over any dependency's version. Two requests neither of
which is above the other cannot be ordered, and resolution fails:

```
Error: cannot order main against v1-2026.09.30: they are not versions of one
kind, and neither repository is above the other. Ask for versions in both,
or set the revision in a repository above both, such as the root
```

No git history is read, so a shallow CI checkout resolves exactly as a
developer machine does. On a developer machine, where the stores hold the
history anyway, a winner that turns out to be behind what a losing request
asked for is flagged in `ls` — `behind imports/c's v1-2026.09.30` — without
changing the result.

What counts as a semver or a calendar version is in
[revision kinds](dependencies.md#revision-kinds).

### Only selected revisions ask for more

Raising B to a new revision changes the `.gitscale.toml` that decides D, so
resolution repeats until nothing moves. Only the revisions that are selected
make requests: the configs of the checkouts the workspace ends up with are
exactly what decided the result, and a revision that loses neither raises
anything nor brings in a checkout.

Configs are read from git objects at the selected commit, not from working
trees — except a checkout already at that commit, whose own file is read, so
an edit not yet committed takes effect at once.

## Overrides

A request is a minimum. To hold a dependency **down** — to step around a
regression in v1.5.0, say — a repository marks its entry `override = true`:

```toml
"imports/d" = { url = "git@github.com:org/d.git", revision = "v1.4.0", override = true }
```

- It asks for exactly that revision, and needs one.
- It wins over every request from a repository it is above, and replaces them.
- It must agree with every other request: each must be at or below it.
  Otherwise resolution fails, naming both.
- Of two overrides, the one from the repository above the other wins; neither
  above the other, they must name the same commit — and then each wins over
  what its own repository is above.
- Any repository above both sides of a conflict settles it with an override of
  its own — ultimately the root, which is above everything.
- It also covers a dependency pinned to a revision its repository does not
  have — a deleted branch, a tag that was removed — in a config you cannot
  edit. Overruled by an override from above, that pin is only a note:
  `held at v1.2.0, imports/b wants develop (no such revision)`. Without one it is an
  error.

`ls` shows the icon `↧`, `override` in STATUS, and
`held at v1.4.0, imports/c wants v1.6.0` in RESOLUTION on a row an override
holds below a request it beat.

## Implicit dependencies

A dependency the root does not declare is checked out anyway, as an *implicit*
checkout: checked out, linked and reported like a declared one, but never written
into the root config.

```toml
[resolve]
hoist_dir = "imports"                  # default
allow = ["github.com/partner-org/*"]   # see below
```

### Where they go

- `<hoist_dir>/<name>`, where `<name>` is the last part of the directory the
  dependant declared: `vendor/shared` lands at `imports/shared`.
- When dependants name it differently, the repository's own name from its URL.
- A second major gets a suffix — see [two majors](#two-majors-of-one-repository).
- Two repositories wanting one path is an error; declare one at the root under
  another directory.

Like [every checkout](dependencies.md#checkouts-are-kept-out-of-git-status),
they are kept out of the root's `git status`.

### Source or artefact

An implicit checkout arrives as any checkout does: its sources, unless the
workspace [prefers](artefacts.md#choosing-how-a-checkout-arrives) its artefact,
or cannot read its sources. Like every checkout it is detached
and read-only until [joined to a topic](topics.md#git-topic-join--leave). To
choose its path for yourself, declare it at the root with no revision — the
revision still comes from resolution:

```toml
"imports/d" = { url = "git@github.com:org/d.git" }
```

### The allowlist

The root listing every URL used to double as a review of what the workspace
pulls in. Implicit checkouts let a dependency bring in a repository the root
never named, so they come only from repositories an allowlist covers:

- every repository the root declares allows its host and top-level owner —
  `git@github.com:org/core.git` allows `github.com/org/*`, nested groups
  included;
- the root repository's own `origin` does the same;
- `[resolve] allow` adds patterns, in the syntax
  [`hook install --allow`](hooks.md) takes.

Only the root's config feeds it, so trust does not grow down the graph. Local
paths are never allowed by the first two rules. Anything else fails, with the
line to add:

```
Error: root → imports/b@v2.1.0 → libs/x wants git@github.com:stranger/x.git, which is
not on the allowlist for implicit dependencies; add "github.com/stranger/*" to
[resolve] allow in the root .gitscale.toml, or declare it at the root
```

## Two majors of one repository

Different majors get a checkout each, placed automatically: no dependant ever
sees the hoisted path, only its own link.

| Dependants want | Root declares | Checkouts |
|---|---|---|
| `mylib` v1.x and v2.x | nothing | `imports/mylib` for v1, `imports/mylib_v2` for v2 |
| v1.x and v2.x | `imports/mylib` at v1.2.0 | the root's for v1; `imports/mylib_v2` for v2 |
| v1.x and v2.x | `imports/mylib` and `imports/mylib_v2`, with revisions | the root's, by major |
| v0.3.x and v0.4.x | nothing | `imports/mylib` for 0.3, `imports/mylib_v0.4` for 0.4 |

The lowest major keeps the plain name, so a new major *above* those already
there never renames anything; a new major below them takes the plain name, and
the others move to suffixed names on the next placement. A plain name the root
already uses for another major of the repository is never taken: the implicit
one gets its suffix instead (`imports/mylib_v1` beside the root's v2 at
`imports/mylib`). Each such row says `2 majors` in `ls`. Two root
entries for one repository need revisions to tell their majors apart.

### singleton

Some repositories must never be checked out twice — protocol definitions, a
schema, a library with global state. Mark the entry, wherever the repository is
declared:

```toml
"imports/proto" = { url = "git@github.com:org/proto.git", revision = "v2.1.0", singleton = true }
```

or let the repository say so of itself, with a top-level `singleton = true` in
its own `.gitscale.toml`. Every request for it must then be one major, or
resolution fails; an override settles it. An explicit `singleton = false`
relaxes a `true` from the repositories its own repository is above — on the
root's entry, any.

## Errors

Every error is raised by resolution, before anything is checked out, moved or
linked. `ls` prints it above the table and marks the rows `unresolved`.

| Error | When |
|---|---|
| `cycle` | A chain of dependencies comes back to a repository already on it, the root included. Checked across every revision resolution considers, not only the ones selected, which is what guarantees resolution ends |
| `cannot order` | Two requests that are not versions of one kind, neither from a repository above the other |
| `override conflict` | An override below a request it is not above |
| `conflicting overrides` | Two overrides neither above the other, at different commits |
| `two repositories want` | Two implicit checkouts on one path |
| `not on the allowlist` | An implicit dependency from somewhere the allowlist does not cover |
| `is a singleton` | Different majors of a singleton |
| `is not a branch, tag or commit` | A branch or tag the repository does not have, and no override from a repository above the one that asked for it. A full SHA is not checked by name: one the repository does not have fails when its config is read, as `cannot fetch .gitscale.toml at <sha>` |

## Deduplication by symlink

A symlink is created when the target checkout exists; entries whose target is
not there yet are skipped and picked up on a later run. GitScale never clobbers
a real file or directory sitting at a link path — that is reported by
[`git scale ls`](status.md) as [`unlinked`](#unlinked-checkouts) and fixed by
the next [placement](stores.md#placement).

- A git command run across the workspace with `git scale`, and
  [`clean`](clean.md), never go through a link: the checkout it points to is
  reached under its own path.
- `ls` shows them as `⤷ symlink`, with the link target in the `PATH` column.
- A checkout taken as an artefact has its dependencies linked inside the
  extracted image like any checkout's — see
  [artefacts](artefacts.md#what-gets-published).
- Symlink dedup is a Unix mechanism; GitScale runs on Linux and macOS. Windows
  is [planned](plans/windows-support.md).

## Turning it off: `recursive = false`

```toml
"vendor/tools" = { url = "https://github.com/org/tools.git", revision = "main", recursive = false }
```

That repository's `.gitscale.toml` then has no part in this workspace's
resolution: it makes no requests, gets no symlinks, and
[`clean`](clean.md#per-repo-clean) cleans it without the keep-list that config
would have supplied. An implicit checkout is read unless every request for it
says `recursive = false`.

### A root of its own

An entry of the root with `recursive = false` is an **own root**: its
dependencies are resolved from its own `.gitscale.toml`, at its own pins, as in
a clone of it. Use it for a root that groups repositories which each build,
test and release on their own, so that two of them may pin one library at
different versions:

```toml
# the root that groups them
[repos]
"repos/app" = { url = "https://github.com/org/app.git", recursive = false }
"repos/web" = { url = "https://github.com/org/web.git", recursive = false }
```

- **When they are placed.** `git topic join repos/app` places what `app`
  declares, and every placement of the root keeps them current from then on. A
  detached one that has none gets none, until a sync inside it. `post_sync` in
  its config runs in it, each time. When they cannot be placed, the root's own
  `post_sync` still runs, and the command exits non-zero — unless `repos/app` is
  detached: then it is a warning.
- **Its branch is yours.** `git scale sync`, `git scale pull` and a merge in the
  root leave it on the branch it is on, and say so when that is not the topic:
  `skip  repos/app (left on fix, not the topic feat; git topic join repos/app
  moves it)`. Moving the root to another branch does move it: a topic command,
  `git scale switch`, or `git switch` in the root with the
  [hook](hooks.md#git-hooks) installed. One that is detached goes where the root
  has it. One in the middle of a rebase, a merge or a bisect stays there,
  whatever the root does.
- **Inside it**, the commands about dependencies — `sync`, `ls`, `explain`,
  `require`, `git upgrade`, `check`, `clean` and the rest — are about its own.
  `git topic` and forwarded git commands are the outer root's, from anywhere
  below it. See [finding the workspace](cli.md#finding-the-workspace).
- **On a topic**, a dependency follows its remote's branch of the same name as
  the own root's, detached and read-only as in CI, and returns to its pin when
  the remote's branch is deleted.
- **To change a library** its dependants use, join it at the outer root too.
  In every own root on the same branch, its checkout then becomes a link to the
  joined one, whatever each pins, so an edit shows in all of them before it is
  committed. Join it as an entry of the outer root's own config: one placed
  there only because another repository asks for it is not linked.
  - Its own dependencies are the ones placed in the joined checkout, at the
    versions that pins, not the ones the own root would have chosen.
  - Of two majors of it in one own root, only the one on the branch is a link.
  - `git topic leave` puts the pins back.
  - `override = true` on an entry keeps that own root at its pin. So does
    another dependency placed inside this one's directory.
  - `git upgrade` in an own root raises its pin once the library is released,
    and leaves the joined checkout alone. The library's branch is deleted on
    its remote by the last own root whose pin the release raises. While the
    library is joined, one that uses it in another major, or only through
    another repository, is named: without the branch it goes back to the version
    it asks for. Then `git push` there, and `git topic leave` the library:
    `git scale push` would push its branch again.
  - A checkout with work of its own in the link's place is kept, and fails the
    placement; `git scale sync --force` replaces it, and what it held is lost.
    Files git ignores go with any checkout a link replaces.
- **Its stores** are in its own store, shared by every worktree of the outer
  root. One for a repository the outer root has a store of starts from that
  one's files, as hard links, and fetches only what is missing.

## Unlinked checkouts

A path that should be a symlink can hold a real checkout instead: someone
cloned into it by hand, or it comes from a layout made before the dependency
was hoisted. `ls` flags the **parent repo** as `unlinked`, and every
[placement](stores.md#placement) fixes it:

- A clean checkout is removed and the symlink restored.
- One with uncommitted changes or unpushed commits is kept and reported, and
  the placement exits non-zero until it runs with `--force` — `git scale sync
  --force`, or `git scale pull --force-sync`. The check descends into its own
  nested dependencies, so work in a grandchild counts too.

## Orphaned symlinks

When a dependency is removed from a child config, the symlink it had is left
behind. GitScale recognises its own links — relative, and pointing at a
checkout of the workspace, anything under the hoist directory, or a direct
child of the workspace root — and reports them as `orphan`:

- **Broken orphans** (the target is gone) are removed by every placement.
- **Orphans whose target still resolves** are only removed with `--force`,
  since something may still be using them.

An implicit checkout nothing asks for any more — like a declared one whose
entry was removed — is removed by placement when it holds nothing to lose (no
uncommitted changes, unpushed commits or stash; files git ignores go with it), and
kept otherwise, with placement failing until it is dealt with or `--force` is
given. See [placement](stores.md#placement).

A symlink the repository tracks is one of its files, and is never touched. Nor is
one pointing at something inside a checkout, as a package manager makes, one you
created yourself, or anything absolute or pointing elsewhere.

## When resolution asks the remotes

| Placement or command | Network |
|---|---|
| The [hook](hooks.md#git-hooks) in the root (clone, `switch`, a merging `pull`, `worktree add`) | Online |
| `git scale sync`, `check`, `require`, `unrequire`, `git scale pull` | Online |
| `git scale fetch` | Online: every store, and every artefact's image, refreshed; nothing placed |
| The end of any other git command run with `git scale`; the [hook in a child](hooks.md#the-hook-in-a-child) | Fetch on miss |
| `ls`, `explain` | Offline, in CI too: they show what was placed. `--fetch` goes online |
| `git topic status`, `git topic list` | Online: whether a branch is merged or released is the remotes' to say. `--offline` reads what is here |
| **Any placement in CI** | **Online** |

**Online** fetches every store resolution reads, first. **Offline** reads only
what this machine has. **Fetch on miss** resolves offline, then fetches each
store that lacked something resolution asked for — a revision its refs do not
have included — and resolves again, while new gaps appear. Each store is
fetched at most once; what is still missing is an error.

A fetch that fails falls back, outside CI, to the refs fetched before, with a
warning. In CI it fails resolution: runners keep the build directory between
jobs, and refs an earlier job fetched would build a stale commit.

Resolution reads, per repository, its branches and tags and the
`.gitscale.toml` of each selected commit — never history:

- **Developer machine**: from the repository's [store](stores.md), the bare
  clone its checkouts are worktrees of, fetched once per command.
- **CI**: refs from `git ls-remote`, kept in a small store in the workspace's
  git directory, and each config from that one commit fetched at depth 1
  without files beyond it — from the [cache](stores.md#the-ci-cache)'s snapshot
  when the runner has one.
- **A repository whose sources cannot be read**: its released versions from
  its registry's tags, and the config from each image's manifest, kept
  with the images — see [no access](artefacts.md#no-access-to-the-sources).

Offline, a repository nothing has fetched yet is `unresolved`, with a hint to
run `git scale ls --fetch`.

---

[← 2.2 The workspace](status.md) · [Contents](README.md) · [Next → 2.4 Everyday workflow](workflow.md)
