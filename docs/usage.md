# Usage guide

This guide shows how to use the tools, task by task. Each section gives
one short example and links to the deep doc. The rules are in
`spec/layers.md`. The plan and the status are in `PLAN.md`.

## 1. Set up

All tools come from mise (see `AGENT.md`). Install them, then build the
binaries:

```sh
mise install                 # rust, nushell, josh-cli, josh-proxy, watchman
mise run release             # target/release/layer, jj-layer, examples/git-http
mise run fixture             # small test repo in .work.noindex/fixture
```

The binaries:

| Binary | What it is |
|---|---|
| `layer` | The layer CLI: check, view, checkout, switch, status, diff, clone, enter, hooks, Josh filters. |
| `jj-layer` | The jj 0.48.0 CLI plus a `layer` working copy and the `layer-*` commands. This guide writes it as `jj`: `alias jj=jj-layer`. |

Two global flags apply to each `layer` command: `--repo <dir>` (default
`.`) and `--rev <rev>` (default `HEAD`, the revision to read layers from).

## 2. Create a layer

A layer is a directory with a `LAYER.toml`. The layer ID is its
repo-relative path, for example `platform/web`. All paths in the file are
repo paths. Full rules: spec §2.

| Field | Meaning | Example |
|---|---|---|
| `include` | Layers that this layer sees. Recursive, no cycles. | `include = ["core"]` |
| `readonly` | Subset of `include`. Edits from this layer are refused (E9). | `readonly = ["core"]` |
| `owners` | Reviewers. The server rules use them for protected paths (E10). | `owners = ["@platform-team"]` |
| `slots` | Own paths that a higher layer may replace. | `slots = ["core/branding/logo.txt"]` |
| `dropins` | Own directories where higher layers add files. | `dropins = ["core/conf.d"]` |
| `sealed` | Own paths that no layer may override or remove. | `sealed = ["core/LICENSE"]` |
| `readers` | Secret layer: who may read it. Empty: public. | `readers = ["@vault-team"]` |

A higher layer keeps its contributions in its own `.layer/` directory:
the content in `.layer/tree/<target path>`, and one record per override
or whiteout in `.layer/contrib.toml` (spec §4.1). Do not write records by
hand. Use the commands of §5.

Check the repo after each change of a `LAYER.toml`:

```sh
layer check                  # E1-E8, E11 errors and W1 warnings; exit 1 on an error
layer view product           # path, source layer, kind[, stale]
layer view product --out /tmp/view   # also write the view files
```

## 3. Choose a client

| Client | Shows | Use it when |
|---|---|---|
| Phase 1 sparse Git | Model A: the closure at repo paths. | You use plain Git and a monorepo clone. |
| Josh clone | Model A, optional remap. Per-layer history. | You want a small repo for one layer, with plain Git. |
| jj layer workspace | Model B: the live view, contributions applied. | You edit overrides, slots or drop-ins, or you want the view on disk. |
| Tree clone (Git) | Model A: the files of the layers you enter. A layer that you do not enter has no directory; `layer ls` lists all layers. | You work in a tree of nested layers and want only what you open (§3.5). |

Model A shows contributions as files under `<layer>/.layer/tree/`. Model
B shows them at their target paths. `mise run cross-client` checks that
the three clients give the same files and the same commits
(`docs/clients.md`).

### 3.1 Phase 1: sparse Git checkout

`layer checkout` sets sparse-checkout to the closure, records the layer
in `.git/layer` and installs the pre-commit hook.

```sh
git clone --no-checkout <monorepo url> mono && cd mono
layer checkout platform      # prints the sparse patterns
```

The pre-commit hook runs `layer hook pre-commit`. It refuses a commit
that changes a file that is not writable from the layer (E9).

`layer switch` shows another layer in the same checkout. It changes the
sparse patterns and the layer of the hook. Like `git checkout`, it
refuses when a local change would stay behind: a changed or untracked
file of a layer outside the new closure.

```sh
layer switch product         # prints the new sparse patterns
```

### 3.2 Josh clone

`layer josh-filter` prints the Josh filter of the closure. Clone through
josh-proxy with it, then run `layer setup` in the clone. `setup` records
the layer and the directories that the filter excludes, and installs the
pre-commit hook. It does not touch sparse-checkout.

```sh
F=$(layer --repo mono josh-filter platform)
git clone "http://<proxy>/mono.git$F.git" platform && cd platform
layer setup platform
```

With `--remap`, the own files of the layer show at the clone root
(spec §4.6). Give `--remap` to both commands. `setup` checks the tree and
stops if the flag is wrong:

```sh
F=$(layer --repo mono josh-filter --remap product)
git clone "http://<proxy>/mono.git$F.git" product && cd product
layer setup --remap product
```

In a remapped clone, `view`, `override`, `whiteout`, `rebase`, `status`
and `diff` take or show clone paths. `checkout` is refused. `switch` is
refused in each Josh clone: a Josh clone shows one layer, so clone the
other layer again.

`josh-filter --overlay` gives a model B clone. It takes edits of existing
contributions only: it cannot create an override or a whiteout, and
`layer setup` does not apply to it. Use jj for model B
(`docs/josh.md` §4).

Do not run a shared, long-running josh-proxy 26.8.28. It fails after a
few dozen pushes (`docs/josh.md` §9).

