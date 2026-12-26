# Secret layers, 2026-12-26

Status: design plus prototype (§7.4: conditional go). Answers `PLAN.md`
§5 question 3.

Question: can some layers be secret, so that a user who may not read them
gets no information from them, while the repo keeps one history and atomic
cross-layer commits?

Short answer:

- **Not inside one Git history that the user fetches.** A commit ID covers
  the full tree, so a user who has the real commits has, or can ask for,
  every object. A secret layer needs a server that gives the restricted
  user **other** commits (redacted) or **other** repos.
- **Recommended path:** a gate in front of josh-proxy that serves each user
  only an allowlist of exact layer filters, plus a pre-receive rule that a
  restricted push keeps hidden content. It reuses Phase 2b. It hides
  content and names. It leaks the messages, authors and dates of
  cross-layer commits, and it has new commit IDs.
- **Not recommended:** encrypted blobs (names, sizes and diffs leak; no
  merge, so model B rebase fails), and plain sparse checkout (hides
  nothing, spec §7.2).
- **Fallback:** a separate private repo on top of the public one, when the
  gate fails the go/no-go in §7.

Sources: tags in brackets, list in §9. Repo facts come from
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
| P deletes a file that S overrides | Policy (open question 2) | The override of S becomes E4 at the new commit. Spec §8 S1 refuses the push for a reason the pusher cannot see. |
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
   The full text goes to the server log and to the owners of the layer.
4. **No new errors (S1).** A public change can make a hidden layer fail
   (case "P deletes a file that S overrides"). Default: refuse with a
   redacted message (rule 3), so the tree stays valid. Open question 2.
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
2. Build option a: a gate with an exact-filter allowlist in front of
   josh-proxy, and S3 in the pre-receive.
3. Accept the cross-layer message leak, with a rule: a commit that touches
   a secret layer and a public layer must have a message that is fine for
   all readers. Optional: a hook warning.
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
| `layer acl <names> [--url <base>]` | `src/main.rs`; `tests/cli.rs` (`acl_lists_filters_of_readable_closures`, `check_reports_public_layer_that_includes_secret_layer`) |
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
nu scripts/josh-proxy-e2e.nu .work/gate-e2e --port 8831 --bin target/release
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
   audience (§4.1).
5. **Push identity.** The prototype sets `LAYER_READERS` in the upstream
   environment for all pushes (as `LAYER_OWNERS`). A real host must set
   it per pusher; josh-proxy forwards the user's credentials, but the
   gate drops them. The gate must pass the identity in another way, for
   example a signed header that the host maps (§2.1 step 6). The reader
   push in G5 is a local push with `LAYER_READERS=@vault-team`.
6. **S3 limits.** A non-fast-forward push (and a new branch from an old
   commit, as for S2 in `docs/josh.md` §8.2) by a restricted user is
   refused when a hidden layer changed since. An octopus merge whose
   parents differ in a hidden layer is refused. The full text of a
   redacted error is not logged on the server yet (§6.3 rule 3).
7. **Cost of `--check-wants`.** Each fetch makes one extra advertisement
   request to josh-proxy. Not measured on the large repos.
8. Not tested: the `jj-layer` crate tests with the new fixture layer
   (the crate was not built in this step).

## 8. Open questions for the project owner

1. Do file names and the existence of a secret layer have to be hidden, or
   only content? If only content, option c with real IDs (Phase 4, jj
   backend) becomes simpler and keeps signatures.
2. A public push that breaks a hidden layer (§6.3 rule 4): refuse with a
   redacted message, or accept and notify the owners of S?
3. Is the cross-layer message leak acceptable with a message rule, or must
   a commit that touches a secret layer be split (which breaks
   atomicity)?
4. Can the monorepo host be closed to restricted users, with all daily
   access through the gate (§2.3)? A hosted service may make this hard.
5. Who maps a user to `readers` names: the same source as `owners`
   (`docs/josh.md` §8.4 question 1)?
6. Are secret layers always leaves (nothing public above them, which R1
   gives), or must a secret layer sit in the middle of the tree?

## 9. Sources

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
