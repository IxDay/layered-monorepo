# Secret layers, 2026-12-26

Status: design plus prototype (§7.4: gate, conditional go; §8: mirror
per audience, go on the fixture; hardened and measured at 1M files in
§8.2, §8.7). Answers `PLAN.md` §5 question 3.

Question: can some layers be secret, so that a user who may not read them
gets no information from them, while the repo keeps one history and atomic
cross-layer commits?

Short answer:

- **Not inside one Git history that the user fetches.** A commit ID covers
  the full tree, so a user who has the real commits has, or can ask for,
  every object. A secret layer needs a server that gives the restricted
  user **other** commits (redacted) or **other** repos.
- **Recommended path (decided 2026-12-28):** a mirror per audience (§8).
  Each audience reads from its own bare repo that holds only its
  filtered histories. No josh-proxy serves reads, so a parser bug cannot
  leak a hidden object. It hides content and names. It costs one store
  per audience and a slower push: a push returns only when all mirrors
  have the commit. It leaks the messages, authors and dates of
  cross-layer commits (accepted 2026-12-30, §7.1), and it has new
  commit IDs.
- **Alternative:** a gate in front of josh-proxy that serves each user
  only an allowlist of exact layer filters, plus a pre-receive rule that a
  restricted push keeps hidden content (§7). It reuses Phase 2b. It has
  the same leaks, and a bug in its request parsing leaks everything
  (§8.5).
- **Not recommended:** encrypted blobs (names, sizes and diffs leak; no
  merge, so model B rebase fails), and plain sparse checkout (hides
  nothing, spec §7.2).
- **Fallback:** a separate private repo on top of the public one, when the
  gate fails the go/no-go in §7.

Sources: tags in brackets, list in §11. Repo facts come from
`docs/josh.md`, `docs/jj.md` and `spec/layers.md`.

## 1. Threat model

### 1.1 Actors

| Actor | Trust |
|---|---|
| Reader of S | May read layer S. Same rights as today. |
| Restricted user | May read and write the public layers in its allowlist. Must not learn S. May run any Git client and craft any request or push. |
| Server operator | Trusted. Holds the full repo (host, josh-proxy cache, CI). |
| CI | Trusted. Sees the whole tree (`PLAN.md` §3.6). Its logs and artifacts are a separate leak path, out of scope here. |

### 1.2 What must not leak

For a restricted user and a secret layer S:

| Item | Must hide? | Note |
|---|---|---|
| File content in S | Yes | The minimum meaning of "secret". |
| File and directory names in S | Yes, by default | Names often tell the project. A policy can relax this. |
| Size of S, number of files | Should | Pack sizes and object counts leak it. |
| Commits that touch only S | Should | Their existence, time and author show activity. |
| Messages of commits that touch S and public layers | Policy | A cross-layer commit is one commit (`PLAN.md` §3.1). Its message is one text. |
| The existence of S | Policy | Its layer ID can show in public files (OWNERS, build files, docs). |
| Error messages of the server | Yes | A hook message must not name a hidden path (§6.3). |

### 1.3 What "secret" cannot mean in one history

A Git commit ID is a hash of the commit object, which names the root tree
by ID. The tree names its entries and their IDs, recursively. So:

1. A user who has commit C of the monorepo can prove what each subtree ID
   is. If the user does not get the subtree of S, the user still sees its
   ID, its name and the fact that it changed.
2. A server that sends a commit without some objects (partial clone,
   `--filter=blob:none`) still sends the trees. The client asks for missing
   objects by ID later [git-partial-clone]. Git says that the fetch and
   push protocols "are not designed to prevent one side from stealing
   data", and that private data belongs in another repository
   [gitnamespaces]. `uploadpack.allowTipSHA1InWant` and
   `allowReachableSHA1InWant` carry the same warning [git-uploadpack].
3. So, with real commit IDs, the best case is "content hidden, names and
   change times visible". To hide names, the user must get **synthetic
   commits**: other IDs, other trees. Then signatures, CI statuses and
   commit links of the monorepo do not apply to the user's commits.

Consequence: each option below either rewrites commits for the restricted
user (a, c), splits the history (b), or keeps real commits and accepts
leaks (d, and the jj variant of c).

## 2. Option a: josh-proxy with an allowlist of filters

### 2.1 How it works

```
user ──HTTPS──> gate ──> josh-proxy ──service credential──> monorepo host
                 │                                              │
            user → allowed filters                    pre-receive (§6.3)
```

1. josh-proxy serves a filtered clone for each URL filter (Phase 2b,
   `docs/josh.md` §7). A model A layer filter selects the closure and
   excludes nested layers that are not in it. A filtered history has only
   the commits that change the filtered tree (`docs/josh.md`, A1).
2. Josh has **no ACL**. Two community ACL pull requests were closed
   without merge [josh-pr-493] [josh-pr-561]. A maintainer said that a URL
   check belongs in a reverse proxy, that it is hard to apply to the
   GraphQL API, and that a user can add paths with workspace filters
   [josh-pr-493]. josh-proxy 26.8.28 has `--require-auth` and
   `--filter-prefix`, no ACL flag (`josh-proxy --help`).
3. josh-proxy passes the user's credentials to the upstream host
   [josh-proxy]. So today a user who can use the proxy can also read the
   full upstream repo. The gate must change this: users get **no** read
   access on the upstream repo; the gate checks the user and calls
   josh-proxy with a service credential.
4. The gate accepts a request only when its filter is **byte-equal** to an
   entry of the user's allowlist. The allowlist is the output of
   `layer josh-filter <L>` for each layer L whose closure has only layers
   that the user may read. It refuses all other paths, including the full
   repo URL (no filter) and the `/~/` endpoints (GraphQL, UI).
5. Why exact match, not a prefix: Josh filters are a language. A message
   template can insert the original commit ID (`{@}`) and file content
   (`{/path}`); `:rev(...)` and stored filters read other commits and
   files [josh-filters]. Some of these may see beyond a prefix filter. An
   exact allowlist removes the language from the attack surface.
6. Pushes go the same way. The gate passes the pusher's identity to the
   hook (`LAYER_OWNERS` today, plus the readable layers, §6.3).

### 2.2 What leaks

| Item | Leaks? |
|---|---|
| Content and names of S | No, if the filter excludes S and §7 G6 passes. |
| Commits that touch only S | No: Josh drops them from the filtered history. |
| Cross-layer commits (S + public) | Message, author, committer, dates, and the public part of the change. |
| Size of S | No direct leak. Timing of josh-proxy (cache work) is a weak side channel. |
| Existence of S | Only through public files that name it. |
| Hidden objects by ID | **Yes, unless the gate checks wants** (§7.4, G6). josh-proxy keeps all upstream objects in its local repo (`--local`) and serves any of them to a `want <id>`. The precondition is a known object ID; filtered trees do not show hidden IDs. Delta bases (`have`) are not tested. |

### 2.3 Cost

- A new component: the gate (a small HTTP reverse proxy with auth). Josh
  itself is unchanged.
- The upstream repo must not be readable by restricted users. On a hosted
  Git service this means a separate org or repo permission for the
  monorepo, and all daily access through the gate.
- Synthetic IDs: a restricted clone has other commit IDs than the
  monorepo. Links, signatures and CI statuses need a map. Josh rewrites
  each commit, so a signature on the monorepo commit does not cover it.
- Scale: the same as Phase 2b (`docs/josh.md` §7.3). One filter per
  layer, so the josh-proxy cache does not grow with the number of users.

### 2.4 Prior art

Josh workspaces and filters [josh-filters]. Perforce protections give a
per-path `list`/`read` level, and `p4 describe` lists only files with at
least `list` access [p4-protect]. Perforce still shows other metadata to
users with `list` access, and a description of a restricted changelist
shows as "no permission" [p4-describe]. That is the same leak class as
the cross-layer message here.

## 3. Option b: a separate repo per secret layer

### 3.1 How it works

Two variants:

1. **Secret repo glued in.** The public monorepo has a gitlink (submodule)
   at the path of S. Readers of S init the submodule. Git names access
   control as a reason for submodules [gitsubmodules].
2. **Private overlay repo.** The private repo is on top: it pins a commit
   of the public monorepo (gitlink or Copybara import) and adds the
   secret layers. Copybara keeps a confidential and a public repo in sync,
   with one repo as the source of truth [copybara].

### 3.2 What leaks

Variant 1: the gitlink path and its commit ID in public history, and each
bump time. Variant 2: nothing in the public repo. The private repo is
plain Git, so all its readers see all of it.

### 3.3 What it breaks

| Feature | Effect |
|---|---|
| Atomic cross-layer commit (S + public) | Gone. Two commits in two repos, plus a gitlink bump. A change can land half. |
| One history | Two histories. `jj layer-log` and `layer rebase` need two repos. |
| `layer` reads Git objects of one repo | Needs gitlink resolution: the closure and the view cross a repo boundary. |
| Model B, S overrides a public file | Works in variant 2: the override record names a blob of the pinned public commit. Staleness follows the pin, so a public change shows as W1 only after a bump. |
| Model B, a public layer overrides a file of S | Impossible (§6.1 rule R1 forbids it anyway). |
| Pre-receive (spec §8) | Each repo checks itself. No hook sees the whole tree at one commit. |

### 3.4 Cost

Low for the server (no new component). High for users: two repos, pin
bumps, split reviews. CI must test pairs of commits.

## 4. Option c: server-side redaction with synthetic commits

### 4.1 How it works

The server keeps the full history. For each audience (a set of readable
layers) it builds a redacted history: the same commits with hidden
subtrees removed, so new IDs. Option a is one way to build it (Josh does
this on request). Others: a mirror per audience (for example a josh-proxy
instance with `--filter-prefix :exclude[::<S>/]`), or a host that does it
natively.

The other form keeps real IDs and refuses reads per path:

- Piper has file-level ACLs. Most of the repo is open; "key config and
  business-critical code" can be restricted. Reads are logged
  (`research/google/README.md` §2.1). Piper has numbered changes, not tree
  hashes, so a path ACL does not fight with IDs.
- jj supports this shape. A backend can refuse a read, and jj shows the
  value as "access denied" in diffs and `absorb`. jj-lib ships
  `SecretBackend`, a test backend that refuses to read paths with
  "secret" in the name [jj-secret-backend].
- Gerrit has read rights per ref, not per path [gerrit-acl].

### 4.2 Effect on hashes, signatures and pushes

| Form | Hashes | Signatures | Push from a restricted user |
|---|---|---|---|
| Synthetic commits (a, mirror) | New IDs per audience | Monorepo signatures do not apply; the server can sign the redacted commits | Server must map back: put the hidden subtrees of the real parent into the pushed commit. Josh does this (unapply). A mirror needs its own map. |
| Real IDs, refused reads (Piper, jj backend) | Same IDs for all | Valid | The client keeps hidden tree IDs and writes them back unchanged. Names and change times of hidden files leak, unless the backend also hides tree entries, which breaks the hash check of the client. |

### 4.3 Cost

Synthetic mirrors: one rewrite per audience, and a map for each. Real IDs:
a custom server and a custom client backend. This is Phase 4 work
(`PLAN.md` §4), not Phase 2.

## 5. Option d: encrypted blobs in one history

### 5.1 How it works

git-crypt style: a clean/smudge filter encrypts the files of S on commit.
Readers with the key see plain text; others see ciphertext.

### 5.2 Why it fails here

| Problem | Source |
|---|---|
| File names, commit messages, symlink targets and gitlinks are not encrypted. | [git-crypt] |
| Change times, file length and file equality leak. | [git-crypt] |
| Each change stores the full file; no delta. | [git-crypt] |
| No text diff or 3-way merge on ciphertext. Model B rebase (spec §4.4) treats it as binary: each stale override of S is a conflict. | spec §4.4, [git-crypt] |
| The server cannot read `LAYER.toml` of S, so `layer check` and the pre-receive (spec §8) cannot validate S. | spec §8 |
| A removed reader keeps the old key. Old ciphertext stays in history. Revocation needs a new key and does not cover the past. | follows from one history |

Use it only for a few config secrets, not for a layer.

## 6. Fit with model A and model B

### 6.1 New rules (proposed spec text)

| Rule | Text | Why |
|---|---|---|
| R1 | A layer that is not secret must not include a secret layer (new error, E11). | Its closure would contain S, so its view is not complete for a restricted user, and its filter would select S. Same idea as Bazel visibility (`PLAN.md` §3.5). |
| R2 | A secret layer marks itself with `readers = ["@team", ...]` in its `LAYER.toml`. No `readers` = public. A nested layer of S is secret with at least the readers of S. | The layer spec stays a file in the tree (`PLAN.md` §3.2). `readers` and `owners` are separate, as in Piper (`research/google/README.md` §2.1). |
| R3 | `readers` is a protected path (spec §8 rule 3 already protects `LAYER.toml`). | A restricted user must not add itself. |
| R4 | A secret layer should not be under the directory of a public layer, and its layer ID should not tell its topic. | A model A filter of the public layer excludes the nested dir, but the parent's own files (build files, docs) can name it. |
| R5 | A layer whose `LAYER.toml` does not parse (E8, also a byte that is not UTF-8) is read by nobody, nor a layer below it (spec §2 rule 9, decided 2027-01-01). | Its `readers` are not known. A default config with no `readers` made one stray byte turn a secret layer public to every audience. |

With R1, the existing model A filter of every public layer already
excludes all secret layers: the closure has none, and nested layers that
are not in the closure are excluded (`docs/josh.md` §8.3). So option a
needs no new filter code.

### 6.2 Model B cases

| Case | Allowed? | What happens |
|---|---|---|
| Public layer P overrides a file of secret S | No | P would need S in its closure (spec §4.2, E1). R1 forbids that. |
| Secret S overrides, fills a slot of, or adds a drop-in to public P | Yes | The contribution is an own file of S (`S/.layer/tree/...`, spec §4.1), so it is secret. Public views do not apply it: only views of layers above S do, and they are secret by R1. |
| `sealed` path of P | Same as today | The server sees all, so E2 works. |
| P changes a file that S overrides | Allowed | S becomes stale (W1). The author of P cannot see it. CI with full access must report W1 to the owners of S. |
| P deletes a file that S overrides | Yes (decided 2026-12-30, §9 question 2) | The override of S becomes E4 at the new commit. The push is accepted, and the owners of S get a record in the notify log (spec §8 rule 10, `layer notify list`). The pusher sees nothing of it. |
| Drop-in name clash (E6) between S and a public layer Q | Only in views above both, which are secret | The error is about S; report it with redaction (§6.3). |

### 6.3 Push-back from a restricted client

The pre-receive (spec §8) gets new duties. Let H be the set of paths of
the layers the pusher may not read, at the old tip and at the new tip.

1. **S3, hidden content kept, per commit.** For each new commit C, the
   subtree of each hidden layer must be equal to that subtree in one of the
   parents of C. For a merge whose parents differ in H, it must equal the
   server's own 3-way merge of H (`git merge-tree`); else refuse. Reason:
   Josh builds the monorepo commit from the pushed filtered commit and the
   hidden subtrees of one parent. A merge can so drop the hidden changes of
   the other parent without an error. The pusher cannot resolve a hidden
   conflict, so a conflict in H refuses the push.
2. **S3, net change.** Each path in H must be the same at the old and the
   new tip, unless a commit of the push took it from a parent (rule 1).
   This covers root commits and force pushes, as spec §8 S2 does.
3. **Redacted messages.** An error at a path in H prints "error in a
   hidden layer" with the error code, and no path, layer ID or message.
   The full text goes to the server log and to the owners of the layer:
   for a hidden S1 error, the notify log (`layer notify list`, spec §8
   rule 10). For a refusal that the pusher sees redacted (any code,
   E12 included), the same log with the kind `refused` (built: spec §8
   rule 12, `layer notify list --kind refused`; a cap per pusher drops
   repeats and counts them in a summary record; `layer hook ci
   --notify-out` writes the same records). Only a reader of the layer
   sees the record. The full text needs a reader of each other
   layer that the text names; other readers of the layer see it
   redacted.
4. **No new errors (S1).** A public change can make a hidden layer fail
   (case "P deletes a file that S overrides"). Decided 2026-12-30
   (§9 question 2): accept the push, and notify the owners of the
   hidden layer (built: spec §8 rule 10). The record goes to the log
   only when the ref update lands: the pre-receive hook keeps it pending,
   and `layer hook post-receive` confirms it. `layer notify health` shows
   the failures of the notify step. Reason: a refusal, even with a redacted
   message (rule 3), tells the pusher that a hidden layer depends on
   the path. W1 already accepts "P changes a file that S overrides".