### 3.3 jj layer workspace

A layer workspace shows the model B view of one layer, or of a set of
entered layers (§3.5). Each edit maps back to the correct repo path when
jj takes a snapshot. Details: `docs/jj.md`.

```sh
jj git clone --no-colocate <monorepo url> mono && cd mono
jj layer-add ../ws product           # new workspace for layer product
cd ../ws && jj new main              # check out: the disk shows the view
```

Variants of `layer-add`:

```sh
jj layer-add --remap ../ws product   # own files of product at the root
jj layer-add ../ws2 --from ../ws     # clone a clean workspace (APFS, macOS)
```

`--from` takes the layer of the source. It falls back to a normal
check-out if the source has changes or refused edits, or is on another
volume.

Commands in a layer workspace. All paths are view paths.

| Command | Example | Does |
|---|---|---|
| `layer-switch` | `jj layer-switch platform` | Show another layer. `--remap` or `--no-remap` toggles the remap. `jj undo` brings back the old layer. |
| `layer-enter` | `jj layer-enter vault` | Add the layer of a path to the shown layers (§3.5). `jj undo` takes it out again. |
| `layer-leave` | `jj layer-leave vault` | Remove a layer that `layer-enter` added. |
| `layer-ls` | `jj layer-ls org` | One `<state>\t<layer>` line per layer at or below the path, as `layer ls`. |
| `layer-status` | `jj layer-status` | Changes of `@` in the view, refused edits and view conflicts. |
| `layer-diff` | `jj layer-diff -r @-` | Diff of two views. `--from` and `--to` take revisions. Default: `@-` against `@`. Takes the `jj diff` format flags. |
| `layer-log` | `jj layer-log -- core/config.yaml` | `jj log` of the commits that touch the closure. Paths after `--` limit it. `--print-revset` prints the revset. |
| `layer-file-show` | `jj layer-file-show -r main core/config.yaml` | Content of a view path in the view of a revision. |
| `layer-override` | `jj layer-override core/config.yaml` | Copy the lower file into this layer as an override. |
| `layer-whiteout` | `jj layer-whiteout core/legacy.txt` | Hide the lower file in this view. |
| `layer-restore` | `jj layer-restore core/LICENSE` | Write the view over refused edits. No path: all. |
| `layer-rebase` | `jj layer-rebase --accept` | 3-way merge each stale override. `--accept` also refreshes stale whiteouts. |
| `layer-gc` | `jj layer-gc` | Remove old view trees from `.jj/working_copy/view-store/`. Commands do it when the store passes 10,000 objects. `--now` also removes trees of the last 10 minutes. |

Plain jj commands (`jj status`, `jj commit`, `jj git push`) work as
usual. `jj diff` and `jj file show` show repo paths: use `layer-diff` and
`layer-file-show` for view paths.

### 3.4 Git commands: status and diff

Two commands show the layer view of a Phase 1 checkout or a Josh clone,
as `jj layer-status` and `jj layer-diff` do in jj. The paths are view
paths: an override shows at its target, not under `.layer/tree/`. In a
remapped clone, the paths are clone paths. Untracked files count as
changes, as in jj. Ignored files do not.

```sh
layer status                 # layer, changes, refused edits, stale contributions
layer diff                   # view diff: HEAD against the working tree
layer diff HEAD~1 HEAD --stat
layer diff --name-status -- core/config.yaml
```

Example `layer status` in a checkout of `product`:

```
Layer: product (checkout)
Own files:
M product/main.txt	product
Contributions (view paths):
A core/config.yaml	override	product
Refused by the pre-commit hook:
M core/LICENSE	not writable from product (owned by core)
Stale contributions (W1, `layer rebase`):
core/config.yaml	override	platform
```

A contribution line gives the view path, the kind and the contributing
layer, and `hidden by <layer>` when a higher layer wins at that path.
`layer status` only reports. The hook and the server rules decide.
`layer diff` writes the two views as Git trees (only the changed paths)
and runs `git diff` on them, so `--stat`, `--name-status` and
`--name-only` work as in Git.

| Git | jj |
|---|---|
| `layer status` | `jj layer-status` |
| `layer diff [<rev> [<rev>]]` | `jj layer-diff --from <rev> --to <rev>` |
| `layer switch <layer>` (Phase 1 only) | `jj layer-switch <layer>` |

### 3.5 Tree clone: enter a layer on demand

A tree clone is for a tree of nested layers, for example an org
(the root layer), its repos (one layer each) and the crates of a repo
(sub-layers). The files of a layer arrive only when you enter it. A
layer that is not checked out has no directory on disk: `layer ls`
lists the layers. Rules: spec §3.5.

```sh
layer clone <monorepo url> mono    # partial clone: no blob, files at the top only
cd mono
layer ls DHHwasRight               # the layers under DHHwasRight and their state
layer enter DHHwasRight/jt         # check out jt, fetch only its blobs
layer enter DHHwasRight/brocanth   # its own files; its crates stay out
layer leave DHHwasRight/jt         # remove the files and the directory
```

- `layer clone` runs `git clone --filter=blob:none --no-checkout`. The
  server must allow filters (`uploadpack.allowFilter`).
