# Google: Piper, CitC and the surrounding system

Research notes for a layered monorepo (a tree made of layers that you can
check out one by one). Scope: Google only. jj, Sapling, VFS for Git and Josh
are covered elsewhere.

Every claim links to a source. The link labels (`[S1]`...) resolve to URLs at
the end of this file and in [sources.md](sources.md). "UNVERIFIED" marks a
claim that comes from a snippet, a third party, or my inference.

## 1. Scale numbers (with date)

| Metric | Value | Date | Source |
|---|---|---|---|
| Files in repo | ~1 billion (includes release-branch copies, deleted files, data) | Jan 2015 | [S1] |
| Unique source files | ~9 million | Jan 2015 | [S1] |
| Lines of source code | ~2 billion | Jan 2015 | [S1] |
| History | ~35 million commits | Jan 2015 | [S1] |
| Size | 86 TB | Jan 2015 | [S1] |
| Size | "over 80 TB of content and metadata" | book, 2020 | [S5] |
| Commits per workday | 16,000 human + 24,000 automated | 2015 | [S1] |
| Commits per workday | 15k human + 30k automated (45k) | talk, Sep 2015 (third-party notes) | [S4] |
| Commits per workday | 60,000 to 70,000 | book, 2020 | [S5] |
| Engineers | >25,000 | 2015 | [S1] |
| Engineers | ~50,000 | 2020 | [S5] |
| Read QPS | ~500k average, ~800k peak, mostly build/test systems | 2015 | [S1] |
| Weekly churn | ~15M lines in ~250,000 files | 2014 | [S1] |
| Data centers | 10, Paxos replication | 2015 | [S1] |
| CitC adoption | >80% of Piper users | 2015 | [S1] |
| Average CitC workspace | <10 files | 2015 | [S1] |
| Mercurial share | 2.5% of commits | 2017 | [S23] |
| Code Search | ~1.5 TB indexed, ~200 QPS, >1M queries/day, median <50 ms, index latency <10 s | book, 2020 | [S6] |
| TAP | >50,000 unique changes/day, >4 billion test cases/day | book, 2020 | [S10] |
| Code review | ~9M changes studied, median 24 lines changed, median 1 reviewer | 2018 | [S13] |
| Tricorder | ~50,000 review changes analysed/day | Jan 2018 | [S12] |

## 2. Components

### 2.1 Piper (the repository server)

What it does: stores one large repository ("google3", the third source layout)
and serves it to all tools. [S1] [S16]

How it works, as far as public:

- Built on standard Google infrastructure: first Bigtable, now Spanner. [S1]
- Spread over 10 data centers. Paxos keeps the replicas consistent. Caching
  and asynchronous operations hide network latency. Developers must be
  online. [S1]
- Replaced one Perforce instance on a single machine, with custom caching,
  that Google used for more than 10 years. Google moved from CVS to Perforce
  in 1999. [S1]
- Commit model: changes go to the repository "in a single, serial ordering".
  A change is a "changelist" (CL), "the equivalent of a Git commit". [S1] [S16]
- Each file has one name: a path, optionally with a revision number. [S1]
- Linear history: Code Search indexes "the linear Piper history" and can
  search any snapshot. [S6]
- Piper does not send the full repository to each developer, so binary
  artifacts in the repo are "fairly common". [S5]
- Create a client, add a file, commit an unreviewed change: about 15 s. [S5]
- Piper also works without CitC (local workspaces) and has "limited
  interoperability with Git". [S1]
- Storage model per file / per path in Bigtable or Spanner rows: NOT PUBLIC.
  The paper names the databases, not the schema. Spanner itself groups keys
  with a common prefix into a "directory", the unit of placement and
  replication [S15]; whether Piper maps paths onto Spanner directories is
  UNVERIFIED.
- Numbered CLs: CLs have numbers and Blaze users "sync their workspace back
  to an old change number" [S14]. Whether the numbers are global and
  monotonic is UNVERIFIED (Perforce numbers are; Piper replaced Perforce).

Permissions:

- File-level access control lists. Most of the repo is visible to all Piper
  users; key config and business-critical code can be restricted. [S1]
- Under 1% of files were access-controlled in 2016 (Wikipedia, citing the
  CACM footnote, which I could not read directly: UNVERIFIED). [S29]
- Read and write access is logged. A file committed by mistake can be
  purged, and read logs show who read it before. [S1]
- Ownership is separate from read access: "Each and every directory has a set
  of owners who control whether a change to files in their directory will be
  accepted." [S1]

### 2.2 OWNERS (write control per subtree)

- A subtree can have a file that lists its owners. Subdirectories inherit
  owners from parents; inheritance can be switched off. Each subtree needs at
  least two owners. [S14]