5. **Identity.** The gate gives the hook the pusher's readable layers, as
   it gives `LAYER_OWNERS` today. Missing = reads nothing (fail closed).

Josh already protects excluded paths on push: a reverse filter uses the
same path set as the forward one, "so a push cannot change which paths the
selector protects" [josh-filters], and a push into an excluded path is
dropped (`docs/josh.md` §7.2, P7). S3 is the server check that does not
depend on Josh: a direct push to the host, a bug in the proxy, or a
crafted merge.

### 6.4 Summary per option

| | a: Josh + gate | b: separate repo | c: redaction (real IDs, jj/Piper) | d: encryption |
|---|---|---|---|---|
| Hides content | Yes | Yes | Yes | Yes |
| Hides names | Yes | Yes (variant 2) | No | No |
| Atomic cross-layer commit | Yes | No | Yes | Yes |
| Model A | Yes, with R1 | Yes, per repo | Yes | Yes |
| Model B, S over public | Yes | Yes, via pin | Yes | Conflicts on rebase |
| Plain Git client | Yes | Yes | No (custom backend) | Yes, with key setup |
| Same commit IDs for all | No | n/a | Yes | Yes |
| New component | Gate | None | Server + backend | None |
| Phase | 2 | any | 4 | none |

## 7. Recommendation

### 7.1 Decision

1. Adopt R1-R4 (§6.1) now. They cost little and keep all options open.
2. Build the mirror per audience (§8), and S3 in the pre-receive.
   Decided 2026-12-28, after the prototypes of both (§8.5). The first
   plan was option a, a gate with an exact-filter allowlist in front of
   josh-proxy. The gate stays documented as the alternative (§7.3-7.4).
3. Accept the cross-layer message leak, with a rule: a commit that touches
   a secret layer and a public layer must have a message that is fine for
   all readers. Decided 2026-12-30 (§9 question 3), with a pre-commit
   and pre-receive warning (W2, spec §8 rule 11). The author and the date of
   such a commit leak too.
4. Keep option b (variant 2) as the fallback if §7.3 says no-go.
5. Revisit option c (real IDs) only with Phase 4, if a custom server is
   built.

### 7.2 Phases

| Phase | Work | Output |
|---|---|---|
| S0 | Spec text: `readers`, R1 (E11), R3; `layer check` reports E11. | Spec §2 and §5 update, tests in `tests/model.rs`. |
| S1 | Prototype gate (§7.3). | `examples/josh-gate.rs`, cases in `scripts/josh-proxy-e2e.nu`. |
| S2 | Pre-receive S3 with redacted messages. | `layer hook pre-receive`, `pre_receive_hidden_*` tests in `tests/cli.rs`. |
| S3 | Hosted setup notes: upstream repo closed to users, service credential, audit log of gate requests. | Section in `docs/josh.md`. |

### 7.3 Prototype step (next in this repo)

Build S0 for one fixture layer and S1:

1. Fixture: add a secret layer `vault/` with `readers = ["@vault-team"]`,
   which includes `core` and overrides one file of `core`.
2. `layer acl <user-readers>`: print the allowlist, one
   `layer josh-filter` URL per layer whose closure is readable. Pure Rust,
   tested in `tests/cli.rs`.
3. `examples/josh-gate.rs`: a small HTTP proxy on 127.0.0.1 (the same
   style as `examples/git-http.rs`). It reads a user from a test header or
   Basic auth, maps it to readers, forwards only allowlisted filter URLs to
   josh-proxy, and returns 403 for all else. No real auth: a test tool.
4. New cases in `scripts/josh-proxy-e2e.nu`, run through the gate.

Go/no-go criteria:

| ID | Test | Go if |
|---|---|---|
| G1 | Restricted user clones `platform` through the gate. | Works. No blob, tree or path of `vault/` in the clone (`git cat-file --batch-all-objects --batch-check`, compared with the object IDs under `vault/` in the monorepo). |
| G2 | Restricted user asks for `:/vault`, the full repo URL, a hand-made filter that selects `vault/`, a `{@}` message filter, and `/~/graphql`. | Each gets 403. |
| G3 | Restricted user pushes a change to `platform`. | Lands. The `vault/` subtree at the new tip equals the old one. |
| G4 | A push that changes or drops `vault/` content, made with the restricted identity (crafted commit sent to the upstream with the hook environment of a restricted user). | Refused. The message names no path under `vault/`. (Needs S2; until then, record the result.) |
| G5 | Reader makes one commit over `vault/` and `platform/`. | The restricted clone shows the commit with the `platform` part and the full message. Recorded as the known leak, not a failure. |
| G6 | Restricted user sends `want <id>` for a blob and a tree of `vault/` (IDs taken from the monorepo), with and without a matching `have`, through the gate. | No object of `vault/` comes back. |
| G7 | Incremental fetch with enough haves that Git gzips the request, through the gate with the want check. Crafted gzip requests. | The fetch works. A gzip `want` of a hidden object gets 403; a body that decodes above the limit gets 413. |

No-go: G1, G2 or G6 fails and the gate cannot fix it without changes to
josh-proxy. Then use option b (variant 2) for secret layers, and keep Josh
for public layers only.

### 7.4 Prototype results (2026-12-26)

**Verdict: conditional go.** G1-G5 pass. G6 fails with a gate that only
checks the URL. The gate fixes G6 when it also checks each `want` against
the ref advertisement of the same URL (`josh-gate --check-wants`). No
change to josh-proxy is needed. G7 (gzip request bodies) passes with
`--check-wants`. The conditions are in "Open issues" below.

What was built:

| Part | Where |
|---|---|
| `readers` in `LAYER.toml`; rule 8 and E11 | spec §2, §5; `src/model.rs`; `tests/model.rs` (`e11_*`, `nested_layer_of_a_secret_layer_is_secret`, `readable_layers_need_a_readable_closure`) |
| Fixture layer `vault/` (`readers = ["@vault-team"]`, includes `core`, overrides `core/legacy.txt`) | `fixtures/build.nu`, `fixtures/expected/views/vault.tsv` |
| `layer acl <names> [--url <base>]` | `src/main.rs`; `tests/cli.rs` (`acl_lists_filters_of_readable_closures`, `acl_finds_layer_files_at_any_depth_only`, `check_reports_public_layer_that_includes_secret_layer`) |
| Pre-receive S3 (E12), redacted messages, `LAYER_READERS` | spec §8 rule 9; `src/main.rs` (`Hidden`); `tests/cli.rs` (`pre_receive_hidden_*`, `pre_receive_public_push_keeps_hidden_layers`) |
| Gate | `examples/josh-gate.rs`: std only, like `examples/git-http.rs`. Principal from Basic auth or `X-Layer-User`; allowlist file per principal from `layer acl`; exact path match after one percent-decode; only `info/refs`, `git-upload-pack`, `git-receive-pack`; client credentials dropped; each decision logged. With `--check-wants`: decodes a gzip request body (`zlib-rs`, already in `Cargo.lock` through gitoxide; a dev-dependency for the example only), at most 8 MiB decoded, else 413; forwards the original body. |
| Cases G1-G7 | `scripts/josh-proxy-e2e.nu` (`gate-cases`, `g7`) |

Setup: josh-proxy 26.8.28 (mise), Git 2.56.1, the fixture behind
`examples/git-http.rs`. alice: allowlist of `layer acl ""` (4 public
layers). bob: `layer acl "bob,@vault-team"` (adds `vault`). The upstream
hook runs without `LAYER_READERS`, so a push through Josh is a restricted
push. To repeat:

```sh
cargo build --release -p layer --bins --examples
nu scripts/josh-proxy-e2e.nu .work.noindex/gate-e2e --port 8831 --bin target/release
```

| ID | Result | Evidence (one run) |
|---|---|---|
| G1 | PASS | alice clones `platform` through the gate with Basic auth (the first request gets 401, Git retries with the user). The clone has 31 objects: 0 of the 8 objects of `vault/` in the monorepo history, 0 monorepo commit IDs, 0 `vault/` paths in `git log --all --name-only`. |
| G2 | PASS | 403 for: `:/vault`; the exact `vault` filter of bob; the full repo; `:[::core/,::vault/]`; the `platform` filter plus `,::vault/`; the `platform` filter plus `:"{@}"`; a double-encoded path (`%253A`); dumb HTTP `/HEAD`; `POST /~/graphql/mono.git`; `/~/ui/`. Controls: alice on `platform` and bob on `vault` get 200; no principal gets 401. |
| G3 | PASS | alice pushes a `platform` change through the gate. Monorepo commit `platform: via gate` changes only `platform/server.txt`. `main:vault` is the same tree before and after. |
| G4 | PASS | A commit that changes `vault/keys.txt` and a `platform` file, pushed to the upstream with the restricted hook environment: refused. Output (tabs shown as spaces): `E12    push changes a layer the pusher may not read  (449aed6976ed in refs/heads/main)`. No `vault` in the output. Also: alice adds `vault/new.txt` in her `platform` clone with `--no-verify` and pushes through the gate. josh-proxy drops the file (`REWRITE`, exit 0, as P7 in `docs/josh.md` §7.2); the monorepo has no `vault/new.txt` and the same `vault` tree. |
| G5 | PASS, known leak | A reader commits `vault/keys.txt` and `platform/server.txt` in one commit, message `reader: rotate vault keys, bump server`. alice fetches: she sees the full message and author, and only `platform/server.txt`. |
| G6 | **FAIL** | URL check only. alice sends `git fetch <url> <id>` through the gate for the blob of `vault/keys.txt`, the tree of `vault/`, and the monorepo commit, with protocol v2 and v0, from her clone (with haves) and from an empty repo (no haves). **All 12 fetches get the object** (exit 0). The monorepo commit brings the full tree, `vault/` included. |
| G6, josh config | FAIL | josh-proxy writes `uploadpack.allowAnySHA1InWant`, `allowReachableSHA1InWant` and `allowTipSHA1InWant` = `true` into its `mirror` and `overlay` repos. With all three set to `false` (josh-proxy keeps the change while it runs): the commit want gets `not our ref`, but the blob and tree wants still get the object (8 of 12 fetches). |
| G6, `--check-wants` | PASS | The gate reads the `want` lines of the `git-upload-pack` request and fetches the ref advertisement of the same URL from josh-proxy. A want that is not an advertised tip gets 403. All 12 fetches fail (`HTTP 403`), no object arrives. A normal clone through this gate works. |
| G7 | PASS | Incremental fetch with a gzip body through `--check-wants`. alice pushes 50 `platform` commits. A second clone makes 60 local commits on a branch that it does not push. alice pushes 50 more commits. The second clone runs `git fetch`: exit 0, `origin/main` is the server tip. Gate log: `-> forward (gzip 966 -> 1791 bytes, 1 wants, 32 haves)`. Crafted gzip bodies: `want <tip>` gets 200; `want` of the `vault/` blob, the `vault/` tree and the monorepo commit each get 403; 9 MB decoded gets 413; `Content-Encoding: deflate` gets 403. |

josh-proxy 26.8.28 speaks only protocol v0 over HTTP. It answers a
`Git-Protocol: version=2` request with a v0 advertisement, and Git falls
back to v0. So the "proto 2" fetches of G6 ran as v0. The crafted
requests of G7 use v0.

Why G6 fails: Josh serves a filtered repo from a local repo that holds
every upstream object. The URL check limits the refs, not the objects. So
the only safe layer is a check of the object IDs that a client may ask
for. A ref tip check is enough for a plain clone or fetch, because Git
wants only tips.

Open issues (the conditions of the go):

1. **gzip request bodies: fixed (G7).** Git compresses a
   `git-upload-pack` request between 1 KiB and `http.postBuffer`. The
   gate decodes gzip and checks the wants. It refuses a body above 8 MiB
   decoded with 413 (zip-bomb guard), and any other encoding with 403. A
   request above `http.postBuffer` comes as a plain chunked body; the
   gate reads it in full and has no size limit for it yet.
2. **`have` lines: not checked, by decision.** Evidence from G7 (one
   `want <tip>` and one `have`, no gzip):

   | have | First response line | Response bytes |
   |---|---|---|
   | none | `NAK` | 31810 |
   | unknown ID | `NAK` | 31810 |
   | hidden: monorepo commit | `ACK <id>` | 31851 |
   | hidden: `vault/keys.txt` blob | `ACK <id>` | 31851 |
   | hidden: monorepo `platform/` tree | `ACK <id>` | 31418 |
   | public: parent of the tip | `ACK <id>` | 470 |

   So a client that knows a hidden ID learns that the object exists (ACK
   instead of NAK). With a hidden tree, it also learns which public
   objects that tree shares (the pack is 392 bytes smaller). It gets no
   byte of a hidden object. It cannot get a hidden ID from the gate (G1:
   0 monorepo IDs).

   Why the gate does not refuse a have that is not in the filtered
   history: a normal client sends haves for its local commits, which the
   server does not have. In G7 the second clone has 60 local commits, and
   most of the 32 haves of the gzip request are their IDs. A refusal
   breaks that fetch. A correct check must tell "hidden" from "unknown".
   That needs the set of object IDs of the filtered history in the gate:
   a mirror per filter URL, updated with one fetch from josh-proxy before
   each `git-upload-pack` request. The gate would then drop (not refuse)
   the other haves and rewrite the body. That is a second copy of each
   filtered repo, one more round trip per request, and body rewriting.
   It is not cheap, and it fixes only an existence oracle for IDs that
   the client must already know. The per-audience mirror of item 4
   removes the oracle too. Decision: keep the haves as they are, and
   record the oracle as a known leak.
3. **`want-ref`** (protocol v2) is refused. A Git client uses it only with
   special settings.
4. **Defense in depth.** josh-proxy still holds every object. A bug in the
   gate parser is a full leak. A per-audience mirror that holds only the
   filtered objects removes this class, at the cost of one mirror per
   audience (§4.1). Prototype and results: §8.