- `layer ls [<path>]` (default `.`) prints one line per layer at or
  below the path: `<state>`, a tab, the layer ID. State: `entered`,
  `closure` (checked out because an entered layer includes it) or `out`
  (not checked out, not on disk). The path need not exist on disk. It
  reads tree objects only (and the cached list `.git/layer-index`).
- `layer enter <path>` (default `.`) finds the layer of the path: the
  deepest layer directory at or above it. The path need not exist on
  disk: `layer enter org/b/crates/c1/src` works before `org/b` is
  there. It checks out the own files of that layer and of the layers it
  includes. Git fetches the missing blobs in one request. Nested layers
  stay out until you enter them. The command prints the layers that
  came in.
- `layer leave <path>` undoes `layer enter` of that layer. It refuses
  when a file that leaves has a local change or is untracked. It deletes
  a directory that leaves and keeps only ignored files (for example
  `target/`), as `git sparse-checkout` does in cone mode.
- Do not make files in a layer that is not entered. Run `layer enter`
  first. A directory on disk inside a layer that is not checked out
  breaks Git 2.56 with the sparse index (`docs/scale.md`, "Tree clone").
- Git's cone mode also checks out the direct files of each directory
  above an entered layer (for example `DHHwasRight/README.md` when you
  enter jt), and the files at the top. They belong to other layers: you
  can read them, and the pre-commit hook refuses their edits (E9).
- The pre-commit hook refuses a commit that changes a file outside the
  writable layers (E9): writable are the layers you entered, and the
  layers they include unless an include marks them `readonly`.
- Each worktree has its own entered layers: `git worktree add` starts
  with none. The state is in `.git/layer-entered` (in a linked worktree,
  in its own Git directory), the patterns in `info/sparse-checkout`.
- After `git pull`, `git checkout` or `git rebase`, the hooks of `layer
  clone` (post-checkout, post-merge, post-rewrite) apply a changed
  `include`. A new layer upstream shows in `layer ls` as `out`.
- `layer checkout` and `layer switch` are refused in a tree clone. Do not
  run `git sparse-checkout set` or `add` yourself: the next `layer`
  command writes its own patterns again.
- `git reset` does not run a hook. After `git reset --hard <commit>`,
  the next `layer enter` or `layer leave` applies the closures of the
  new commit.

**Agents and IDEs.** Before an agent or an IDE reads or edits files of a
layer, it runs `layer ls <dir>` to see the layers and their state, and
`layer enter <path>` for each layer it needs. A path is enough, also
one that is not on disk yet. `layer enter` prints the layers that came
in, and nothing if the layer was already checked out. There is no cd
hook: you cannot `cd` into a layer that is not on disk.

**Git settings.** `layer clone` sets these keys:

| Key | Value | Why |
|---|---|---|
| `core.sparseCheckout`, `core.sparseCheckoutCone` | `true` (per worktree) | Cone mode (`git sparse-checkout init --cone`). |
| `index.sparse` | `true` (per worktree) | The sparse index: one entry per directory outside the cone, not one per file (454 bytes, not 72 MB, after a clone of 1M files). `sparse.expectFilesOutsideOfPatterns` stays at Git's default (`false`): with the sparse index, its check costs nothing measurable. |
| `core.untrackedCache` | `true` | `git status` caches the untracked scan of each directory. |
| `index.version` | `4` | A smaller index (prefix-compressed paths). |
| `maintenance.auto`, `maintenance.strategy` | `true`, `incremental` | Each fetch of `layer enter` adds a small pack; `git maintenance run --auto` after each fetch packs them with a multi-pack-index, and does not rewrite the first big pack. `git maintenance register` adds the hourly schedule, if you want it. |
| `core.fsmonitor` | `true` | Only if Git has its file system monitor daemon (`git version --build-options`). `--no-fsmonitor` skips it. |
| `layer.tree` | `true` | Marks a tree clone. |

**jj.** A jj layer workspace enters layers the same way. The view is
the model B view (§3.3) of all entered layers together. Details and
limits: `docs/jj.md` §8.

```sh
git init mono && cd mono           # a partial clone that jj can use
git remote add origin <monorepo url>
git config remote.origin.promisor true
git config remote.origin.partialclonefilter blob:none
git fetch --filter=blob:none origin
jj git init --colocate
jj sparse set --clear              # the default workspace reads no blob
jj new main@origin
jj layer-add ../ws org/b           # a layer workspace, first layer org/b
cd ../ws && jj new main@origin
jj layer-ls org                    # same output as `layer ls`
jj layer-enter org/c/src           # fetch and show org/c too
jj layer-leave org/c
```

- `jj layer-enter <path>` adds the layer of the path. The path need not
  exist on disk. It prints the layers that came in. In a partial clone,
  it fetches the blobs of the new view in one request first.
- `jj layer-leave <path>` removes a layer that `layer-enter` added. Its
  directory goes too, if only ignored files stay in it.
- `jj layer-ls [<path>]` prints the same lines as `layer ls`.
- The entered layers are in the operation log: `jj undo`, `jj redo` and
  `jj op restore` bring back the old set. Concurrent enters and leaves
  merge their sets. After other concurrent changes (`jj layer-switch`),
  the workspace shows the selection of the `@` that jj kept, and a
  warning names the dropped selection.
- Writable: the entered layers, and the layers they include unless an
  include marks them `readonly`. Other edits are refused (E9).
