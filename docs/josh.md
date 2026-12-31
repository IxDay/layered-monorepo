# Phase 2: per-layer repos with Josh, 2026-12-09

Question: can Josh give each layer its own clonable Git repo with its own
history, and do pushes from that repo land in the monorepo at the right
place? Model A (selection) and model B (contributions) are tested
separately.

Short answer:

- **Model A: yes.** A Josh clone of a layer has only the closure files and
  only the commits that touch them. Pushes land at the right paths, and one
  commit over three layers stays one monorepo commit. Josh does not enforce
  read-only or sealed paths; a hook must do that.
- **josh-proxy (Phase 2b): yes.** A plain `git clone` through josh-proxy
  gives a per-layer repo with only the closure objects, and a plain `git
  push` lands in the monorepo (§7). A pre-receive hook on the monorepo now
  refuses new `layer check` errors in any pushed commit, and changes
  to protected paths by non-owners (§8).
- **Model B: partly.** The hypothesis as stated fails. A changed filter
  shape gives the exact `layer view` tree, and edits to existing
  contributions go back to `<layer>/.layer/tree/` on push. New, deleted and
  whited-out files do not work, and one case loses an edit with no error.
- **Real repo (§10): measured.** On a real monorepo with 1,328
  commits, a clone through josh-proxy takes 1.8-4.0 s cold and 0.5-1.2 s
  warm; a fetch or a push takes 0.6-2.0 s. A new mapping needs no
  server-side commit.

## 1. Setup

| Item | Value |
|---|---|
| Josh | josh-cli 26.8.28 for the results in this file. `mise.toml` now pins 26.12.4 (§9.5): crate `josh-cli` from the Josh Git repo at the release commit, built with `--locked`. Gives `josh` and `josh-filter`. |
| josh-proxy | josh-proxy 26.8.28 for §3-§8; 26.12.4 now (§9.5), crate `josh-proxy` from the same commit. Tested in §7. The `josh` CLI uses the same filter engine, but it filters on the client (§5). |
| Machine | Apple M4 Pro, macOS 27.2.1, git 2.56.1 |
| Filter generator | `layer josh-filter <layer> [--overlay]` (this PR) |
| Experiments | `scripts/josh-e2e.nu` (fixture), `scripts/josh-scale.nu` (timings) |

To repeat:

```sh
mise install                                   # josh-cli and the other tools
mise run josh-e2e                              # writes to .work.noindex/josh-e2e
mise run gen-large .work.noindex/scale/r100k --files 100000 --layers 50
mise run josh-scale .work.noindex/scale/r100k group0/l45 1000
```

## 2. The filter

`layer josh-filter <layer>` prints one composition with one part per layer
of the closure: the layer directory minus all nested layer directories
(spec §3.1). Each part keeps the `.layer/` of its layer, as a sparse
checkout does (spec §3.1, decision 2026-12-26). Nested layers that are in
the closure get their own part.

```
$ layer josh-filter platform
:[::core/,::platform/:exclude[::platform/web/]]
```

The root layer `.` becomes `:/:exclude[::<every other layer>/]`.

Until 2026-12-26 the filter also cut the `.layer/` of each included
layer. Then a `platform/web` clone could not edit the `platform`
override (spec §3.3 allows it), `layer view` in a clone missed the
contributions of the included layers, and `layer override` in a clone
copied the wrong lower content (the file of the owner, not the visible
override). `docs/clients.md` §3 has the check, the cost and the
push-back test.
Paths that need quoting in Josh syntax (`:`, `,`, `[`, space, ...) are
refused.

With `--overlay`, each path that the view contributes to (spec §4.3) is cut
out of its owner's part, and each winner that is not a whiteout is mapped
from `.layer/tree/` onto its target. The overlay filter hides every
`.layer/`, including the requested layer's. On E6, the command still prints
a filter, with no cut and no mapping for the E6 path (so the lower file
shows), and exits 1 with the E6 line.

```
$ layer josh-filter --overlay product
:[::core/:exclude[::core/.layer/,::core/branding/logo.txt,::core/conf.d/20-product.conf,::core/config.yaml,::core/legacy.txt],
  ::platform/:exclude[::platform/.layer/,::platform/web/],
  ::platform/web/:exclude[::platform/web/.layer/],
  ::product/:exclude[::product/.layer/],
  ::core/branding/logo.txt=product/.layer/tree/core/branding/logo.txt,
  ::core/conf.d/20-product.conf=product/.layer/tree/core/conf.d/20-product.conf,
  ::core/config.yaml=platform/.layer/tree/core/config.yaml]
```

(Line breaks added here; the command prints one line.)

With `--remap` (spec §4.6, added 2026-12-26), the part of the requested
layer selects its directory with `:/<layer>`, so its own files show at the
root. Its excludes are then relative to that directory. The other parts
do not change: an included layer stays at its layer ID. A `jj layer-add
--remap` workspace uses the same scheme (`docs/jj.md` §5, item 6). The
command refuses a closure with the root layer, and an own file that would
collide with an included layer.

```
$ layer josh-filter --remap product
:[::core/,::platform/:exclude[::platform/web/],::platform/web/,:/product]
```

Manual check with josh-cli 26.8.28 on the fixture: the clone has
`LAYER.toml`, `main.txt` and `.layer/` at the root, and `core/`,
`platform/` and `platform/web/` at their layer IDs. One commit that edits
`main.txt` and `platform/server.txt` lands in the monorepo as
`product/main.txt` and `platform/server.txt`. To prepare a remapped
clone, run `layer setup <layer> --remap` (§8.3).

## 3. Model A results

All cases: `josh clone file://<bare monorepo> <filter> <dir>`, edit,
`git commit`, `josh push origin main`. Output from `scripts/josh-e2e.nu`.

| Case | Result |
|---|---|
| A1 clone `platform` | Works. 10 files: `core/*`, `platform/{LAYER.toml,server.txt}` and `platform/.layer/`; no `platform/web/`, no `core/.layer/`. History: the 2 commits that touch them. (Filter of 2026-12-09; the filter now keeps the `.layer/` of every closure layer, §2.) |
| A2 edit `platform/server.txt`, push | Works. Monorepo commit `platform: v2` changes only `platform/server.txt`. |
| A3 one commit over `platform/web`, `platform`, `core` | Works. One monorepo commit, 3 files in 3 layers. |
| A4 push from a stale clone | Refused (`! [rejected] ... (fetch first)`, exit 1). `josh fetch` + `git rebase origin/main` + push works. |
| Edit of read-only `core` (A3) and of sealed `core/LICENSE` | **Accepted.** Josh knows nothing about spec §3.2. |
| A5 `layer hook pre-commit` inside the Josh clone | Works only after `echo <layer> >.git/layer`: `E9 platform core/LICENSE not writable from platform (owned by core)`. Without that file the hook passes every commit, because only `layer checkout` writes it. |

A3 evidence:

```
mono: web+platform+core
 core/LICENSE         | 2 +-
 platform/server.txt  | 2 +-
 platform/web/app.txt | 2 +-
```

So model A needs two more parts before use: a clone step that writes
`.git/layer` and installs the pre-commit hook, and a pre-receive hook on the
monorepo (the client hook can be skipped). Both can run the existing
`layer` code.

## 4. Model B results

### 4.1 The hypothesis as stated fails

Hypothesis: list the contributions before the own files, and Josh's "first
filter that consumes a file" rule makes the tree equal `layer view`.

- **N2, contributions first:** the tree is wrong. `core/config.yaml` and
  `core/branding/logo.txt` show the lower content. The "first filter" rule
  is about which part consumes an *input* path. When two parts write the
  same *output* path, the **later** part wins (B11 shows both orders).
- **N1, contributions last:** the tree equals `layer view product`. But a
  push copies every contribution down into the lower layer. Edit of
  `core/config.yaml` in the clone gives:

  ```
  mono: N1 edit override
   core/branding/logo.txt      | 2 +-     <- product's slot fill copied into core
   core/conf.d/20-product.conf | 1 +      <- product's drop-in copied into core
   core/config.yaml            | 4 +---   <- the edit, written to the lower file
  ```

  The reverse filter sends each output path to the first part that can
  produce it, the owner's part. This corrupts the lower layer.

### 4.2 What works: cut the targets out of the owner's part

The fix: exclude every contributed path from its owner's part (the
generator above). Each output path then has one source, so the order no
longer matters and the reverse is exact.