5. **Push identity.** The prototype sets `LAYER_READERS` in the upstream
   environment for all pushes (as `LAYER_OWNERS`). A real host must set
   it per pusher; josh-proxy forwards the user's credentials, but the
   gate drops them. The gate must pass the identity in another way, for
   example a signed header that the host maps (§2.1 step 6). The reader
   push in G5 is a local push with `LAYER_READERS=@vault-team`. The
   mirror per audience (§8) sets the identity on the server (G4'a).
6. **S3 limits.** A non-fast-forward push (and a new branch from an old
   commit, as for S2 in `docs/josh.md` §8.2) by a restricted user is
   refused when a hidden layer changed since. An octopus merge whose
   parents differ in a hidden layer is refused. A new S1 error in a
   hidden layer is accepted and goes to the notify log (spec §8 rule
   10). The full text of a redacted refusal (E10, E12 and the other
   redacted errors) goes to the notify log as a `refused` record
   (2026-12-31, spec §8 rule 12, §6.3 rule 3). The pusher's output does
   not change.
7. **Cost of `--check-wants`.** Each fetch makes one extra advertisement
   request to josh-proxy. Not measured on the large repos.
8. Not tested: the `jj-layer` crate tests with the new fixture layer
   (the crate was not built in this step).

## 8. Mirror per audience

### 8.1 Why

The gate of §7.4 works, but three problems stay:

1. josh-proxy holds every object of the monorepo. Only the parser of the
   gate stands between a request and a hidden object. A parser bug is a
   full leak (§7.4 issue 4). The `have` oracle stays (issue 2).
2. The gate drops the user's credentials, so the host does not know the
   pusher. The identity needs a new channel (issue 5).
3. josh-proxy 26.8.28 fails after about 16 pushes per process: josh-core
   opens its overlay repo once with 32 gix pack slots, and each push adds
   one or two packs (`docs/josh.md` §9, "josh-proxy limit: 32 pack files
   per process", on branch `test/josh-proxy-repro`). A deployment must
   restart the proxy often. Update: josh-proxy 26.12.4 fixes this limit
   (`docs/josh.md` §9.5). A long-lived proxy must run with `--gc` and
   background housekeeping. Problems 1 and 2 stay.

A mirror per audience removes the first two problems by construction, and
it has no long-running josh process.

### 8.2 Design

Terms:

| Term | Meaning |
|---|---|
| Audience | A set of principals with the same allowlist (`layer acl <readers>`). The fixture has two: `public` (readers `""`, 4 layers) and `vault` (readers `@vault-team`, 5 layers). The count grows with distinct reader sets, not with users. |
| Mirrored branches | The upstream branches that the mirrors carry: config `branches` in `config.nuon` (`build --branches`), default `main` and `release/*`. A pattern ends in `*`. |
| Builder | One trusted bare repo per upstream. It holds a copy of the mirrored branches and the josh cache. For each layer that some audience may read, and each mirrored branch, it makes `refs/filtered/<layer>/heads/<branch>` with `josh-filter <filter> refs/heads/<branch>`. One filtered history per layer and branch, shared by all audiences. Never served. |
| Audience mirror | One bare repo per audience. One ref per allowed layer and mirrored branch: `refs/heads/layer/<layer id>/<branch>`. It gets objects only from a `git push` of filtered refs from the builder (only reachable objects travel) and from the pushes of its users. |

```
          trusted, never served                             served
upstream mono.git ──fetch──> builder.git ──push filtered refs──> public.git ──┐ git http-backend
  pre-receive: layer hook    josh-filter                         vault.git  ──┤ auth per repo
  post-receive: refresh                                                       │
        ^                                                                     │
        └── push, identity of the user <── push-back (mirror pre-receive) <───┘ users
```

**Read path.** A plain Git HTTP server serves the mirrors
(`examples/git-http.rs --auth`): each user reaches the mirror of its
audience only. This is the repo-level read permission that every Git host
has. No josh-proxy, no gate, no request parsing. A `want` of a hidden ID
fails because the object is not in the store.

**Refresh.** The refresh works per mirrored branch. After an upstream
push (the upstream post-receive hook) or a push-back, only the pushed
branch gets a refresh round: fetch that branch into the builder, run
`josh-filter` for each allowed layer on it (incremental with the josh
cache), and push its filtered refs `layer/<id>/<branch>` to each mirror.
`build` and `refresh` (a polling job) run a round for each branch. A
mirror ref of the branch that is no longer planned is deleted. If its
layer left an allowlist, `git gc --prune=now` removes its objects from
that mirror. A branch that the upstream deleted leaves the mirrors, then
the builder. A ref of a deleted branch needs no gc: its objects were
readable, and the next `gc` (below) removes them.

A round of `main` can change the other branches: a layer on another
branch must also be readable on `main`. So when the set of layers of an
audience on `main` changes, the round of `main` runs a round for each
other branch too, before its push returns.

A mirror ref `refs/heads/layer/<id>/<branch>` belongs to the longest
known branch (in the builder or the upstream) that ends the ref. A round
deletes only refs of its own branch. A planned ref that a longer branch
also claims stops the round (see §8.6 item 3).

The refresh skips the `josh-filter` run of a layer when its filtered tip
cannot change. `filtered/<branch>.nuon` in the state records, per filtered ref,
the filter and the branch commit of the last run. A run is skipped when
the filter is the same and the new commits have no merge and touch no
path of the filter: josh drops such commits, so the filtered tip stays
the same. The record is written after the runs, so a kill leaves an older
record: the next refresh runs more filters, never fewer. `AUDIENCE_MIRROR_NO_SKIP=1`
runs every filter; `AUDIENCE_MIRROR_VERIFY_SKIP=1` also runs each skipped
filter and stops if its tip differs (used in §8.7).

The layers that are not skipped are filtered in one `josh-filter -g`
process (a GraphQL query with one `rev(at, filter) { hash }` field per
layer and branch), not in one process per layer. The script sets the
refs from the returned tips with one `git update-ref --stdin`. Same josh
cache, same tips (§8.8). A query that fails makes the script filter its
layers one by one, which gives the error of the failing layer.
`AUDIENCE_MIRROR_NO_BATCH=1` uses one process per layer.

**ACL per branch.** A layer is mirrored on a branch when `layer acl` at
that branch allows it, and also at `main`. An old release branch, where a
layer was still public, cannot open a layer that `main` made secret.

**Write path (push-back).** The pre-receive hook of the mirror does this.
Steps 2-5 run under the lock of the upstream branch of the ref:

1. The ref must be a layer ref of this mirror: an allowed layer on a
   mirrored branch that the upstream has. Deletes are refused: one mirror
   ref cannot delete an upstream branch, which also holds other layers. A
   ref for a branch that the upstream does not have is refused; create
   the branch upstream first. The hook finds the branch with `git
   ls-remote` before it takes the lock. Then it copies the pushed
   commits from the push quarantine to the builder, also before the
   lock: the copy only adds objects to the trusted builder. Its ref,
   `refs/pushback-in/<pid>-<random>`, is private to the push, because
   pushes to one branch copy at the same time. It keeps the objects until
   the push-back ends, then goes; no step reads it. The copy runs no auto
   gc (Git refuses ref writes inside a quarantine).
2. Fetch the upstream branch (and `main`, for the ACL) into private
   builder refs, `refs/pushback/<branch>/`, and filter the layer. If the
   filtered tip is the pushed commit, an earlier push-back stopped after
   its upstream push: accept (idempotent). The two `layer acl` runs of
   a branch other than `main` (at the branch and at `main`) run at the
   same time.
3. The filtered tip must be an ancestor of the pushed commit. If not: "not a
   fast-forward" when the mirror was up to date; "the upstream already
   has these commits" when the pushed commit is an ancestor of the tip;
   else "the mirror was behind" (refuse, then refresh). A push on top of
   a commit that a killed push-back already sent upstream passes.
4. `josh-filter --reverse --check-roundtrip <filter>
   refs/pushback/<branch>/base --update refs/pushback/<branch>/filtered`.
   Josh builds the monorepo commits with the hidden subtrees of the
   parent. If the forward filter of the result is not the pushed commit
   (a change outside the filter), refuse. josh-filter 26.8.28 prints
   `Roundtrip failed` and exits 0 in that case, so the script checks the
   output, not the exit code.
5. Write the inflight marker of the mirror ref (below). Push the builder
   ref to the same upstream branch with `LAYER_READERS` = the readers of
   the audience and `LAYER_OWNERS` = the owner names of the mirror user.
   The user is `REMOTE_USER`, which the mirror's own auth sets; the
   prototype maps it with `users.tsv`. The upstream pre-receive runs S1,
   S2 (E10) and S3 (E12) with this identity. Its output goes back to the
   client.
6. Refused: refuse the mirror push (the private refs need no reset).
   Accepted: release the branch lock. Git sets the pushed ref to the
   user's commit, which is the new filtered tip (step 4): no rewrite on
   the client. Then the mirror's post-receive hook removes the inflight
   marker and asks for a refresh of the branch (the marker records it),
   and waits for it. When the client's push returns, all mirrors have the
   commit. This guarantee is M1 (all mirrors before return). It is not
   spec rule R1 (§6.1).

**Locks.** All locks are symlinks in `<state>/locks/`:

| Lock | Held by | Held for |
|---|---|---|
| `branch.<branch>` | a push-back to that upstream branch | steps 2-5 |
| `refresh.<branch>` | the refresh of that branch | one round of the branch |
| `refresh` | a refresh of all branches (`build`, `refresh`); a config change | all rounds; the config write |
| `mirror.<audience>` | each push of a refresh to that mirror, and its gc; the checks of a review push and its post-receive check (§10.7); `review gc` | one push and gc; one check |
| `josh` | each `josh-filter` run in the builder | one process |
| all of them | `gc` | the whole gc |

Push-backs to different upstream branches do not wait for each other
(C2). Push-backs to the same branch wait, as before: they move the same
upstream ref. Refresh rounds of different branches do not wait for each
other either (C5): they share no builder ref and no record. The e2e
checks both with a test point (`branch-locked` for C2, `refresh-held`
for C5): each of the two pushes stops there with its lock held, and the
case passes only if both stop there at the same time. Two rounds
of one branch never overlap, so no round loses its compare-and-swap
(below) to a round that read an older upstream. The `mirror` lock keeps a
`gc --prune=now` of a mirror (revocation) away from a push of another
round into the same mirror: the gc could delete the objects of that push
before its ref update. The `josh` lock is needed because josh-filter keeps its
cache in a sled database that one process opens at a time: a second
process fails at once (`could not acquire lock`). A probe with 11
parallel josh-filter runs in one repo, 30 rounds of 400 commits: 316 of
360 runs failed with 26.8.28, 315 of 360 with 26.12.4; no run gave a
wrong tip. Lock order: `refresh`, then `refresh.<branch>` (`main` first,
then sorted), then `branch.<branch>` (sorted), then `mirror.<audience>`,
then `josh`. A process takes locks only in this order, so no deadlock
can occur. The round of `main` that refreshes the other branches holds
`refresh.main` and takes the others one at a time. `gc` takes all locks
in this order.

`ln -s` creates a lock atomically, and its target records the holder:
`pid=<pid>;host=<host>;since=<epoch s>`. A waiter takes over a stale
lock and logs it (`mirror: lock: taking over a stale lock (<why>):
<holder>`). Stale means: on the same host, `kill -0 <pid>` says "No such
process"; on any host, not refreshed for longer than the timeout (600 s;
`AUDIENCE_MIRROR_LOCK_TIMEOUT`). The age is the mtime of the symlink
itself, not `since`. While a process holds a lock, a thread of that
process (`lock-keep`, a nushell job) sets the mtime with `touch
--no-deref` every quarter of the timeout (at least each second). The
thread stops when the lock is no longer its own or when the process
ends. So a holder that runs longer than the timeout (a gc, a full
refresh, `forge serve`) keeps its lock, also when it hangs; a dead
holder stops the refresh, and its lock goes stale. The check uses
`kill -0`, not `ps`: a sandboxed service may not start the setuid
`/bin/ps`. A PID of another user ("Operation not permitted") counts as
alive. A reused PID also looks alive, but nothing refreshes its lock, so
the lock waits for the timeout: a delay, not a second holder. A holder
that is frozen for longer than the timeout (SIGSTOP, a host that sleeps)
can still lose its lock. `since` stays the time the holder took the lock;
`health` uses it for the hold time. A second symlink,
`<lock>.takeover`, makes sure that only one waiter removes the stale
lock, and only a lock that is still stale under that guard (the waiter
judges it again there). The holder removes the lock
only if the target is still its own. An old `<state>/lock` of an earlier
version is not used: stop all hooks before an upgrade. A version before
the lock refresh judges a lock by `since`, so it can take over a lock of
a newer holder: stop all hooks, timers and `forge serve` before that
upgrade too.

**Refresh requests.** A push-back and the upstream post-receive ask for a
refresh of one branch; `build` and `refresh` ask for all branches. Each
request writes a file in `<state>/refresh-req/<scope>/` (`branch.<branch>`
or `all`) and waits until the file is gone. The process that gets the
lock of the scope lists the files, runs one round, removes the listed
files and releases the lock. A request that arrives during a round waits for the next
round, because that refresh may have fetched the upstream before the
request's commit. All requests that wait for the same round share it.
Requests whose server dies stay; the next waiter takes over the lock and
serves them.

**Refresh next to push-backs.** The refresh runs while push-backs run.
Two rules keep it from breaking them:

1. Inflight marker. Git's receive-pack sets the pushed mirror ref after
   the pre-receive hook, and checks that the ref still has its old value.
   If a refresh set the ref first, the user's push would fail although
   its commit is upstream. So the push-back writes
   `<state>/inflight/<hash of mirror and ref>` before its upstream push.
   The refresh does not touch a ref with a marker. The post-receive hook
   removes the marker; a refused push removes it in the pre-receive. A
   marker older than 120 s (`AUDIENCE_MIRROR_INFLIGHT_TIMEOUT`) belongs
   to a dead push and is ignored.
2. Compare-and-swap. The refresh reads the mirror refs before it fetches
   the upstream, and pushes each ref with `--force-with-lease=<ref>:<old
   value>`. If a push set the ref after the read, the ref is newer than
   the refresh: the lease fails, the refresh logs `<n> ref(s) of
   <audience> changed by a push meanwhile; left as is`, and that push's
   own refresh request sets the rest. A refresh never moves a mirror ref
   back (C4). Any other failed ref stops the refresh.

**Kill safety.** Every step sets refs to values computed from the
upstream, so a kill at any point leaves a state that the next refresh or
push-back repairs. The worst case is a kill after the upstream push and
before the ref update (K1, K2 below): the upstream has the commit, the
mirrors do not, and the client sees a refused push. The dead push leaves
its branch lock and its inflight marker. The next push of the same commit
takes over the lock and is accepted by step 2; a push of a new commit on
top passes step 3. A killed refresh leaves its lock (`refresh.<branch>`
or `refresh`) and the request files; the next request takes over the
lock. A killed round of a deleted branch leaves the builder ref of the
branch, so the next round of all branches still finds it.

**Maintenance.** `audience-mirror.nu gc --state <dir>` runs, under all
locks, `reflog expire --expire=now --all` and `gc --prune=now` on each
mirror (loose objects into one pack; unreachable objects out), and `gc`
on the builder (default prune, after it deletes the copy refs that killed
push-backs left). Before the mirror gc it deletes the review refs and
creator records of gone layer refs that a killed review push left
(§10.7). A host runs it from a timer.

**Operations (health).** `audience-mirror.nu health --state <dir>`
reports what the operator must know to run the mirrors safely. It
changes nothing: it takes no lock, writes no file, runs no fetch and
calls no forge. Each finding is an item with a severity. `action` means
that a person must act; `notice` means that the state heals itself or
that a user must act. The last line is the summary, with counts only:
`health: <ok|action|error>: <n> action(s), <n> notice(s), <n> error(s)`.
Exit 0: no action (notices are allowed). Exit 1: at least one action.
Exit 2: a check could not run. A crash of nushell itself exits 1 with no
summary line, so a monitor must also alert when the summary is missing.

To know what each mirror reflects, each refresh round now writes
`<state>/refreshed/<branch>.nuon`: per audience, the upstream commit of
the round and the time (`refreshed-save`). It also records the layer set
of `main` that the round applied (`acl`: a SHA-256 of the sorted layer
IDs that the audience may read on `main`), the `main` commit that the
round read (`main`) and, on `main`, the time its set last changed
(`acl_at`). The round writes the entry
after its push to that mirror, atomically, and only when the push set
every planned ref (no ref skipped for an inflight marker, no lost
lease). All entry points (`build`, `refresh`, the upstream and mirror
post-receive, the forge handler) reach this write through
`refresh-branch`, under `refresh.<branch>`. A deleted branch loses the
file with its builder ref. A state from before this change has no
records: run `refresh` once after the upgrade.

| Check | Action | Notice |
|---|---|---|
| Refresh (per audience and branch) | Behind the upstream tip for `--max-lag` s or more (default 300); no record; the branch was deleted upstream but is still mirrored (the last two not while a round may run) | Behind for less than `--max-lag` |
| ACL lag (per audience and branch other than `main`) | The last round of the branch applied another layer set of `main` than the last round of `main`, for `--max-lag` s or more since `main` took its set, and no round of the branch or of `main` runs (live lock `refresh.<branch>`, `refresh.main` or `refresh`): the branch can still serve a layer that `main` closed | The same for less than `--max-lag`, or while such a round runs |
| Drift (mirrors, not a forge) | A layer ref differs from its filtered ref in the builder, and no round, push-back or inflight marker covers it | The same while a round may run |
| Locks | Held for longer than the lock timeout (by `since`) by a holder that still refreshes it: it keeps the lock, so it hangs or runs long | Stale: holder PID dead, or not refreshed for the timeout (the next waiter takes it over); held for more than 60 s; a `.takeover` guard older than 30 s |
| Inflight markers | | Older than the inflight timeout (a push-back died) |
| Refresh requests | Older than `--max-wait` min (default 5) and the waiting PID runs (a round does not finish) | Older, and the waiter is dead |
| Test hook files | Any `test-*` file that changes the service (`test-no-recheck` turns off a revocation check) | |
| Review (mirrors, not a forge) | A review ref whose layer ref is gone (it keeps revoked objects; run `gc`); `review gc --older-than <--gc-days>` would delete a topic older than twice that age (the timer does not run) | Approvals at an older commit; the last topic or merge CI run of a topic failed within `--since` hours (default 24); `review gc` would delete something |
| Forge (with `--spool`) | No heartbeat for 60 s: "forge serve does not run", or, when a live holder still refreshes `serve.lock`, "holds serve.lock but hangs" (no other `serve` replaces it: restart it); `serve.lock` stale (holder dead, or not refreshed for the timeout); a request not taken for 30 s; a spool entry that is not a regular file | A request in `work/` for longer than the lock timeout; a refused merge in `forge.tsv` within `--since` hours; a forge audience and no `--spool` |
| Hooks (mirrors, not a forge) | A mirror hook is missing or names another state; `objects/info/alternates` exists | |

Lag. `behind` counts the upstream commits that the mirror lacks (at most
10000). `lag_s` is the time since the upstream ref changed: the mtime of
its loose ref file, which Git writes at each push (server time, not the
committer date, which the pusher sets). This is a lower bound of the
time the mirror has been behind. A stuck round still shows: as an old
lock, as an old request of a live waiter, or as drift. A reftable
upstream has no loose ref file; health then uses the time of the last
round, and gives no action while a round may run.

Secrecy. Health runs on the mirror host as the mirror service user (Git
refuses repos of another owner). The output is for the operator only.
It names audiences, branches, users, topics and the layer IDs in the refs
of each mirror, and it counts upstream commits, which can be in hidden
layers. It prints no upstream commit ID, no `merge` head of `ci.tsv` and
no builder `refs/filtered` name. It never reads `ci-notify.tsv`,
`filtered/` or `forge/*.token`. It opens no spool file (forge data): it
reads only names, types and mtimes, so a symlink or a FIFO in the spool
cannot make it read a state file or hang. Control characters in printed
text become `?`. A failed check prints a fixed text in its item; the
error goes to stderr. `--quiet` prints only the summary line and no
error text, for a journal that other people read.

ACL lag. A round of a branch other than `main` also depends on the
layers on `main`: it mirrors a layer only if the audience may also read
it on `main`. If the round that follows a change of those layers fails,
a release branch can keep a layer that `main` closed. Its upstream tip
did not move, so the refresh row shows no lag. Rules:

1. Each round records the layer set of `main` that it applied (`acl`)
   and the `main` commit that it read. The round of `main` records when
   its set changed (`acl_at`).
2. Health compares the `acl` of each branch with the `acl` of `main`,
   per audience. A difference is an ACL lag item; the row status is
   `acl behind`. The lag counts from `acl_at` of `main`: the time the
   branch became wrong. It uses `--max-lag`.
3. No item when the record of `main` has no `acl` (its own row shows a
   missing record), or when the branch round read a newer `main` than the
   record of `main` (its `main` commit descends from that record's
   commit): then `main` lags, and its own row shows that. After a
   rewrite of `main`, the commits are not related, and the rule 2
   applies.
4. A record from before this check has no `acl`; it counts as another
   set. Run `refresh` after the upgrade.
5. Only live locks make the item a notice. A request file does not: a
   failed post-receive leaves one with a dead PID.
6. The state heals itself. A round of `main` also runs the round of
   each branch whose `acl` differs (not only when the set of `main`
   changes). One failed branch round does not stop the rounds of the
   other branches; the round of `main` fails at the end.

Health compares two records. It does not run `layer acl` and prints no
digest and no commit ID. The digest covers layer IDs only: a branch
takes its filters from its own `LAYER.toml`, not from `main`. The records
are operator data (the mirror host, not a mirror), like the other state.

Design review of the ACL lag (2027-01-01): four reviewers, two with the
repo (C1, C2) and two with a brief only (F1, F2). All four: record the
digest and the `main` commit, compare the records (no `layer acl` in
health), the clock `acl_at`, live locks only, IDs only in the digest (F2
wanted filters too; a branch's filters come from the branch). Majority:
reuse `--max-lag` (C1, C2, F1; F2 wanted a tighter, separate limit); no
item in the "ahead" case (C1, C2, F1; F2: only when the ancestry is
proven, which the rule does). An old record counts as another set:
a notice that becomes an action after `--max-lag` (F1; C1 and F2 wanted
an action, C2 a notice). Taken from C1 and C2: the self-repair of rule 6
(a retry never ran the failed round, because the mirror refs of `main`
no longer changed) and the failure of one branch that no longer stops
the others (C1). F1 and F2: a version prefix in the digest input
(`acl-v1`). Not done here: requests with a dead PID still count as
"a round may run" for the refresh and drift checks (C1, C2), and a
round still deletes the refs of a closed layer only after its filter
step (C1).

Design review (2027-01-01): four reviewers, two with the repo (C1, C2)
and two with a brief only (F1, F2). Taken from them: the record plus a
drift check (C1, C2, F1; F2 deferred the drift check); no record after
a partial push (C1, C2); the push time from the loose ref, not the
committer date, which can be in the future (all four); exit 0/1/2 with a
`try` per check (all four); no upstream commit ID at all (all four);
`test-*` files as actions (C1, C2); `serve.lock` judged by its PID only,
because `forge serve` never renewed its `since` (C1; since D22 in
`docs/review-forge.md`, every holder refreshes its lock, and health judges
`serve.lock` like the other locks); a spool read with no
open (F2); `--quiet` (F2). Split decisions, by majority: a dead holder
and a dead waiter are notices (C2, F1; F2 wanted actions): the next
waiter or round repairs them, and the lag and drift checks show any
damage. An old inflight marker is a notice (C1, C2, F1). No disk check
(C1, C2 against F1, F2): host monitoring covers disks.

**Identity.** The push-back runs on the server, after the mirror's auth.
It sets the hook environment itself. No identity travels through a proxy.

**Pack-slot bug.** No josh process lives longer than one command. Each
`josh-filter` run opens the repo once and exits. `git http-backend` runs
once per request. L1 below: 30 pushes in a row, no failure. josh-proxy
26.12.4 fixes the bug (`docs/josh.md` §9.5); the mirror does not need
the fix.

**Implementation choice.** A nushell script (`scripts/audience-mirror.nu`),
not a `layer mirror` subcommand: every step is an external tool (`git`,
`josh-filter`, `layer acl`, `layer hook pre-receive`), and the script has
no tree logic. It reads only Git objects (builder and mirrors, all bare).
Rust changes: `layer acl --ids` (layer ID before each filter) and
`examples/git-http.rs --auth` (Basic-auth user per repo path, sets
`REMOTE_USER`; no password check).

Client side: `git clone -b layer/platform/main <host>/public.git platform`,
then `layer setup platform` and `git push origin HEAD:layer/platform/main`.
A real host can map `<host>/<audience>/<layer>.git` to these refs with
`GIT_NAMESPACE`.

```sh
cargo build --release -p layer --bins --examples
nu scripts/audience-mirror.nu build public --readers "" --upstream <mono.git> --state <dir> --out <public.git>
nu scripts/audience-mirror-e2e.nu .work.noindex/mirror-e2e --port 8901 --bin target/release
nu scripts/audience-mirror-e2e.nu .work.noindex/mirror-t1 --port 8901 --bin target/release --only T --bench 10   # T1 only
nu scripts/audience-mirror.nu gc --state <dir>
nu scripts/audience-mirror-scale.nu --files 100000 --layers 50   # §8.7
nu scripts/audience-mirror-bench.nu <gen-large repo> --work <dir> --branches 4 [--script <old audience-mirror.nu>]   # §8.4, T1 at 1M
```

### 8.3 Cost

| Item | Cost |
|---|---|
| Storage | One store per audience with the filtered histories of its layers (layers of one audience share objects). Worst case: audiences × the readable part of the repo. Plus the builder: a full copy and the josh cache. Fixture after the run: upstream 864 KiB, builder 864 KiB, each mirror about 1.6 MiB (loose objects, one 4 KiB block each; `git gc` packs them). Large repos: §8.7 (1M files, 200 layers: mirror of all layers 112 MiB, builder 140 MiB). |
| Refresh latency | One refresh per upstream push: `josh-filter` per allowed layer whose filtered history the push can change (§8.2 skip), one push per mirror. All these layers go to one `josh-filter -g` process (§8.8). 1M files: 1.7-1.8 s for a commit in a leaf layer, 2.4-2.6 s for a commit in a layer that all 200 layers include (§8.8; 43-45 s before the batch, §8.7). A polling refresh adds the poll interval. A direct upstream push (G5') reaches the mirrors before its `git push` returns, because the post-receive refresh runs in the push. |
| Push latency | Push-back: 2 `josh-filter` runs plus those of the refresh, the upstream push with its hook, and the refresh. Fixture: median 1.6-2.9 s in the latest runs (L1, §8.4; 3.3-4.5 s in the first runs). One-layer push-back: 7-10 s at 100k files, 23-26 s at 1M (§8.7); a solo push at 1M 3.8-5.0 s after the S3 fix (§8.4). |
| Concurrency | One lock per upstream branch serializes the push-backs to that branch; push-backs to other branches run at the same time (C2). The refresh runs per branch, outside the branch locks: rounds of different branches run at the same time (C5), and waiting requests of one branch share a round. Each `josh-filter` run takes a short josh lock; the pushes into one mirror take its lock. A push on a mirror that is behind is refused with a clear message (C3). A killed holder leaves its lock; the next waiter takes it over (K1-K4). Throughput: §8.4, T1. |
| Commit IDs | Synthetic, as option a. |

### 8.4 Results (2026-12-26)

Setup: josh-cli 26.8.28 (mise), Git 2.56.1, the fixture. Users: alice
(`public`, owns `@platform-team`), carol (`public`, owns `@core-team`),
bob (`vault`, owns `@vault-team`). Upstream: a bare repo on disk with
`layer hook pre-receive` and the refresh as post-receive. Mirrors behind
`git-http --auth`. No josh-proxy. Two runs of `nu
scripts/audience-mirror-e2e.nu` (30-push loop), with the same results.
Counts below are from both runs; times show both. The test machine had a
load average of about 50 from other jobs during the runs, so the times
are upper bounds: a single `josh-filter` or `layer acl` call took
0.05-0.1 s.

Build of the two mirrors: 1.2-2.2 s (`public`) and 0.9-1.7 s (`vault`,
with a warm josh cache).

| ID | Result | Evidence |
|---|---|---|
| G1' | PASS | Whole store of `public.git` on the server: 50 objects; 0 of the 8 `vault/` objects of the upstream, 0 of its 2 commits, 0 of its 2 root trees, 0 unreachable objects, 0 `vault` paths. alice's clone: the same 50 objects. Control: `vault.git` has 62 objects, the 8 `vault/` objects among them. |
| G2' | PASS | 200 for alice on `public.git` and bob on `vault.git`; 401 with no user; 403 for alice on `vault.git`, on `public.git/../vault.git`, on `%2e%2e`, and on a josh filter URL (`public.git:/vault.git`). |
| G6' | PASS | alice fetches the blob of `vault/keys.txt`, the tree of `vault/`, the monorepo commit and its root tree by ID, from her clone and from an empty repo, with default settings and with `uploadpack.allowAnySHA1InWant=true` on the mirror: 16 fetches, each exit 128, no object received. `git cat-file -e` on the mirror store: none of the 4 objects exists. |
| G3' | PASS | alice pushes a `platform` change to `public.git`. The upstream commit `platform: via mirror` changes only `platform/server.txt`; the `vault` tree is the same. The mirror ref is alice's own commit (no rewrite). 4.3 s and 2.6 s. |
| R1 (checks M1) | PASS | In the same push: `layer/platform/main` and `layer/platform/web/main` of `public.git` and of `vault.git` are equal, and `platform/web` has the change. |
| G4'a | PASS | alice edits sealed `core/LICENSE` (`--no-verify`): refused by the upstream, `E10 core core/LICENSE sealed path needs an owner (@core-team); pusher owns @platform-team`. Upstream and mirror do not move. carol (same audience, owns `@core-team`) pushes the same edit to `layer/core/main`: lands. The identity comes from the mirror's auth. |
| G4'b | PASS | alice adds `vault/new.txt` in her `platform` clone (`--no-verify`): refused before the upstream, `the push changes paths outside the filter of layer platform`. josh-proxy drops this file without an error (P7, G4 of §7.4). |
| G4'c | PASS | S3 with the identity of the mirror: alice merges an orphan commit (only `platform/orphan.txt`) into her `platform` branch and pushes. The reverse filter maps the orphan to a monorepo root commit without `vault/`. The upstream refuses with two `E12 push changes a layer the pusher may not read` lines (one per new commit). No `vault` in the output. |
| G3'b | PASS | bob pushes a `vault/keys.txt` change to `layer/vault/main` of `vault.git`: lands (S3 passes with `@vault-team`). The refs of `public.git` do not change. |
| G5' | PASS, known leak | A reader pushes one commit over `vault/` and `platform/` to the upstream. The post-receive refresh updates both mirrors. alice pulls: full message, only `platform/server.txt`. Same leak as G5. |
| L1 | PASS | alice pushes 30 times in a row through `public.git`: 0 failures, 30 commits on the upstream `main`, the mirror tip equals her tip. Push time (run 1; run 2): min 2.5 s; 1.9 s, median 3.3 s; 4.5 s, max 4.6 s; 6.8 s. `public.git`: 0 packs, 348 loose objects. |
| C1 | PASS | alice (`platform`) and carol (`core`) push at the same time. The lock serializes them: both land, no lock is left, every mirror ref equals its filtered tip. If carol goes first, alice must get "the mirror was behind" (step 2); this order did not occur in the run. |
| G1' final | PASS | After all pushes (38 monorepo commits, 12 `vault/` objects): `public.git` 368 objects, 0 hidden, 0 unreachable (refused pushes leave nothing). alice's and carol's clones: 0 hidden. `vault.git` (control): 12 `vault/` objects. |
| A1 | PASS | Revocation: `build vault --readers ""` again. `vault.git` loses `layer/vault/main`; after `gc --prune=now` its store has 368 objects, 0 hidden, 0 unreachable. |

Hardening cases (branch `phase2/mirror-hardening`, two runs of `mise run
audience-mirror-e2e`, 30-push loop, all cases PASS in both; load average
about 57 from other jobs; counts from run 1):

| ID | Result | Evidence |
|---|---|---|
| K1 | PASS | alice's push-back is killed with SIGKILL after the upstream push, before the refresh (test hook). Client: exit 1. Upstream: has the commit. Mirror ref: unchanged. The lock stays, with the dead PID. alice pushes the same commit again: `taking over a stale lock (holder pid 8029 does not run)`, then `the upstream already has this commit`; exit 0, the commit is once on the upstream, every mirror ref equals its filtered tip, no lock left. |
| K2 | PASS | Killed again at the same point. alice adds a commit on top and pushes: the waiter takes over the lock, both commits land once each, mirror tip = her commit. |
| K3 | PASS | A lock from host `elsewhere.invalid`, 3600 s old: `refresh` takes it over (`held for 3600 s (timeout 600 s)`). |
| K4 | PASS | A lock of a live process on this host, timeout set to 2 s: `refresh` waits, then takes it over (`held for 4 s`); 4.6-6.3 s in all. |
| B1 | PASS | The upstream gets `release/1.0` (with a `vault/` change) and `feature/x`. `public.git` gets `layer/<id>/release/1.0` for its 4 layers, `vault.git` for its 5; no `feature/x` ref. `public.git` store: 0 hidden objects. |
| B2 | PASS | alice pushes to `layer/platform/release/1.0`: it lands on the upstream `release/1.0` only (`main` unchanged), the branch keeps its own `vault/keys.txt`, mirror tip = her commit. |
| B3 | PASS | A push to `layer/platform/release/9.9` (no upstream branch): `not a layer ref of this mirror`. A delete of `layer/platform/release/1.0`: `delete refused`. Nothing moves. |
| B4 | PASS | The upstream deletes both branches: the post-receive refresh deletes every `release/` ref of both mirrors. No gc (9 unreachable, readable objects stay in `public.git`; 0 hidden). |
| GC1 | PASS | `gc`: `public.git` 404 loose objects (9 unreachable) to 0 loose, 395 in 1 pack; `vault.git` 432 to 0 loose, 419 packed; refs unchanged. After gc: 0 hidden, 0 unreachable, and a fresh clone over HTTP works and is clean. |
| N1 | PASS | Added 2026-12-30 (spec §8 rule 10). carol pushes, through the public mirror, the delete of a core file that only a vault override uses. The upstream accepts it; her output names nothing. Readers of vault get 2 records (E4, E8) in `layer notify list`; others get none. `layer view vault` fails, but the vault mirror refreshes and a new build of it succeeds. Putting the file back lands and adds no record. Since 2027-01-01 the upstream post-receive also runs `layer hook post-receive` (first, with a copy of stdin), which writes the records of the pushes that landed. |

L1 push time: run 1 median 3.3 s (min 2.0 s, max 9.7 s), as before the
change; run 2 median 7.4 s (min 2.8 s, max 57 s), under load from other jobs.

Per-branch locks and the refresh after the lock (branch
`perf/mirror-lock`, 2026-12-28; josh-filter 26.12.4 from mise, Git
2.56.1). Two full runs of `audience-mirror-e2e.nu` (30-push loop): all
26 cases PASS in both, including all earlier cases. Load average 5-10
from other jobs. New and changed cases (run 1; run 2):

| ID | Result | Evidence |
|---|---|---|
| C2 | PASS | alice pushes `platform` to `main` and to `release/c2` from two clones at the same time. Both land once on their upstream branch. The push-back trace shows the two branch locks held at the same time for 595 ms; 616 ms (each hold about 0.6-0.8 s). Mirror refs = filtered tips, no lock left. |
| C3 | PASS | Two clones of alice push `platform` on `main`, both based on the same tip. One lands. The other gets `the mirror was behind the upstream; fetch, rebase and push again`, rebases and lands. Each commit is once on the upstream. No push is lost. |
| C4 | PASS | A `refresh` waits 4 s (test hook) after its fetch. alice pushes meanwhile: her push-back runs at once; her refresh request waits for the running refresh. The running refresh finds her ref changed and logs `1 ref(s) of public changed by a push meanwhile; left as is` (compare-and-swap). Push exit 0 after 4.5 s; 4.7 s. Refresh exit 0. Every ref of both mirrors equals a fresh `build` from the same upstream in a new state. |
| K1, K2 | PASS | As before, with the lock of `main` (`locks/branch.main`) left by the killed PID and taken over by the next push. |
| K3 | PASS | A 3600 s old lock from another host on `locks/refresh`: `refresh` takes it over. The same on `locks/branch.main`: a push takes it over and lands. |
| K4 | PASS | A live holder of `locks/refresh`, timeout 2 s: `refresh` waits 3.1 s; 2.8 s, then takes it over. |
| L1 | PASS | 30 pushes in a row: median 1.66 s; 1.64 s. One push alone takes about 0.15 s more than with one lock (L1 with `--loop 6`: 1.6 s against 1.4 s): the refresh now runs in the post-receive, after the ref update. |

Throughput (T1, `--bench 10`): 10 pushes of `platform`, 5 to `main` and
5 to `release/t1`, from two clones in parallel; each clone pushes in a
row. Same machine, same load, old script from `main` against the new
one, two runs each:

| Script | Wall time | Pushes/s | Median push |
|---|---|---|---|
| One lock per upstream (before) | 13.5 s; 14.0 s | 0.74; 0.71 | 2.5-2.7 s |
| One lock per branch, refresh after the lock | 8.9 s; 9.3 s | 1.12; 1.08 | 1.6-1.7 s |

Gain: about 1.5x with two branches. The limit is the refresh: one runs
at a time (about 0.5 s on the fixture), and a push waits for a refresh
that starts after its request. On the fixture, the push-back under the
branch lock (about 0.6-0.8 s) costs about as much as the refresh.

**T1 at 1M files (2026-12-28).** `scripts/audience-mirror-bench.nu`
(`mise run audience-mirror-bench`) on a repo from `fixtures/gen-large.nu
--files 1000000 --layers 200 --seed 1` (1,003,219 files). Setup as in
§8.7: every layer outside `group0/` is secret. Two audiences: `pub`
(readers `""`: `group0/l0` only) and `all` (readers `@secret`: 200
layers, so 200 mirror refs per branch). The upstream has 2 or 4 branches
(`main`, `release/b1`, ...) at the same commit. One client per branch
clones `layer/group0/l0/<branch>` of `pub.git` and pushes a change of one
file in `group0/l0` over the local transport (no HTTP). Each push changes
the filtered history of all 200 layers of `all`. 8 pushes per run, the
clients in parallel, each client in a row. Old script: `main` before the
change (`4c077f9^`). josh-filter 26.12.4, Git 2.56.1. Old and new run as
interleaved pairs (old-2, new-2, old-4, new-4, then again), one run at a
time. Another session shared the machine: a run starts when the 1-minute
load average is under 9; the start and maximum load are sampled every 5 s.

| Branches | Run | Script | Load start / max | Wall time | Pushes/s | Median push | Refresh rounds | Median refresh | Median branch lock hold |
|---|---|---|---|---|---|---|---|---|---|
| 2 | 1 | before | 8.4 / 9.8 | 64.5 s | 0.12 | 15.9 s | 8 | 2.1 s | n/a |
| 2 | 1 | after | 8.8 / 11.2 | 48.3 s | 0.17 | 10.8 s | 8 | 2.7 s | 7.7 s |
| 2 | 2 | before | 8.8 / 9.9 | 80.0 s | 0.10 | 20.2 s | 8 | 2.6 s | n/a |
| 2 | 2 | after | 8.0 / 8.1 | 39.7 s | 0.20 | 9.3 s | 8 | 2.4 s | 6.3 s |
| 4 | 1 | before | 8.7 / 12.6 | 94.9 s | 0.08 | 34.5 s | 8 | 4.1 s | n/a |
| 4 | 1 | after | 8.8 / 11.4 | 43.4 s | 0.18 | 18.9 s | 5 | 4.9 s | 10.4 s |
| 4 | 2 | before | 7.4 / 7.9 | 86.1 s | 0.09 | 21.9 s | 8 | 3.9 s | n/a |
| 4 | 2 | after (*) | 7.9 / 12.6 | 50.1 s | 0.16 | 18.6 s | 5 | 6.3 s | 9.0 s |

(*) The maximum loads of this pair differ by 4.7 (more than 3). The new
script ran at the higher load, so its gain in this pair is a lower bound.

Gain (wall time before / after): 1.3x and 2.0x with 2 branches; 2.2x and
1.7x (*) with 4 branches. "Refresh" is the sum of the stages of the
`timing:` line (fetch, `layer acl`, filter, push to the mirrors). "Branch
lock hold" is the push-back under the lock of its branch (test hook
`test-trace`); the old script has one lock and does not record it.

Solo pushes (one push at a time, before the parallel part; median of 2):

| Branches | Script | Push | Refresh in it | Push-back (difference) |
|---|---|---|---|---|
| 2 | before | 7.6-8.7 s | 1.9-2.1 s | about 6 s |
| 2 | after | 8.4-9.5 s | 2.4-2.5 s | about 6-7 s |
| 4 | before | 9.9-13.4 s | 3.5-4.0 s | about 6-9 s |
| 4 | after | 11.2-12.1 s | 4.6-4.7 s | about 7 s |

Same output: after each run, every push landed once on its branch, no
lock was left, and the refs of `pub.git` and `all.git` equal those of a
fresh build from the same upstream in a new state (8 of 8 runs).

Findings:

1. The gain does not come close to the number of branches. It is
   1.3-2.0x with 2 branches and 1.7-2.2x with 4. Going from 2 to 4
   branches adds little.
2. The push-back costs about 6-7 s alone and the refresh 2-5 s, so the
   push-back is about 2-3x the refresh, not 10x. The 12-26 s of §8.7 and
   §8.8 was a whole push (push-back and refresh) at a higher load.
3. The refresh grows with the number of mirrored branches: it plans,
   filters and pushes 200 refs of `all` per branch (2.1-2.7 s with 2
   branches, 3.9-6.3 s with 4). One refresh runs at a time, and all
   pushes wait for one. With 4 branches, 8 pushes shared 5 rounds of
   about 5 s: about 25-30 s of the 43-50 s wall time.
4. Under parallel load, the branch lock hold rises from about 6-7 s
   (solo) to 6.3-7.7 s with 2 branches and 9.0-10.4 s with 4. The josh
   lock serializes the `josh-filter` runs of all push-backs and of the
   refresh, and the push-backs share the CPU.
5. What would help next: a push that returns before its refresh, or a
   refresh that pushes only the branch that changed (§8.6 item 1).

**Refresh per branch (branch `perf/mirror-refresh-parallel`,
2026-12-28).** A push changes one upstream branch, and M1 needs only
that branch in all mirrors. So the refresh now works per branch (§8.2):
a push-back refreshes only its branch, under the lock of that branch.
Rounds of different branches run at the same time. Two parts still
serialize: the `josh-filter` runs (josh lock) and the pushes into one
mirror (lock `mirror.<audience>`, which also keeps the revocation gc
away from a push).

Other designs, not built. One refresh lock per mirror, after a shared
filter step: the filter and the ACL still cover all branches, so the
cost still grows with the branch count. A josh cache per branch, to
filter branches in parallel: the batched filter of 200 refs costs about
0.5-0.7 s at 1M (§8.8), a small part of the refresh. It needs one
builder per branch.

Probe on the fixture (load 8-9, local transport, 3 push-backs to `main`
each, median; refresh = sum of the `timing:` stages):

| Script | Branches | Refs filtered and pushed per refresh | `layer acl` | Refresh |
|---|---|---|---|---|
| one refresh for all branches | 1 | 5 | 70 ms | 608 ms |
| one refresh for all branches | 4 | 20 | 262 ms | 833 ms |
| refresh per branch | 1 | 5 | 58 ms | 644 ms |
| refresh per branch | 4 | 5 | 61 ms | 683 ms |

e2e: two full runs of `audience-mirror-e2e.nu` (30-push loop), all 28
cases PASS in both. Load 6-8. New cases:

| ID | Result | Evidence (run 1; run 2) |
|---|---|---|
| C5 | PASS | alice pushes `platform` to `main` and to `release/c5` at the same time. Each branch refresh holds its lock 2 s (test hook `test-refresh-hold`). The trace shows the two refresh rounds at the same time for 2606 ms; 2624 ms (both rounds about 2.7-3 s). With one refresh lock, two rounds cannot overlap. Both land once, mirror refs = filtered tips, no lock left. |
| A2 | PASS | `release/a2` exists, and `public.git` has `layer/product/main` and `layer/product/release/a2`. A direct push to `main` adds `readers = ["@product-team"]` to `product/LAYER.toml`. The round of `main` logs `the layers on main changed; refreshing the other branches`. When the push returns, both `product` refs are gone from `public.git`. |

All earlier cases pass as before: C2 overlap 817 ms; 613 ms. C4 push
exit 0 after 4.7 s; 4.6 s. K4 waited 3.7 s; 3.1 s. L1 median 1.59 s;
1.66 s.

T1 at 1M files, as above (same repo, same bench). Old script: `main`
before the change. Interleaved pairs, a run starts when the 1-minute
load is under 9; load sampled every 5 s:

| Branches | Run | Script | Load start / max | Wall time | Pushes/s | Median push | Refresh rounds | Median refresh | Most refreshes at once | Median branch lock hold |
|---|---|---|---|---|---|---|---|---|---|---|
| 2 | 1 | one refresh | 8.9 / 12.0 | 44.5 s | 0.18 | 10.4 s | 8 | 2.7 s | 1 | 7.1 s |
| 2 | 1 | per branch | 8.4 / 10.2 | 35.2 s | 0.23 | 8.3 s | 8 | 2.1 s | 2 | 6.0 s |
| 2 | 2 | one refresh | 8.4 / 10.5 | 38.6 s | 0.21 | 8.9 s | 8 | 2.4 s | 1 | 5.9 s |
| 2 | 2 | per branch | 8.3 / 8.3 | 37.7 s | 0.21 | 9.0 s | 8 | 2.1 s | 2 | 6.4 s |
| 4 | 1 | one refresh | 8.3 / 10.2 | 36.3 s | 0.22 | 17.6 s | 5 | 4.9 s | 1 | 7.4 s |
| 4 | 1 | per branch | 7.8 / 9.7 | 25.8 s | 0.31 | 11.4 s | 8 | 3.0 s | 4 | 7.7 s |
| 4 | 2 | one refresh | 7.1 / 9.2 | 35.6 s | 0.22 | 17.0 s | 5 | 4.8 s | 1 | 7.8 s |
| 4 | 2 | per branch | 8.6 / 11.4 | 35.0 s | 0.23 | 16.1 s | 8 | 3.7 s | 4 | 11.3 s |

Solo pushes (median of 2): refresh in the push 2.4-2.9 s (2 branches)
and 4.3-5.6 s (4 branches) before; 1.8 s and 1.9-2.2 s after.

Same output: after each run, every push landed once on its branch, no
lock was left, and the refs of `pub.git` and `all.git` equal those of a
fresh build from the same upstream (8 of 8 runs).

Findings:

1. The refresh of one push no longer grows with the branch count: solo
   1.8-2.2 s with 2 or 4 branches, against 2.4-5.6 s before. Each push
   gets a round of its own branch (8 rounds), and with 4 branches all 4
   rounds run at the same time.
2. Gain in wall time: 1.26x and 1.02x with 2 branches; 1.41x and 1.02x
   with 4 branches. Smaller than the refresh gain, because the push-back
   now sets the pace. It costs 6-8 s under its branch lock, 11.3 s in
   the last run (maximum load 11.4), against 2-4 s of refresh.
3. Under parallel load, a refresh round takes 2.1 s (2 branches) and
   3.0-3.7 s (4 branches) against 1.8-2.2 s solo. The josh lock and the
   mirror lock serialize parts of the parallel rounds, and the
   push-backs share these locks and the CPU.
4. The old script ran faster here than in the earlier T1 table (36 s
   against 86-95 s with 4 branches): the load was lower. Compare pairs,
   not tables.
5. What would help next: a cheaper push-back. It fetches, runs `layer
   acl` twice and josh-filter twice, all under its branch lock (§8.6
   item 1).

**Cheaper push-back (branch `perf/mirror-pushback`, 2026-12-28).**
Profile of one push-back at 1M files (repo and audiences as in T1, one
push of `group0/l0` to `main` through `pub`, solo, load 8-11). Stage
times come from the new `timing: push-back` line
(`AUDIENCE_MIRROR_TIMING`); the upstream hook ran under `time` and
`GIT_TRACE2_PERF`.

| Stage | Before | After |
|---|---|---|
| Copy of the pushed objects from the quarantine | 175-270 ms, under the lock | 130-200 ms, before the lock |
| Fetch of the upstream branch | 75-100 ms | 75-155 ms |
| `layer acl` (two runs on a branch other than `main`) | 170-220 ms | 180-190 ms (the two runs at the same time) |
| Forward filter | 60-75 ms | 55-90 ms |
| Reverse filter and roundtrip check | 95-115 ms | 90-115 ms |
| Upstream push | 4.8-5.5 s | 1.0-1.1 s |
| of which the upstream pre-receive hook | 5.0 s | 0.67-0.69 s |
| Branch lock hold | 5.6 s | 1.4-1.6 s |

The top cost was S3 in `layer hook pre-receive`. It ran one `git
rev-parse <rev>:<dir>` per hidden directory and commit (at the base, at
each new commit and at its parent). `pub` has 199 hidden directories, so
one pushed commit cost 481 git processes: 4.7 s of the 5.0 s hook. Now
one `git cat-file --batch-check -Z` per commit reads all hidden
directories (`Git::trees_at`). A record that starts with an object ID is
a found entry, as `rev-parse` gives it (also a gitlink). The josh
reverse filter already does the roundtrip check in the same process, so
there was no separate check to skip.

The second change moves the copy out of the lock (§8.2 step 1). The
copy only adds objects to the trusted builder. Its ref is private to the
push, because pushes to one branch now copy at the same time. With one
ref per branch, the second update failed and the push failed with no
message (e2e C1 and C3 failed in the first run). The copy also runs no
auto gc: Git refused its `pack-refs` inside the quarantine on every push.

What stays under the lock: fetch, ACL, forward filter, reverse filter
(about 0.5 s together) and the upstream push (about 1 s: the hook 0.7 s,
the receive-pack with its connectivity check 0.3 s). The hook still
loads the layer state at the base for S1 (two walks of the tree for the
`LAYER.toml` and contribution target blobs, about 0.25 s each).

Enforcement parity: an old and a new `layer` binary as the upstream hook
of two copies of the fixture upstream, 29 push steps. E10 on a sealed
file, a sealed directory (edit and new file), `LAYER.toml`, a `.layer/`
path and a root `LAYER.toml`; E12 on a hidden edit (with readers `""`,
with no `LAYER_READERS`, and in a second secret layer), on `.layer/` of
the hidden layer, a deleted hidden directory, a file or a gitlink in its
place, an orphan, a merge of an orphan, a change and its revert, two
commits, and a non-fast-forward revert; non-UTF-8 paths in a readable
layer, in the hidden layer, in a directory name and in `.layer/`; and
the accepted cases (owner, reader). Each step gives the same exit code
and the same hook output with both binaries. New tests: `trees_at` equals
`tree_at` (root, nested, non-ASCII name with a space, a blob, a gitlink,
missing paths), and a gitlink in place of a hidden directory gives E12.

e2e: two full runs of `audience-mirror-e2e.nu` (30-push loop) after the
fix of the copy ref: all 28 cases PASS in both. Load 10-16 from other
jobs. L1 median 2.9 s; 1.6 s. C2 overlap 2182 ms; 600 ms. C4 push exit
0 after 4.1 s; 4.5 s. K4 waited 3.8 s; 3.0 s.

T1 at 1M files, same bench as above. Old: script and `layer` binary of
`main` before the change. Interleaved pairs (old-2, new-2, old-4, new-4,
then again), a run starts when the 1-minute load is under 9; load
sampled every 5 s:

| Branches | Run | Script | Load start / max | Wall time | Pushes/s | Median push | Solo push | Median refresh | Median branch lock hold |
|---|---|---|---|---|---|---|---|---|---|
| 2 | 1 | before | 8.2 / 10.9 | 41.4 s | 0.19 | 10.2 s | 7.7 s | 2.1 s | 7.6 s |
| 2 | 1 | after | 8.1 / 9.4 | 21.2 s | 0.38 | 5.0 s | 3.8 s | 2.3 s | 1.9 s |
| 2 | 2 | before | 8.9 / 8.9 | 35.3 s | 0.23 | 8.4 s | 7.4 s | 1.9 s | 5.9 s |
| 2 | 2 | after | 6.7 / 7.8 | 19.8 s | 0.40 | 4.6 s | 4.1 s | 2.1 s | 1.7 s |
| 4 | 1 | before | 8.7 / 8.7 | 25.6 s | 0.31 | 11.8 s | 8.1 s | 2.7 s | 8.0 s |
| 4 | 1 | after | 7.3 / 11.2 | 15.5 s | 0.52 | 6.5 s | 3.9 s | 3.7 s | 1.9 s |
| 4 | 2 | before | 7.4 / 8.6 | 27.6 s | 0.29 | 12.2 s | 8.6 s | 2.9 s | 8.8 s |
| 4 | 2 | after | 7.4 / 10.7 | 17.7 s | 0.45 | 7.2 s | 5.0 s | 3.4 s | 2.6 s |

The new script ran at the higher maximum load in both pairs with 4
branches (2.1-2.6 more), so its gain there is a lower bound.

Same output: after each run, every push landed once on its branch, no
lock was left, and the refs of `pub.git` and `all.git` equal those of a
fresh build from the same upstream (8 of 8 runs).

Findings:

1. The branch lock hold drops from 5.9-8.8 s to 1.7-2.6 s (3.4-4.2x),
   and the solo push from 7.4-8.6 s to 3.8-5.0 s.
2. Gain in wall time: 1.95x and 1.78x with 2 branches; 1.65x and 1.56x
   with 4 branches.
3. The refresh (2-4 s) now costs more than the push-back under its lock
   (about 1.5-2.6 s). With 4 branches, the refresh rounds run at the
   same time and share the josh and mirror locks and the CPU (median
   3.4-3.7 s against 1.8-2.2 s solo).
4. What would help next: the refresh in the push (a push that returns
   before its refresh; not taken, it breaks M1, §8.6 item 1), and the
   S1 state load at the base in the hook (about 0.5 s).

### 8.5 Gate or mirror

| | Gate in front of josh-proxy (§7.4) | Mirror per audience (§8) |
|---|---|---|
| Store behind restricted reads | josh-proxy: every object of the monorepo | Only the filtered histories of the audience |
| What stops a hidden read | Request parsing: exact URL allowlist, `--check-wants`, gzip decode | The object is not in the store (G6', also with `allowAnySHA1InWant`) |
| Effect of a parser bug | Full leak | None: the server has no hidden object to send |
| `have` existence oracle | Yes: ACK for a hidden ID (§7.4 issue 2) | No ACK is possible for an object the store does not have (by construction; not measured) |
| Pusher identity at the upstream hook | Needs a new channel (signed header) | Set by the push-back from the mirror's auth (G4'a, G4'c) |
| Push of a path outside the filter | josh-proxy drops it, exit 0 (G4) | Refused with a message (G4'b) |
| josh-proxy pack-slot bug | Applied to 26.8.28 (one proxy process, about 16 pushes); fixed in 26.12.4 (`docs/josh.md` §9.5) | Does not apply: no josh-proxy; 30 pushes pass (L1) |
| Components on the read path | Gate and josh-proxy | `git http-backend` only |
| Freshness | Live: josh filters on request | After the refresh (inside the push for push-backs and post-receive) |
| Storage | One josh cache | Builder plus one store per audience |
| Push cost | One proxy push | 2 `josh-filter` runs plus the refresh (one batched `josh-filter` process); one lock per upstream branch, one refresh round per branch at a time (1M files: solo push 3.8-5.0 s, median push 4.6-7.2 s with 2-4 branches, §8.4 T1) |
| Access control | Per user and per filter URL, in the gate | Per repo, in any Git host |
| Cross-layer message leak | Yes (G5) | Yes (G5') |
| Branches | All | Configured patterns, default `main` and `release/*` (B1-B5) |

Verdict: **go on the fixture** for the mirror. It meets G1', G2', G3',
G4', G6' with no request parsing, and it removes §7.4 issues 2, 4 and 5.
Measured on the large repos (§8.7): a refresh costs 1-7 s when a push
changes a leaf layer. With the batched filter (§8.8), a push that
changes all 200 layers at 1M files costs 2.4-2.6 s (43 s before). The lock, branches and
gc are in place (K1-K4, B1-B5, GC1).

### 8.6 Open issues

1. **Lock.** Done: stale-lock takeover, kill-safe push-back (§8.2, K1-K4),
   one lock per upstream branch and the refresh after the lock (§8.2,
   C2-C4; 1.5x throughput with two branches on the fixture, 1.3-2.2x with
   2-4 branches at 1M files, §8.4 T1), and the refresh per branch
   (§8.2, C5, A2; refresh of one push 1.8-2.2 s with 2 or 4 branches at
   1M against 2.4-5.6 s, wall time 1.0-1.4x, §8.4). A per-layer lock
   is not safe: the push-back moves a shared upstream branch. The
   holder refreshes its lock while it runs (§8.2), so a critical section
   may be longer than the timeout. The longest section measured is the
   first `build` at 1M files and 200 layers, 104 s (§8.7); a refresh
   server holds the lock for one round only. Across hosts, only the
   timeout detects a dead holder, and it trusts the clocks.
   Left:
   - Pushes to one branch still wait for each other, and every push
     waits for one refresh round of its branch. A push could return
     before its refresh (the other mirrors then lag), but that breaks
     M1. It also breaks case A2: the refs of a newly secret layer must
     be gone when the push returns. It breaks the C3 remedy "fetch,
     rebase and push again", because the mirror can still be behind.
     And a refresh request then has no waiter to run its round
     (`request-refresh` in `scripts/audience-mirror.nu`), so it needs
     a polling job and an alert on the age of a request. Decided
     2026-12-28: keep the push synchronous (M1). More speed only
     through changes that keep M1 (the items below, or a lower fixed
     cost per refresh, item 2), and only if a push-rate target needs
     it.
   - The push-back held its branch lock 6-11 s at 1M. Done: one
     `git cat-file` for the S3 lookups and the copy before the lock:
     1.7-2.6 s, wall time 1.6-2.0x (§8.4, cheaper push-back). Left
     under the lock: fetch, ACL, two josh-filter runs (about 0.5 s) and
     the upstream push (about 1 s, of which the hook 0.7 s).
   - Compare-and-swap push (not built). Compute the reverse filter
     without the branch lock, on private refs, and push upstream with
     `--force-with-lease=<branch>:<old tip>`; a push that loses the race
     runs again. The josh lock still serializes the josh-filter runs
     (josh-filter 26.12.4 opens its sled cache in one process at a time).
   - Batch the queue (not built). One holder handles all waiting
     push-backs of one branch in one upstream push.
2. **Scale.** Measured in §8.7 and §8.8. The refresh cost does not grow
   with the history. Done: one `josh-filter -g` process filters all
   changed layers and branches (§8.8): 21 s to 0.6 s for 200 layers at
   1M. Left: the fixed cost of the fetch, `layer acl` and the push.
3. **Branches.** Done for configured patterns (§8.2, B1-B5). Left: a
   mirror user cannot create or delete an upstream branch (by design:
   the branch also holds hidden layers); create it upstream. A layer ID
   that ends like a mirrored branch name (`a/release` and `release/*`)
   would give two equal mirror refs; the refresh stops with an error.
   Branch names with `*` in other places than the end are not supported.
4. **Revocation.** A layer that leaves an allowlist loses its ref and its
   objects (`gc --prune=now`). Its review refs (§10.7) go before the
   gc, also those of a review push that runs during the revocation
   (§10.7, A3-A5). A user who moves to another audience only
   needs a change in the host's repo permissions. Data that a user has
   already fetched stays with that user, as with every revocation.
5. **Housekeeping.** Done: `audience-mirror.nu gc` (GC1). Small pushes
   arrive as loose objects (`transfer.unpackLimit`); the host must run
   `gc` from a timer. A gc repacks a whole mirror under all locks, so
   pushes wait during it.
6. **Upstream access.** The upstream must still be closed to restricted
   users (§2.3). The mirror host needs only repo-level permissions.
   Decided 2026-12-30 (§9 question 4): the upstream is a self-hosted
   bare repo with a pre-receive hook, not GitHub. The push-back gives
   `LAYER_READERS` to a local `git push` as environment variables
   (`scripts/audience-mirror.nu`). Only a local transport takes them to
   the upstream hook. Restricted users lose host pull requests and CI
   statuses. Review path: decided 2026-12-30, review refs on the
   audience mirror (§10, option a2); built (§10.7).
7. **Test tool.** `git-http --auth` checks no password. A real host gives
   the auth and `REMOTE_USER`.
8. **Times.** Measured on a loaded machine (see §8.4, §8.7); repeat on an
   idle one.

### 8.7 Refresh cost at scale (2026-12-26)

`mise run audience-mirror-scale` (`scripts/audience-mirror-scale.nu`)
generates a repo with `fixtures/gen-large.nu`, then makes every layer
outside `group0/` secret (`readers = ["@secret"]`). States, one audience
each: `all` (readers `@secret`: every layer), `pub` (readers `""`: only
`group0/l0` passes `layer acl`; the other `group0/` layers include a
secret layer), and at 100k also `full` (as `all`, with every
`josh-filter` run: the refresh before the skip). The upstream has
`layer hook pre-receive`. Each upstream commit changes one file, either
in `group0/l0` (in the closure of every layer) or in a layer that no
layer includes (leaf). Same machine as §8.4, load average about 57 from
other jobs, so times are upper bounds.

Build (first filter of the whole history):

| Repo | Audience | Mirror refs | Build | Mirror | Builder |
|---|---|---|---|---|---|
| 100k files, 50 layers | `all` | 50 | 12.6-20.1 s | 10 MiB | 12 MiB |
| 100k files, 50 layers | `pub` | 1 | 3.6-7.1 s | <1 MiB | 10 MiB |
| 1M files, 200 layers | `all` | 200 | 104 s | 112 MiB | 140 MiB |
| 1M files, 200 layers | `pub` | 1 | 19 s | 1 MiB | 112 MiB |

Refresh after one upstream commit (100k: 6 commits, the range of 3 per
kind; 1M: 4 commits, 2 per kind):

| Repo | Audience | Commit in | `josh-filter` runs | Filter step | Refresh total |
|---|---|---|---|---|---|
| 100k / 50 | `full` (no skip) | `group0/l0` | 50 | 6.8-8.3 s | 8.0-9.5 s |
| 100k / 50 | `all` | `group0/l0` | 50 | 10.1-10.2 s | 11.2-11.7 s |
| 100k / 50 | `full` (no skip) | leaf | 50 | 2.3-3.0 s | 3.6-5.5 s |
| 100k / 50 | `all` | leaf | 1 | 0.34-0.44 s | 1.8-2.4 s |
| 100k / 50 | `pub` | either | 0-1 | 0.18-0.32 s | 1.0-1.9 s |
| 1M / 200 | `all` | `group0/l0` | 200 | 37.1 s | 42.8-45.3 s |
| 1M / 200 | `all` | leaf | 1 | 0.27-0.57 s | 3.2-6.6 s |
| 1M / 200 | `pub` | either | 0-1 | 0.11-2.3 s | 2.1-6.9 s |

Push-back through `pub` (one layer, includes the upstream hook and the
refresh): 7.3-9.9 s at 100k, 22.8-26.2 s at 1M.

Findings:

1. The refresh does not grow with the history: the josh cache in the
   builder makes each run filter only the new commits (commits 1, 3 and
   5 cost the same).
2. Before the skip, each refresh ran one `josh-filter` per allowed layer:
   45-60 ms for a layer with no new content, 135-280 ms with new
   content. So the cost grew with the number of layers on every push.
3. With the skip, the cost grows with the number of layers that the
   commit changes (the closure of the changed paths). A commit in a leaf
   layer: 1 run instead of 50 (filter step 2.3-3.0 s to 0.34-0.44 s at
   100k). A commit in a layer that every layer includes still runs all
   (185 ms per layer at 1M: 37 s for 200).
4. Correctness: after each commit, the refs of `full.git` and `all.git`
   are equal. A `--verify` run (100k, 4 commits) also filtered each
   skipped layer and got the same tip every time.
5. What stays: `layer acl` (0.2-0.9 s at 100k, 1.4-3.5 s at 1M, once per
   audience and branch), the fetch, the push, and the start of `nu`. At
   1M the ACL step is the largest fixed cost. The push-back runs the ACL
   twice (plan, then refresh). Fixed on 2026-12-27, see below.

**`layer acl` reads only the `LAYER.toml` files (2026-12-27).** The
cost of `layer acl` did not depend on the principal. It loaded the full
file list (`git ls-tree -r`: 83 MB of output and a 1M-entry map at 1M
files) and used only the `LAYER.toml` blobs. A model A filter needs
only the layer configs (closure, nesting, `readers`). Now a
`git diff-tree` from the empty tree with a `LAYER.toml` pathspec gives
those blobs: Git walks the trees and prints one line per layer. Repos
from `fixtures/gen-large.nu` (seed 1) with `readers` added to the
layers outside `group0/` (four reader sets). 9 principals, best of 3
runs, CPU s (`layer` and its `git` children) / wall s / max RSS MiB,
load average about 26 from other jobs:

| Repo | Before | After |
|---|---|---|
| 100k files, 50 layers | 0.08-0.10 / 0.14-0.31 / 32 | 0.03-0.05 / 0.06-0.10 / 13 |
| 1M files, 200 layers | 0.57-0.67 / 0.68-0.98 / 269 | 0.16-0.17 / 0.18-0.23 / 57 |

Same output: `layer acl` with no flag, `--ids` and `--url` for each
principal gives byte-identical output before and after (27 outputs per
generated repo, 24 on the fixture). The 1.4-3.5 s in finding 5 was
measured through `nu` at a load average of about 57; it includes the
start of the process.

### 8.8 Batched filter (2026-12-27)

**What josh-filter 26.8.28 supports.** The CLI takes one filter and one
input. It has no option for many filters with one ref each:

- A second positional argument is the input, not a second filter.
- A workspace filter (`:[a=::x/,b=::y/]`) gives one tree and one ref,
  not one ref per part.
- The josh cache (`josh/` in the repo) persists across calls, and the
  builder already reuses it. A run without new commits still costs one
  process: open the repo, load the cache, walk the refs.
- `-g <query>` runs a GraphQL query in one process. Each field
  `rev(at: "<ref>", filter: "<filter>") { hash }` gives the filtered tip.
  The filtered commits go into the repo with the same cache as a normal
  run. One query can have many fields (aliases `f0`, `f1`, ...). This is
  the batch mode.

Quirks of `-g`: the CLI also applies its positional filter to its
positional input and prints that tip first (so the script passes `:/`
and an existing branch: a builder `HEAD` that does not resolve stops the
call); an error in any field (bad filter, unknown ref) gives `null` for
the whole result and exit 0; a filter that keeps no commit gives the zero
ID. The script checks each field, falls back to one call per layer if one
is missing, and does not set a ref for a zero ID (as `--update` does).

**Overhead vs work** (100k files, 50 layers, load average about 27):

| Case | One process per layer | One `-g` process |
|---|---|---|
| 50 layers, no new commit (warm cache) | 1.8 s (36 ms per call) | 50-77 ms |
| 50 layers, one new commit (4 commits; with a `git rev-parse` per call) | 3.9-12.4 s | 0.18-0.67 s |
| 50 layers, cold cache, 402 commits | 3.4 s | 1.2 s |

The cost per layer is almost all process start. The filter of one new
commit is a few ms per layer. The tips of the two modes are equal in each
case, the `-g` commits exist in the repo, and `git fsck
--connectivity-only` passes.

**Parallel calls** were not needed: the batch removes the per-process cost
that parallel calls would only spread over cores. Concurrent
`josh-filter` runs on one cache are not possible: a probe with 11
parallel runs (§8.2, `josh` lock) shows that a second process fails at
once on the sled cache lock, and no run gives a wrong tip. So the `josh`
lock serializes the runs.

**Results.** `mise run audience-mirror-scale` now has four states:
`full` (no skip, one process per layer: the refresh before §8.2 skip),
`serial` (skip, one process per layer: the refresh before this change),
`all` (skip and batch: now), and `pub`. All in the same run, load average
12-16. 100k: 6 commits, 3 per kind; 1M: 4 commits, 2 per kind.

| Repo | Commit in | Refs filtered | Filter step, `serial` | Filter step, `all` | Refresh, `serial` | Refresh, `all` |
|---|---|---|---|---|---|---|
| 100k / 50 | `group0/l0` | 50 | 4.8-5.4 s | 0.24-0.46 s | 5.3-6.5 s | 0.7-1.5 s |
| 100k / 50 | leaf | 1 | 0.17-0.19 s | 0.18-0.22 s | 0.6-1.3 s | 0.6-1.0 s |
| 1M / 200 | `group0/l0` | 200 | 20.7-21.2 s | 0.50-0.68 s | 22.8-23.5 s | 2.35-2.57 s |
| 1M / 200 | leaf | 1 | 0.26-0.29 s | 0.23-0.28 s | 1.8-2.1 s | 1.7-1.8 s |

| Repo | Build, `serial` (200 or 50 processes) | Build, `all` (1 process) |
|---|---|---|
| 100k / 50 | 6.1 s | 1.7 s |
| 1M / 200 | 34.0 s | 11.6 s |

Same output: after each commit, the refs of `full.git`, `serial.git` and
`all.git` are equal (the script stops if not), at 100k and at 1M.

What stays: a commit in a layer that every layer includes now costs about
as much as a leaf commit. The refresh is now bound by the fetch, `layer
acl` and the push (about 0.6 s each at 1M). Push-back through `pub` (one
layer, no gain from the batch): 3.0-3.8 s at 100k, 12.1-13.0 s at 1M,
lower than §8.7 because the load was lower.

## 9. Open questions for the project owner

1. Do file names and the existence of a secret layer have to be hidden, or
   only content? If only content, option c with real IDs (Phase 4, jj
   backend) becomes simpler and keeps signatures. Decided 2026-12-28:
   hide names and existence, with one mirror per audience (§8). Option
   c needs read ACLs on a server, and no such server exists.
2. A public push that breaks a hidden layer (§6.3 rule 4): refuse with a
   redacted message, or accept and notify the owners of S? Decided
   2026-12-30: accept, and notify the owners of S (built: spec §8 rule
   10, `layer notify`). A
   refusal tells the pusher that a hidden layer depends on the path,
   against the decision to hide existence (question 1). W1 already
   accepts "P changes a file that S overrides" (§6.2).
3. Is the cross-layer message leak acceptable with a message rule, or must
   a commit that touches a secret layer be split (which breaks
   atomicity)? Decided 2026-12-30: accept the leak, with the message
   rule (§7.1 item 3) and a pre-commit and pre-receive warning (W2,
   spec §8 rule 11). The author and the date leak too.
4. Can the monorepo host be closed to restricted users, with all daily
   access through the mirror of their audience (§8)? A hosted service
   may make this hard. Decided 2026-12-30: close it. The upstream is a
   self-hosted bare repo with a pre-receive hook, not GitHub. Reason:
   only a local transport takes `LAYER_READERS` from the push-back to
   the upstream hook (§8.6 item 6). Restricted users lose host pull
   requests and CI statuses. Review path for their pushes: decided
   2026-12-30, option (a2) of §10; built (§10.7).
5. Who maps a user to `readers` names? Open: moved to `PLAN.md` §5
   question 15.
6. Must a secret layer sit in the middle of the tree? Open: moved to
   `PLAN.md` §5 question 16.

## 10. Review path for restricted users (decided 2026-12-30, (a2), built)

Status: decided 2026-12-30 by the project owner: build option (a2),
review refs on the audience mirror (§10.6). It is built and tested
(§10.7, e2e RV1-RV18). Option (a1), a forge web UI on top of it, is
built too (§10.7, `docs/review-forge.md`, e2e group F). §10.1-§10.6 keep the proposal text
as the record of the decision. It answers the open point of `PLAN.md`
§5 question 3 and §8.6 item 6.

Marks: **(repo)** is a fact from a file in this repo. **(gen)** is
general knowledge about other tools. It is not tested here.

### 10.1 Problem

- A restricted user works only through the mirror of its audience. A
  push to a layer ref goes to the upstream branch at once, through the
  push-back (§8.2 step 5) (repo).
- The upstream checks only the hook rules: S1, E10, E12, rule 10 and
  W2 (spec §8) (repo). Spec §8 rule 7 says: "Review by owners is a
  code-review rule, not a push rule" (repo). No step makes an owner
  look at the change.
- The upstream is a self-hosted bare repo (§9 question 4). So
  restricted users have no host pull requests, no review and no CI
  statuses (§8.6 item 6) (repo).
- The mirror pre-receive refuses each ref that is not a layer ref
  (`not-a-layer-ref` in `scripts/audience-mirror.nu`) (repo). So a
  user cannot store a change for review on the mirror today.

| ID | Requirement |
|---|---|
| V1 | The owners of each changed layer can review and approve the change before it reaches the upstream. |
| V2 | CI runs on the change before the merge, and the author sees the result. |
| V3 | The author and the audience learn nothing of hidden layers (§1.2): not from CI output, approvals or refusals. |
| V4 | M1 stays: a push that reaches the upstream returns when all mirrors have the commit (§8.2). |
| V5 | One history: the upstream stays the only source. Review data never makes a second line of commits. |

### 10.2 Constraints from the current design

1. Commit IDs differ between the mirror and the upstream (§8.3)
   (repo). An approval of a mirror commit does not name the upstream
   commit. The push-back makes the upstream commit only at merge time
   (§8.2 step 4) (repo).
2. Model A layer filters keep real paths: remap is opt-in (`PLAN.md`
   §5 question 2) (repo). The reverse filter copies the hidden subtrees
   of the parent (§8.2 step 4) (repo). So the diff of the upstream
   commit is the diff of the mirror commit, and their `git patch-id`
   is the same (gen: patch-id hashes only the diff).
3. S3 cannot run in a CI that does not have the hidden layers (spec §8
   rule 8: "Rule 9 (S3) does not apply") (repo). `layer hook ci`
   applies rule 10 with `--author-readers` and writes hidden errors to
   `--notify-out` (`src/main.rs`) (repo).
4. A hidden-layer owner cannot block a restricted change in a way that
   the author sees. A block tells the author that a hidden layer
   depends on the path. This is the reason for rule 10 (§9 question 2)
   (repo). Hidden owners get the notify record and fix forward.
5. A CI job of a secret layer must run on trusted runners. Its logs
   are a leak path (§1.1, row CI) (repo).

### 10.3 Options

**(a) Review refs on the audience mirror.** The author pushes to a
review ref on its own mirror, for example
`refs/review/layer/<id>/<branch>/<topic>`. The mirror stores the ref.
It does not push back. Owners fetch the ref and review the projected
diff. The merge is a push of the approved commit to the layer ref:
the existing push-back. Two variants:

- (a1) A self-hosted forge per audience mirror (gen: Forgejo and Gitea
  have pull requests, review, branch protection and CI runners). The
  forge holds the mirror repo. Its merge must run the push-back. Gen:
  these forges run server-side repo hooks on a merge, with their own
  pusher variables, not `REMOTE_USER`. Not tested here. Gen: Gerrit has
  native `refs/for/<branch>`, but its submit does not run repo hooks,
  so it needs a plugin for the push-back.
- (a2) A minimal tool in `scripts/audience-mirror.nu`. The mirror
  pre-receive accepts the review namespace. An owner approves with a
  push of `refs/review/.../<topic>/approve/<user>` at the reviewed
  commit. The mirror auth gives the user (`REMOTE_USER`) (repo). The
  hook writes an approval only for that user, and only if the user is
  an owner of a changed layer. No signature is necessary: the mirror
  host is trusted. Comments stay out of band (mail, chat) or go in
  notes.

CI for (a) runs in two zones:

- Audience CI runs on the projected tree (a clone of the review ref).
  It can run on runners that the audience can see. It runs `layer
  check` on the view and the tests of the readable layers. The author
  sees its output.
- Trusted CI runs next to the builder. It makes the upstream candidate
  with the reverse filter, as the push-back step 4 does, but it does
  not push. It runs `layer hook ci --base <upstream tip> --head
  <candidate> --author-readers <audience readers> --notify-out <log>`
  and the full build. The author sees only the jobs of readable layers.
  A hidden failure goes to the notify log, as rule 10 does. This is the
  only place where secret-layer checks run before the merge. The
  upstream hook runs S3 again at the merge.

**(b) One forge in front of the upstream, with projected pull requests
per audience.** The forge holds the full monorepo. Each audience sees a
filtered diff of each pull request. Gen: no common forge has read
rights per path; Gerrit has rights per ref only [gerrit-acl]. So the
forge must make the projections itself. Each page, API call, search
index, notification and fetch of `refs/pull/*` is a leak path. Every
hidden object is behind restricted reads, as with the gate (§8.5: a
parser bug is a full leak) (repo). It opens the upstream to restricted
users, against §9 question 4 (repo). Its merge does not give
`LAYER_READERS` to the hook unless someone changes the forge: only a
local transport takes the variables (§8.6 item 6) (repo).

**(c) Owner approval checked in the pre-receive.** The review is out
of band, for example patches by mail (gen: `git format-patch`, `git
send-email`, `git am`). An owner signs an approval of the patch-id of
the change (constraint 2) with an SSH or GPG key (gen: Git signs with
SSH keys since 2.34). The approval goes in a commit trailer or a note.
The upstream hook gets a new rule: a change to the own files of layer X
needs a valid approval by an owner of X. This changes spec §8 rule 7.
A trailer changes the commit ID, so the author amends after the review.
A note ref is not a layer ref, so the mirror refuses it today (repo).
CI can be a second approver: a trusted CI key signs the patch-id after
a green run.

**(d) Post-push review and revert.** Pushes stay direct. The upstream
post-receive adds one review record for each accepted push and changed
layer, as the notify log does (spec §8 rule 10) (repo). `layer notify
list` shows the records to the owners. An owner acknowledges or
reverts. Trusted CI runs on the upstream after the push. The author
sees no CI result.

### 10.4 Comparison

| | (a1) forge per mirror | (a2) review refs, minimal | (b) one forge, projections | (c) signed approval in hook | (d) post-push review |
|---|---|---|---|---|---|
| Reviewer sees | Projected diff, web UI, comments | Projected diff with `git fetch`, `git log -p`, `git range-diff` | Full or projected diff, web UI | Patch by mail | Upstream commit, after the push |
| What leaks | Nothing new: the forge holds only the audience mirror. If one forge serves many audiences, its repo ACL guards the secret mirrors | Nothing new: review refs hold only audience objects | Hidden objects through each forge read path | Nothing new | Nothing new |
| CI | Forge runners on the projected view; trusted CI posts a redacted status | Audience CI on the review ref; trusted CI on the candidate | Full CI on the upstream; each status redacted per audience | None before the merge, unless CI signs an approval | Trusted CI after the push only |
| Secret checks (S3, hidden builds) | Trusted CI; S3 again in the upstream hook | Trusted CI; S3 again in the upstream hook | In the forge, full tree | Upstream hook only | Upstream hook, CI after the push |
| M1 impact | None for review pushes (no upstream). Merge = push-back: M1 as today, inside the forge merge (gen: forge hook timeouts; push-back 3.8-5.0 s solo at 1M, §8.4 T1) | None for review pushes. Merge = push-back: M1 as today | Needs a new forge-to-mirror sync; not designed | None: one more hook check | None |
| One history | Kept: review refs stay in the mirror | Kept | Kept, but forge refs hold full commits | Kept | Kept |
| Ops cost | One forge (database, users, runners) per audience | Mirror refs; a timer deletes old review refs | One custom forge: high | Key registry for owners and CI | Lowest |
| Git compatibility | Plain Git plus forge UI | Plain Git | Plain Git plus forge UI | Plain Git plus signing and mail setup | Plain Git |
| Work to build | Spike: the forge merge runs the push-back with the right identity; map forge users to owners and readers | Medium: hook namespace, approve and merge rules, CI glue | Large: path ACLs in a forge | Medium: hook rule, approval format, key registry, spec change | Small: record kind, `ack` exists |
| Meets V1-V5 | All, if the spike passes | All | Fails V3; breaks §9 question 4 | V1, V3-V5; V2 weak | V3-V5 only |

### 10.5 Rules for every option

1. Review refs and approvals are not layer refs. They never go to the
   upstream and never start a push-back.
2. Revocation (§8.6 item 4) also deletes the review refs of a layer
   that leaves the allowlist, before `gc --prune=now`. Else the review
   refs keep its objects (case A2, §8.4).
3. The merge check binds an approval to the exact commit (a2) or to
   its patch-id (c). A rebase needs a new approval. A policy can keep
   the approval when the patch-id stays the same.
4. A hidden owner never blocks a restricted change in a visible way
   (constraint 4). Hidden breakage goes to the notify log.
5. Messages of the review tool follow §6.3 rule 3: no hidden path,
   layer ID or message. A comment of a hidden owner is a policy risk,
   the same as the commit message rule (§7.1).
6. The time of a trusted CI run is a weak side channel: hidden builds
   make it longer. Report the status only when all jobs end.

### 10.6 Recommendation

Build **(a2)**: review refs on the audience mirror, approvals that the
mirror hook writes from the mirror auth, the merge through the existing
push-back, and trusted CI on the reverse-filtered candidate.

Reason:

- It keeps M1 and one history as they are. Review pushes do not touch
  the upstream. The merge is the push-back that §8.4 tests.
- It adds no trusted component behind restricted reads. The mirror
  holds only audience objects (§8.5).
- It uses built parts: push-back steps 1-4, `REMOTE_USER` and
  `users.tsv`, `layer hook ci --author-readers --notify-out` and the
  notify log.
- It works with each Git client, and agents can use it.
- (a1) can come later on the same refs, for a web UI, if the forge
  spike passes. (d) stays as the safety net: the notify log exists.
  (c) is the fallback when review must work without the mirror host,
  for example for patches by mail.

First build step: the mirror pre-receive accepts
`refs/review/layer/<id>/<branch>/<topic>` for an allowed layer on a
mirrored branch. The commit must descend from the layer ref. Only the
user who made the topic can move or delete it. The hook stores the ref.
It does not push back and does not refresh. Revocation deletes the
review refs of the layer. Test it in `scripts/audience-mirror-e2e.nu`:
a stored review ref with no upstream change, a refused write by another
user, and the delete on revocation. Next steps: `approve/<user>` refs
with the owner check; a merge rule that needs an owner approval of each
changed layer and a green trusted CI record; then the trusted CI
runner.

### 10.7 What is built (2026-12-30, follow-ups 2026-12-31)

All steps are plain `git push` commands to the mirror of the user's
audience. The mirror's pre-receive and post-receive hooks
(`scripts/audience-mirror.nu`) apply the rules. The user is
`REMOTE_USER` from the mirror auth. `users.tsv` maps the user to owner
names, as for the push-back (§8.2 step 5).

**Topic.** `git push origin HEAD:refs/review/layer/<id>/<branch>/<topic>`.
A topic name has letters, digits, `.`, `_` and `-`. The hook accepts the
ref when:

1. The mirror has the layer ref `refs/heads/layer/<id>/<branch>`. The
   refresh makes this ref only for a layer that the audience may read
   on a mirrored branch. So the hook reads no ACL and does not contact
   the upstream.
2. The pushed commit descends from that layer ref.
3. The pusher created the topic. A move or a delete by another user is
   refused.

The hook stores the ref only. No push-back, no refresh, no upstream
contact. The mirror post-receive does not refresh for a review ref.

**Creator record.** The state directory holds one symlink per topic:
`review/<audience>/<topic ref>`, with the user as its target. The hook
creates it with `ln -s`, so of two pushes that create one topic, one
wins. The state is trusted and never served, so no user can forge the
record. The commit metadata of the topic is not used: the author sets
it. A refused push removes the record that it created. A delete of the
topic removes the record.

**Approval.** An owner fetches the topic and pushes its tip to
`refs/review-approvals/layer/<id>/<branch>/<topic>/<user>`. A separate
namespace is necessary: Git cannot store `<topic>` and `<topic>/...`
as two refs. The hook accepts the ref when the last part is the pusher,
the pusher is not the author, the commit is the topic tip, and the
pusher owns one of the required layers of the topic (below). Owners: the
`owners` of the layer's `LAYER.toml` and of each layer above it, as
`Repo::resolved_owners` computes them, read from the upstream copy in
the builder, never from the topic. A user can delete only an own
approval.

**Required layers.** The topic layer, and each layer that the topic
changes in the projected view of the audience. The hook takes the paths
of the diff from the merge base of the layer ref and the topic tip to the
tip. A path belongs to the deepest directory above it that has a
`LAYER.toml` in the builder copy of the branch. Only layers that the
audience may read (`layer acl`) count. The view has no other path, and a
hidden owner uses the notify log (§10.5 rule 4). Example: a platform
topic that changes `platform/` and `core/` needs an approval by a
platform owner and by a core owner. One approval counts for each layer
that its user owns. The topic layer stays required also when the topic
changes only other layers, because the merge moves its layer ref.

**Approval store.** The approval refs are the store. An approval is
valid only while its commit is the topic tip. A new push to the topic
makes it invalid. The post-receive also deletes it, so `git ls-remote`
shows no stale approval. `review list` (on the mirror host) shows each
topic with its creator, tip, valid and stale approvals, the approvals
that each required layer has and needs (`core 0/1`), the last use, the
audience CI result at the tip and the last trusted CI result.
`--nuon` prints NUON for scripts.

**Policy.** Per mirror, in the `review` record of its audience entry in
`config.nuon`. `review config` sets it under the `refresh` lock. A
rebuild (`build`) keeps it.

| Key | Default | Scope | Effect |
|---|---|---|---|
| `requiredApprovals` | 1 | mirror | Approvals per required layer, each by a different owner of that layer who is not the author. |
| `layers.<id>.requiredApprovals` | the mirror value | layer | The count for one layer. |
| `keepOnSamePatch` | false | mirror | A push that moves the topic keeps an approval when the patch-id stays (§10.5 rule 3). |

The defaults give the rules from before the policy. With
`keepOnSamePatch`, the post-receive compares the patch-id (`git
patch-id --stable`) of the diff from the merge base with the layer ref to
the old commit and to the new tip. It moves each approval with the same
patch-id to the new tip and deletes the others. So a rebase onto a moved
layer ref, or an amend that changes only the commit metadata, keeps the
approval. A change of the diff drops it. The merge check does not
change: it reads approvals at the tip.

**Merge.** `git push -o review=merge origin :refs/review/.../<topic>`,
by the author or an owner of the topic layer. The mirror sets
`receive.advertisePushOptions` (`build`). The delete names the topic tip
that the client saw. The hook:

1. Checks that the topic tip is still that commit.
2. Needs, for each required layer, `requiredApprovals` approvals at that
   commit by owners of the layer who are not the author. The refusal
   names each layer that lacks approvals.
3. Runs the push-back of the tip to the layer ref (§8.2 steps 1-5) with
   the identity of the author. After the reverse filter (step 4) and
   before the upstream push, trusted CI runs `layer hook ci --base
   <upstream tip> --head <candidate> --author-readers <audience readers>
   --author-owners <author owners> --notify-out review/ci-notify.tsv` in
   the builder. Each run adds a `merge` line to `review/ci.tsv`. A failure
   refuses the merge, and nothing goes upstream. The output drops the
   commit column (upstream commit IDs).
4. Git deletes the topic. The post-receive refreshes the branch (the
   inflight marker of the topic ref records it) and deletes the
   approvals. When the merge push returns, all mirrors have the commit
   (M1). The layer ref is the author's commit, as for a direct push.

An error that the candidate adds in a layer that the audience cannot
read does not fail CI (spec §8 rule 10). It goes to
`review/ci-notify.tsv`, and the upstream hook records it in the notify
log at the merge, as for a direct push. A hidden-layer owner is never
in the audience mirror of the topic, so it cannot see, approve or
block the topic.

**Audience CI on the topic.** The mirror post-receive starts `review
ci-run` for each created or moved topic. The run is in the background:
`sh` detaches it, and its output goes to `review/ci-run.log`, so the push
does not wait for it. It runs `layer hook ci --base <layer ref> --head
<topic tip> --author-readers <audience readers> --author-owners <author
owners>` in the mirror. The mirror holds only what the audience may
read, so the run sees no hidden layer. It adds a `topic` line to
`review/ci.tsv` (columns `time audience topic author head result kind
ms`). It does nothing if the topic moved or went before the run started.
`review list` shows the result at the current tip, or `pending`. This
result is for the author and the reviewers. The merge does not read it:
the trusted CI on the upstream candidate (step 3 of the merge) stays and
is still required. On the fixture a run takes 0.13-0.15 s, and a topic
push takes 0.3-0.4 s.

**Cleanup.** `review gc --state <dir> --older-than <days> [--audience
<name>]` deletes each topic with no push and no approval for that many
days, with its approvals and creator record. The mtime of the creator
record is the last use: a topic push and an approval set it. The command
also deletes approvals of no topic, topics with no creator record, and
creator records of no topic that are as old (a refused or killed push
leaves one). It works on each mirror with its mirror lock held. The
pre-receive checks each review push under the same lock and sets the
mtime before it releases the lock. So gc never deletes a topic between
the check of a push and its ref update. A topic that gc deleted first
refuses a stale push ("the topic moved or was deleted"), because the
hook compares the old value of the command with the ref. A second run
deletes nothing, so a timer can run it. The objects of a deleted topic
stay until the next `gc`; the audience may read them.

**Revocation.** When a refresh deletes a layer ref from a mirror, it also
deletes the review refs and creator records of that layer ref, before
the gc (§10.5 rule 2). This covers a layer that leaves an allowlist
(A1) and a deleted branch. The refresh holds the mirror lock for the
delete of the layer ref, the read and delete of the review refs, and the
gc. It deletes every review ref and creator record of a gone layer ref,
of any branch.

**Revocation during a review push (2027-01-01).** The pre-receive checks
a review ref under the mirror lock, but Git writes the ref after the
hook ends. So a refresh can revoke the layer between the check and the
write and not see the ref; if its gc runs after the write, the ref keeps
the objects of the layer. The fix is a check in the post-receive. A push
that wrote a topic or an approval takes the mirror lock, deletes each
review ref and creator record whose layer ref is gone, and runs `reflog
expire` and `gc --prune=now`. It starts no topic CI for a deleted topic.
The client sees `mirror: review: <ref>: its layer left this mirror
during the push; deleted`. Either the refresh saw the ref, or the check
sees the gone layer ref, so no ref of a revoked layer stays after the
push returns. The check runs first in the post-receive, with no other
lock held (no deadlock: the mirror lock is the lowest but `josh`).
Other cases:

- The gc runs before the write: Git loses the push quarantine
  (`--prune=now` removes old `tmp_objdir-*` folders) and refuses the
  push. The creator record of the topic goes with the refresh (A4).
- The push dies between the write and the check (a kill, a lost
  client): the next refresh round of any branch or the next `gc`
  deletes the ref and runs the gc (A3 shows the `gc` path).
- Cost: one mirror lock and one `for-each-ref` per review push. The gc
  runs only when a ref goes.
- A gc with `--prune=now` (refresh, this check, `gc`) can also remove the
  quarantine of another push in progress on the same mirror; that push
  fails and the user pushes again. This was already the case for the
  refresh.

Decision: four reviewers (C1 design fit and C2 runtime with the repo; F1
correctness and F2 skeptic with a brief only). Options: (A) the check in
the post-receive; (B) an inflight marker that makes the refresh wait for
the review push; (C) a `reference-transaction` hook that holds the mirror
lock from the check to the commit. Taken: A, with a sweep of all branches
in every refresh round and in `gc` (C1, C2, F1; F2: A, or C for a zero
window). B lets a user hold off a revocation, and a dead push delays it
by the marker timeout. C needs a second hook on every ref transaction
and must not wait for the lock that its own refresh holds. Reviewer facts
checked in the runs: a paused push loses its quarantine to a `gc
--prune=now` and fails with no ref (C2, A4); a refused or failed write
left the creator record before this fix (F1, F2; A4 fails without the
sweep).

**Tests.** `scripts/audience-mirror-e2e.nu`, group R, all pass:

| Case | Check |
|---|---|
| RV1 | A topic is stored; the upstream, the layer ref and the other mirror do not change; the creator record names the author. |
| RV2 | A topic for a layer that the audience cannot read is refused. |
| RV3 | A topic that does not descend from the layer ref is refused. |
| RV4 | Another user cannot move or delete the topic. |
| RV5 | Approvals by a non-owner, under another user's name and by the author are refused. |
| RV6 | An owner approves; a new push to the topic deletes the approval. |
| RV7 | A merge without an approval is refused. |
| RV8 | A merge with an approval: CI passes, both commits land upstream, both mirrors have them when the push returns, topic and approval are gone. A merge push takes 1.9-2.6 s on the fixture (the merges of RV8, RV10, RV13 and RV14 in several runs, loaded machine). |
| RV9 | A topic that edits a sealed path (E10): approved, the merge is refused by CI, the upstream does not change. The author then deletes the topic. |
| RV10 | A core topic breaks only the hidden vault layer: the vault user sees no review ref and cannot approve, CI passes, the output names no hidden layer, CI and the upstream record the error for the vault owners. |
| RV11, A1 | A vault topic and its approval are deleted when the vault audience loses the layer; the store has no vault object. |
| RV12 | The upstream and the builder have no review ref; the other audience has none of this mirror's review refs. |
| RV13 | A topic that changes platform and core: a platform owner approves, the merge is refused for core only, `review list` shows `platform 1/1` and `core 0/1`; a core owner (not a platform owner) approves, and the merge lands. |
| RV14 | Policy `layers.platform.requiredApprovals = 2`: one approval is refused ("it has 1"), a second platform owner approves, and the merge lands. |
| RV15 | `keepOnSamePatch` off: an amended push drops the approval. On: the layer ref moves, the author rebases the topic, and the approval moves to the new tip; a change of the diff then drops it. |
| RV16 | Topic pushes start audience CI in the background: a good topic passes, a topic that edits a sealed path fails (E10); `review list` shows both results. |
| RV17 | `review gc --older-than 7` deletes an old topic with its approval and record, and an old record of no topic; a fresh topic stays; a second run deletes nothing; the other mirror keeps its topic. |
| RV18 | A push to an old topic holds the mirror lock (test delay of 3 s) while `review gc` runs: gc waits for the lock, the push lands, and the topic stays with its record. `--older-than 0` then deletes every topic of the mirror. |

Group A, revocation during a review push (test points that wait for a
file, no sleep race: the review push stops after its pre-receive, the
refresh after it dropped the review refs and before its gc):

| Case | Check |
|---|---|
| A3 | Control, with the post-receive check off (test file `test-no-recheck`): bob creates a vault topic and vic approves an older one while vault loses `@vault-team`; both refs are written after the refresh dropped the review refs and before its gc. Both refs and the vault objects stay (the race). Then `gc` deletes the refs and the objects. |
| A4 | The revocation runs its gc while a topic push waits after its check: Git refuses the push, no ref, no creator record (it stayed before the fix), the store has no vault object. |
| A5 | A3 with the check on: both pushes exit 0 and print the delete; no review ref, no creator record, no vault object, no topic CI, no lock left. |

**Forge mode, option (a1) (built 2026-12-31).** A forge (Forgejo
17.0.5) serves one audience mirror as a web UI with pull requests. The
spike (`docs/review-forge-spike.md`) gave a conditional go; the build of
its conditions is `docs/review-forge.md`. Summary:

- An AGit push (`git push origin
  HEAD:refs/for/layer/<id>/<branch>/<topic>`) makes the pull request.
  Reviews in the web UI are the approvals; only reviews at the pushed
  head count.
- A fast-forward merge in Forgejo runs the (a2) merge policy
  (`merge-policy`, the same function as `review=merge`): owners per
  changed layer, counts, trusted CI, then the push-back with the author's
  identity and M1. A direct push or a web edit of a layer ref is a
  push-back with the pusher's identity.
- Two processes. The forge side (`forge hook`, a `#!/bin/sh` shim in the
  forge repo, the Forgejo OS user) never opens the state. It sends each
  push and merge as a request with a pack of the pushed objects through a
  spool directory. The mirror service (`forge serve`, the mirror user)
  runs one `forge handle` per request in a clean environment.
- Full split (2026-12-31, follow-up). The service never opens the forge
  repo. Forgejo makes the repo; the service fills and refreshes it with
  git over HTTP as a forge bot user (token in the state, sent as an HTTP
  header from a clean env). Forgejo writes its own repo, runs its own
  hooks and keeps its branch table. The forge hook sends no request for a
  bot push, and after a delete by the bot it runs the gc of the forge repo
  (revocation). A hostile `config` in the forge repo runs nothing in the
  service. No user can write a tag (a protected-tag rule that only the
  bot passes), and revocation also deletes tags and other refs that hold
  objects of no kept ref (`docs/review-forge.md` D23-D25).
- The service runs in its own sandbox too (e2e: `sandbox-exec`, writes
  only to the state, the upstream, the spool and its own mirrors; no read
  of the forge's files). The lock code uses `kill -0` instead of the
  setuid `/bin/ps`.
- The inflight marker of a forge merge names the layer ref, so a refresh
  between the upstream push and the forge's ref update leaves it.
- Every upstream push of a push-back runs under `env -i` with an
  allowlist: no inherited `core.hooksPath`, `GIT_CONFIG_*` or forge
  variable can skip the upstream hook.
- Users are keyed on the Forgejo user ID (`users.tsv` column
  `forge_id`); a rename is refused.
- Tests: `mise run audience-mirror-forge-e2e` (macOS; builds Forgejo
  once), group F of the e2e: FG0-FG11, FG7b, FR1 (race, with a negative
  control), FE1-FE1b (hostile env), FI1-FI2 (isolation), FH1 (hostile
  forge repo config, with a positive control), FS1 (service sandbox, with
  a negative control), FB1 (bot pushes), FL1 (lock stress: merge,
  refreshes and gc at once), FV1 (revocation through the forge, with its
  pull requests, an AGit push during it, tags and a renamed layer ref,
  `docs/review-forge.md` D20-D21, D24). Forgejo
  and its hooks run in one sandbox, the service in another. Not in `mise
  run ci`.
- Production step: Forgejo and the mirror service as two OS users
  (`docs/review-forge.md` §6).

**Later (not built).**

- The full trusted build and the tests of all layers on the candidate.
  Only `layer hook ci` runs today, on the topic and at the merge.
- Comments stay out of band.

## 11. Sources

Read on 2026-12-26.

- [git-uploadpack] git-config `uploadpack.*`:
  https://git-scm.com/docs/git-config#Documentation/git-config.txt-uploadpackallowAnySHA1InWant
  (saved copy outside the repo: `ecosystem/raw/git-config-uploadpack.adoc`).
- [gitnamespaces] gitnamespaces(7), section SECURITY:
  https://git-scm.com/docs/gitnamespaces
- [git-partial-clone] Partial clone design, dynamic object fetch:
  https://git-scm.com/docs/partial-clone
- [gitsubmodules] gitsubmodules(7): https://git-scm.com/docs/gitsubmodules
- [josh-proxy] josh-proxy guide, credentials and `--require-auth`:
  https://github.com/josh-project/josh/blob/master/docs/src/reference/proxy.md
  (saved copy: `ecosystem/raw/josh-proxy.md`).
- [josh-filters] Josh filter reference (stored filters, `:rev`, message
  templates, reverse filtering of `exclude`):
  https://github.com/josh-project/josh/blob/master/docs/src/reference/filters.md
  (saved copy: `ecosystem/raw/josh-filters.md`).
- [josh-pr-493] "feature: add simple (user, path) based access control",
  closed 2021-10-10, not merged:
  https://github.com/josh-project/josh/pull/493
- [josh-pr-561] "Permissions", closed 2025-11-24, not merged:
  https://github.com/josh-project/josh/pull/561
- [p4-protect] Perforce `p4 protect`, access levels `list` and `read`:
  https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/p4_protect.html
- [p4-describe] Perforce `p4 describe`, restricted changelists:
  https://www.perforce.com/manuals/v15.1/cmdref/p4_describe.html
- [gerrit-acl] Gerrit access controls (rights per ref):
  https://gerrit-review.googlesource.com/Documentation/access-control.html
- [copybara] Copybara README: https://github.com/google/copybara
- [git-crypt] git-crypt README, security and limitations:
  https://github.com/AGWA/git-crypt
- [jj-secret-backend] jj-lib `secret_backend.rs` ("a backend for testing
  ACLs"), read in the jj-git-backend 0.48.0 crate source; also
  https://docs.rs/crate/jj-lib/0.42.0/source/src/secret_backend.rs
- Piper ACLs: `research/google/README.md` §2.1 (source S1 there).