- `jj layer-enter` refuses two entered layers that contribute to the
  same path when neither includes the other (E6). It also refuses in a
  remapped view, with refused edits, and while a Git rebase runs in a
  colocated repo.
- `jj layer-switch <layer>` shows one layer again; `jj undo` brings back
  the set. `jj layer-override`, `layer-whiteout` and `layer-rebase`
  need a workspace that shows one layer.
- Limit: jj's Git backend has no lazy fetch. A jj command that reads a
  blob outside the entered layers fails (for example `jj diff` or `jj
  file show` of another layer, or `jj rebase` onto a commit that changed
  a file you also changed). Check out the new commit in the layer
  workspace first (`jj new <commit>`): the check-out fetches the blobs of
  the view.

`mise run e2e-dhh` runs a tree clone on a local monorepo of the 11
public repos of the GitHub org DHHwasRight, at the commits that
`fixtures/dhh/repos.toml` pins. `scripts/dhh-fixture.nu` builds it: one
snapshot commit, no history. The first run fetches the pinned commits
into `.work.noindex/dhh/cache.git`. Later runs are offline. With
`--history` it also builds `mono-history.git`: the same tip tree with
the real history of each repo (1,327 commits, `docs/josh.md` §10). The
full histories are cached in `.work.noindex/dhh/history.git`.

## 4. Refused edits and how to clear them

An edit that the spec does not allow is refused. Nothing is lost.

| Code | Cause | Fix |
|---|---|---|
| E9 | Edit or delete of a file of a read-only layer. | Make an override or a whiteout (§5), or change the file from a layer that can write it. |
| E9 | Josh clone: a path that the filter excludes. josh-proxy would drop it with no error. | Edit it from a clone of the layer that owns it. |
| E4 | New file in a read-only layer, outside a drop-in directory. | Put it in your own layer, or in a drop-in directory. |
| E1 | Path outside the closure. | Use a layer that includes it. |

How each client refuses:

- **Phase 1 and Josh:** the pre-commit hook stops `git commit` and prints
  one line per path (`E9<TAB>layer<TAB>path<TAB>reason`). Revert the file with
  `git restore <path>`, then commit again.
- **jj:** the snapshot keeps the refused edit out of `@`, lets the other
  edits land, and prints a warning on each command. `jj layer-status`
  lists the refused edits. `jj layer-restore [<path>...]` writes the view
  back. A copy of each replaced file goes to `.jj/working_copy/refused/`.
  `jj restore` does not work here: `@` has no change at a refused path.
  A refused edit stays refused until the file changes, also when the
  rules change (`docs/jj.md` §5 item 1).

The pre-commit hook is a client rule only. The server cannot know the
view of the pusher (`docs/josh.md` §8.1).

## 5. Overrides, whiteouts and stale rebases

An edit never creates an override, and a delete never creates a
whiteout. Make them on purpose (spec §4.5). The commands act for the
current layer (the recorded one, or `--layer <id>` in Git).

```sh
layer override core/config.yaml      # Git: copy into .layer/tree/, add the record
layer whiteout core/legacy.txt       # Git: add a whiteout record
jj layer-override core/config.yaml   # jj: same, in @
```

The override copies what the view shows, not the file of the owner. The
record keeps `from` (the layer that gave that content) and `base` (its
blob ID). Then edit the override: in Git the file under `.layer/tree/`,
in jj the view path.

When the lower content changes, the override is stale (W1). `layer view`
marks it `stale`. A 3-way merge brings it up to date (spec §4.4):

```sh
layer rebase                         # all stale contributions of the layer
layer rebase core                    # only targets under core/
layer rebase --accept                # also refresh stale whiteouts
jj layer-rebase                      # jj: same, in @
```

`layer rebase` exits 1 if a stale contribution is left: a conflict (the
file keeps conflict markers) or a whiteout without `--accept`. It stops
before any write (exit 2) if a file that it changes has uncommitted
edits. In jj, a conflict stays a jj conflict in `@`. Review the change of
the lower content before `--accept`.

## 6. Server side

The client hook is optional, so the monorepo needs its own check. Spec
§8 has the rules. Details: `docs/josh.md` §8.

### 6.1 Pre-receive hook

`layer hook pre-receive` refuses a push that adds `layer check` errors
in any commit (S1), or that changes a protected path (`LAYER.toml`,
`.layer/`, `sealed`) when the pusher is not an owner (E10, S2). Install
it in the bare monorepo:

```sh
printf '#!/bin/sh\nexec layer hook pre-receive\n' > mono.git/hooks/pre-receive
printf '#!/bin/sh\nexec layer hook post-receive\n' > mono.git/hooks/post-receive
chmod +x mono.git/hooks/pre-receive mono.git/hooks/post-receive
```

The post-receive hook writes the notify records of the pushes that
landed (spec §8 rule 10). If the repo already has a post-receive hook,
give a copy of its stdin to each command:

```sh
#!/bin/sh
in=`cat`
echo "$in" | layer hook post-receive
echo "$in" | exec my-other-post-receive
```

Environment, set only by the Git host:

