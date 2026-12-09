# Ecosystem survey: Piper/CitC-like systems and partial checkout

Scope: open-source and industry systems that copy or approach Google's
Piper/CitC model, with a focus on checking out PART of a monorepo. Goal: inform
a monorepo shaped as a tree of layers, where each layer can be checked out
alone. jj (Jujutsu) and Google's own papers are covered in `../jj/` and
`../google/`.

Survey date: 2026-12-04. Repo status data (archived flag, license, last push,
latest release) comes from the GitHub REST API on that date (`gh api
repos/<owner>/<repo>` and `.../releases/latest`). Saved copies of key pages (`raw/` below) are
kept outside the repo, for copyright. Every source is listed in `sources.md`.

Rule: each claim has a link. A claim marked **UNVERIFIED** comes from a search
summary or memory, not from a page that I read.

---

## 1. Meta

### 1.1 Sapling SCM (client)

- **What:** A source control client used at Meta. It started as a Mercurial
  extension about 10 years ago and became its own system. The open-source client
  can clone and work with Git repos and GitHub.
  [fb-sapling-2022](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/)
- **Status:** Active. GPL-2.0 (website and ISL are MIT). 7.3k stars. The repo
  now resolves to `meta/sapling`. Latest release `0.2.20261103-145137+6282ac56`
  (2026-11-04). [gh-sapling](https://github.com/facebook/sapling),
  [sapling-releases](https://github.com/facebook/sapling/releases)
- **Architecture:** Three parts: the client, a virtual file system (EdenFS) and
  a server (Mononoke). In 2022 only the client was supported outside Meta.
  "Many of our scale features require using a Sapling-specific server."
  [fb-sapling-2022](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/)
- **Partial checkout:**
  - *Sparse profiles:* files committed in the repo that list `[include]` and
    `[exclude]` patterns. A profile can `%include` another profile, so
    profiles compose into a hierarchy. "Exclude rules override include rules."
    A `profile_directory` config sets where profiles live.
    [sapling-sparse.py](https://github.com/facebook/sapling/blob/main/eden/scm/sapling/ext/sparse.py)
    (copy: `raw/sapling-sparse-docstring.py.txt`)
  - Engineers get profile updates on checkout or rebase.
    [fb-sapling-2022](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/)
  - *Lazy history:* remotefilelog (2013), lazy trees (2017), segmented
    changelog (2020), on-demand commits (2021). The lazy commit graph needs
    no "deepen" command. [sapling-scale](https://sapling-scm.com/docs/scale/overview)
  - *Directory branching (2025):* `sl subtree copy|import|graft|merge` treats a
    directory like a branch. Copy metadata records source dir and revision,
    so full history is recoverable, and the monorepo still sees linear
    commits. [fb-dir-branching-2025](https://engineering.fb.com/2025/10/16/developer-tools/branching-in-a-sapling-monorepo/)
- **Scale:** "tens of millions of files, tens of millions of commits, and tens
  of millions of branches" (with server + VFS). Smartlog under 1 s at any repo
  size. [fb-sapling-2022](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/)
- **Limits:** Against a Git server, "some of these optimizations will not
  apply." [fb-sapling-2022](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/)
  Sparse profiles narrow the working copy only. The history stays full (lazy).

### 1.2 EdenFS (virtual file system)

- **What:** "a virtual filesystem designed for efficiently serving large
  source control repositories". Lazy file fetch. FUSE on Linux, NFSv3 on
  macOS, ProjFS on Windows. Change events through Watchman.
  [eden-overview](https://github.com/facebook/sapling/blob/main/eden/fs/docs/Overview.md)
- **Status:** "used in production within Meta" but "not yet supported for
  external usage"; OSS builds are for "unsupported experimentation".
  [gh-sapling](https://github.com/facebook/sapling)
- **Architecture, relevant to layers:** EdenFS keeps an **overlay** per
  checkout. "The term 'overlay' comes from the fact that it behaves like an
  overlay filesystem ... where local modifications are overlaid on top of the
  underlying source control state." Only *materialized* (possibly modified)
  inodes go in the overlay. All other content comes from source control on
  demand. [eden-glossary](https://github.com/facebook/sapling/blob/main/eden/fs/docs/Glossary.md)
  Checkout becomes O(changes), not O(repo).
  [eden-inodestorage](https://github.com/facebook/sapling/blob/main/eden/fs/docs/InodeStorage.md)
  (copies in `raw/`)
- **Limits:** Not supported outside Meta. Needs a server that gives file
  metadata (Mononoke gives sizes and SHA-1s so EdenFS need not load files).
  [eden-inodestorage](https://github.com/facebook/sapling/blob/main/eden/fs/docs/InodeStorage.md)

### 1.3 Mononoke (server)

- **What:** The Sapling server, mostly in Rust, built for "thousands of
  commits every hour across millions of files". Open-source build supports
  MySQL, SQLite, file and S3 blobstores.
  [mononoke-readme](https://github.com/facebook/sapling/blob/main/eden/mononoke/README.md)
- **Status:** "still in development". The GitHub export omits functions
  (Thrift APIs, MySQL failover, CacheLib). No config docs.
  [mononoke-readme](https://github.com/facebook/sapling/blob/main/eden/mononoke/README.md)
- **Role:** Push throughput and fast indexes (2017).
  [sapling-scale](https://sapling-scm.com/docs/scale/overview)

### 1.4 Mercurial at Facebook (2014), remotefilelog, narrowhg

- **Why Mercurial:** Git internals "would be difficult to work with for an
  ambitious scaling project"; Mercurial is modular Python. Facebook kept one
  repo for atomic refactors. [fb-hg-2014](https://engineering.fb.com/2014/01/07/core-infra/scaling-mercurial-at-facebook/)
- **remotefilelog:** clone/pull fetch only commit metadata; file contents come
  on demand from cache or server. Clone/pull 10x faster; server load down
  more than 10x. Needs "a reliable Mercurial server".
  [fb-hg-2014](https://engineering.fb.com/2014/01/07/core-infra/scaling-mercurial-at-facebook/)
- **hgwatchman:** status "more than 5x faster than Git's status".
  [fb-hg-2014](https://engineering.fb.com/2014/01/07/core-infra/scaling-mercurial-at-facebook/)
- **Narrow (narrowhg):** The `narrow` extension "create[s] clones which fetch
  history data for subset of files (EXPERIMENTAL)"; `hg tracked` edits the
  narrowspec. Imported into core Mercurial in 2018 from narrowhg revision
  cb51d673e9c5 and "marked extension experimental".
  [hg-narrow-import](https://lists.mercurial-scm.org/pipermail/mercurial-devel/2018-February/110545.html)
  The design: only filelogs inside the spec are kept; changelog and manifest
  stay full unless "ellipsis" (holey history) is used, where the server
  squashes unrelated commits. Renames across the boundary are not traced;
  merges that change outside files are refused.
  [hg-narrowclone-plan](https://wiki.mercurial-scm.org/NarrowClonePlan)
  (the page is a plan and may be out of date). **UNVERIFIED:** narrowhg came
  from Google; the source header credits Google (search summary only; the
  hg web server blocked my fetch).

---

## 2. Microsoft

### 2.1 GVFS / VFS for Git

- **What:** Virtualizes the file system under a Git repo. Objects download
  only when needed; Git considers only the files the user touched. Needs
  Windows 10 1607+, the `microsoft/git` fork, and a server with the GVFS
  protocol. [vfsforgit-readme](https://github.com/microsoft/VFSForGit)
  (copy: `raw/vfsforgit-README.md`)
- **Status:** **Not archived** (correction to the brief). MIT. Latest release
  `v2.0.26281.1` (2026-10-08), last push 2026-12-04 (GitHub API). The README
  says: "for new deployments, we strongly recommend you consider Scalar
  instead of VFS for Git." [vfsforgit-readme](https://github.com/microsoft/VFSForGit)
- **Scale (2017):** Windows repo about 3.5M files, about 300 GB, about 4,000
  engineers, 8,421 pushes/day, 1,760 official builds/day; P80 clone 127 s.
  [bharry-2017](https://devblogs.microsoft.com/bharry/the-largest-git-repo-on-the-planet/)
- **Limits:** Windows-only file system driver, forked Git, special server
  protocol. [vfsforgit-readme](https://github.com/microsoft/VFSForGit)

### 2.2 Scalar

- **What:** Started as a fork of VFS for Git, then shrank to a thin CLI over
  core Git features: partial clone, background prefetch, sparse-checkout,
  fsmonitor, commit-graph, multi-pack-index, incremental repack.
  [scalar-readme](https://github.com/microsoft/scalar) (copy:
  `raw/microsoft-scalar-README.md`)
- **Status:** `microsoft/scalar` repo kept only for links and tests (last
  release 2021-03-24). Scalar now ships in `microsoft/git` and is "Part of the
  git suite" upstream. [scalar-readme](https://github.com/microsoft/scalar),
  [git-scalar](https://git-scm.com/docs/scalar)
- **Partial checkout:** `scalar clone` clones "only commit and tree objects"
  and enables sparse-checkout with only top-level files; `--full-clone`
  turns that off; background maintenance on by default.
  [git-scalar](https://git-scm.com/docs/scalar)
- **Scale:** Windows repo over 3M index entries, over 100 GB compressed, 90M
  objects; a GVFS clone downloads about 15 GB. Office developers need about
  700k of 3M files. `git status` 12.2 s to 1.5 s with fsmonitor.
  [scalar-intro](https://devblogs.microsoft.com/devops/introducing-scalar/)

### 2.3 Git partial clone (`--filter`)

- `blob:none` fetches all commits and trees, blobs on demand; the most used
  option. `tree:0` fetches only commits; switching commits and path history
  are expensive; for throwaway CI only. Shallow clones: "Fetching from shallow
  clones can cause more harm than good!"
  [gh-partial-clone](https://blog.github.com/open-source/git/get-up-to-speed-with-partial-clone-and-shallow-clone/)
- `sparse:oid=<blob-ish>` "uses a sparse-checkout specification contained in
  the blob ... to omit blobs that would not be required for a sparse checkout".
  `sparse:path` was dropped for security.
  [git-rev-list](https://git-scm.com/docs/git-rev-list)
- Server side: `uploadpack.allowFilter`; each filter (including `sparse:oid`)
  can be allowed or banned with `uploadpackfilter.<filter>.allow`.
  [git-config-uploadpack](https://github.com/git/git/blob/master/Documentation/config/uploadpack.adoc)
- **Limit:** a partial clone keeps the same commits and SHA-1s; it only defers
  objects. It is not a separate history per subtree.
  [josh-faq](https://github.com/josh-project/josh/blob/master/docs/src/faq.md)
- **UNVERIFIED:** `clone --filter=sparse:oid` was historically buggy and is
  not accepted by major hosts (2019 mailing-list and GitLab issue in search
  results only).

### 2.4 sparse-checkout cone mode

- Cone mode: you name directories; you get everything under them plus files in
  leading directories. Non-cone mode uses gitignore patterns with "inherent
  quadratic performance problems". Out-of-cone files stay tracked with the
  SKIP_WORKTREE bit. [git-sparse-checkout](https://git-scm.com/docs/sparse-checkout)
- Rule detail: `set A/B` includes `A/B/**`, `A/*` files and root files. Cone
  patterns go into two hashsets, so matching is about O(M + N·d); a 5-minute
  match fell to under 1 s. With `--filter=blob:none` you download only what the
  cone needs. [gh-sparse-2020](https://blog.github.com/2020-01-17-bring-your-monorepo-down-to-size-with-sparse-checkout/)

### 2.5 Sparse index

- The index stores one directory entry (a tree) for each out-of-cone directory.
  Needs cone mode. On a 2M-file repo: `git status` 1.3 s to under 200 ms;
  index 180 MB to under 10 MB. Commands without integration expand the full
  index. [gh-sparse-index](https://blog.github.com/open-source/git/make-your-monorepo-feel-small-with-gits-sparse-index/)

### 2.6 git maintenance

- Tasks: prefetch, commit-graph, loose-objects, incremental-repack, gc,
  pack-refs. The `incremental` strategy disables gc and runs commit-graph and
  prefetch hourly, loose-objects and incremental-repack daily, pack-refs
  weekly. [git-maintenance](https://git-scm.com/docs/git-maintenance)

---

## 3. Subtree projection and sync tools

### 3.1 Josh ("Just One Single History") — most relevant

- **What:** "fast, reversible Git history transformation" so that any part of
  a repo can be shown as an independent repo, "preserving history and ability
  to contribute". Ships the `josh` CLI and `josh-proxy` (HTTP/SSH proxy with
  shared cache and GraphQL API).
  [josh-readme](https://github.com/josh-project/josh)
- **Status:** Active. MIT. Latest release `r26.08.28` (2026-08-28), last push
  2026-12-04 (GitHub API). 2.0k stars.
- **Architecture:** A filter maps a commit to a new commit, so a filtered
  history is a normal Git history. A persistent cache makes re-filtering cost
  "proportional to the number of changes since the last run". Filters are a
  restricted DSL so that they are reversible.
  [josh-intro](https://github.com/josh-project/josh/blob/master/docs/src/intro.md)
- **Filter syntax (selection):** `:/a` (subdir to root), `::a/` (keep at
  path), `:prefix=a`, composition `:[:f1,:f2]` ("overlaying the outputs";
  "The first filter that consumes a file is the one deciding"), `:exclude[..]`,
  `:invert[..]`, scope `:<X>[..]`, stored filter `:+path` (reads
  `path.josh`), `:workspace=a`, globs `::**/X`, history filters `:linear`,
  `:rev(...)`, `:prune=trivial-merge`, message rewrite, `:hook=`.
  [josh-filters](https://github.com/josh-project/josh/blob/master/docs/src/reference/filters.md)
  (copy: `raw/josh-filters.md`)
- **Workspaces:** "persisted, versioned filters". A `workspace.josh` file in a
  directory maps other monorepo paths into it, e.g. `modules/lib1 =
  :/library1`. A change made to `modules/lib1` in the workspace is pushed back
  to `library1/` in the monorepo; other workspaces pull it. "Each workspace is
  an isolated view, but they all share the same underlying history."
  [josh-workspaces](https://github.com/josh-project/josh/blob/master/docs/src/guide/workspaces.md)
- **Partial checkout:** `git clone http://josh/monorepo.git:/path/to/library.git`
  gives a repo with only that subtree and only the commits that touch it; fetch
  and push both work. [josh-usecases](https://github.com/josh-project/josh/blob/master/docs/src/usecases.md)
- **Plain git clients:** yes through `josh-proxy`. The proxy is "semantically
  stateless"; several instances can share load.
  [josh-proxy](https://github.com/josh-project/josh/blob/master/docs/src/reference/proxy.md)
- **Limits:**
  - Adding a new mapping needs a server-side commit (`git push -o create`)
    and then `git pull --rebase`, because the client lacks the mapped content.
  - Removing a mapping leaves a copy: "Effectively creating a fork of that
    code".
  - Josh recommends code review because it creates commits on the server.
  [josh-workspace-ref](https://github.com/josh-project/josh/blob/master/docs/src/reference/workspace.md)
  - Mapping changes add synthetic merges (`no-splice` turns them off).
  [josh-filters](https://github.com/josh-project/josh/blob/master/docs/src/reference/filters.md)
  - No published scale numbers in the docs I read.

### 3.2 Copybara

- **What:** "a tool used internally at Google. It transforms and moves code
  between repositories." Apache-2.0. Git is the only fully supported repo type.
  State is stored "in the destination repository (As a label in the commit
  message)", so any runner gets the same result.
  [copybara-readme](https://github.com/google/copybara)
- **Modes:** `SQUASH` (one commit), `ITERATIVE` (each change),
  `CHANGE_REQUEST` (import a pending PR to the source of truth),
  `CHANGE_REQUEST_FROM_SOT`. Labels such as `GitOrigin-RevId` track the last
  imported change. `reversible_check` verifies transforms invert.
  [copybara-reference](https://github.com/google/copybara/blob/master/docs/reference.md)
- **Status:** Active; latest release `v20261123` (2026-11-23) (GitHub API).
- **Limits:** A batch sync job, not a live view. One side is the source of
  truth.

### 3.3 git subtree

- `split` builds a synthetic history with only commits that touch `<prefix>`;
  repeated splits give identical IDs. `--rejoin` makes later splits
  incremental; `--squash` imports one commit instead of history. Without
  rejoin, "this can take a long time" on large projects.
  [git-subtree](https://github.com/git/git/blob/master/contrib/subtree/git-subtree.adoc)
- Josh calls itself "a much faster implementation of `git subtree split`"
  and says `git subtree` is only fast with squash.
  [josh-faq](https://github.com/josh-project/josh/blob/master/docs/src/faq.md)

### 3.4 git submodules

- A gitlink in the superproject pins one commit of a separate repo; histories
  stay separate. Git docs name repo size, "partial trees" in fetch, and access
  control as reasons to split with submodules.
  [gitsubmodules](https://git-scm.com/docs/gitsubmodules)
- **Limit for layers:** no atomic commit across layers; each layer is its own
  repo. [gitsubmodules](https://git-scm.com/docs/gitsubmodules)

### 3.5 git-filter-repo

- "a versatile tool for rewriting history", "now recommended by the git
  project" over filter-branch. `--path src/` plus `--to-subdirectory-filter`
  extracts a subproject. It is a one-time rewrite in a fresh clone.
  [filter-repo](https://github.com/newren/git-filter-repo)
- Josh FAQ: filter-repo is more flexible; Josh adds incremental and
  bidirectional filtering. [josh-faq](https://github.com/josh-project/josh/blob/master/docs/src/faq.md)
- Status: last release v2.47.0 (2024-12-04) (GitHub API).

### 3.6 Google `repo` and manifests (Android)

- XML manifest: `remote`, `default`, `project` (`path`, `revision`,
  `groups`), `include`, `extend-project`, `superproject` (work in progress),
  `submanifest` (a child client with its own `default-groups`). Projects in
  group `notdefault` are not downloaded; `--groups=` selects at init. Local
  manifests in `.repo/local_manifests/*.xml`.
  [repo-manifest](https://gerrit.googlesource.com/git-repo/+/HEAD/docs/manifest-format.md)
- Status: active (last push 2026-12-03, Apache-2.0) (GitHub API mirror).
- 2015: Google said narrow clones had no timeline, so they "split repos and
  use a tool called repo". [szorc-gitmerge-2015](https://gregoryszorc.com/blog/2015/05/12/notes-from-git-merge-2015)

### 3.7 west (Zephyr)

- A manifest repo; each manifest commit pins commits of all projects.
  Recursive `import` of manifests from other projects ("This process recurses
  if necessary"), first definition wins. `groups` + `group-filter` skip
  projects on `west update`. [west-manifest](https://docs.zephyrproject.org/west/latest/manifest.html)
- Status: Apache-2.0, v1.5.0 (2025-09-23) (GitHub API).

### 3.8 meta and mani

- **meta:** repo `mateodelnorte/meta` now redirects to `gitkb/meta`. "Meta makes
  multi-repo architectures feel like monorepos"; `.meta.yaml` lists repos;
  "treats repos as peers, not hierarchy". MIT, v0.4.1 (2026-12-03).
  [meta-readme](https://github.com/gitkb/meta)
- **mani:** "manage multiple repositories and run commands across them";
  `mani.yaml` with projects and tasks; flat list, auto-discovers sub-dirs with
  `.git`. MIT, v0.32.1 (2026-05-15). [mani](https://github.com/alajmo/mani)

### 3.9 Monorepo-to-polyrepo splitters (splitsh/lite)

- "a faster implementation of the `git subtree split` command"; keeps a cache
  of split commits; "two splits of the same code always results in the same
  history and the same sha1s"; outputs "read-only standalone repositories".
  MIT, v2.0.0 (2023-10-26). [splitsh-lite](https://github.com/splitsh/lite)
- **Laravel:** `bin/split.sh` runs `splitsh-lite --prefix=...` per component
  and force-pushes to `illuminate/*` repos.
  [laravel-split](https://github.com/laravel/framework/blob/13.x/bin/split.sh)
  (copy: `raw/laravel-split.sh.txt`)
- **Symfony:** `splitsh.json` maps about 200 subtree names to paths, e.g.
  `"framework-bundle": "src/Symfony/Bundle/FrameworkBundle"`.
  [symfony-splitsh](https://github.com/symfony/symfony/blob/8.3/splitsh.json)
  (copy: `raw/symfony-splitsh.json`)
- **Limit:** one-way. Contributions go to the monorepo, not the splits.

---

## 4. Other VCS ideas

### 4.1 Pijul (patch theory)

- Stores changes, not snapshots. "for any two changes A and B, either A and B
  can be applied in any order, or A depends on B, or B depends on A."
  [pijul-why](https://pijul.org/manual/why_pijul.html)
- **Partial clone:** each change records the files it touches; pulling only
  the changes for file x gives the dependency closure (A, B, E in the example)
  with no rehash. [pijul-partials-2020](https://pijul.org/posts/2020-12-19-partials)
- **Monorepo:** an extra root level lets you merge unrelated repos into
  subdirectories and keep commutation; "not all commands related to this
  feature are implemented." [pijul-monorepos-2022](https://pijul.org/posts/2022-01-07-monorepos)
- **Status:** still beta: `1.0.0-beta.26` (2026-10-30), GPL-2.0-or-later
  (crates.io API). **UNVERIFIED:** `clone --path` bugs (#757, #882) still
  open (search summary only).

### 4.2 Perforce (Helix Core / P4) client views and streams

- **Client views:** map depot paths to workspace paths. "-" excludes, "+"
  "overlay[s] previous mappings", "a later mapping in a view always overrides
  an earlier mapping", "&" maps one depot file to several places (read-only).
  [p4-views](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/views.html)
- **Stream paths:** `share`, `isolate`, `import` (sync only), `import+`
  (submit allowed), `import&`, `exclude`. Virtual, sparse and task streams
  always inherit the parent view; sparse streams "always have an overlay
  mapping". [p4-stream-paths](https://help.perforce.com/helix-core/server-apps/p4guide/current/Content/P4Guide/streams.paths.html)
- **Stream components:** a stream view can include other streams as
  components, `readonly` (optionally pinned `@change`), `writeimport+` or
  `writeall` (writable since 2022.2). Nesting to any depth; no cycles; the
  most restrictive type in a chain wins. Off by default
  (`dm.stream.components`). Client views only, not branch views.
  [p4-stream-components](https://help.perforce.com/helix-core/server-apps/p4guide/current/Content/P4Guide/stream-components.html)
- **Limit:** centralized and proprietary; the view is server state, not a
  file in the code tree.

### 4.3 Plastic SCM / Unity Version Control

- **Xlinks:** a directory entry that points to a directory in another repo at a
  pinned version. Read-only or writable (`wXlink`). "Partial Xlinks are read
  only because writable partial Xlinks overcomplicate merges." Do not use
  partial read-only Xlinks with Gluon.
  [unity-xlinks](https://docs.unity.com/unity-version-control/xlinks)
- **Gluon partial workspaces:** `cm partial configure +/path` loads,
  `-/path` unloads; folders with only some files loaded go to "manual mode".
  **UNVERIFIED** (search summary of
  [unity-gluon-configure](https://docs.unity.com/en-us/unity-version-control/gluon/configure-workspace);
  the Gluon overview page I fetched had no detail).

### 4.4 Mercurial narrow / sparse

See 1.4. Sapling's sparse profile format (with `%include`) descends from the
Mercurial sparse extension.
[sapling-sparse.py](https://github.com/facebook/sapling/blob/main/eden/scm/sapling/ext/sparse.py)

### 4.5 Git LFS

- Large-file extension (Go). `lfs.fetchinclude` / `lfs.fetchexclude` (and
  `-I`/`-X`) restrict which paths' LFS objects are fetched.
  [lfs-fetch](https://github.com/git-lfs/git-lfs/blob/main/docs/man/git-lfs-fetch.adoc)
  Active; v3.8.1 (2026-10-22) (GitHub API). Path filtering for big blobs
  only, not for history.

### 4.6 Company write-ups

- **Twitter (2015):** monorepo "Used to be 3 repos"; custom index format; file
  monitor; wanted sparse repos but "haven't gotten to that yet". Second-hand
  notes. [szorc-gitmerge-2015](https://gregoryszorc.com/blog/2015/05/12/notes-from-git-merge-2015)
- **Uber:** GitFarm runs Git in pre-warmed sandboxes; Go monorepo clone about
  15 min, 40+ GB disk; "currently operates exclusively on full repository
  checkouts". [uber-gitfarm](https://www.uber.com/blog/gitfarm-as-a-service/)
  SubmitQueue treats changes to disjoint package sets as independent (search summary, UNVERIFIED).
  [uber-submitqueue](https://eng.uber.com/blog/bypassing-large-diffs-in-submitqueue/)
- **Canva (2022):** ~500k files, ~60M LOC; fsmonitor, `feature.manyFiles`,
  scheduled maintenance, sparse checkout to drop generated `.xlf` files (~70%
  of files), team sparse patterns built from the Bazel graph. `git status`
  10 s to 3 s. [canva-500k](https://www.canva.dev/blog/engineering/we-put-half-a-million-files-in-one-git-repository-heres-what-we-learned/)
- **Shopify:** the post found covers merge queues, not checkout (search summary, UNVERIFIED).
  [shopify-mergequeue](https://shopify.engineering/introducing-the-merge-queue)
- **Stripe:** ~50M lines of Ruby; selective tests from recorded file access
  (LD_PRELOAD), ~5% of tests per build on average.
  [stripe-ste](https://stripe.dev/blog/selective-test-execution-at-stripe-fast-ci-for-a-50m-line-ruby-monorepo)

### 4.7 Affected-target computation (which layers a change touches)

- **Turborepo:** `--filter=[main...my-feature]` runs tasks for packages
  "affected by your changes". [turbo-run](https://turborepo.dev/docs/crafting-your-repository/running-tasks)
- **Nx:** git diff `--base/--head`, then select tasks whose inputs include a
  changed file; `dependsOn` alone does not mark a task affected.
  [nx-affected](https://nx.dev/docs/features/ci-features/affected)
- **bazel-diff:** hash every target ("canonical SHA256 ... all attributes and
  inputs") at two revisions and diff the maps.
  [bazel-diff](https://github.com/Tinder/bazel-diff)
- Relevance: a layered tree can use the same idea: a layer is affected if a
  path under it, or an input it imports, changed.

---

## 5. Overlay and layered file system ideas

- **OverlayFS:** upper over lower tree; upper wins; lower can be read-only;
  deletions are whiteouts in the upper (search summary of the kernel doc, UNVERIFIED wording).
  [kernel-overlayfs](https://www.kernel.org/doc/html/latest/filesystems/overlayfs.html)
- **OCI layers:** each layer is a changeset; whiteouts `.wh.<name>` and opaque
  `.wh..wh..opq`; "One or more layers are applied on top of each other".
  [oci-layer](https://github.com/opencontainers/image-spec/blob/main/layer.md)
- **VCS use:** EdenFS uses the overlay idea for local edits over a source
  control snapshot (see 1.2). Josh composition `:[...]` and Perforce `+`
  mappings are overlays at the tree/view level (first-wins in Josh,
  later-wins in Perforce). I found no mainstream VCS that stacks *versioned*
  layers like OCI. `maw-workspaces` (agent workspaces on git worktrees,
  v0.61.0) came up in search; its docs page does not show an overlay backend.
  [maw](https://docs.rs/crate/maw-workspaces/latest)
- **Nix:** no source read. **UNVERIFIED** that it is relevant beyond
  content-addressed store paths.

---

## 6. Comparison table

| System | Partial checkout mechanism | Server needed? | History model per subtree | Plain git clients? | Maturity |
|---|---|---|---|---|---|
| Sapling + sparse profiles | In-repo profiles with `%include`; lazy history | Git host works; scale features need Mononoke | Full shared history (lazy) | No (Sapling client; talks to Git servers) | Prod at Meta; OSS client active |
| EdenFS | Virtual FS, lazy fetch, overlay for edits | Yes (Mononoke-like) | Full shared history | No | Not supported outside Meta |
| Sapling `sl subtree` | Directory = branch (copy/merge with metadata) | No | Linear in monorepo; copy metadata recovers history | No | New (2025) |
| Mercurial narrow | Narrowspec; filelogs only for spec; optional ellipsis | Yes (narrow-aware) | Full changelog, partial filelogs, or ellipsis | No | Experimental |
| VFS for Git | ProjFS virtualization | Yes (GVFS protocol) | Full shared history | No (`microsoft/git`) | Maintained; not for new deployments |
| Scalar | blob:none + cone sparse + maintenance | Partial-clone server | Full shared history | Yes (Git ships it) | Mature |
| git partial clone + cone + sparse index | Object filter + cone dirs | Host must allow filters | Full shared history (same SHAs) | Yes | Mature (sparse:oid weak, UNVERIFIED) |
| **Josh** | Filtered repo per path or `workspace.josh` | josh-proxy (or local CLI) | **Separate synthetic history per view, bidirectional** | **Yes via proxy** | Active, small project |
| Copybara | Transform + copy between repos | CI job | Destination history, rev-id labels | Yes | Google-internal origin, active |
| git subtree / splitsh-lite | Split to synthetic repo | No / push target | Synthetic per subtree, deterministic | Yes (read-only splits) | Mature, one-way |
| git-filter-repo | One-time rewrite | No | New history | Yes | Mature, one-off |
| Submodules | Separate repos via gitlink | No | Independent repos | Yes | Mature, no atomic commits |
| repo / west | Manifest + groups; recursive imports/submanifests | No (plain git hosts) | Independent repos pinned by manifest | Yes | Mature |
| meta / mani | Config lists repos | No | Independent repos | Yes | Active, flat |
| Pijul | Path-scoped dependency closure of patches | No | Commuting patches, no rehash | No | Beta |
| Perforce views/streams/components | Server views; `+` overlay, `-` exclude; nested components | Yes (central) | Central depot; stream inheritance | No (Git Connector exists, UNVERIFIED) | Mature, proprietary |
| Plastic Xlinks / Gluon | Pinned dir links; partial workspaces | Yes | Per-repo | No | Mature, proprietary |
| Git LFS | Path include/exclude for big blobs | LFS server | n/a | Yes | Mature |

---

## 7. Closest prior art to a layered tree monorepo

1. **Josh (workspaces + filter DSL).** It is the only open-source tool that
   gives each view its own clonable Git history *and* pushes changes back
   into one monorepo. `workspace.josh` is a versioned file in the tree that
   maps other paths into a view, so a layer can declare "I include layers X
   and Y at these paths". Composition `:[..]` is an ordered overlay, and
   stored filters `:+path` let one definition reuse another. Plain Git clients
   work through `josh-proxy`. Gaps: new mappings need a server-side commit;
   no published scale numbers; synthetic merges on mapping changes.
   [josh-workspaces](https://github.com/josh-project/josh/blob/master/docs/src/guide/workspaces.md),
   [josh-filters](https://github.com/josh-project/josh/blob/master/docs/src/reference/filters.md),
   [josh-workspace-ref](https://github.com/josh-project/josh/blob/master/docs/src/reference/workspace.md)
2. **Perforce streams with stream components and overlay views.** The model
   is closest in *shape*: streams inherit views from parents, components
   nest to any depth with readonly/writable types, the most restrictive type
   in a chain wins, and `+` mappings overlay earlier ones (later wins). This
   is a layer tree with access rules. Gaps: centralized, proprietary,
   configuration lives in server specs, not in the code tree.
   [p4-stream-components](https://help.perforce.com/helix-core/server-apps/p4guide/current/Content/P4Guide/stream-components.html),
   [p4-stream-paths](https://help.perforce.com/helix-core/server-apps/p4guide/current/Content/P4Guide/streams.paths.html),
   [p4-views](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/views.html)
3. **Sapling sparse profiles (with `%include`) on a lazy-history client, plus
   EdenFS overlay.** Profiles are versioned files in the repo that include
   other profiles, so "check out layer L" is "enable profile L", and the
   profile tree mirrors the layer tree. History stays one shared graph (no
   per-layer rewrite), which keeps atomic cross-layer commits. Directory
   branching (`sl subtree`) adds per-directory branching. The plain-Git
   equivalent is cone-mode sparse-checkout + `blob:none` + sparse index
   (Scalar defaults), but Git has no `%include` for cone sets.
   [sapling-sparse.py](https://github.com/facebook/sapling/blob/main/eden/scm/sapling/ext/sparse.py),
   [fb-dir-branching-2025](https://engineering.fb.com/2025/10/16/developer-tools/branching-in-a-sapling-monorepo/),
   [git-scalar](https://git-scm.com/docs/scalar)

Honorable mention: `repo` submanifests and west recursive imports give a
layer tree *of repos* (no atomic commits), and Copybara/splitsh give one-way
per-layer publishing.

---

## 8. Gaps

- No first-party Twitter source; only 2015 second-hand notes.
- Shopify: no checkout/VCS write-up found, only merge queues.
- Mercurial narrow/sparse docs: hg web servers blocked fetches (bot
  protection); used the 2018 import mail, the NarrowClonePlan wiki and the
  Sapling copy of sparse.py.
- Sapling's `sl sparse` doc page returned 404; used the source docstring.
- Gluon detail and Perforce Git Connector are UNVERIFIED.
- Josh: no benchmark or scale data in the docs read.
- Status of `clone --filter=sparse:oid` on GitHub/GitLab today is UNVERIFIED.