| Case (overlay clone of `product`) | Result |
|---|---|
| B0 tree vs `layer view product --out` | **Same tree** (blob IDs equal). |
| B1 edit an override (`core/config.yaml`) | **Works.** Lands in `platform/.layer/tree/core/config.yaml`, only that file. |
| B2 edit a slot fill (`core/branding/logo.txt`) | **Works.** Lands in `product/.layer/tree/core/branding/logo.txt`. |
| B3 edit a drop-in (`core/conf.d/20-product.conf`) | **Works.** Lands in `product/.layer/tree/core/conf.d/20-product.conf`. |
| B4 edit a lower file with no contribution | Lands in the lower file `core/conf.d/10-core.conf`. This is the spec's explicit copy-on-write (no override by accident), but `core` is read-only for `product` and Josh accepts it. |
| B5 add a new file in the drop-in dir | **Wrong.** Lands in `core/conf.d/30-new.conf`, an own file of `core`, not a drop-in of `product`. |
| B6 re-create a whited-out file (`core/legacy.txt`) | **Fails silently.** `josh push` prints `Everything up-to-date` and `Pushed 1 ref(s)`; the monorepo does not change; the edit is lost. The path has no source in the filter. |
| B7 delete an overridden file | Deletes `platform/.layer/tree/core/config.yaml`. The `contrib.toml` record stays: `layer check` gives `E8 ... override record for core/config.yaml has no override file`. The clone then shows no `core/config.yaml` at all (the old filter still cuts it). |
| B8 delete a slot fill | Deletes `product/.layer/tree/core/branding/logo.txt`. Same as B7: the path vanishes from the clone until the filter is regenerated; the lower default does not come back. |
| B9 stale override (W1) | The clone shows the override content, as `layer view` does. The upstream commit `core: change port` is not in the clone history (the tree did not change), so nothing in the clone shows that the override is stale. |
| B11 unordered contributions (E6) | The generator reports `E6 product core/config.yaml unordered contributions from extra, platform` and exits 1. Josh itself has no E6: with both mappings, the later one wins silently (`... -> extra config` or `... -> log: json`, by order). |
| B12 `layer hook pre-commit` in an overlay clone | **False E9:** `core/config.yaml not writable from product (owned by core)`, but the edit goes to `platform/.layer/`. The hook would need the reverse mapping. |

### 4.3 The filter changes when contributions change

The overlay filter depends on the contributions at HEAD. One static filter
is wrong for older commits:

- **B10, static filter:** after `product` adds an override of
  `core/conf.d/10-core.conf`, the old filter does not show it (`core=1`).
  The regenerated filter rewrites the whole filtered history (new commit IDs
  from the first commit), and the first commit then has no
  `core/conf.d/10-core.conf` at all (the file is cut, and the override did
  not exist yet).
- **B13, stored filter (works):** commit the filter to
  `product/.layer/view.josh` and clone with `:+product/.layer/view`. Josh
  reads the filter of each commit from that commit. After a new override
  and a regenerated `view.josh`, the old commit IDs stay the same, the
  clone shows the override, and an edit of it lands in
  `product/.layer/tree/core/conf.d/10-core.conf`.

  ```
  efaa402 product: regenerate view filter
  25cf180 product: override 10-core.conf
  2bd3e3e product: store view filter        <- same ID before and after
  e6acafa fixture: initial layers
  ```

  The cost: each change to contributions (from any layer of the closure)
  needs a second commit that regenerates the `view.josh` of every layer
  above. `layer check` does not verify this yet.

### 4.4 Model B summary by kind

| Kind | Tree = view | Edit maps back | Create in clone | Delete in clone |
|---|---|---|---|---|
| Slot fill | yes | yes | no (goes to lower, B4) | removes the fill; path vanishes until regenerate (B8) |
| Drop-in | yes | yes | no (goes to lower layer, B5) | removes it |
| Override | yes | yes, copy-on-write to `.layer/tree/` | no; use `layer override` in a full checkout | dangling record, E8 (B7) |
| Whiteout | yes | n/a | n/a | re-create is lost silently (B6) |
| Stale (W1) | yes, as view | yes | | not visible in the clone (B9) |
| Unordered (E6) | generator exits 1; its filter shows the lower file | | | |

Josh gives a correct *read* view of model B and correct edits of existing
contributions. Any change to the *set* of contributions needs the `layer`
tool, a filter regeneration commit, and code review, because the clone
cannot express it and one case loses data without an error.

## 5. Timings

`scripts/josh-scale.nu <repo> <layer> [N]`: `josh-filter` on a bare copy,
biggest layer of the repo (made by the former Python generator; `gen-large.nu` makes the same shape), with N extra commits (each changes one file of
the layer). "first" has an empty Josh cache; "again" is the same filter with
a warm cache; "+1 commit" is after one more commit. Each value is one run.
The 1002-commit columns were re-run after the review fixes; "again" rows
there are from the first run.

Layer: `group0/l45` (48k files in view) in the 100k-file, 50-layer repo;
`group3/l173` (285k files in view) in the 1M-file, 200-layer repo.