| Variable | Meaning |
|---|---|
| `LAYER_OWNERS` | Owner names of the pusher, separated by commas or whitespace (space, tab, newline). Not set: every protected change is refused. |
| `LAYER_READERS` | Reader names of the pusher, for secret layers (E12), separated as in `LAYER_OWNERS`. Not set: the pusher reads no secret layer. |
| `LAYER_MAX_CHECKS` | Most full tree checks in one push. Default 200. |

Git settings of the bare monorepo:

| Setting | Meaning |
|---|---|
| `layer.notifyHook` | A shell command. After each push that lands and breaks a hidden layer, the post-receive hook runs it with the new notify records on stdin. Use it to send mail or chat to the owners. The push does not wait for it. Its output goes nowhere. A failure goes to `layer-notify.err`. |
| `layer.notifyHookTimeout` | Seconds before the notify hook is killed. Default 600. `0`: no timeout. |
| `layer.warnCrossSecret` | `false` turns off the W2 warning of the hook. Default: on. |
| `layer.notifyCapSecs` | The window of the cap on refused records, in seconds. Default 600, at most 86400. `0` turns the cap off. |
| `layer.notifyCapMax` | The most refused records per pusher and layer in a window. Default 100. `0`: no limit. |

**A push that breaks only a hidden layer** (spec §8 rule 10). A change
can break a secret layer that the pusher may not read, for example the
delete of a file that only a secret override uses. The hook accepts
this push and shows the pusher nothing: a refusal would tell the pusher
that the secret layer uses that path. The pre-receive hook keeps one
pending record per error. Git can still refuse the push after this hook:
another hook refuses it, or a concurrent push moved the ref first. The
post-receive hook gets only the ref updates that landed, and appends
their records to `layer-notify.log` in the Git directory. So a record
always names a commit that is on its ref. A commit pushed to two refs
at once gets one record per error, under a ref that landed (the first
in push order if both land). The pre-receive hook waits for the lock
of the log with no limit, so it never drops a record. Git never serves
these files.
A push that also breaks a layer that the pusher may read is refused as
before, and the output shows only that error.

Without the post-receive hook, a record shows only 10 minutes after
its push, at the next `layer notify` command or post-receive, if its
commit is on its ref. Then `layer-notify.err` also gets a line, and
`layer notify health` shows it.

The owners read and acknowledge the records on the server:

```sh
LAYER_READERS=@vault-team layer --repo mono.git notify list
LAYER_READERS=@vault-team layer --repo mono.git notify ack --layer vault
```

`list` prints `id<TAB>time<TAB>ref<TAB>commit<TAB>code<TAB>layer<TAB>path<TAB>owners<TAB>message`
for each record that is not acknowledged (`--all`: all records).
`ack` prints `layer<TAB>count`; `--upto <id>` stops at a record ID
from `list`. Both show only the layers that the names in
`LAYER_READERS` may read. Set it from the identity of the caller, as
for the hook. The notify hook gets the log lines on stdin:
`error<TAB>time<TAB>ref<TAB>commit<TAB>code<TAB>layer<TAB>path<TAB>owners<TAB>message`.
Example, a mail per push:

```sh
git -C mono.git config layer.notifyHook \
  'mail -s "layer: hidden layer broken" layer-owners@example.invalid'
```

The notify step never fails a push. Its errors go to
`layer-notify.err` in the Git directory. A failure of the notify hook
(an exit status other than 0, a signal or the timeout) also goes there,
as `notifyHook: exit status 3 (2 records)`.

Check the notify step, for example from a monitor:

```sh
LAYER_READERS='@vault-team @other-team' layer --repo mono.git notify health
```

It prints one line per problem and exits 1 if an `err` or `hook` line
shows:

| Line | Meaning |
|---|---|
| `err<TAB>count<TAB>time<TAB>text` | Lines in `layer-notify.err` in the last `--since` seconds (default 86400; `0`: all), and the last one. |
| `hook<TAB>count<TAB>time<TAB>text` | Failures of `layer.notifyHook` in that time, and the last one. |
| `pending<TAB>count<TAB>time` | Pending records older than 10 minutes, and the oldest time: a push that Git refused after the pre-receive hook, or a missing post-receive hook. |
| `cap<TAB>layer<TAB>pushers<TAB>written<TAB>dropped` | Open cap windows of refused records (see below). |

The text of `layer-notify.err` can name any layer. So the `err`,
`hook` and `pending` lines show only when the names in `LAYER_READERS`
may read every layer: set the reader names of all teams for a monitor.
A `cap` line shows to the readers of its layer. For others the output
is empty and the exit code is 0, as for a healthy server.

**A refused push with a redacted error** (spec §8 rule 12). The pusher
sees only the code and "error in a hidden layer" (or the E12 line). The
hook also appends the full text of each such error to
`layer-notify.log`, as a record of kind `refused`. E12 gives one record
per hidden layer that the commit changes, with the reason in the
message (for a merge: the first such layer only). The pusher's output
does not change. `list` adds `<TAB>refused` to these lines, so a script
that splits a line into 9 fields gets it at the end of the message. It
shows such a record when the names in `LAYER_READERS` may read its
layer. If the text names another layer that they may not read, the
record shows as the pusher saw it: the code, an empty path and "error
in a hidden layer". Select a kind with `--kind`:

```sh
LAYER_READERS=@vault-team layer --repo mono.git notify list --kind refused
LAYER_READERS=@vault-team layer --repo mono.git notify list --kind broken
```