- "Code ownership is path-based; an owner of a directory implicitly owns all
  subdirectories as well." Even owners need a review. [S12]
- Piper is in-house, so Google enforces ownership at commit time, not with
  hooks or separate repos. "ownership is just a text file, not tied to a
  physical separation of repositories". [S5]
- Code owners can add custom presubmit analyses for their directories. [S1]
- Rosie and the LSC process use OWNERS to split and route changes; "global
  approvers" can approve any change in the repo. [S9]

### 2.3 CitC (Clients in the Cloud)

What it does: gives each developer a workspace that shows the whole repo
without a clone or sync. [S1]

How it works:

- A cloud storage backend plus a Linux-only FUSE file system. [S1]
- "Developers see their workspaces as directories in the file system,
  including their changes overlaid on top of the full Piper repository." [S1]
- "only modified files are stored in their workspace"; average workspace has
  fewer than 10 files. [S1]
- Workspaces are visible from any machine, and other developers and tools
  (cloud build, tests, Code Search, review) can read them. [S1]
- Every write is saved as a CitC snapshot, so a rollback is easy (talk notes,
  third party). [S4]
- A workspace is synced to a repo revision ("basically a fork"). [S4] Code
  Search searches the unchanged files of a workspace at the snapshot the
  workspace is synced to, and the changed files by brute force. [S6]
- A workspace snapshot can be shared for review; auto-commit after review and
  tests is possible; Code Search can edit a file through a CitC workspace. [S1]
- Mercurial runs "on top of a virtual FS which knows nothing about it"; the
  internal extension "srcfs/citc" gives hg the virtual FS. [S23]

### 2.4 Fig (Mercurial frontend over Piper)

- Glossary: "An internal developer workflow client for Piper built on
  Mercurial, now being succeeded by Jujutsu (jj)." [S16]
- 2015: Google worked with the Mercurial community to add scale features so
  hg can serve "a codebase the size of Google's". [S1]
- 2017 sprint notes, "State of hg at Google": [S23]
  - 2.5% of commits via Mercurial.
  - Uses `narrowhg`, `remotefilelog`, full `evolve`.
  - Linear history, no merges; "hg push starts a review, does not land a
    commit"; submit is a click in the web UI.
  - `hg citc newworkspace` creates a workspace that is a virtual file system.
  - "Update a file get the directory added to the narrow spec": the narrow
    spec grows automatically when you edit a directory.
  - `hg uploadchain` uploads the stack and attaches a review URL to each
    commit.
  - "mercurial would be sitting on piper, new state should not list millions
    of files"; "Google restricts what can be walked".
- 2023 slides say a clone takes a slice of the monorepo "sliced by both files
  and history", each hg commit becomes one CL in a chain (UNVERIFIED: from a
  search snippet, the PDF host failed TLS). [S26]
- 2014: a Google blog post on a Mercurial sprint describes the plan for
  shallow clones (part of history) and narrow clones (history of some files
  only). [S25] (Read from a search summary, not the full page.)

### 2.5 Code Search

- Central index, updated per commit; only touched files are re-indexed.
  Median commit-to-index latency under 10 s. [S6]
- Cross-references come from Kythe, which instruments the build and merges
  per-rule graphs. This index is rebuilt daily, not per commit. [S6]
- Indexes full Piper history (2.5x the resources); search at any snapshot,
  deleted code, blame, links to Critique. [S6]
- Index moved from RAM to flash; trigram, then suffix array, then sparse
  n-gram. [S6]
- Workspaces are searched brute force and evicted LRU. [S6]

### 2.6 Critique (code review)

- One LGTM plus enough approvals (owners) and no unresolved comments. [S8]
- An author uploads snapshots; reviewers diff any two snapshots. Upload runs
  Tricorder analyzers; review request and submit run presubmits. [S8]
- Workspaces are "stored in a FUSE-based filesystem, accessible beyond a
  particular developer's computer". [S8]
- Median 24 lines per change, median one reviewer, median review time under
  4 hours (2018). [S13]

### 2.7 TAP (presubmit and postsubmit testing)

- Presubmit: a fast subset chosen by each team; a pass means "95%+" chance to
  pass the rest. Postsubmit runs all affected tests asynchronously. [S10]
- Affected tests come from "a near-real-time version of the global dependency
  graph" kept by Forge and Blaze. [S10]
- Batching when load is high, then culprit finding by splitting the batch;
  automatic rollback when confident. [S10]
- Fewer affected tests means faster results, which pushes developers to make
  small changes. [S10]

### 2.8 Rosie and large-scale changes (LSCs)

- Rosie takes one large patch, splits it along project directories and
  ownership, tests each shard, sends each to owners, and commits on pass. [S1]
  [S9]
- "the largest atomic change possible counterintuitively decreases" as the
  repo grows; so LSCs are sharded. [S9]
