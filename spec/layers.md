# Layer spec, v0 (draft)

Status: draft for Phase 0. Section numbers are stable; refer to them in
issues and code (for example "spec §4.3").

## 1. Terms

| Term | Meaning |
|---|---|
| Repo | One Git repository. One history for all layers. |
| Layer | A directory that contains a `LAYER.toml` file. |
| Layer ID | The repo-relative path of the layer directory, for example `core` or `platform/web`. |
| Own files | The files under the layer directory, minus the files of nested layers and minus `.layer/`. Each file of the repo is an own file of exactly one layer, or of no layer. |
| Closure | A layer plus all the layers it includes, recursively. |
| View | The file tree that a layer sees: the own files of its closure, with the contributions (§4) applied. |
| Contribution | A file that a higher layer puts at a path that a lower layer owns: a slot fill, a drop-in, an override or a whiteout. |

## 2. Layer file

Each layer has a `LAYER.toml` at its root.

```toml
# core/LAYER.toml
include  = []                 # layer IDs. Recursive. No cycles.
readonly = []                 # subset of include. Edits are refused.
owners   = ["@core-team"]     # reviewers of the own files

slots    = ["core/branding/logo.txt"]  # paths a higher layer may replace
dropins  = ["core/conf.d"]             # directories a higher layer may add files to
sealed   = ["core/LICENSE"]            # paths nobody may override or remove
readers  = []                 # secret layer: who may read it. Empty: public.
```

Rules:

1. All paths in `LAYER.toml` are repo-relative.
2. `slots`, `dropins` and `sealed` must point into the own files of the
   layer. A `sealed` entry can be a directory; it then covers all paths
   below it.
3. A layer ID in `include` must be a directory with a `LAYER.toml`.
4. The include graph must have no cycle.
5. The root directory can have a `LAYER.toml`. Its layer ID is `.`.
6. The name `.layer` is reserved in each layer directory (§4.1).
7. `LAYER.toml` and everything under `.layer/` are always sealed.
8. **Secret layers** (built, `docs/secret-layers.md` §6.1). A layer is
   secret when it, or a layer whose directory contains it, has a
   non-empty `readers` list. A principal may read a layer when its names
   meet each `readers` list on that path (one entry of each list). A
   layer that is not secret must not include a secret layer (E11).
   `readers` is in `LAYER.toml`, so rule 7 and §8 protect it. `readers`
   and `owners` are separate lists.