`broken`: an accepted push broke a hidden layer (log kind `error`).
`refused`: a refused push, redacted for the pusher. `ack` covers both
kinds. The hook does not run `layer.notifyHook` for a refused push. It
waits at most 2 seconds for the lock of the log; then the records go
nowhere, and the error goes to `layer-notify.err`.

A pusher can repeat a refused push, so the hook caps the refused
records. The pusher is the pair of `LAYER_OWNERS` and `LAYER_READERS`.
In a window of `layer.notifyCapSecs` (default 10 minutes), the hook
drops a record that an earlier push of the same pusher logged with the
same text (all fields but the time and the commit). It also drops each
record past `layer.notifyCapMax` (default 100) per pusher and layer.
The pusher's output does not change. When the window ends, the next
refused push or `layer notify list` or `ack` adds one summary record
with the count at the end of the message:

```text
... (3 more refusals not logged from 2026-12-31T10:00:05Z to 2026-12-31T10:04:41Z: same text as an earlier record)
```

The summary is the last dropped record. The hook keeps the open
windows in `layer-notify.cap` in the Git directory.

**W2: a commit message across a secret layer** (spec §8 rule 11). A
commit that changes a secret layer and a public layer gets a warning.
All readers of the public layer can read its message, author and date,
so write a message that is fine for them. The pre-commit hook prints
the layers; the pre-receive hook prints the commit only, and only to a
pusher who may read the secret layer. Turn it off with
`git config layer.warnCrossSecret false`.

### 6.2 CI check

On a host without pre-receive hooks (GitHub), run the same rules as a
required check on each pull request. Layers and owners come from
`--base` only, never from `--head`:

```sh
layer hook ci --base origin/main --head HEAD --author-owners @alice
layer hook ci --base HEAD --head "$HEAD_SHA" \
  --owners-from-env LAYER_AUTHOR_OWNERS --format github
```

`--format plain` (default) prints `code<TAB>layer<TAB>path<TAB>commit<TAB>message`.
`--format github` prints workflow annotations. Without owner names, the
author owns nothing.

Secret layers: give the reader names of the author with
`--author-readers` or `--readers-from-env <VAR>`. Without them, the
author reads no secret layer. A new error in a layer that the author
may not read does not fail the check and does not show (spec §8 rule
10). `--notify-out <file>` appends these errors to a file in the format
of the notify log, for a channel that only the owners read. An error
whose text names a hidden layer shows only its code and "error in a
hidden layer", and fails the check. `--notify-out` also appends its
full text as a record of kind `refused`, as the pre-receive hook does
(spec §8 rule 12), with no cap. The output does not change. Do not
show the file to the author. The example workflow is
`docs/examples/layer-check.yml` (`pull_request_target`, pinned actions).
Trust model: `docs/josh.md` §8.5.

### 6.3 Secret layers: mirror per audience

A layer with `readers` is secret. `layer acl` prints the filters that a
principal may fetch:

```sh
layer acl "@alice @vault-team"               # one Josh filter per readable layer
layer acl "" --url /mono.git --ids           # public layers: <id><TAB><url><filter>.git
```

The recommended setup is one bare mirror per audience. A mirror holds
only the filtered histories that its audience may read. A plain Git HTTP
server serves it, so no hidden object is on the read path. Pushes to a
mirror map back to the monorepo. Design and results:
`docs/secret-layers.md` §8.

```sh
nu scripts/audience-mirror.nu build public --readers "" \
  --upstream mono.git --state state --out public.git
nu scripts/audience-mirror.nu refresh --state state   # after each upstream push
nu scripts/audience-mirror.nu gc --state state
```

Check the mirrors (on the mirror host, as the mirror service user). The
command changes nothing. It shows per audience and branch the last
refresh and the lag behind the upstream, stale locks, inflight markers
and refresh requests, review state (approvals at an older commit, review
refs of a gone layer, CI failures, topics that `review gc` would
delete), and in forge mode the spool and refused merges. The last line
is a summary with counts only. Exit 0: ok; 1: an item needs action; 2:
a check could not run. The output names audiences, branches, topics and
the layers of each mirror: it is for the operator only. Rules and
thresholds: `docs/secret-layers.md` §8.2, Operations.

```sh
nu scripts/audience-mirror.nu health --state state
nu scripts/audience-mirror.nu health --state state --spool spool --max-lag 120 --nuon
```

A state from before `health` has no refresh records: run `refresh` once.
Sample cron line (not installed): every 5 minutes, log the summary and
alert on a non-zero exit (a crash also exits non-zero):

```sh
*/5 * * * * cd /srv/mirror && out=$(nu scripts/audience-mirror.nu health --state state --quiet); rc=$?; logger -t mirror-health "$out"; [ "$rc" = 0 ] || your-alert-command "$out"
```

The same as a systemd timer (not installed). The unit fails on exit 1
or 2, so an `OnFailure=` unit or the monitoring of failed units alerts:

```ini
# /etc/systemd/system/mirror-health.service
[Service]
Type=oneshot
WorkingDirectory=/srv/mirror
TimeoutStartSec=120
ExecStart=/usr/local/bin/nu scripts/audience-mirror.nu health --state state

# /etc/systemd/system/mirror-health.timer
[Timer]
OnCalendar=*:0/5
Persistent=true

[Install]
WantedBy=timers.target
```