- LSCs are 10 to 20% of changes in a typical project; the largest removed
  over 1 billion lines in three days. [S9]
- A formal LSC review process started in 2013. [S1]

### 2.9 Copybara (and MOE)

- Moves and transforms code between repositories. One repo must be
  authoritative. State lives in the destination as a commit-message label, so
  the tool is stateless. [S18]
- `origin_files`: glob of files read from the origin. `destination_files`:
  glob of files the migration manages; files outside it are never removed.
  [S19]
- Modes: `SQUASH`, `ITERATIVE`, `CHANGE_REQUEST` (import a pending change into
  the source of truth), `CHANGE_REQUEST_FROM_SOT`. [S19]
- `core.move` relocates a subtree; `reversible_check` verifies that the
  transforms can be inverted (default on for `CHANGE_REQUEST`). [S19]
- Predecessor MOE did "synchronizing, translating, and scrubbing" between
  repos (svn, hg, git), archived 2023. [S20]
- Third-party code lives under `//third_party` in google3; Google
  modifications of it go there too. [S17]

### 2.10 Blaze / Bazel (the build graph)

- BUILD files declare targets with `srcs`, `deps`, `visibility`. [S7]
- A package is a directory with a BUILD file. It holds all files below it
  "except those which themselves contain a BUILD file"; no file is in two
  packages. [S21]
- Visibility default is private; options `__pkg__`, `__subpackages__`,
  `package_group`, public. [S22] Google set new API visibility to private by
  default in 2011. [S1]
- Build steps are hermetic: only declared inputs go to the remote machine,
  so the build "can be relied on to know the true dependencies". Compilers are
  inputs too. [S14] [S12]
- BUILD files are checked in so the system finds dependencies "by analyzing
  only the build files rather than the source files". [S14]
- ObjFS (Bigtable + FUSE daemon) holds build outputs; Forge runs actions
  remotely. [S7]
- One-version rule for third-party code; 1:1:1 rule (one directory, one
  package, one target) for Java. [S7] [S5]
- How the build graph limits what a workspace needs: Blaze reads only the
  declared inputs, and CitC fetches files lazily, so a build touches only its
  transitive closure. The two facts are public; the claim that CitC fetch is
  driven by Blaze reads is my inference (UNVERIFIED).

### 2.11 Spanner (only as it relates to Piper)

- Piper runs on Spanner since its move from Bigtable. [S1]
- Spanner gives globally consistent reads at a timestamp and snapshot reads
  in the past. [S15] This matches a "read the tree at CL N" model, but the
  link is UNVERIFIED.
- A Spanner "directory" is a set of keys with a common prefix and the unit of
  placement. [S15]

### 2.12 Perforce client views (inherited model)

Piper replaced Perforce [S1], and Piper workspaces compare to "a client in
Perforce" [S1]. Whether Piper/CitC keep Perforce-style view specs is NOT
PUBLIC (UNVERIFIED). The Perforce syntax itself: [S27]

```
//depot/...                    //ws/...            # map all
-//depot/dir/exclude/...       //ws/dir/exclude/...  # exclude
+//depot/dir2/...              //ws/build/...      # overlay: add, many-to-one
&//depot/shared/include/...    //ws/dir2/include/... # ditto: one-to-many, read-only
```

- Later lines override earlier lines for the same files. [S27]
- Overlay (`+`) is for client views only, not branch views. [S27]

### 2.13 Branches and trunk

- Nearly all work at head. Release branches are cut from a revision and get
  cherry-picks from trunk. Long-lived dev branches are rare. [S1] [S5]
- Features are hidden by flags, not branches. [S1]
- Fewer than 10 of ~1,000 teams keep a long-lived dev branch. [S5]

### 2.14 Survey evidence on trade-offs (Jaspan 2018)

- 869 engineers answered (46%). Visibility of the codebase is the top
  benefit: find APIs, see usage examples, get updates when an API migrates.
  [S11]
- Multi-repo benefits named: stable versioned dependencies, build time,
  access control/privacy, toolchain freedom. [S11]
- 88% preferred the monorepo; 79% when tooling is held equal. [S11]
- Median engineer: 28% of file views and 5% of commits outside their own
  product area. [S11]

## 3. Ideas for a layered monorepo

Your idea: one tree made of layers (subtrees); a developer checks out one
layer or a few.