| Step | 100k, 2 commits | 100k, 1002 commits | 1M, 2 commits | 1M, 1002 commits |
|---|---|---|---|---|
| A: first filter | 0.09 s | 0.40 s | 0.13 s | 0.75 s |
| A: again (warm cache) | 0.03 s | 0.04 s | 0.04 s | 0.03 s |
| A: +1 commit | 0.09 s | 0.09 s | 0.11 s | 0.10 s |
| B (overlay): first filter | 0.22 s | 2.88 s | 0.45 s | 6.88 s |
| B: again | 0.08 s | 0.08 s | 0.14 s | 0.14 s |
| B: +1 commit | 0.17 s | 0.17 s | 0.30 s | 0.30 s |
| Filter length A / B | 1.1 KB / 32 KB | | 2.8 KB / 80 KB | |
| `josh clone` (model A, file://) | 6.1 s | 4.8 s | 28.0 s | 27.6 s |
| Clone `.git` vs monorepo `.git` | 15 MB vs 9.6 MB | 18 MB vs 12 MB | 125 MB vs 94 MB | 131 MB vs 99 MB |

The filtered trees have the expected size: model A 285,247 files (with the layer's own `.layer/`), model B
285,248 files (= `layer view` line count) on the 1M repo.
Limit: the 1000 extra commits each change one file of the measured layer;
no test with a deep history of commits outside the layer here; §10
measures a real history of 1,328 commits.

Notes:

- Josh filters trees, not files, and reuses subtrees it has seen. The cost
  is per commit, not per file: model A on 1000 commits of the 100k repo
  takes 0.40 s, and 0.75 s at 1M files. After one new commit, both
  models re-filter in 0.1-0.3 s.
- The overlay filter is 30 times longer (one exclude and one mapping per
  contributed path). It costs 7-9 times more for the first filter of the
  full history (6.9 s for 1000 commits at 1M files) and 2-3 times more per
  new commit.
- The `josh` CLI fetches the **whole monorepo** into the clone and filters
  on the client (`refs/josh/remotes/origin/main` is the unfiltered head).
  The clone's `.git` is bigger than the monorepo's. A small per-layer
  download needs `josh-proxy` on a server: see §7.

## 6. Recommendation

- **Model A: go**, with Josh as the way to give a layer its own repo and
  history. It works on the fixture, it is fast at 1M files, and pushes are
  exact. Phase 2b (§7-8) added josh-proxy, so clones are small, `layer
  setup` for the clone, and a pre-receive hook on the monorepo.
- **Model B: no-go as the main engine.** Josh can show the view and take
  edits of existing contributions, with the cut-out filter and a stored
  `view.josh`. Adding, removing and whiting out contributions stay in the
  `layer` tool, B6 loses data silently, and the pre-commit hook gives false
  E9. A live model B working copy with write-back is the Phase 3 (jj)
  question.

So: model A is ready for a pilot (§8.4 lists what is still open). Start
Phase 3 for model B.

## 7. Phase 2b: josh-proxy with a plain git client

Question: does `git clone http://<proxy>/<repo>.git<filter>.git` give a small
per-layer repo, and does a plain `git push` land in the monorepo?

Answer: **yes, both.** No Josh tool is needed on the client.

### 7.1 Setup

| Item | Value |
|---|---|
| josh-proxy | 26.8.28, built from source with `--locked` (26.12.4 now, §9.5). No Docker. |
| Upstream | `examples/git-http.rs`: a small Rust server that runs `git http-backend` (CGI) per request. It binds 127.0.0.1 only and has no auth. |
| Script | `scripts/josh-proxy-e2e.nu`, task `mise run josh-proxy-e2e` |
| Git | 2.56.1, plain client, no Josh tool |

josh-proxy accepts only an `http://`, `https://` or `ssh://` remote
(`josh-proxy/src/cli.rs`). With `--remote file://...` it stops with
`Error: invalid value for one of the arguments`. So a local test needs a
local HTTP upstream. The `hyper_cgi` test server of the Josh project
(22.4.15) does not build: its published code does not match its own
`Cargo.lock` (clap 3 API errors). So the repo has its own small server.

To repeat:

```sh
mise install
mise run josh-proxy-e2e                                   # fixture only
mise run gen-large .work.noindex/scale/r1m --files 1000000 --layers 200
mise run josh-proxy-e2e -- .work.noindex/pe-1m --large .work.noindex/scale/r1m --large-layer group3/l173
```

The clone URL is the output of `layer josh-filter`, unescaped:

```
git clone 'http://127.0.0.1:8765/mono.git:[::core/,::platform/:exclude[::platform/web/]].git' platform
```

### 7.2 Results on the fixture

Source: one run of `mise run josh-proxy-e2e`. The sample outputs below are
copied from that run (commit IDs change with each run).

| Case | Result |
|---|---|
| P1 clone `platform` | Works. Same 10 files and same 2-commit history as A1 (§3). |
| P2 `layer setup platform`, edit `core/LICENSE`, commit | Refused by the pre-commit hook: `E9 platform core/LICENSE not writable from platform`. |
| P3 edit `platform/server.txt`, `git push origin HEAD:main` | Works. Monorepo commit `platform: v2` changes only `platform/server.txt`. |
| P4 same edit of sealed `core/LICENSE` with `git commit --no-verify` | Refused by the pre-receive hook (E10). Josh passes the hook output to the client. |
| P5 add `platform/.layer/tree/core/new.txt` | Refused by the pre-receive hook (E4). |
| P7 add `platform/web/new.txt` in the `platform` clone (`platform/web` is a nested layer that the filter excludes) | The pre-commit hook refuses it (E9, §8.3). With `--no-verify`, **josh-proxy drops the file without an error**: the push prints `REWRITE(...)` and exit 0, and the monorepo does not change. The server sees nothing, so only the client hook can catch this. |
| P6 one commit over `platform/web` and `platform`, from a `platform/web` clone | Works. One monorepo commit, 2 files in 2 layers. `layer check` on the monorepo: 0 errors. |

P4 and P5 output on the client (the double `remote:` is josh-proxy relaying
the upstream):

```
remote: remote: E10	core	core/LICENSE	sealed path needs an owner (@core-team); pusher owns @platform-team,@web-team; in refs/heads/main
remote: remote: layer: push refused: 1 errors (spec §8)
remote:  ! [remote rejected] JOSH_PUSH -> main (pre-receive hook declined)
 ! [remote rejected] HEAD -> main (hook declined)

remote: remote: E4	platform	core/new.txt	new file in core outside a drop-in directory	(a7e439dc6f35 in refs/heads/main)
remote: remote: layer: push refused: 1 errors (spec §8)
```

### 7.3 Clone size: layer vs full

Full = plain `git clone` from the upstream server. Layer = plain `git clone`
through josh-proxy. "again" = the same layer clone a second time (warm Josh
cache). Time includes the checkout. `.git` = disk use of `.git`; packs =
`size-pack` + `size` from `git count-objects -v`. One run each, same machine
as §1.

| Repo | Clone | Time | `.git` | Packs | Objects | Files |
|---|---|---|---|---|---|---|
| fixture | full | 0.13 s | 120 KiB | 5 KiB | 47 | 17 |
| fixture | `platform` | 0.50 s | 232 KiB | 124 KiB | 31 | 10 |
| 100k, 50 layers | full | 8.2 s | 20.1 MiB | 9.5 MiB | 102,650 | 100,796 |
| 100k | `group0/l45` | 4.8 s | 9.9 MiB | 4.5 MiB | 48,706 | 48,114 |
| 100k | `group0/l45` again | 4.3 s | 9.9 MiB | 4.5 MiB | 48,706 | 48,114 |
| 1M, 200 layers | full | 82.7 s | 194 MiB | 93.9 MiB | 1,010,653 | 1,003,204 |
| 1M | `group3/l173` | 26.9 s | 54.9 MiB | 26.5 MiB | 286,654 | 285,247 |
| 1M | `group3/l173` again | 28.8 s | 54.9 MiB | 26.5 MiB | 286,654 | 285,247 |

Notes:

- The layer clone has only the closure's objects. Size and time follow the
  share of files in the closure: about 48% of the files and objects (100k),
  28% (1M). The measured layers are the biggest of each
  repo; a smaller layer gives a smaller clone.
- Compare with the `josh` CLI (§5): its clone of the same 1M layer had a
  131 MB `.git`, bigger than the monorepo, because it downloads everything.
- On the fixture the layer clone looks bigger. A fetch of fewer than 100
  objects is stored as loose objects (Git `transfer.unpackLimit`), each
  takes one 4 KiB disk block. This is not a Josh cost.
- A warm Josh cache does not make the second clone faster: the time is in
  pack transfer and checkout, not in the filter.
- The generated repos have 2 commits. §10 measures the proxy on a real
  repo with 1,328 commits.

## 8. Server-side enforcement: `layer hook pre-receive`

A push through josh-proxy reaches the monorepo as a normal push of normal
commits. The client hook (§3, A5) is optional, so the monorepo needs its
own check.

### 8.1 What the server can decide

The server sees the old and new commits. It does not see the view of the
pusher: josh-proxy does not send the filter upstream, and a plain monorepo
clone has no view. With a host, it can know who pushes. So each spec rule
falls in one of three groups:

| Rule | Server-decidable? | Why |
|---|---|---|
| E1-E8 (`layer check`) | **Yes.** | They depend only on the tree. |
| W1 stale | Yes, but not refused. | A lower layer must be able to change its own files (spec §4.4). |
| E9 / read-only (spec §3.2-3.3) | **No.** | Read-only is a property of a view, not of a layer. `core` is read-only from `platform` and writable from `core`. The same commit is legal from one view and illegal from another. |
| "Some view could make this commit" | Yes, but rejected. | It refuses commits that only a full checkout can make (large refactors, CI bots), and it catches almost nothing: a `platform` clone that edits only `core/LICENSE` passes, because a `core` clone could make the same commit. |
| Who may change `LAYER.toml`, `.layer/` and `sealed` paths | **Yes, with the pusher's identity.** | The spec has `owners` per layer. The host knows the pusher. This is new spec text (§8 of the spec, proposed). |
| OWNERS review of all own files | Not in a hook. | Spec `owners` are reviewers. Review is a code-review feature (like CODEOWNERS), not a push rule. A push rule here would stop the atomic cross-layer commits that model A exists for. |

### 8.2 What the hook does

`layer hook pre-receive` reads `<old> <new> <ref>` lines on stdin. It has
two checks with different scopes.

**S1, no new check errors, per commit.** For each new commit
(`git rev-list <new> --not --all`, parents first), each E code of
`layer check` at the commit must be at one of its parents. Errors are
compared by (code, layer, path), not by message. So:

- a bad commit cannot hide behind a later fix in the same push;
- errors already at the old tip do not block, and a merge of `main` into a
  branch does not count the errors that `main` has;
- warnings (W1) never refuse a push.

**S2, protected paths (E10), on the net change of each ref update.** A
per-commit check can be bypassed: a root commit has no parent to compare
with, a merge can take content from an orphan or an old commit, and a
force push to a commit the server has already seen adds no new commit. So
S2 compares the old and the new tip of the ref, whatever the commits are:

- base = the old tip. For a new ref: the tip of the default branch (`HEAD`
  of the bare repo). If there is none: the empty tree, so every path is
  changed.
- paths = `git diff --name-only --no-renames <base> <new>`.
- A path is protected, read from the layers at base, when it is:
  - the `LAYER.toml` of a layer: protected by that layer;
  - a new `LAYER.toml`: protected by the layer that owned the directory
    (the new layer takes files from it);
  - under the `.layer/` directory of a layer (its contributions: `tree/`
    files, `contrib.toml`, view files): protected by that layer;
  - in a `sealed` entry of its owner: protected by that layer.
- The same rules apply at the new tip for layers that are not at base. So
  a new layer needs an owner of its containing layer (at base) and of
  itself (at new).
- The owners of a layer X are the `owners` of X plus the `owners` of every
  layer whose directory contains X (like Google OWNERS files,
  `research/google/README.md` §2.2). If this set is empty, every change to
  a path that X protects is refused (fail closed).

Consequence: a new branch is compared with the default branch. A branch
that starts from an old commit shows the later changes of `main` as its
own, so a non-owner must start new branches from the current `main`.

**Ref delete.** Delete of the default branch is refused. Other deletes are
allowed.

**Pusher identity.** The pusher passes S2 when one of its owner names is in
the owner set. Only the Git host may set `LAYER_OWNERS` (comma or space
separated) in the hook environment. Do not use a transport that passes the
pusher's own environment to the hook (for example a local `file://` or SSH
`git-receive-pack` that the pusher starts): then the pusher can choose its
own owner names. Without `LAYER_OWNERS`, every protected change is refused
(fail closed). There are no per-layer push rights: an own file that is not
protected needs no owner.

Install on the monorepo:

```sh
printf '#!/bin/sh\nexec layer hook pre-receive\n' > mono.git/hooks/pre-receive
chmod +x mono.git/hooks/pre-receive
```

**Cost.** S2 loads the layer files at base and at the new tip, once per ref
update. S1 keeps the state (errors, contribution targets) of each commit it
has read. A commit with one parent that changes no `LAYER.toml`, no path
under `.layer/` and no contribution target keeps its parent's state: it
costs one `git diff`. Every other commit (merge, root, or a change to such
a path) costs one `layer check` of its tree. The first parent outside the
push costs one check too. `LAYER_MAX_CHECKS` (default 200) limits these
checks per push; above it the hook refuses with `push it in parts, or
raise LAYER_MAX_CHECKS`.

The hook does not load the full file list. The rules need only the
`LAYER.toml` files, the `.layer/` files and the blobs at the contribution
targets (`docs/scale.md`, "Hooks, 2026-12-27"). The first commit that the
hook reads costs one filtered tree walk; each next commit costs the diff
from the commit before.

One manual run on the 1M-file repo (200 layers), hook only: a bare copy of
the repo; commits made with `git commit-tree` on top of `main`; then
`echo "<old> <new> refs/heads/main" | layer --repo <bare> hook
pre-receive`. One run each:

| Push | Time |
|---|---|
| 20 commits, each changes `group3/l173/conf.d/00-base.conf` (not a target) | 2.1 s: about 1.7 s fixed (S2 loads, first parent check), then about 20 ms per commit |
| 5 commits, each changes a `.layer/tree/` file | 4.2 s: about 0.6 s per commit |

Same pushes after the change above (2026-12-27), CPU s / max RSS MiB,
best of 3 (`layer hook ci` costs the same):

| Push | Before | After |
|---|---|---|
| 1 commit, 1 own file | 1.73 / 800 | 0.42 / 57 |
| 1 commit, a `.layer/tree/` file | 2.15 / 798 | 0.61 / 57 |
| 20 commits, `group3/l173/conf.d/00-base.conf` | 1.93 / 800 | 0.64 / 57 |
| 5 commits, a `.layer/tree/` file | 4.44 / 881 | 1.62 / 57 |

Tests (`tests/cli.rs`): `pre_receive_*`: cross-layer push, new E4, old
errors and new W1 pass, bad commit then fix in one push, sealed and
`LAYER.toml` need an owner, `.layer/` needs an owner, orphan commit to a new
branch and to `main`, merge of an orphan, merge that takes an old sealed
file, force push to `main~1` that reverts an owners change, owners inherit
from containing layers, fail closed without `LAYER_OWNERS`, merge of `main`
keeps the errors of `main`, default-branch delete, full-check limit.

### 8.3 Clone setup: `layer setup <layer>`

After a josh-proxy clone, run `layer setup <layer>` in the clone. It writes
`.git/layer` and installs the pre-commit hook, as `layer checkout` does,
but it does not touch sparse-checkout (the clone has only the closure).

The clone does not contain the nested layers that the filter excludes (for
`platform`: `platform/web/`). Without them, the hook sees a new file under
`platform/web/` as a `platform` file, and josh-proxy drops it on push
without an error (P7). So `layer setup` also reads the filter in the URL of
`origin`, and writes its included (`+dir`) and excluded (`-dir`)
directories to `.git/layer-excluded`. The pre-commit hook
refuses a path when the longest matching entry is an exclude (E9). So a
`platform/web` clone can still change `platform/web/`: that filter excludes
it from the `platform` part, but includes it as its own part.
Spec §3.3 lets a commit change the `.layer/` of each writable layer. The
model A filter keeps the `.layer/` of every closure layer (§2), so the
hook applies the normal E9 rule to it: a writable layer's `.layer/` is
allowed, a read-only one's is refused
(`setup_allows_layer_dir_of_writable_included_layer`). Until 2026-12-26
the filter cut those directories and the hook refused all of them.

Tests: `setup_records_layer_and_installs_hook`,
`setup_refuses_paths_the_josh_filter_drops`,
`setup_allows_a_nested_layer_the_filter_includes`,
`setup_allows_layer_dir_of_writable_included_layer`,
`pre_commit_refuses_layer_dir_of_read_only_layer`.

**Remapped clone (added 2026-12-26).** A clone made with `layer
josh-filter --remap <layer>` (§2) shows the own files of the layer at the
root. Prepare it with `layer setup <layer> --remap`:

```sh
git clone "http://<proxy>/mono.git$(layer josh-filter --remap product).git" product
cd product
layer setup --remap product
```

- The flag is explicit. `layer setup` also checks the tree at `HEAD`: a
  remapped clone of L has L's `LAYER.toml` at the root and no
  `<L>/LAYER.toml`. A wrong flag stops `setup` with a hint, in both
  directions. The check uses Git objects only, so it does not depend on
  the form of the URL. (Detection from the URL alone was rejected: a
  remote can be renamed, rewritten by `insteadOf`, or encoded.)
- `setup` writes the layer to `.git/layer-remap`. Each command then reads
  the clone tree, finds the closure from the `LAYER.toml` files of the
  clone (L's at the root, each included layer's at its layer ID), and maps
  each clone path to its repo path with `layer::remap::Remap` before it
  loads the layers.
- The pre-commit hook applies the excluded directories of the filter to
  the clone path (the excludes of `:/<layer>` are relative to the layer, so
  they are clone paths too). Then it applies the E9 rules (read-only,
  outside the closure) to the repo path. It reports the clone path, and
  the repo path when it differs:
  `E9 product core/LICENSE not writable from product (owned by core)`.
- `layer view`, `override` and `whiteout` take and print clone paths
  (spec §4.6 rule 6). `override` and `whiteout` write to `.layer/` at the
  clone root; with `--layer <X>` of an included layer, to `<X>/.layer/`.
  `check` and `josh-filter` load the mapped tree.
- `layer rebase` (added 2026-12-26) takes clone paths. A target or a
  directory maps with the same map; an included layer (`core`) or a
  directory above one keeps its path. The plan comes from the mapped tree.
  The merge reads and writes the override at its clone path
  (`.layer/tree/<target>`), and the new records go to `.layer/contrib.toml`
  at the clone root. `--layer` of another layer is refused. A stale
  whiteout needs `--accept`, as in a monorepo checkout.
- In every checkout, `layer rebase` plans from `HEAD` (`--rev`) but writes
  the files on disk. If `contrib.toml` or an override file that it merges
  differs from `HEAD`, it stops before any write and names the file
  (exit 2). Before, it rewrote only the records it found and skipped the
  others without a message, or merged into uncommitted content that Git
  cannot restore.
- `layer checkout` refuses in a remapped clone.
- The clone has the `.layer/` of every closure layer (§2), so `layer view`
  in the clone is the full view, and the lower content of an override is
  the visible one (in the fixture, the `platform` override of
  `core/config.yaml`). Before 2026-12-26 the filter cut those
  directories, and both were wrong.

Results of `scripts/josh-proxy-e2e.nu` on the fixture (clone of `product`
through josh-proxy with the `--remap` filter):

| Case | Result |
|---|---|
| R1 clone, `layer setup --remap product` | Works. `LAYER.toml`, `main.txt` and `.layer/` at the root; `core/`, `platform/`, `platform/web/` at their layer IDs. |
| R2 edit `main.txt` and `platform/server.txt`, push | Works. One monorepo commit: `product/main.txt` and `platform/server.txt`. |
| R3 edit read-only `core/LICENSE` | Refused by the pre-commit hook: `E9 product core/LICENSE not writable from product (owned by core)`. |
| R4 `layer override core/conf.d/10-core.conf` (a clone path), edit, push | The override goes to `.layer/` at the clone root. The pusher of the script does not own `product`, so the pre-receive hook refuses it with E10 on `product/.layer/contrib.toml` and `product/.layer/tree/core/conf.d/10-core.conf`: the clone paths map to the right repo paths. |

Tests: `setup_checks_the_remapped_layout`,
`pre_commit_maps_remapped_clone_paths`,
`view_and_override_use_remapped_clone_paths`,
`rebase_merges_a_stale_override_in_a_remapped_clone`,
`rebase_conflict_in_a_remapped_clone_keeps_markers`,
`rebase_accepts_a_stale_whiteout_in_a_remapped_clone`,
`rebase_refuses_uncommitted_records_and_overrides` (`tests/cli.rs`),
`rebase_refuses_a_contrib_toml_with_other_records` (`tests/model.rs`),
`remap_from_a_clone_tree_equals_the_repo_remap` (`tests/remap.rs`).

### 8.4 Open questions

Decided 2026-12-09: `.layer/` is protected like `LAYER.toml`; S1 checks
every pushed commit; S2 checks the net change of each ref; owners inherit
from containing layers; no per-layer push rights.

1. The host must map the pusher to owner names. Spec `owners` are names
   like `@core-team`, with no membership list in the repo. Which system is
   the source of truth (the Git host's teams)? For the CI check (§8.5),
   the example workflow passes the login of the PR author; teams need an
   extra step with an org token.
2. A non-owner cannot push a new branch that starts from an old commit
   when `main` has since changed a protected path (§8.2). Is that
   acceptable, or should the base of a new ref be the merge base with the
   default branch (which an orphan or a merge can game)?
3. Model B (overlay clones): the server sees B5 (a new file in a drop-in
   directory lands in the lower layer) as a normal own-file change, and B6
   and P7 send nothing. Only the client hook can catch these.

### 8.5 CI check without a pre-receive hook: `layer hook ci`

Most teams cannot install a pre-receive hook (GitHub, GitLab SaaS). They
can run a required check on each pull request. `layer hook ci` runs the
§8.2 rules on a pull request, with the same code as the pre-receive hook
(`server_check` in `src/main.rs`):

```sh
layer hook ci --base <target tip> --head <PR tip> \
  [--author-owners <names> | --owners-from-env <VAR>] [--format github]
```

**What it checks.**

- S1: each commit of `base..head` (`git rev-list head --not base`) adds
  no E1-E8 that none of its parents has.
- S2: E10 on the net change of the pull request. The paths are the diff
  from each merge base of base and head to head (all paths of head if
  the histories are unrelated). This is the change that the merge brings:
  a path where head equals the merge base keeps the content of base. So a
  pull request that is behind base does not show the later changes of
  base as its own (unlike a new ref in the pre-receive hook, §8.2).

**Trust model.**

1. Layers and owners come from **base only**, never from head. A commit
   in the pull request that adds its author to `owners` does not count
   for the same pull request: an owner must merge that change first
   (`ci_reads_owners_from_base_not_head`). A layer that is not at base is
   checked at head with its owners at head, but its new `LAYER.toml`
   needs an owner at base of the layer that contains it.
2. The owner names of the author come from the CI system, never from the
   repo. The pusher is not known as in a pre-receive hook. The example
   workflow (`docs/examples/layer-check.yml`) passes
   `@<login of the PR author>` from the GitHub event. GitHub sets it, the
   pull request cannot change it. So an `owners` entry `@alice` matches
   the login `alice`. A team entry (`@org/team`) matches only if the
   workflow also passes the teams of the author; reading team membership
   needs a token with org read access (`GITHUB_TOKEN` cannot). Without
   owner names (no flag, or the env var is not set), the author owns
   nothing (fail closed).
3. The PR author, not `GITHUB_ACTOR`. The actor is whoever triggered the
   run (the last pusher, or the user who re-runs it). The author is fixed
   for the life of the pull request and is accountable for its content.
4. The check itself must come from base. With the `pull_request` event,
   the workflow file comes from the pull request, so a pull request can
   remove its own check. The example uses `pull_request_target`: the
   workflow, `mise.toml` and the `layer` binary come from base. The job
   checks out base, fetches the pull request commits as objects only
   (`refs/pull/<N>/head`), and never runs code from them. `layer` reads
   Git objects only. The job has `contents: read` and no secrets.
5. Make the job a required status check. The result is valid for the
   base it ran on. If base later changes owners, re-run the check: use
   "require branches to be up to date" or a merge queue.

**Output.** One line per error on stdout, exit 1 on any error (exit 2 on
a usage or Git error):

- plain (default): `code<TAB>layer<TAB>path<TAB>commit<TAB>message`.
  `commit` is the full ID for S1 and empty for E10 (net change).
- `--format github`: a workflow annotation per error,
  `::error file=<path>,title=<code> <layer>::<message>`, escaped as GitHub
  needs. There is no `line=`: the rules give a path, not a line.

`LAYER_MAX_CHECKS` limits the full checks, as in the pre-receive hook.

Tests (`tests/cli.rs`): `ci_passes_a_clean_range`,
`ci_refuses_a_commit_that_adds_a_check_error`,
`ci_refuses_a_non_owner_change_to_a_layer_file`,
`ci_reads_owners_from_base_not_head`, `ci_compares_with_the_merge_base`,
`ci_github_format`, `ci_github_format_escapes`.

## 9. josh-proxy limit: 32 pack files per process

Status: fixed in josh-proxy 26.12.4 (§9.5). §9.1-§9.4 describe 26.8.28.

Found with `scripts/cross-client.nu` (`docs/clients.md` §5), reproduced
with `scripts/josh-proxy-repro.nu` (task `mise run josh-proxy-repro`).
This is a josh-proxy 26.8.28 bug, not a usage error on our side. Draft
upstream report: `docs/josh-upstream.md` (not posted).

### 9.1 Symptom

One josh-proxy process serves clones and pushes. After about 16 pushes,
every push fails:

```
remote: upstream: response status: 500 Internal Server Error
remote: CommitData::read: The slotmap turned out to be too small with 32 entries, would need 1 more
remote: error: hook declined to update refs/heads/main
 ! [remote rejected] HEAD -> main (hook declined)
```

- The push **lands** in the upstream all the same. The client sees a
  refusal for a commit that is on `main`.
- The josh-proxy log has no error line for it.
- A push through a filter that the proxy first sees after the limit can
  fail earlier, with `range walk: old filtered oid not found` in the log
  and no upstream push. That is the symptom of the first cross-client
  runs.

### 9.2 Cause

- josh-core opens the overlay and mirror repos once per process
  (`shared_gix_repo`), with the default gix slot count: 1.1 x the pack
  indices on disk at the first open, minimum 32.
- The josh object store writes a new pack to `<local>/overlay` at each
  flush: one or two packs per push in these runs.
- When the overlay has more pack indices than slots, gix returns
  `InsufficientSlots` for each lookup in a new pack. josh-proxy reads the
  pushed commit after the upstream push, so the push lands and the reply
  is a 500.

Evidence: the client output above names the gix error; the push fails
when the overlay goes from 32 to 33 pack indices, for any filter and any
mix of repos; the pushed commit is on disk in the overlay
(`git cat-file -t`).

### 9.3 Minimal sequence

17 clone/edit/push cycles through one filter (`:[::core/]`) of one
upstream repo, on one josh-proxy:

```sh
mise run josh-proxy-repro -- c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a,c@a
```

| Cycle | Overlay packs after it | Push |
|---|---|---|
| 1-16 | 2, 4, ..., 32 | accepted |
| 17 | 34 | refused (500), but on upstream `main` |

`--reduce` drops one step at a time: without any one of the 17 cycles,
the 16 others pass. Same first failed step in each run (3 runs of 17 or
more cycles: step 16, 0-based). The cross-client order (`c,c,c,c!,cr,...`,
the default sequence) fails at step 22, when the overlay reaches 33
packs.

Results that rule out other causes:

- Filters, repo names and refused upstream pushes do not matter: one
  filter on one repo fails at the same pack count as the mixed order.
- Background housekeeping does not matter (`--no-background` in the
  script). `--gc` repacks only once per hour.
- `git repack -a -d --keep-unreachable` of the overlay under a running
  proxy is not a workaround: a push still failed after 14 cycles (the
  slots of deleted packs are not reused, by our reading of gix).
- The flaky 500 "The file system could not be traversed" at a first
  clone and the slow startup seen earlier did not occur in these runs.
  Open.

### 9.4 Rule for our scripts and deployments (26.8.28, replaced by §9.5)

- One josh-proxy process can serve about 15 pushes (32 overlay packs)
  from an empty `--local`. `scripts/josh-proxy-e2e.nu` makes 13 packs:
  one proxy is fine.
- `scripts/cross-client.nu` makes about 100 pushes. It keeps a fresh
  josh-proxy (empty `--local`) per layer and Josh mode, at most 7 pushes
  each.
- A shared, long-running josh-proxy of this version fails after a few
  dozen pushes. Do not deploy it without a fix upstream.

### 9.5 Fix in josh-proxy 26.12.4

Josh release r26.12.04 (2026-12-08) fixes the bug. Its release notes
say: "Busy mirrors recover before gitoxide exhausts pack slots".

- Fix: [josh-project/josh#2641](https://github.com/josh-project/josh/pull/2641),
  merged 2026-11-25, commit
  [9852996](https://github.com/josh-project/josh/commit/9852996950f91a67f37f29e75d375b191688edc2).
  `shared_gix_repo` in josh-core now opens each store with
  `Slots::Given(4096)` (`GIX_PACK_SLOTS`), not with the gix default.
- The same commit adds a housekeeping actor to josh-proxy. It checks the
  overlay pack count at most once per 10 s and repacks at 500 packs. It
  runs only with `--gc` and without `--no-background`.
- gix is 0.86.0 in both releases. The fix is in Josh, not in gix.
- Release: [r26.12.04](https://github.com/josh-project/josh/releases/tag/r26.12.04).
  crates.io has josh-proxy and josh-cli 26.12.4 (published 2026-12-23).
  On 2026-12-28 no later release exists.

Evidence (`scripts/josh-proxy-repro.nu`, one proxy, `--no-background`):

| Sequence | 26.8.28 | 26.12.4 |
|---|---|---|
| 40 x `c@a` | refused at cycle 17 (33 packs) | 40 pushes accepted, 80 overlay packs |
| default (cross-client order, 25 steps) | refused at step 22 | no failed step |

**Install.** The crates.io packages of 26.12.4 have no `Cargo.lock`
(26.8.28 had one). Without it, cargo must resolve `bisync = "^0.3.0"`
(a gix-protocol dependency), and crates.io has yanked every `bisync`
version. Thus `cargo install --locked josh-proxy@26.12.4` fails. The
Josh repo has a `Cargo.lock` at the release commit. `mise.toml`
installs both crates from the Git repo at that commit
(`2d56f1b33a71ca0566bcb65b4e2b61c898c8382d`, tag `r26.12.04`), with
`--locked`. mise takes one crate per tool key, so the two keys name the
same repo with and without `.git`. The commit ID pins the source. The
repo's `Cargo.lock` pins each dependency with its checksum.

**Rule now.**

- One josh-proxy process serves `scripts/cross-client.nu` (about 100
  pushes) and `scripts/josh-proxy-e2e.nu`.
- Without `--gc`, or with `--no-background`, a process has 4096 pack
  slots: about 2000 pushes at two packs per push (our reading of the
  code; not tested to the limit).
- Run a shared, long-running josh-proxy with `--gc` and background
  housekeeping, so that the overlay repacks at 500 packs.

## 10. A real repo with history, 2026-12-31

Question: what does the Josh filter cost on a real repo, with real
history, through josh-proxy? And what does a new layer mapping cost?

Short answer:

- On the real repo, each step through josh-proxy takes 0.5-4 s. The
  upstream fetch and the pack transfer take most of the time. The filter
  itself takes 0.1-1.8 s for 1,328 commits, once per filter.
- The filter time grows with the filter size, not only with the number
  of commits. A 1-part filter walks the 1,328 commits in 0.14 s. A
  79-part filter (the org layer) takes 1.82 s.
- The history shape changes only the org filter. On one interleaved
  mainline, where each commit carries all 11 repos and changes one, the
  org filter takes 2.03 s against 1.69 s for the same commits joined by
  merges (+20%). The other 5 filters, the clones, fetches, pushes and
  the new mapping cost the same in both shapes (§10.3.1).
- A new mapping needs no server-side commit in our design. The note in
  the plan comes from Josh `workspace.josh` files, which we do not use.
  A new `include` is a normal `LAYER.toml` commit. The clone of the new
  filter is a normal clone of a new URL: 0.68 s on a warm proxy. The
  cost is elsewhere: 51 of 79 filters change, and a clone that moves to
  the new filter gets new commit IDs for its whole history.

### 10.1 Setup

| Item | Value |
|---|---|
| Repo | The DHHwasRight monorepo (`scripts/dhh-fixture.nu`, `docs/usage.md` §3.5): 11 public repos, 2,646 files, 79 layers. |
| Snapshot variant | `mono.git`: one commit (plus the bench commit). |
| History variant | `mono-history.git` (`dhh-fixture.nu --history`): the same tip tree, with the full history of each repo at its pin: 1,327 commits, 1,328 with the bench commit. brocanth has 1,155 commits and 86 merges; the other 10 repos have 4-32 commits each. |
| Interleaved variant | `mono-interleaved.git` (`dhh-fixture.nu --interleaved`): the same 1,317 repo commits on one mainline, plus one commit that adds the layer files: 1,318 commits, 1,319 with the bench commit. 880 mainline commits, 87 merges. §10.3.1. |
| Bench commit | `scripts/josh-real.nu` adds one commit to each variant. Each brocanth crate includes its workspace dependencies (`[dependencies]` and `[build-dependencies]` of its `Cargo.toml`: the real graph; 57 crates get an `include`). The org layer gets `owners = ["@dhh"]`, so that a `LAYER.toml` change can pass the pre-receive hook. The shared fixture does not change: other results say "the crate includes nothing" (`docs/jj.md`). |
| josh-proxy | 26.12.4, `--no-background`, default `--cache-duration 0`. Upstream: `examples/git-http.rs`, with the pre-receive hook. |
| Client | git 2.56.1, `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_NOSYSTEM=1`. Clones use `--no-checkout`; the checkout is its own row. |
| Machine | Apple M4 Pro, shared; the macOS file cache is warm (no `purge`). Run 2026-12-31 17:50-18:56 UTC. |
| Timings | Median of 5 runs; min and max are in the script output. Before each run, the script waits while the 1-minute load is over 12 (it waited about 40 times). Load at the runs: 8.2-12.0. No run crossed a machine sleep (wall time against monotonic time). |

To repeat:

```sh
mise install
mise run dhh-fixture -- --history --interleaved  # fetches the 11 full histories once
mise run josh-real -- --runs 5 --variants snapshot,history     # about 65 min on a busy machine
mise run josh-real -- --runs 5 --variants history,interleaved  # §10.3.1: about 50 min
```

How the history is built (`history` in `dhh-fixture.nu`): Git fetches
each repo at its pinned commit with its full history into
`.work.noindex/dhh/history.git` (Git checks each object by its ID). One
`git fast-import` stream replays each repo under `DHHwasRight/<repo>/`:
the same commit graph and dates, and one file command per commit
(`M 040000 <original tree> DHHwasRight/<repo>`), so no blob data goes
through the stream. The author is the test identity, and the message is
`<repo> <original commit>` (original messages can carry e-mail
addresses). A chain of 2-parent merges then joins the 11 histories, as a
subtree-merge import does. The last merge takes the snapshot tree. The
script checks that the tip tree is the snapshot tree. The build takes
5 s and gives the same commit ID each time.

How the interleaved history is built (`interleaved` in
`dhh-fixture.nu`): the first-parent chains of the 11 repos go onto one
mainline in committer-date order (then author date, then repo name),
and each repo keeps its own order. A mainline commit is the previous
mainline commit with `DHHwasRight/<repo>` set to the original tree, so
it changes one repo and carries the other repos at their latest state.
A brocanth commit off its first-parent chain (a branch) gets the mono
commits of its original parents as parents, and the tree of its first
mono parent with `DHHwasRight/brocanth` set: the branch forks from the
mainline state at its fork point. A mainline merge gets the previous
mainline commit as first parent. A last commit adds the layer files.
The script checks the `DHHwasRight/<repo>` tree of each of the 1,317
commits, the repos of the last mainline commit against the pins, and
the tip tree against the snapshot tree. Two builds give the same commit
ID; the merge-chain variant keeps its commit ID.

### 10.2 Layers

| Kind | Layer | Filter parts / bytes | Commits in the clone (history) | Files | Clone objects / pack (history) |
|---|---|---|---|---|---|
| org | `DHHwasRight` | 79 / 3,495 | 2 | 2 | 9 / 36 KiB |
| repo (control) | `DHHwasRight/jt` | 1 / 20 | 8 | 54 | 140 / 133 KiB |
| repo | `DHHwasRight/brocanth` | 68 / 3,264 | 681 | 213 | 5,537 / 2.9 MiB |
| crate, many commits | `.../crates/brocanth-scaffold` | 1 / 51 | 106 | 6 | 784 / 232 KiB |
| crate, few commits | `.../crates/brocanth-bundle` | 1 / 49 | 6 | 4 | 42 / 180 KiB |
| include-heavy | `.../crates/brocanth-cli` | 56 / 2,680 | 977 | 1,476 | 30,249 / 23.3 MiB |

The org layer is 2 files and 78 excludes. brocanth has 68 parts: the
repo minus its 69 crates. brocanth-cli includes 55 crates (its
transitive workspace dependencies).

Check: for each layer and variant, the tree of the josh-proxy clone is
the tree of the josh-filter CLI output.

### 10.3 Results

Seconds, median of 5. "Proxy-cold": a new josh-proxy process and an
empty `--local`, so the mirror fetch is in the time. "New filter": a new
process whose mirror is fetched first (an untimed `git ls-remote` of the
unfiltered URL). Then `ls-remote` of the layer URL runs the upstream
fetch and the full filter, with no pack. "Warm": the same filter again on
the same process.

| Step | org | jt | brocanth | scaffold | bundle | cli |
|---|---|---|---|---|---|---|
| **Snapshot (2 commits)** | | | | | | |
| CLI: first filter / again | 0.11 / 0.03 | 0.09 / 0.03 | 0.10 / 0.03 | 0.09 / 0.03 | 0.09 / 0.03 | 0.10 / 0.03 |
| Proxy-cold clone | 0.84 | 0.95 | 0.99 | 0.86 | 0.78 | 1.11 |
| New filter: ls-remote / clone after it | 0.26 / 0.63 | 0.29 / 0.74 | 0.39 / 1.30 | 0.22 / 0.60 | 0.27 / 0.67 | 0.31 / 0.80 |
| Warm clone / warm ls-remote | 0.65 / 0.28 | 0.66 / 0.28 | 0.68 / 0.32 | 0.71 / 0.31 | 0.56 / 0.24 | 0.79 / 0.30 |
| Fetch after 1 upstream commit | 0.71 | 1.06 | 0.99 | 0.75 | 0.76 | 0.84 |
| Push 1 commit, with hook / no hook | 1.40 / 1.42 | 2.03 / 0.87 | 1.27 / 0.86 | 1.14 / 0.91 | 1.09 / 1.01 | 1.21 / 1.22 |
| **History (1,328 commits)** | | | | | | |
| CLI: first filter / again | 1.82 / 0.03 | 0.14 / 0.03 | 1.72 / 0.04 | 0.22 / 0.04 | 0.22 / 0.03 | 1.42 / 0.04 |
| CLI first filter per 1k upstream commits | 1.37 | 0.11 | 1.30 | 0.17 | 0.17 | 1.07 |
| Proxy-cold clone | 3.37 | 2.26 | 3.33 | 2.35 | 1.78 | 4.04 |
| Checkout after the clone | 0.01 | 0.03 | 0.04 | 0.02 | 0.01 | 0.33 |
| New filter: ls-remote / clone after it | 1.49 / 1.66 | 0.75 / 1.08 | 1.26 / 1.70 | 0.58 / 0.82 | 0.90 / 0.98 | 1.46 / 2.43 |
| Warm clone / warm ls-remote | 0.67 / 0.33 | 0.52 / 0.25 | 0.66 / 0.27 | 0.58 / 0.25 | 0.88 / 0.44 | 1.23 / 0.24 |
| Fetch after 1 upstream commit | 0.75 | 0.65 | 0.74 | 1.25 | 0.87 | 0.62 |
| Push 1 commit, with hook / no hook | 1.23 / 1.31 | 0.99 / 0.85 | 1.16 / 1.28 | 1.03 / 0.91 | 1.70 / 1.04 | 1.48 / 1.41 |

Baselines (no layer filter):

| Step | Snapshot | History |
|---|---|---|
| Clone straight from the upstream, no proxy | 0.38 | 1.11 |
| Proxy: `ls-remote` of the unfiltered URL (the upstream fetch on each request) | 0.25 | 0.33 |
| Proxy: warm clone of the unfiltered URL | 0.70 | 1.83 |

The josh-proxy `--local` after the steps of one layer (history): mirror
29 MiB (the monorepo is 28.6 MiB packed), sled cache 1-4.5 MiB, overlay
0.3-34 MiB. The overlay holds the filtered objects: 34 MiB for brocanth,
24 MiB for brocanth-cli. Snapshot: 11 MiB in total.

Notes:

- **The filter cost is per filter part and per commit.** The jt and
  crate filters (1 part) walk 1,328 commits in 0.14-0.22 s. The org,
  brocanth and cli filters (56-79 parts) take 1.4-1.8 s. The generated
  1M-file repo (§5) took 0.75 s for 1,002 commits with a 2.8 KB filter;
  here a 3.5 KB filter takes 1.82 s for 1,328 real commits. The number
  of commits in the result does not set the cost: the org filter keeps
  2 commits and costs the most.
- **The filter runs once per filter.** After the first run, the same
  filter takes 0.03-0.04 s (CLI). A warm `ls-remote` costs the same as
  the unfiltered one (0.24-0.44 s): only the upstream fetch is left.
- **A cold proxy pays the mirror fetch once, then each filter.** The
  history proxy-cold clone (1.8-4.0 s) is about the "new filter"
  ls-remote plus the clone, plus the mirror fetch.
- **Fetch and push do not depend on the history.** A fetch after one
  upstream commit takes 0.6-1.3 s, and a push of one commit takes
  0.9-2.0 s, in both variants. Josh filters only the new commit. The
  hook adds 0-0.7 s in most rows, but in 4 of 12 rows the push without
  the hook is slower: at a load of 8-12, the hook cost is in the noise.
- **The pack transfer sets the warm clone time.** The warm clone of
  brocanth-cli (977 commits, 30k objects) takes 1.23 s; the other warm
  clones take 0.5-0.9 s. Josh builds a new pack for each clone.
- **The checkout is small here.** 0.33 s for the 1,476 files of
  brocanth-cli, at most 0.04 s for the others. At 1M files (§7.3) the
  checkout was most of the clone.

### 10.3.1 Merge chain against one interleaved mainline

Question: does the merge-chain shape make the filters look cheaper than
a real monorepo, where each commit carries the whole tree and changes
one repo?

Run: `josh-real --variants history,interleaved`, 2026-12-31 20:13-21:03
UTC, the same machine. The script runs each step layer by layer, first
the merge-chain variant and then the interleaved one, so both see about
the same load. Median of 5 runs; min-max in brackets. 1-minute load at
the runs 8.2-11.8 (the script waited 32 times); no run crossed a sleep.

| Step | Shape | org | jt | brocanth | scaffold | bundle | cli |
|---|---|---|---|---|---|---|---|
| CLI: first filter | merges | 1.69 (1.68-1.74) | 0.13 | 1.66 (1.56-1.96) | 0.21 | 0.19 | 1.36 (1.32-1.39) |
| | interleaved | **2.03 (1.96-2.14)** | 0.14 | 1.70 (1.62-2.05) | 0.21 | 0.20 | 1.35 (1.22-3.42) |
| CLI: again | both | 0.03-0.04 | 0.04 | 0.03-0.04 | 0.03 | 0.02-0.03 | 0.03-0.04 |
| Proxy-cold clone | merges | 3.76 | 1.49 | 3.10 | 2.32 | 1.77 | 4.55 |
| | interleaved | 3.82 | 1.61 | 3.09 | 2.27 | 1.90 | 3.58 |
| New filter: ls-remote | merges | 1.26 | 0.28 | 2.55 (0.87-3.57) | 0.46 | 0.51 | 1.15 |
| | interleaved | 1.47 (1.22-1.69) | 0.28 | 0.94 | 0.79 (0.40-1.31) | 0.45 | 0.90 |
| New filter: clone after it | merges | 1.60 | 0.58 | 2.48 | 0.87 | 0.79 | 2.46 |
| | interleaved | 1.68 | 0.57 | 1.80 | 0.68 | 0.73 | 2.09 |
| Warm clone | merges | 0.58 | 0.58 | 0.64 | 0.55 | 0.69 | 1.56 |
| | interleaved | 0.57 | 0.48 | 0.57 | 0.55 | 0.61 | 1.77 |
| Fetch after 1 upstream commit | merges | 0.72 | 0.77 | 0.86 | 0.64 | 0.75 | 0.85 |
| | interleaved | 0.84 | 0.75 | 0.66 | 0.60 | 0.80 | 0.85 |
| Push 1 commit, with hook | merges | 1.03 | 1.10 | 1.08 | 1.06 | 1.27 | 1.14 |
| | interleaved | 1.06 | 1.12 | 1.42 | 0.97 | 1.23 | 1.21 |

New mapping (5 includes on brocanth-scaffold, §10.4):

| Step | Merges | Interleaved |
|---|---|---|
| Push of the `LAYER.toml` change (old filter) | 1.42 s | 1.11 s |
| First clone of the new filter, warm proxy | 1.14 s (0.73-1.21) | 0.85 s (0.78-1.04) |
| CLI: first filter of the new filter | 0.27 s | 0.27 s |
| Old clone moves to the new filter (fetch) | 1.73 s | 1.38 s |

Facts (the same in both shapes unless given):

| Fact | Value |
|---|---|
| Commits / merges / distinct trees in the CLI result | org 2/0/2, jt 8/0/8, brocanth 681/80/668, scaffold 106/25/93, bundle 6/1/5, cli 977/83/967. |
| Filtered commit IDs equal to the merge-chain result | All but the commits above the last repo commit: jt 7 of 8, brocanth 680 of 681, scaffold 105 of 106, bundle 5 of 6, cli 975 of 977, org 0 of 2. Those commits (the layer-file commit and the bench commit) differ in the two variants. |
| Clone objects / pack | The same: for example cli 30,249 objects, 23.3 MiB. |
| Proxy cache after one layer | Mirror 29 MiB in both; overlay and sled cache within 1 MiB. |
| Merges kept in the jt result | 0 in both. On the interleaved mainline a brocanth branch carries an old `jt` tree, and its merge has two parents with different jt trees; Josh still keeps no merge in the jt result. |

Notes:

- **Only the org filter costs more on the interleaved mainline:** 2.03 s
  against 1.69 s, and the min-max ranges do not overlap. That is 1.54 s
  per 1k upstream commits against 1.27 s. The org filter is 2 files and
  78 excludes over the whole `DHHwasRight` tree. In the merge chain, the
  `DHHwasRight` tree of a brocanth commit holds only brocanth, so the
  excludes of the other repos find nothing. On the interleaved mainline,
  each commit holds all the repos that exist at that time, so each
  exclude applies, and each commit has a new `DHHwasRight` tree that
  the filter must rebuild. Josh caches by tree ID, so the unchanged repo
  subtrees cost little, and the cost grows by 20% only.
- **The 1-part filters and the brocanth and cli filters cost the same.**
  Their parts all point below `DHHwasRight/brocanth` or
  `DHHwasRight/jt`. That subtree is the same in both shapes: a commit of
  another repo leaves it unchanged, Josh finds its filtered tree in the
  cache and drops the commit. The jt filter walks all upstream commits
  (1,319 or 1,328) in 0.13-0.14 s in both shapes. The concern of the
  first review (a filter that skips most commits costs more per commit
  on one mainline) does not show here.
- **The filtered history is the same.** The 1-repo filters give the
  same commit IDs in both shapes up to the last repo commit. So the
  clones, fetches and pushes move the same objects, and their times
  differ only by noise. Where the medians differ (brocanth new filter
  2.55 against 0.94 s, cli proxy-cold 4.55 against 3.58 s), the
  merge-chain runs have a wide range, and the faster shape changes from
  row to row.

### 10.4 A new mapping

Each run adds one more `include` to `brocanth-scaffold` (a crate with no
includes and 106 commits in its clone), on one long-running josh-proxy
that has served the 6 layers. Each new include is a crate that includes
nothing, so the include graph has no cycle. The `LAYER.toml` change goes
through the old filter, as a normal push. Then the run clones the new
filter, which this proxy has not seen. A copy of the upstream gives the
CLI time of the same filter.

| Step (history variant) | Median of 5 (min-max) |
|---|---|
| Push of the `LAYER.toml` change through the old filter (the pre-receive hook passes) | 0.94 s (0.91-1.06) |
| First clone of the new filter, warm proxy | 0.68 s (0.64-0.70) |
| CLI: first filter of the new filter | 0.23 s (0.21-0.24) |

What else changes (after 5 includes: assets, bundle, command-macros,
events, image):

| Fact | Value |
|---|---|
| Layers whose filter changes | 51 of 79: scaffold and the 50 crates whose closure contains it (45 crates include it directly). |
| Layers whose filter does not change | The same filtered tip before and after, for the 4 measured layers that do not include scaffold. |
| Commits in the scaffold clone | 106 before, 126 after (the history of the 5 included crates joins). |
| Old clone, old filter | Still served. `git fetch`, rebase and push of a local commit: accepted, and it lands upstream. |
| Old clone moves to the new filter (`git remote set-url`, `git fetch`) | 1.05 s. All 127 commits of the new history are new commit IDs: the old history shares no commit with it. |
| Rebase of 1 local commit onto the new history (`git rebase --onto origin/main <old origin/main>`) | 0.04 s; the push to the new filter lands. |

So "a new mapping needs a server-side commit" does not apply to our
design:

1. That limit is about Josh workspaces: a `workspace.josh` file maps
   paths, and a new mapping needs a commit that josh-proxy makes
   (`research/ecosystem/README.md` §3.1). We put the filter in the URL
   and generate it from the `LAYER.toml` files (§2).
2. A new `include` is a normal commit, pushed through any filter that
   contains the `LAYER.toml`. The hook checks it like any change.
3. The first clone of the new filter costs one filter run: 0.2 s of
   filter on this repo, and 0.68 s for the clone on a warm proxy.
4. The real cost is for clients. Each layer whose closure grows has a
   new filter, so a new URL and new commit IDs for the whole history.
   The old URL keeps working, so no client breaks. A client that wants
   the new files must move: `git remote set-url`, `git fetch`,
   `git rebase --onto` of its local branches, and `layer setup` again,
   because `.git/layer-excluded` comes from the URL (§8.3).

### 10.5 Limits

- 1,328 commits is a small history. Do not extrapolate the "per 1k
  commits" row: it depends on the filter size and on the shape.
- The history shape: measured in §10.3.1. One interleaved mainline makes
  the org filter 20% more expensive and changes nothing else. The
  fixture still has limits: brocanth has 88% of the commits, so "a
  filter that skips most commits" is mostly a jt or crate filter over
  brocanth commits. No commit changes two repos, and each repo joins
  the mainline at its first commit, not at one import date. A monorepo
  with many merges between busy teams can differ.
- All "cold" rows are Josh-cold, not OS-cold: macOS keeps the files in
  its cache.
- The upstream and the proxy run on one machine (localhost): no network
  time.
- `--no-background` makes the rows repeatable. With background
  maintenance, josh-proxy pre-filters `::X/` for the directories at
  depth 1 and 2 every 60 s and filters the known filters again. So a
  deployed proxy often has the org and repo filters warm.
- Each fetch run and each push run adds one upstream commit. The script
  restores the upstream before each layer.

### 10.6 Design decisions (2026-12-31)

Four reviewers (two read the repo, two read only a design bundle)
answered seven questions. Taken:

| Question | Decision | Why |
|---|---|---|
| Include-heavy layer | Each crate includes its workspace dependencies (the real Cargo graph, no dev-dependencies), in a bench-only commit. Measure brocanth-cli. | All four reviewers. Closures are recursive (spec §2). Dev-dependencies can make a cycle (E8). |
| History import | A `git fast-import` stream from `git log`, one `M 040000 <tree>` per commit, tip tree checked. | All four. No blob data, no Josh in the input, and the tree check proves the result. Messages replaced (two reviewers): they can carry e-mail addresses. |
| Which history | All 11 repos, joined by a chain of 2-parent merges. | Both repo reviewers. One bundle reviewer asked for an octopus merge, the other for one interleaved line (measured later: §10.3.1). |
| Cold | Three states: empty cache, new filter with a warm mirror, warm. A new process for each cold run, `--no-background`. | All four: memory caches and background maintenance make a restart alone, or a copied cache, not cold. |
| Push | With and without the hook. | Three of four. |
| Layers | org, jt (control), brocanth, a crate with many commits and one with few, brocanth-cli. | Three of four: choose crates by commit count. |
| New mapping | 5 different includes on one warm proxy (no copied cache), plus fan-out, old-clone push, switch and rebase. | No copied cache (one reviewer: a copy can break the sled cache); fan-out and rebase (three reviewers). |

The interleaved variant (§10.3.1): four more reviewers (two read the
repo, two read only a design brief) answered seven questions. All four
agreed on each decision. Taken:

| Question | Decision | Why |
|---|---|---|
| Mainline shape | Keep the merges: brocanth branches fork from the mainline state at their fork point. Not a fully linear line, not first-parent only. | A linear line makes the brocanth folder flip between branch states (trees that no real repo has). First-parent only drops 434 commits, so the shape and the count change together. |
| Order key | Committer date, then author date, then repo name; each repo keeps its own order. | The committer date is when a commit landed; rebased commits keep old author dates. |
| Layer files | One last commit, as in the merge-chain variant. | One variable at a time: the org layer keeps 2 commits in both shapes. |
| Baseline | Run the merge-chain variant again in the same run, layer by layer next to the interleaved one. | At a load of 8-12, numbers from another session cannot show a 20% difference. |
| New mapping | On both history variants. | One variant alone gives nothing to compare. |
| Checks | The repo tree of each commit, the last mainline commit against the pins, the tip against the snapshot; filtered commit IDs compared across the shapes. | The tip check alone does not prove the middle of the history (three reviewers). Equal filtered IDs prove that only the cost differs (one reviewer). |
| Facts | Commits, merges and distinct trees per filter; clone objects; proxy cache size. | They explain a time difference that comes from a different result (all four). |