Review before a push-back (`docs/secret-layers.md` §10.7). A mirror
user pushes a topic instead of the layer ref. For each layer that the
topic changes (and the topic layer), an owner who is not the author
approves the tip. The author or an owner of the topic layer merges. All
steps are plain `git push` commands to the mirror:

```sh
# author: push a topic; the mirror stores it, nothing goes upstream
git push origin HEAD:refs/review/layer/platform/main/fix-1
# owner: fetch the topic, review it, approve its tip
git fetch origin refs/review/layer/platform/main/fix-1
git log -p origin/layer/platform/main..FETCH_HEAD
git push origin FETCH_HEAD:refs/review-approvals/layer/platform/main/fix-1/<your user>
# author or owner: merge (approval check, trusted CI, push-back)
git push -o review=merge origin :refs/review/layer/platform/main/fix-1
# list the topics of a mirror (on the mirror host): approvals per layer
# (`core 0/1`), last use, CI on the topic tip and at the merge
nu scripts/audience-mirror.nu review list --state state --audience public
```

A new push to the topic drops its approvals. Only the author can move or
delete a topic. An approval ends with the name of the approver. Each
topic push starts `layer hook ci` on the topic tip in the background.
The result goes to `review/ci.tsv` and `review list`. The merge still
runs trusted CI on the upstream candidate.

Review policy, per mirror (on the mirror host). The defaults are one
approval per layer and no kept approvals:

```sh
# two approvals for each changed layer
nu scripts/audience-mirror.nu review config --state state --audience public --required-approvals 2
# two approvals for the platform layer only
nu scripts/audience-mirror.nu review config --state state --audience public --layer platform --required-approvals 2
# keep an approval when a rebase keeps the patch-id
nu scripts/audience-mirror.nu review config --state state --audience public --keep-on-same-patch true
# back to the defaults
nu scripts/audience-mirror.nu review config --state state --audience public --clear
```

Delete stale topics: no push and no approval for 30 days. The command
takes the mirror lock and is safe to run again, so a timer can run it.
Then `gc` removes the objects. Sample cron line (not installed):

```sh
17 3 * * * cd /srv/mirror && nu scripts/audience-mirror.nu review gc --state state --older-than 30 && nu scripts/audience-mirror.nu gc --state state
```

The same as a systemd timer (not installed):

```ini
# /etc/systemd/system/review-gc.service
[Service]
Type=oneshot
WorkingDirectory=/srv/mirror
ExecStart=/usr/local/bin/nu scripts/audience-mirror.nu review gc --state state --older-than 30
ExecStart=/usr/local/bin/nu scripts/audience-mirror.nu gc --state state

# /etc/systemd/system/review-gc.timer
[Timer]
OnCalendar=daily
Persistent=true

[Install]
WantedBy=timers.target
```

Review in a web UI: forge mode (`docs/review-forge.md`). Forgejo serves
one audience mirror. A user pushes a topic as a pull request, owners
approve it in the web UI, and the merge button runs the same policy,
trusted CI and push-back as `review=merge`:

```sh
# user: open or update a pull request
git push origin HEAD:refs/for/layer/platform/main/fix-1
# host, mirror user: the forge mirror and the mirror service
nu scripts/audience-mirror.nu build public --forge --readers "" \
  --upstream mono.git --state state --out <forgejo repos>/<org>/public.git
nu scripts/audience-mirror.nu forge serve --state state --spool spool
# host, Forgejo user: after Forgejo adopts the repo, the hook shims
nu scripts/audience-mirror.nu forge install --repo <forgejo repos>/<org>/public.git --conf forge.nuon
```

`users.tsv` needs the column `forge_id` (the Forgejo user ID of each
user). A renamed Forgejo user is refused. The Forgejo user must not be
able to read the state; run Forgejo and the mirror service as two OS
users (`docs/review-forge.md` §6).

## 7. Performance switches

For large views, three switches cut the cost of a jj layer workspace.
Numbers: `docs/jj.md` §7.7-7.9 and `docs/phase4.md` §3.

| Switch | How | Effect at 1M files, 385k view |
|---|---|---|
| Watchman | `jj config set --user fsmonitor.backend watchman` (watchman comes from mise) | A command with no tree change: 0.1-0.4 s CPU instead of 4-5 s. |
| Clone of a clean workspace | `jj layer-add ../ws2 --from ../ws` | 11.8 s instead of about 90 s for a first check-out. macOS (APFS) only. |
| Parallel first check-out | On by default for a new workspace. `JJ_LAYER_CHECKOUT_THREADS=<n>` sets the thread count (default: CPU count, at most 8; 0 or 1: off). | 101 s instead of 591 s. |

For agents: keep one clean template workspace per layer on `main`, and
create each agent workspace with `--from` (`docs/phase4.md` §3.2).

Debug switches: `JJ_LAYER_VERIFY_VIEW=1` builds the full view after each
update and fails on a difference. `JJ_LAYER_VIEW_LOG=<file>` logs each
view update and the check-out path.

## 8. mise tasks

`mise tasks` lists them all. Pass arguments after `--`.