| Google concept | Mapping to a layered monorepo |
|---|---|
| Piper: one serial history, one path namespace [S1] | Keep one global history and one CL number. A layer is a path prefix, not a separate repo. Then a cross-layer change stays atomic (rename across layers in one commit). |
| CitC overlay, only changed files stored [S1] | A layer checkout can be a view, not a copy: show the base tree read-only, store only local edits. Cost is per edit, not per layer size. |
| CitC lazy fetch + hermetic Blaze [S1] [S14] | Compute "what a layer needs" from the build graph: the layer's targets plus the transitive closure of `deps`. Materialise that closure read-only. This is the clean way to define a layer's checkout set. |
| Bazel package boundary [S21] | A layer boundary should match a package boundary rule: a subdirectory with its own marker belongs to the inner layer, never two layers. |
| Bazel visibility (default private) [S22] [S1] | Encode which layers may depend on which as visibility rules. Lower layers cannot see higher ones. Enforce in the build, not by checkout. |
| OWNERS per directory, inherited [S14] [S12] | Write control per layer is a text file at the layer root, checked at commit time. No repo split is needed for ownership. [S5] |
| File-level ACLs + read logs [S1] | If some layers are secret, enforce read ACLs on the server per path, not on the client. Jaspan names access control as the main multi-repo advantage [S11]; path ACLs close that gap. |
| Fig auto-grown narrow spec [S23] | Start a layer checkout narrow; add a directory to the spec when the user edits or builds it. |
| Perforce view lines `-`, `+`, `&` with order [S27] | A good syntax for a layer spec: map layers, exclude parts, overlay a layer on another (many-to-one), mount a shared layer read-only in two places. Last line wins. |
| Copybara `origin_files` / `destination_files` / `core.move` [S19] | Export or import one layer as its own repo, with a reversible path move. State in the commit message keeps it stateless. Use it for layers that live outside (OSS, vendors). |
| `//third_party` + one-version [S17] [S7] | Make vendored code one layer with one version per library. |
| TAP affected tests from the global graph [S10] | Presubmit per layer = tests in the reverse closure of the changed files, even in layers the developer did not check out. CI must see the whole tree. |
| Rosie sharding by ownership [S1] [S9] | A change across many layers can be split per layer owner, tested and landed per shard. |
| Code Search over the whole history [S6] | A narrow checkout needs a global search and xref service, or developers lose the visibility benefit. [S11] |
| Trunk only, flags not branches [S1] [S5] | Layers should not have their own long-lived branches; a layer version is a global CL number. |

Risks Google reports:

- Easy dependencies lead to bloated graphs; visibility rules early help. [S1]
- Tooling (search, build, IDE) must scale with the repo, at real cost. [S1]
- The model "would not work well for organizations where large parts of the
  codebase are private or hidden between groups". [S1]
- Google's book itself predicts a "virtual monorepo" of federated repos that
  share one trunk notion. [S5]

## 4. Gaps

- Piper's storage schema (per-file history layout, CL numbering rules) is not
  public.
- Whether CitC workspaces carry a Perforce-style view spec is not public.
- The 2023 Fig slides [S26] could not be read (TLS host mismatch).
- The @Scale video [S3] was not watched; facts come from third-party notes
  [S4].
- The CACM PDF is not saved: ACM blocks scripted download. The text was read
  from the web archive.

[S1]: https://doi.org/10.1145/2854146
[S3]: https://www.youtube.com/watch?v=W71BTkUbdqE
[S4]: https://gist.github.com/MartinAmps/c290bc01454d3c1b8c39
[S5]: https://abseil.io/resources/swe-book/html/ch16.html
[S6]: https://abseil.io/resources/swe-book/html/ch17.html
[S7]: https://abseil.io/resources/swe-book/html/ch18.html
[S8]: https://abseil.io/resources/swe-book/html/ch19.html
[S9]: https://abseil.io/resources/swe-book/html/ch22.html
[S10]: https://abseil.io/resources/swe-book/html/ch23.html
[S11]: https://storage.googleapis.com/gweb-research2023-media/pubtools/4479.pdf
[S12]: https://storage.googleapis.com/gweb-research2023-media/pubtools/4365.pdf
[S13]: https://storage.googleapis.com/gweb-research2023-media/pubtools/4476.pdf
[S14]: https://arxiv.org/abs/1702.01715
[S15]: https://www.usenix.org/system/files/conference/osdi12/osdi12-final-16.pdf
[S16]: https://opensource.google/documentation/reference/glossary
[S17]: https://opensource.google/documentation/reference/thirdparty
[S18]: https://github.com/google/copybara
[S19]: https://raw.githubusercontent.com/google/copybara/master/docs/reference.md
[S20]: https://github.com/google/moe
[S21]: https://bazel.build/concepts/build-ref
[S22]: https://bazel.build/concepts/visibility
[S23]: https://wiki.mercurial-scm.org/4.4sprint/Notes
[S25]: https://opensource.googleblog.com/2014/10/mercurial-makers-meet-in-munich.html
[S26]: https://mercurial.paris/download/Mercurial%20at%20Google.pdf
[S27]: https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/views.html
[S29]: https://en.wikipedia.org/wiki/Piper_(source_control_system)