9. **Bad `LAYER.toml` fails closed** (decision 2027-01-01). A
   `LAYER.toml` that does not parse is E8: invalid TOML, an unknown
   field, a field of the wrong type, a duplicate key, or a byte that is
   not UTF-8 anywhere in the file (a comment too). Then:
   - The layer gets the default config (no include, no owners), and no
     principal may read it or a layer below it: it counts as secret,
     with a `readers` list that no name meets. So `layer acl` (the
     mirror build) gives it to no audience, a layer that includes it is
     hidden too (and gets E11 if it is not secret), the hooks redact
     its errors, and `notify list` and `notify health` show its records
     and errors to nobody. This holds for a config that is bad in
     history that did not pass the hook (imported history, a server
     without the hook, an operator's direct write).
   - The server refuses each push that changes the layer (§8 rule 9,
     E12), its fix too. Only an operator fixes it, with a write that
     does not pass the hook. Its own `owners` and `readers` are not
     known, so no principal can prove a right to change them.
   - In the server hooks (§8), a layer that the new tip breaks but that
     parses at the base B keeps its `readers` and `owners` of B. So a
     push that breaks it shows the E8 to its readers at B, not an E12
     (§8 rule 1 refuses it). A layer that is bad at B too, or that B
     does not have, stays unreadable.
   - Clients do not change: `layer enter` and the tree clone refuse a
     closure with a bad `LAYER.toml` (E8), a jj view reads it as the
     default config. A client only has what its mirror gives it, and no
     mirror gives it this layer.
   - Other E8s of a config that parses (unknown include, cycle, a
     `readonly`, `slots`, `dropins` or `sealed` entry that is not
     valid) keep the parsed `readers`.
   - Decision (review of 2027-01-01, 4 reviewers, all for this rule).
     Before, a bad config gave the default config with no `readers`, so
     one stray byte made a secret layer public to every audience.
     Rejected: the last good `readers` from history (a history walk in
     each consumer, a result that differs per branch, and no answer for
     a history with no good version); a parse of the `readers` key
     alone (a guess from a file that is bad, and the bad line can be
     that key); `layer acl` fails for the whole rev (it closes only the
     mirror, not the hooks and notify); a fix by the owners of a parent
     layer (S3 stops a parent owner who is not a reader today; a fix
     path would let such an owner write itself into `readers`). Strict
     UTF-8: TOML requires it, and one rule is simple to test. A file
     with a Latin-1 comment that parsed before is now E8: run `layer
     check` on each branch before an upgrade.
   - Limits: a mirror that got the layer before this rule keeps its old
     objects until its refs and a gc remove them (docs/secret-layers.md
     §8, revocation). While a layer is bad, `notify health` shows its
     error lines to nobody, because nobody reads every layer; the
     operator reads `layer check` and `layer-notify.err` on the server.
     A bad root `LAYER.toml` hides every layer.

## 3. Model A: selection

1. A checkout of layer L contains the own files and the `.layer/`
   directory of each layer in the closure of L. It does not contain the
   files of nested layers that are not in the closure (each file belongs
   to one layer, like a Bazel package). The `.layer/` of a read-only layer
   is in the checkout too: the view (§4.3) and the lower content of an
   explicit override (§4.5) need its contributions, and rule 3 refuses its
   edits. A per-layer clone (Josh, `layer josh-filter`) follows the same
   rule (decision 2026-12-26).
2. Writable layers = L + the layers in the closure that no `readonly` entry
   on the include path marks as read-only. If one include path marks a
   layer read-only, the layer is read-only. (The most restrictive type wins,
   as in Perforce stream components.)
3. A commit made from the checkout of L may change only the own files and
   the `.layer/` directory of each writable layer. (An edit of a
   contribution goes to the layer that made it, reviewed by its owners.)
4. Layer order: X is **above** Y if Y is in the closure of X. Two layers
   are **unordered** if neither is above the other.
5. **Tree clone** (decision 2026-12-29). A tree clone is a partial clone
   (no blob in the clone) with Git's sparse index. Layers nest to any
   depth, for example org, repo, crate. A layer that is not checked out
   has no directory on disk (decision 2026-12-29: no skeleton, so the
   index stays sparse). `layer ls` lists the layers.
   - The layer of a path is the deepest layer directory at or above the
     path. A path in no layer directory has no layer.
   - `layer enter <path>` adds the layer of the path to the **entered**
     layers. The checkout then contains, as in rule 1, the own files and
     the `.layer/` directory of each layer in the closure of an entered
     layer. A nested layer outside these closures is not on disk. Its
     blobs are not fetched. The path need not exist on disk: the layer
     comes from tree objects.
   - `layer leave <path>` removes the layer of the path from the entered
     layers. Only a layer that `enter` named can leave. It is refused if
     a file that leaves the checkout has a local change or is untracked.
     A directory that leaves and holds only ignored files (for example
     build output) is deleted, as Git's cone mode does: a directory on
     disk inside a sparse directory entry breaks Git 2.56 (§7 limit 3).
   - `layer ls [<path>]` prints one `<state>\t<layer>` line for each
     layer at or below the path (default: the current directory), sorted
     by layer ID. State: `entered`, `closure` (checked out through an
     entered layer) or `out`. It reads the layer index and the state
     file, no blob and no full tree walk.
   - The checkout uses Git's cone mode (decision 2026-12-29). A nested
     layer outside the closures is left out: its parent directory shows
     only its direct files, and each sibling directory of the nested
     layer shows all its files. Cone mode also shows the direct files of
     each directory above a shown directory, and the files at the top.
     These files belong to other layers and are read-only (rule 3).
   - Each worktree keeps its entered layers and their closures in its own
     state file in the Git directory (`layer-entered`, one `entered <id>`
     or `closure <id>` line each). One lock (`layer-tree.lock`) guards
     the state and the sparse-checkout file. The state is written first:
     the sparse-checkout file is derived from it. An entered layer that
     the current commit does not have stays in the state, and comes back
     when a commit has it again.
   - Writable layers in a tree clone: each entered layer, and each layer
     of their closures that no include path from an entered layer marks
     read-only (rule 2, together for all entered layers). The pre-commit
     hook refuses other paths (E9). It reads only the `LAYER.toml` files
     of the closures and tree objects, so it fetches no other blob.
   - After a commit moves HEAD (checkout, merge, pull, rebase), hooks
     that `layer clone` installs recompute the closures (an `include` can
     change) and apply them. While a rebase runs, the post-checkout hook
     does nothing; the post-rewrite hook applies the closures at the end.
   - A layer ID with a newline is refused (E8). Glob characters (`*`,
     `?`, `[`, `\`) are escaped in the sparse patterns.
   - The clone fetches the `LAYER.toml` of each entered closure, and the
     files that the cone shows. It fetches no other blob: a nested
     layer outside the closures keeps its `LAYER.toml` on the remote.
   - Requests: the trees are local, so the files of a closure layer are
     known before its `LAYER.toml` is read. A request for a missing
     `LAYER.toml` also takes the files of the closure layers found so
     far. An enter makes one request for each include level whose
     `LAYER.toml` is not local, plus one if files are still missing
     after the walk. So the enter of a leaf, or of a layer whose
     includes are local, makes one request. An enter that needs no blob
     makes none. A leave makes none.
   - **jj layer workspace** (decision 2026-12-29, `docs/jj.md` §8). `jj
     layer-enter`, `jj layer-leave` and `jj layer-ls` follow the rules
     above, with these differences. The disk shows the view (§4.3) of
     the entered set: the view of a layer that includes each entered
     layer and owns no file. So a higher layer wins at a path, and the
     rules of §4.3 resolve the rest. No cone: no file of a layer outside
     the closures is on disk. `jj layer-enter` refuses a set whose view
     has an E6 that no view of one entered layer has: two entered layers
     that do not include each other contribute to one path. The entered
     set is in the jj operation log, so undo and `op restore` bring it
     back. Concurrent enters and leaves merge it (base, plus what each
     side added, minus what each side removed); other concurrent
     changes keep the selection of one side, with a warning. The
     writable layers are as above (E9). A new file at a slot or drop-in
     of a closure layer goes to the one entered layer that includes it;
     if more than one does, the edit is refused (E4).

## 4. Model B: contributions

### 4.1 Storage

A layer keeps its contributions in a mirror tree in its own directory:

```
product/.layer/tree/<target path>     # content of a slot fill, drop-in or override
product/.layer/contrib.toml           # one record per override and whiteout
```

The contributions are own files of the contributing layer, so they are
versioned, reviewed by its owners and sparse-checked-out with it.

`contrib.toml`:

```toml
[[override]]
path = "core/config.yaml"
from = "platform"   # the layer that gave the lower content
base = "<git blob ID of the lower content when the override was made>"

[[whiteout]]
path = "core/legacy.txt"
from = "core"
base = "<git blob ID of the lower content when the whiteout was made>"
```

The **lower content** of `<p>` for layer U is what the view of U shows at
`<p>` without the contribution of U: the winner of §4.3 among the other
layers of the closure of U, or the file of the owner if no other layer
contributes. `from` is the layer that gave it: the owner, or the layer
whose contribution wins below U. `base` is its blob ID.

**One record per path** (decision 2027-01-01). A path has at most one
record in a `contrib.toml`: one override or one whiteout.
- Records that are equal (kind, `path`, `from` and `base`) count as one
  record. A merge of two branches that made the same record gives
  them; they are not an error. `layer rebase` writes them back as one.
- Two or more other records for one path (two overrides, two
  whiteouts, or an override and a whiteout) are E8 at that path. The
  other records of the file keep their rules.
- The view does not change: the override file applies (with two
  override records), the path stays hidden (with two whiteouts), and
  for an override and a whiteout, the override file applies if it
  exists, else the whiteout. The contribution has no record while the
  E8 stands: no W1 and no `layer rebase` at that path. Keep one record
  to fix it (an edit of `contrib.toml`).
- The E8 has the path as its path, so the server refuses each push
  that adds a duplicate at a new path (§8 rule 1). A repo that has a
  duplicate keeps its view, and other pushes pass.
- Decision (review of 2027-01-01, 4 reviewers, 3 for this rule).
  Rejected: an E8 that drops all records of the file (one stray line
  changes the whole view of the layer, and a second duplicate shares
  the key `(E8, layer, contrib.toml)` of the first, so the hook does
  not refuse it); a warning (the hook must refuse a new duplicate);
  no contribution at the path (it changes the view of a repo that has a
  duplicate and sends edits in a live view to a lower layer, and it
  protects nothing: readers of the layer read its contributions).
  Before, the last override record and the first whiteout won with no
  error, and `layer rebase` refused a duplicated override.

The base is a blob ID, not a commit ID, so a history rewrite does not
break it. The base blob stays reachable in history, so a 3-way merge can
read it.

**Old records.** A record without `from` is an old record (before
2026-12-26). It still loads. Its `base` is the blob of the file of the
owner, also when a layer between U and the owner contributes to `<p>`,
and its staleness (§4.4) follows that file only. `layer rebase` keeps it
an old record. A new `layer override` or `layer whiteout` always writes
`from`.

### 4.2 Kinds

For each file `.layer/tree/<p>` of layer U, and for each whiteout of U at
`<p>`: let O be the layer that owns `<p>` (§1). Then:

| Condition, first match wins | Kind | Record in `contrib.toml` |
|---|---|---|
| O is not in the closure of U, or O = U | error E1 | |
| `<p>` is sealed in O | error E2 | |
| Whiteout entry | whiteout | required |
| `<p>` is a slot of O | slot fill | none |
| `<p>` is in a drop-in directory of O and O has no file at `<p>` | drop-in | none |
| O has a file at `<p>` | override | required, else error E3 |
| Otherwise | error E4 (no adding files into another layer outside drop-ins) | |

A whiteout of a path that O has no file at is error E5.

### 4.3 Resolution of a view

Build the view of L:

1. Start with the own files of each layer in the closure of L.
2. For each path, collect the contributions from the layers of the closure.
3. If two contributions to one path come from unordered layers, error E6.
4. Otherwise, the contribution of the highest layer wins.
5. Apply it: whiteout removes the path; the other kinds put the content of
   `.layer/tree/<p>` at `<p>`.
6. Drop-in files are listed in name order. Two drop-ins with the same name
   in one directory are E6 (same path).

### 4.4 Stale contributions

An override or whiteout of U is **stale** when the current lower content
(§4.1) is not its record: its source is not `from`, or its blob is not
`base`. An old record (no `from`) is stale when the current file of the
owner is not `base`. A stale contribution still applies (the view does
not change). `layer check` reports it as a warning W1.

Example: core has `core/config.yaml` = A, platform overrides it with B,
and product (above platform) overrides it with a record
`from = "platform"`, `base = B`.

| Change | product stale? | `layer rebase` in product |
|---|---|---|
| platform changes B to B' | yes | `merge(B, B', product)`, then `base = B'` |
| platform removes its override: the lower content is A of core | yes | `merge(B, A, product)`, then `from = "core"`, `base = A` |
| core changes A while platform still overrides it | no: product never saw A | nothing (platform is stale) |

If two unordered layers below U contribute to `<p>`, the lower content is
not defined: `layer check` reports E6 for U at `<p>`, and the record is
not stale.

`layer rebase` updates a stale override with a 3-way merge:
`merge(base, current lower content, override)`. On success, `base`
becomes the current lower blob and `from` its source (an old record
stays without `from`). If only the source changed, not the blob, only
`from` changes. If a layer below whites out `<p>`, the rebase does not
merge: it reports W1, and a user resolves it. On a conflict, the content
keeps conflict markers and `layer check` reports error E7 until a user
resolves it. In a jj layer workspace, the conflict is a jj conflict in
the commit, and the view shows it with markers (`docs/jj.md`). Binary
files always conflict. In both cases `base` and `from` already follow
the current lower content, so the resolved file is not stale.

**Stale whiteout** (decision 2026-12-26). The lower content changed
after the whiteout was made. A whiteout has no content, so there is
nothing to merge: a rebase can only refresh the record (`base` becomes
the current lower blob, `from` its source; an old record stays without
`from`). The view does not change. `layer rebase` does this only with
`--accept`. Without it, the rebase does not change the record, reports
W1 with the old and the new lower content (`from` and short blob ID),
and exits 1.

Reason: the whiteout is a deliberate hide of content that its author
read. The new lower content can be a fix or a new feature that the
layer must see. W1 is the only signal of that change. A refresh with
only a warning would remove the signal in a bulk rebase, with no
review and no record. `--accept` makes the review a deliberate act, and
the change of `contrib.toml` shows in the commit for the owners. A
refusal loses nothing: the view is the same until the user decides.

A slot fill is never stale: the lower file is only a default.

### 4.5 Explicit override and whiteout

An edit never creates an override, and a delete never creates a whiteout
(§3.3, explicit copy-on-write). A user makes them on purpose with
`layer override <path>` and `layer whiteout <path>` (§6), or with the same
commands of a live view. Each command acts for the current layer U and
changes only the `.layer/` directory of U:

1. Let O be the owner of `<p>`. E1 if O is not in the closure of U or
   O = U. E2 if `<p>` is sealed in O.
2. O must have a file at `<p>` (the lower file). Else: override is E4,
   whiteout is E5. So a drop-in of another layer cannot be overridden or
   whited out.
3. Let the lower content be what the view of U shows at `<p>` without
   the contribution of U (§4.1). E6 if two unordered layers below U
   contribute to `<p>`. Refused if a layer below U whites out `<p>`: the
   view has no file to copy or hide.
4. **Override:** copy the lower content to `.layer/tree/<p>`. If `<p>` is
   a slot of O, the result is a slot fill with no record. Else add an
   `[[override]]` record with `from` = the source of the lower content
   and `base` = its blob ID.
5. **Whiteout:** add a `[[whiteout]]` record with the same `from` and
   `base`. A whiteout of a slot is allowed (§4.2: the whiteout row comes
   first).
6. The new contribution replaces an existing one of U at `<p>`: a whiteout
   deletes `.layer/tree/<p>` and its override record; an override deletes
   the whiteout record. A second override of the same path, or a second
   whiteout, is refused: edit the existing contribution instead.
7. A `contrib.toml` with no record left is deleted.

The override copies what the view shows, not the file of O (decision
2026-12-26). Example: core has `core/config.yaml` = A, platform overrides
it with B, and the view of product shows B. `layer override
core/config.yaml` in product copies B and writes `from = "platform"`,
`base = B`. A copy of A would drop the change of platform without a
warning. The staleness of the new record follows platform (§4.4).

Slot fills and drop-ins keep their rules: they have no record and are
never stale.

### 4.6 Remapped view (optional)

A live view or a per-layer clone of L can remap paths. This is a choice of
the client, not of the repo: `jj layer-add --remap` and
`layer josh-filter --remap`. The view (§4.3) does not change; only its
paths move:

1. A path in the own directory of L moves to the root: `<L>/<p>` shows
   at `<p>`. This includes `LAYER.toml` of L.
2. Each other layer X of the closure stays at its layer ID: `<X>/<p>`
   shows at `<X>/<p>`. Contributions show at their target path, so they
   follow the same rule.
3. A path in a nested layer of L that is in the closure follows rule 2,
   so it stays at its full layer ID (for example `platform/web/`, not
   `web/`).
4. The map must be a bijection. These cases are errors, not silent loss:
   - An own path of L that moves to the path of a layer X of rule 2, or
     inside it, or to a parent directory of it (for example
     `product/core/x` when `core` is in the closure).
   - A view path with no repo path, for example a new file in the real
     directory of L when that directory is under an included layer.
   - A closure that includes the root layer `.`: its files would share
     the root with the files of L. The remap is refused.
5. For L = `.`, the remap changes nothing.
6. Paths in commands of the client (override, whiteout, restore) are view
   paths. Records in `contrib.toml`, `LAYER.toml` entries and commits keep
   repo paths.
7. The root of the view (`.` at the top of the workspace) is the whole
   view: all layers of the closure, not the own directory of L. A command
   that takes view paths treats the root as no path (for example the log
   of the closure, or all contributions of L). A command that needs one
   file (override, whiteout) refuses the root. (Decided 2026-12-28.)

Rule 2 is the same as a model A Josh filter: `::core/` keeps `core/` at
`core/`. So a Josh clone made with `layer josh-filter --remap` and a
`jj layer-add --remap` workspace show the same paths.

## 5. Errors and warnings

| Code | Meaning |
|---|---|
| E1 | Contribution to a layer outside the closure, or to the own layer |
| E2 | Contribution to a sealed path |
| E3 | Override without a record in `contrib.toml` |
| E4 | New file in another layer outside a drop-in directory |
| E5 | Whiteout of a path that does not exist |
| E6 | Two contributions to one path from unordered layers |
| E7 | Unresolved conflict after `layer rebase` |
| E8 | Include cycle, unknown layer ID, bad `LAYER.toml` or bad `contrib.toml`. A `LAYER.toml` that does not parse (or is not UTF-8) makes its layer readable by nobody (§2 rule 9). Two or more different records for one path in a `contrib.toml` are E8 at that path; the view keeps the contribution, with no record (§4.1) |
| E9 | Commit changes a file that is not writable in this checkout (§3.3) |
| E10 | §8: push or pull request changes a protected path, and the pusher or author is not an owner |
| E11 | §2 rule 8: a public layer includes a secret layer |
| E12 | §8, S3: push changes a layer that the pusher may not read |
| W1 | Stale override or whiteout |
| W2 | §8 rule 11: a commit changes a secret layer and a public layer. All readers of the public layer can read its message, author and date. |

## 6. Commands (Phase 1 CLI)

| Command | Does |
|---|---|
| `layer check` | Validate all layer files and contributions. It takes no layer argument. Exit code 1 on any E code. |
| `layer view <layer> --out <dir>` | Write the resolved view to a directory (read-only export, for builds). |
| `layer checkout <layer>` | Set Git sparse-checkout to the closure of the layer and record the layer in `.git/layer`. |
| `layer switch <layer>` | In a Phase 1 sparse checkout: set sparse-checkout to the closure of the new layer and record it for the pre-commit hook. Refused (exit 2) if a changed or untracked file is owned by a layer outside the new closure: sparse-checkout would leave it behind. Refused in a Josh clone: a Josh clone shows one layer. |
| `layer status` | The current layer and the changes of the working tree (untracked files included) against HEAD, at view paths (in a remapped clone, §4.6: clone paths). Groups: own files of writable layers; contributions (override, whiteout, slot, drop-in: one line per target, also for a record change only); edits that the pre-commit hook refuses (E9: read-only, outside the closure, excluded by the Josh filter); stale contributions (W1) of the closure. The rules come from `--rev`, as in the hook; kinds and staleness from the working tree. It only reports (exit 0). |
| `layer diff [<rev> [<rev>]] [-- <path>...]` | `git diff` of the view (§4.3) of two revisions, at view paths. No revision: HEAD against the working tree (untracked files included). One: that revision against the working tree. An override shows as a change of its target, a whiteout as a delete. Takes `--stat`, `--name-status` and `--name-only`. Paths are view paths. File modes are not compared. |
| `layer override <path>` | Copy the lower content (what the view shows) into `.layer/tree/` of the current layer and add its record (§4.5). |
| `layer whiteout <path>` | Add a whiteout record for the lower content to the current layer (§4.5). |
| `layer rebase [<path>...] [--accept]` | 3-way merge each stale override (§4.4). With `--accept`, also refresh the record of each stale whiteout. The paths are targets or directories above them (default: all). Exit 1 if a stale contribution is left. If `contrib.toml` or an override file that the rebase changes differs from `--rev` (an uncommitted change), it stops before any write (exit 2). In a remapped clone (§4.6), the paths are clone paths. `jj layer-rebase` does the same in a live view. |
| `layer hook pre-commit` | Refuse a commit with E9. In a tree clone, with the writable layers of §3.5. Warn with W2 (§8 rule 11). |
| `layer hook post-checkout [<args>]` | Tree clone, from the post-checkout, post-merge and post-rewrite hooks: after HEAD moved, update the closures and the sparse checkout (§3.5). Nothing for a checkout of files (third argument 0), for the post-checkout hook while a rebase runs, or when the HEAD tree did not change. |
| `layer clone <url> <dir> [--no-fsmonitor]` | Make a tree clone (§3.5): `git clone --filter=blob:none --no-checkout -- <url>`, cone mode with the sparse index, the files at the top checked out, no layer directory. Installs the pre-commit, post-checkout, post-merge and post-rewrite hooks. Removes the directory on failure if it made it. |
| `layer enter [<path>]` | In a tree clone: enter the layer of the path (default: the current directory) and check out its closure (§3.5). The path need not exist on disk. Prints the layers that came in. `layer checkout` and `layer switch` are refused in a tree clone. |
| `layer leave [<path>]` | In a tree clone: undo `layer enter` of the layer of the path (§3.5). Prints the layers that went out. |
| `layer ls [<path>]` | In a tree clone: one `<state>\t<layer>` line for each layer at or below the path (default: the current directory). State: `entered`, `closure` or `out` (§3.5). |
| `layer setup <layer>` | Record the layer of a per-layer (Josh) clone and the directories its filter excludes, and install the pre-commit hook. No sparse-checkout. |
| `layer hook pre-receive` | Server side (§8). Refuse a push with new E1-E8, E11, or with E10 or E12. A new error in a layer that the pusher may not read does not refuse the push: it becomes a pending notify record (§8 rule 10). The full text of a redacted refusal goes to the notify log (§8 rule 12). Warn with W2 (§8 rule 11). |
| `layer hook ci --base <rev> --head <rev>` | CI (§8, rule 8). The same rules on the commits of a pull request (no S3). Reader names of the author come from `--author-readers` or `--readers-from-env`; without them the author reads no secret layer. Rule 10 applies; `--notify-out <file>` appends its records to a file. Exit 1 on any error that rule 10 does not accept. |
| `layer notify list [--layer L] [--all] [--kind broken\|refused]` | Server side (§8 rules 10, 12). Print the records of the notify log that are not acknowledged (`--all`: all records), one `id<TAB>time<TAB>ref<TAB>commit<TAB>code<TAB>layer<TAB>path<TAB>owners<TAB>message` line each. A record of a refused push (rule 12) adds `<TAB>refused`. Only records of layers at `--rev` that the names in `LAYER_READERS` may read show. `--kind` shows one kind only. |
| `layer hook post-receive` | Server side (§8 rule 10). Move the pending notify records of the ref updates that landed to the notify log, and run `layer.notifyHook`. Prints nothing, never fails. |
| `layer notify ack [--layer L] [--upto <id>]` | Server side (§8 rules 10, 12). Acknowledge the records that `list` shows (up to `<id>`), so that `list` does not show them again. Prints `layer<TAB>count` per layer. The same reader filter as `list`. |
| `layer notify health [--since <secs>]` | Server side (§8 rule 10). Report the notify step: `err`, `hook` and `pending` lines for a principal who may read every layer at `--rev`, `cap` lines for the readers of their layer. Error lines of the last `--since` seconds (default 86400; 0: all). Exit 1 if an `err` or `hook` line shows. |
| `layer acl <names> [--url <base>] [--ids]` | Print the model A Josh filter of each layer whose closure the names may read (§2 rule 8). With `--url`, print `<base><filter>.git`. A gate allows only these exact paths. With `--ids`, prefix each line with the layer ID and a tab (for audience mirrors, `docs/secret-layers.md` §8). |

## 7. Known limits of v0

1. A Phase-1 checkout shows each file at its real path (no remap, §4.6). Contributions are
   visible in a `layer view` export, not in the working tree. A live view
   with write-back needs Phase 2 (Josh) or Phase 3 (jj).
2. A sparse checkout hides files but does not protect them. Secret layers
   need server-side read control.
3. A Phase 1 checkout (`layer checkout`) uses non-cone sparse patterns to
   leave out nested layers. A tree clone uses cone mode (§3.5): it lists
   the sibling directories of a nested layer that is left out instead,
   with Git's sparse index. Git 2.56 does not support a directory on
   disk inside a sparse directory entry (`docs/scale.md`, "Tree clone",
   has a repro). So a tree clone makes no directory for a layer that is
   not checked out, and `layer leave` deletes a directory that keeps
   only ignored files. Do not make a file in a layer that is not
   entered: run `layer enter` first.
4. Two layers that change parts of one file: not supported. Use a drop-in
   directory instead.
5. Size of a tree clone. `git clone --filter=blob:none` leaves out blobs,
   but it still downloads every commit and every tree of all history.
   At about 1M files and a short history this is fine (30 MB of trees for
   1M files in one commit, `docs/scale.md`). The sparse index holds one
   entry per checked-out file and per directory outside the cone, not
   one per file of the repo. Tree data grows with
   history. Measured at 1M files and up to 100k synthetic commits
   (`docs/scale.md`, "Tree clone and history depth"): the clone grows by
   3.1 KB per commit (2.1 KB of trees, 23 new trees per commit), so
   `.git` = 33.8 MB + 3.08 KB × N. That is about 3.1 GB at 1M commits
   and 31 GB at 10M. Enter, `git status`, `git log` and the fetch and
   merge of one commit do not depend on history (0.01-0.4 s at 100k).
   Only the first clone grows (26 s at 100k over file://). The clone
   passes 5 GB at about 0.5-1.6M commits, by the number of directories
   that a commit touches. Past that point, and at Google size (billions
   of files, millions of commits), a server-side store is necessary:
   jj-server is the planned store, and plain Git users use per-layer
   Josh clones (PLAN.md §5, question 14).

## 8. Server enforcement (Phase 2b, built)

Status: built. `layer hook pre-receive`, `layer hook ci`, `layer hook
post-receive` and `layer notify` apply rules 1-12. Reason and test
results: `docs/josh.md` §8 (§8.5 for the pull request check),
`docs/secret-layers.md` §8 and §10. Tests: rules 1-8 in `tests/cli.rs`
(`pre_receive_*`, `ci_*`). Rule 9: `pre_receive_hidden_*`. Rule 10:
`pre_receive_accepts_a_push_that_breaks_only_a_hidden_layer`,
`notify_*`, e2e N1 and RV10. Rule 12: `refused_*`,
`ci_notify_out_logs_redacted_errors_as_the_hook_does`, e2e FG7b. The
`parity_*` tests show that rule 12 does not change the output of the
pusher. E2e N2 tests §2 rule 9 through the audience mirrors.

The server sees the pushed commits and, through the Git host, the pusher.
It does not see the pusher's view. So E9 (§3.3) is a client rule only: a
commit that is legal from one view can be illegal from another.

A server that receives a push of ref R from old tip O to new tip N:

1. **No new errors, per commit.** For each commit C that the push adds,
   each E1-E8 of `layer check` at C must also be at one of the parents of C
   (a root commit has no parent, so each of its errors is new). Errors are
   compared by code, layer and path. Warnings (W1, W2) do not refuse a
   push. Exception: a new error whose layer the pusher may not read does
   not refuse the push (rule 10). A `LAYER.toml` that stops parsing
   (§2 rule 9) is a new error also when a parent has another E8 on that
   file, and rule 10 never accepts it: the pull request check has no S3
   to catch it.
2. **Protected paths, on the net change.** Let B be O. If R is new, let B
   be the tip of the default branch, or the empty tree if there is none.
   Each path that differs between B and N is checked, whatever commits the
   push contains (root commits, merges and force pushes included).
3. A path is protected, read from the layers at B, when:
   - it is the `LAYER.toml` of a layer X: protected by X;
   - it is a `LAYER.toml` that is not at B: protected by the layer that
     owns that path at B (a new layer takes files from it);
   - it is under the `.layer/` directory of a layer X (its
     contributions): protected by X;
   - it is in a `sealed` entry of its owner X: protected by X.
   The same rules apply at N for each layer that is not at B.
4. The **owners** of X are the `owners` of X plus the `owners` of each
   layer whose directory contains X. A change to a path protected by X
   needs a pusher who is one of the owners of X. Else error **E10**. If the
   owners of X are empty, the change is refused.
5. Only the Git host gives the owner names of the pusher. If it gives
   none, the pusher owns nothing (fail closed).
6. Delete of the default branch is refused (E10). Other deletes are
   allowed.
7. Other own files need no owner on push: there are no per-layer push
   rights. Review by owners is a code-review rule, not a push rule.
8. **Pull request check (CI).** A host without a pre-receive hook runs
   the same rules on each pull request from base B (the target branch
   tip) to head H, as a required check:
   - Rule 1 applies to each commit of `B..H`.
   - Rule 2 uses the net change of the pull request: the paths that
     differ between each merge base of B and H and H (all paths of H if
     there is no merge base). A pull request that is behind B does not
     show the later changes of B as its own.
   - Rule 3 reads the layers, and rule 4 the owners, **at B only**. A
     commit in the pull request cannot make its author an owner: the
     owner change must land on B first, by an owner. A layer that is not
     at B is checked at H with its owners at H (rule 3, last line). Its
     new `LAYER.toml` still needs an owner at B of the layer that
     contains it (rule 3, second item).
   - The CI workflow gives the owner names of the pull request author
     (rule 5). If it gives none, the author owns nothing.
   - The check and its tool come from B, not from the pull request, and
     the check reads the pull request only as Git objects.
   - Rule 9 (S3) does not apply. The CI workflow can give the reader
     names of the author. If it gives none, the author reads no secret
     layer. Rule 10 applies with these names, and the last item of rule
     9 (redaction) applies to the output. Rule 12 applies to the notify
     file of the check, without the cap.
9. **Hidden layers keep their content (S3, built).** Only the Git host
   or the gate gives the reader names of the pusher (`LAYER_READERS`).
   If it gives none, the pusher reads no secret layer (fail closed). Let
   H be the directories of the layers at B and at N that the pusher may
   not read. Then:
   - Each pushed commit with one parent has the same subtree at each
     path of H as its parent. A root commit has the subtree of B.
   - A merge has the subtree of its parents where they agree. Where they
     differ, it has the subtree of the server's 3-way merge of two
     parents (`git merge-tree`), and that merge has no conflict under H.
     Else E12. The pusher cannot see or resolve a hidden conflict.
   - If the push is not a fast-forward from B, N has the subtree of B at
     each path of H. Else E12.
   - An error whose text names a layer of H shows only its code and
     "error in a hidden layer". E12 names no path.
10. **Breakage of a hidden layer (built, decision 2026-12-30).** A
    commit can add an error (rule 1) in a layer of H without a change
    under H, for example a delete of a file that only a hidden override
    uses. Then:
    - The error does not refuse the push. A refusal would tell the
      pusher that a hidden layer depends on the changed path.
    - The pusher sees nothing of it: no line, no code.
    - Each other error keeps rule 1. A push that also adds an error in
      a layer that the pusher may read is refused, and the output shows
      only that error. A pusher who may read the layer is refused.
    - A record names only a commit that landed on its ref. When the
      whole push is accepted, the pre-receive hook keeps one **pending**
      record per error, with the update (R, O, N) of its ref, in the file
      `layer-notify.pending` in the Git directory. Git can still refuse
      the ref update after this hook: another hook refuses, or a
      concurrent push moved R first. A commit that the push sends to more
      than one ref is checked once, but it gets a pending copy of each
      record for each ref update whose new commits hold it, with that
      ref: any one of these refs can land alone.
    - The post-receive hook (`layer hook post-receive`) gets the ref
      updates that landed. It moves the pending records of each such
      update (same R, O and N) to the **notify log**: the file
      `layer-notify.log` in the Git directory, one line per record (time,
      ref, commit, code, layer, path, owners of the layer at N, message).
      Each recorded commit is new in N, so it is on R. A record of an
      error that is already in the log (same commit, code, layer and
      path) is not written again: the copies of a commit sent to two
      refs that both land (the first ref in push order wins), two pushes
      of the same update, or a lost race whose commit lands later.
    - Git does not serve these files, so no fetch shows them. Each write
      holds an exclusive lock on the log, so concurrent pushes append
      whole lines. The pre-receive hook waits for the lock with no limit,
      as the log write of rule 10 always did: a pending record is never
      dropped. The post-receive hook waits at most 2 seconds, because
      the pusher waits for it; then the records stay pending for the
      sweep, with a line in `layer-notify.err`. The log is written before
      the pending file, so a crash leaves a pending record, never a lost
      one.
    - Each write survives a power loss before it counts. An append to
      the log or to the pending file is synced (fdatasync; `F_FULLFSYNC`
      on macOS) before the writer releases the lock, and the first
      create of either file also syncs the Git directory. The rewrite of
      the pending file writes a temp file, syncs it, renames it and then
      syncs the Git directory, still under the lock: the next pre-receive
      hook appends to the new file, and a lost rename would lose that
      append. A failed sync fails the step, so confirm keeps the pending
      records. Git's own ref update is as durable as Git's `core.fsync`
      setting makes it.
    - A line that a writer did not finish (a crash in a write) is no
      record, in the log and in the pending file. The next write first
      ends that line with a DEL character, so the line keeps its ID but
      never parses, and a new line never joins it. A line that is not
      UTF-8 is no record either. A torn copy of a record in the log does
      not count as logged, so its pending entry lands again.
    - Then the post-receive hook runs the command in the Git setting
      `layer.notifyHook`, if set, with the new lines on stdin. The push
      does not wait for the command, and its output goes nowhere. A
      helper process waits for it: an exit status other than 0, a signal
      or the timeout `layer.notifyHookTimeout` (seconds, default 600; 0:
      none) gives a line `notifyHook: <reason> (<n> records)` in
      `layer-notify.err`.
    - **Sweep.** The post-receive hook and `layer notify` also check
      each pending record older than 10 minutes. If N is on R (`git
      merge-base --is-ancestor N R`), the record moves to the log, and
      `layer-notify.err` gets a line: no post-receive hook ran for it (the
      hook is missing, or the server stopped between the ref update and
      the hook). Else, after 24 hours, the record is dropped: its push
      never landed. The file has no size limit: a limit would drop
      records.
    - The notify step never fails the push and prints nothing. Its
      errors go to `layer-notify.err` in the Git directory.
    - `layer notify health` reports the notify step. Only a principal
      who may read every layer at the current tip sees the lines of
      `layer-notify.err` (count, last time, last text; hook failures
      apart) and the count of pending records older than 10 minutes: the
      text can name any layer, and a count tells that a push broke a
      hidden layer. A reader of a layer sees the open cap windows of that
      layer (rule 12). For other principals the output is the same as
      for a healthy server. Exit 1 if an error or hook line shows.
    - `layer notify list` shows a record only to a principal who may
      read its layer at the current tip (`LAYER_READERS`; missing: no
      secret layer). For a layer the principal may not read, the output
      is the same as for no record. `layer notify ack` appends an
      acknowledgement to the log; the log is never rewritten.
    - A later commit whose parent has the same error adds no record. A
      commit that removes the error adds no record.
    - Decision (review of 2027-01-01, landed records): pending records
      in their own file, confirmed by post-receive. The log keeps its
      meaning (a line is a landed record), so `list`, `ack`, the record
      IDs and the records written before this change do not change.
      Rejected: pending lines in the log (an ack up to a later ID hides
      a record that is confirmed after it); a reachability filter in
      `list` (a later force push or ref delete hides records of commits
      that did land, and the hook already ran); a second check in
      post-receive (the new commits are then on refs, and the check runs
      twice); the `reference-transaction` hook (it also runs for local
      ref changes). The sweep covers a missing post-receive hook, and its
      note makes the gap visible. A missing post-receive hook delays the
      records by 10 minutes and the notify hook runs from the next
      `layer notify` or post-receive. Health shows only to a principal
      who reads all layers: it fails closed, and an operator runs it
      with the reader names of all teams.
    - Decision (review of 2027-01-01, no loss): the pre-receive write of
      pending records has no lock timeout and the pending file no size
      limit. A bounded wait or a limit drops the only notice to the
      owners, the same class of fault as a record of a commit that never
      landed. Rule 12 keeps its 2 second wait and its cap: a refused push
      can repeat, and a pusher must not stall the server with it. A
      commit sent to two refs has a pending copy per ref, and the
      dedup on confirm keeps one record.
    - Limits: a record waits for the next post-receive or `layer notify`
      when its post-receive did not get the lock. A held log lock holds
      the pushes that break a hidden layer, as before. A host that
      changes the ref names for post-receive (`proc-receive`, for
      example `refs/for/*`) confirms nothing; the sweep then decides.
      A principal who does not read every layer gets no health line for
      the error file, even when it is not empty.
11. **Commit messages across a secret layer (W2, decision 2026-12-30).**
    A commit that changes a secret layer and a layer that is not secret
    (or a path in no layer) gets a warning, never a refusal: all readers
    of the public layer can read its message, author and date. The
    pre-commit hook names the layers. The pre-receive hook warns only
    for a secret layer that the pusher may read, and names no layer.
    A merge changes the paths that differ from each parent; a root
    commit changes all its paths. The Git setting
    `layer.warnCrossSecret=false` turns the warning off (on the client
    for the pre-commit hook, on the server for the pre-receive hook).
12. **Log of redacted refusals (built, decision 2026-12-31).** The
    pre-receive hook refuses a push with an error that it redacts (rule
    9, last item) or with E12. The pusher's output does not change. The
    readers of the hidden layer must see what was refused and why. Then:
    - The server appends one record per redacted error to the notify
      log of rule 10 (same file, same lock), with the kind `refused`:
      `refused<TAB>time<TAB>ref<TAB>commit<TAB>code<TAB>layer<TAB>path<TAB>owners<TAB>message`,
      then one field for each other layer whose ID is in the text of the
      error (the root layer excluded). Control characters in a field
      become spaces.
    - Each redacted error (any code) gives its full text. For E10 on the
      net change (rule 2), the commit is N.
    - E12 gives one record per hidden directory that the commit does not
      keep. The layer and the path are that directory. The message gives
      the reason and the owner names of the pusher. For a merge, only the
      first directory that fails gives a record. For a push that is not
      a fast-forward, the commit is N.
    - The owners are the resolved owners of the layer at N, or at B if N
      does not have the layer.
    - `layer notify list` shows a `refused` record only to a principal
      who may read its layer at the current tip. Else the output is the
      same as for no record. A layer that is not at the current tip
      shows to nobody. The line ends with `<TAB>refused`; `--kind
      broken|refused` shows one kind.
    - The full text shows only to a principal who may also read each
      other layer in the record, at the current tip. Another reader of
      the layer sees the record as the pusher saw it: the code, an empty
      path and "error in a hidden layer". Reason: the pusher writes the
      paths, so a pusher could name a layer to hide a record from the
      readers of the layer. With the redacted form, each reader of a
      layer sees each of its records.
    - `layer notify ack` covers both kinds of a layer. It covers only
      records that its caller saw, in full or redacted.
    - The step runs after the last line of the hook output. It never
      fails or changes the refusal, and it prints nothing. It waits at
      most 2 seconds for the lock; then it drops the records. Its errors
      go to `layer-notify.err`. It does not run `layer.notifyHook`: a
      restricted pusher can repeat a refused push, and each try would
      send a message to the owners.
    - Decision (review of 2026-12-31): same file as rule 10, so record
      IDs keep one order and one lock serves both. A hook command for
      refusals can come later, with a rate limit.
    - **Cap.** The pusher is the pair of `LAYER_OWNERS` and
      `LAYER_READERS`. The window is the Git setting
      `layer.notifyCapSecs` (default 600, at most 86400; 0: no cap). In a
      window, the server drops a refused record when:
      - an earlier push of the same pusher logged a record with the same
        fields, the time and the commit excluded (an amend does not
        reset it); or
      - the same pusher already has `layer.notifyCapMax` records
        (default 100; 0: no limit) of that layer in the window.
      A record of the same push is never a repeat: one push keeps one
      record per error, up to the limit. A window starts at its first
      record and has a fixed end. When a window with drops ends, the
      next refused push or `layer notify list` or `ack` appends one
      summary record: the last dropped record, at the time of the
      summary, with `(N more refusals not logged from T1 to T2: <reason>)`
      at the end of the message. Per window, a pusher so adds at most
      one record per distinct text and one summary per text and layer,
      and at most `layer.notifyCapMax` records per layer.
    - The cap state is the file `layer-notify.cap` in the Git directory
      (Git does not serve it). The step reads and writes it under the
      lock of the log, and writes it after the log. A missing or bad
      state restarts the cap. The log append is synced before the lock
      goes, as in rule 10. The state is not synced: a crash can restart
      the cap, which logs more records, never fewer, and a sync would
      hold the lock longer during a storm of refused pushes. The state
      keeps at most 2000 entries; past
      that, a record with a new text is a drop. A clock that goes back
      ends the window. A bad setting gives the default and a line in
      `layer-notify.err`.
    - **CI.** `layer hook ci --notify-out <file>` appends a `refused`
      record for each error that its output shows redacted, with the
      same fields as the hook. The ref is the `--head` argument. For E10
      on the net change, the commit is the head. The output and the exit
      code do not change. The cap does not apply: the file belongs to
      the caller, and each run is one CI job. A write error of the file
      gives exit 2, as for rule 10 records. The file holds full text: do
      not show it to the author.
    - Decision (review of 2026-12-31, cap): a dedup alone has no bound,
      because the pusher chooses the ref and the paths, so a limit per
      pusher and layer is also necessary. The summary is a `refused`
      record, so `list`, the redaction and `ack` do not change. A fixed
      window: a sliding window hides a pusher who repeats forever. The
      ref and the message stay in the key, so each distinct refusal
      gets a record.
    - Limits: record IDs are line numbers: a gap shows that other
      records exist. A summary shows only when a window has ended, and
      only at the next refused push, `list` or `ack`. It keeps the text
      and commit of the last drop only. A reader who sees the record
      redacted (an extra layer) does not see the count. Pushers with the
      same owner and reader names share one cap, so one of them can use
      the limit of the others. A lost state file loses its counts.