| Task | Does | Example |
|---|---|---|
| `test` | All tests, one process per test binary. | `mise run test -- --filter cli` |
| `lint` | `cargo fmt --check` and clippy. | `mise run lint` |
| `ci` | `lint`, `test` and `test-scripts`: the CI job `test`. | `mise run ci` |
| `ci-server` | fmt, clippy and tests of `crates/jj-layer-server`: the CI job `server`. | `mise run ci-server` |
| `ci-all` | `ci`, `ci-server` and `audience-mirror-e2e`: all CI jobs. | `mise run ci-all` |
| `verify-branches` | Lint and test branches in parallel worktrees. | `mise run verify-branches -- feat/a feat/b --jobs 2` |
| `fixture` | Build the small fixture repo. | `mise run fixture` |
| `gen-large` | Generate a large repo. | `mise run gen-large -- .work.noindex/r100k --files 100000 --layers 50` |
| `release` | Build the release binaries for the scripts. | `mise run release` |
| `dhh-fixture` | Build the DHHwasRight tree monorepo from the pins. | `mise run dhh-fixture -- --offline` |
| `e2e-dhh` | Tree clone e2e on the DHHwasRight monorepo. Not in `ci`. | `mise run e2e-dhh` |
| `josh-real` | Josh filter cost through josh-proxy on the DHHwasRight monorepo, snapshot and history. Not in `ci`. | `mise run josh-real -- --runs 5` |
| `tree-scale` | Tree clone timings on a generated tree of 5,001 layers and 1M files; `--before <bin>` compares a second binary. | `mise run tree-scale -- --before /tmp/layer-main` |
| `jj-scale` | jj-layer timings on a generated repo. | `mise run jj-scale -- --files 100000 --fsmonitor` |
| `cross-client` | Phase 1, Josh and jj agree on the fixture. | `mise run cross-client -- --only platform` |
| `e2e-watchman` | jj-layer e2e tests with watchman on. | `mise run e2e-watchman` |
| `josh-e2e` | Josh filter experiments on the fixture. | `mise run josh-e2e` |
| `josh-scale` | Josh timings on a large repo. | `mise run josh-scale -- <repo> <layer>` |
| `josh-proxy-e2e` | josh-proxy clone and push, with the pre-receive hook. | `mise run josh-proxy-e2e` |
| `josh-proxy-repro` | josh-proxy pack-limit repro. | `mise run josh-proxy-repro` |
| `audience-mirror-e2e` | Mirror per audience, end to end: the CI job `e2e` (no group F). | `mise run audience-mirror-e2e` |
| `audience-mirror-forge-e2e` | Forge mode with Forgejo (group F, macOS). Builds Forgejo once. Not in `ci`. | `mise run audience-mirror-forge-e2e` |
| `audience-mirror-scale` | Mirror refresh timings. | `mise run audience-mirror-scale -- --files 100000 --layers 50` |
| `jj-server-spike` | jj-layer on a local jj-server. | `mise run jj-server-spike -- --server-bin <dir>` |
| `s3-up` | Start the local S3 test environment (`docs/s3.md`). | `mise run s3-up` |
| `s3-smoke` | Put, get, list and delete one object on the local S3. | `mise run s3-smoke` |
| `s3-down` | Delete the local S3 test environment. | `mise run s3-down` |

The e2e and scale scripts write to `.work.noindex/` by default.

## 9. Working on macOS

On macOS, Spotlight (`mds`), `fseventsd` and `syspolicyd` react to each
new file. A test run that makes many Git clones can push the machine
load from 7 to 20 or more. These rules keep the load low:

- Keep work folders in a folder whose name ends in `.noindex`. Spotlight
  does not index it. All scripts write to `.work.noindex/` at the repo
  top by default. `mise run test` and `verify-branches` set `TMPDIR` to
  `.work.noindex/tmp` for the test binaries, unless `TMPDIR` is already
  a `.noindex` path. If you give a script your own work folder, give it
  a `.noindex` name too.
- Build one target copy at a time. Each worktree with its own `target/`
  makes Cargo build all crates again, and each build writes thousands
  of files.
- Limit the parallel compiler jobs with `CARGO_BUILD_JOBS`, for example
  `CARGO_BUILD_JOBS=6 mise run test`. `verify-branches` uses 6 for each
  branch.
- Give each plain jj workspace inside a checkout its own watch root.
  Watchman watches the closest directory above the workspace that has a
  `.watchmanconfig` or a `.git`. Without a root file, it watches the
  whole checkout. Write `{}` to `.watchmanconfig` at the workspace root
  (`echo '{}' > <ws>/.watchmanconfig`). When `fsmonitor.backend` is
  `watchman`, `jj layer-add` does this automatically for layer
  workspaces (`docs/phase4.md` §3.1).

## 10. Where to read more

| Topic | File |
|---|---|
| Goal, phases, open questions | `PLAN.md` |
| Layer spec: models A and B, remap, errors, server rules | `spec/layers.md` |
| jj layer working copy, limits, scale | `docs/jj.md` |
| Josh filters, josh-proxy, server hooks | `docs/josh.md` |
| Cross-client check | `docs/clients.md` |
| Secret layers, gate, mirror per audience | `docs/secret-layers.md` |
| Checkout cost at scale | `docs/phase4.md`, `docs/scale.md` |
| Local S3 test environment (kind, SeaweedFS) | `docs/s3.md` |
