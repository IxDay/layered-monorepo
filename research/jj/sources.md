# Sources read (2026-12-04)

Saved copies (`raw/`, plain text / JSON) are kept outside the repo, for copyright.

## jj docs and code (github.com/jj-vcs/jj, branch main)
- https://github.com/jj-vcs/jj/blob/main/docs/technical/architecture.md — crates, storage-independent APIs, Backend/Store/Repo/TreeState types
- https://github.com/jj-vcs/jj/blob/main/docs/technical/concurrency.md — lock-free op log, view merge, op heads storage
- https://github.com/jj-vcs/jj/blob/main/docs/technical/conflicts.md — conflict data model (tree lists), simplification
- https://github.com/jj-vcs/jj/blob/main/docs/working-copy.md — working copy as commit, workspaces, stale working copy
- https://github.com/jj-vcs/jj/blob/main/docs/operation-log.md — op log, undo, --at-op, divergent ops
- https://github.com/jj-vcs/jj/blob/main/docs/conflicts.md — user doc on first-class conflicts
- https://github.com/jj-vcs/jj/blob/main/docs/design/sparse-v2.md — Sparse Patterns v2: op-store-versioned patterns + path mappings
- https://github.com/jj-vcs/jj/blob/main/docs/design/copy-tracking.md — copy tracking; scale argument; Google backend queries
- https://github.com/jj-vcs/jj/blob/main/docs/design/run.md — `jj run`; Google `hg run` + CitC prior art
- https://github.com/jj-vcs/jj/blob/main/docs/design/git-submodules.md — submodule roadmap phases
- https://github.com/jj-vcs/jj/blob/main/docs/design/git-submodule-storage.md — submodules as full jj repos with own op log
- https://github.com/jj-vcs/jj/blob/main/docs/roadmap.md — RPC API, cloud server + daemon, VFS, large files
- https://github.com/jj-vcs/jj/blob/main/docs/core_tenets.md — pluggable storage, Google-scale, laziness
- https://github.com/jj-vcs/jj/blob/main/docs/glossary.md — backend, change ID, root commit definitions
- https://github.com/jj-vcs/jj/blob/main/docs/git-compatibility.md — partial/sparse/submodule support, change-id header, conflict storage in Git
- https://github.com/jj-vcs/jj/blob/main/docs/sapling-comparison.md — jj vs Sapling
- https://github.com/jj-vcs/jj/blob/main/docs/git-comparison.md — jj vs Git
- https://github.com/jj-vcs/jj/blob/main/docs/related-work.md — git-branchless, Sapling, Breezy, GitButler
- https://github.com/jj-vcs/jj/blob/main/docs/FAQ.md — colocation cost on large repos, custom binaries at Google
- https://github.com/jj-vcs/jj/blob/main/docs/paid_contributors.md — Google-paid contributors list
- https://github.com/jj-vcs/jj/blob/main/core/src/backend.rs — `Backend` trait
- https://github.com/jj-vcs/jj/blob/main/core/src/op_store.rs — `OpStore` trait
- https://github.com/jj-vcs/jj/blob/main/core/src/op_heads_store.rs — `OpHeadsStore` trait
- https://github.com/jj-vcs/jj/blob/main/core/src/index.rs — `Index` trait incl. revset evaluation
- https://github.com/jj-vcs/jj/blob/main/working-copy/src/working_copy.rs — `WorkingCopy`/`LockedWorkingCopy` traits, sparse patterns
- https://github.com/jj-vcs/jj/blob/main/cli/examples/custom-working-copy/main.rs — example custom working copy
- https://github.com/jj-vcs/jj (tree listing via `gh api`) — crate layout, list of examples

## GitHub issues, PRs, discussions
- https://github.com/jj-vcs/jj/issues/1841 — slow ops on very large repos; Watchman
- https://github.com/jj-vcs/jj/issues/1896 — sparse exclusions FR
- https://github.com/jj-vcs/jj/issues/2288 — bidirectional sparse mappings (Josh-like subprojects)
- https://github.com/jj-vcs/jj/issues/7815 — filesets for sparse; maintainer comments
- https://github.com/jj-vcs/jj/issues/8920 — blob:none partial clone FR
- https://github.com/jj-vcs/jj/issues/6690 — partial clone docs outdated
- https://github.com/jj-vcs/jj/issues/10179 — RFC composable histories / jj submodules
- https://github.com/jj-vcs/jj/issues/10814 — cryptographic access control within one logical repo
- https://github.com/jj-vcs/jj/issues/494, /1869, /12, /80, /10122, /9350 — titles/state only
- https://github.com/jj-vcs/jj/pull/10818 — Martin moves back to Google (2026-11-30)
- https://github.com/jj-vcs/jj/discussions/83 — `jj status` on nixpkgs monorepo
- https://github.com/jj-vcs/jj/discussions/8863 — non-Git backend interop; storage vs sync protocol

## Talks and posts
- https://www.youtube.com/watch?v=v9Ob5yPpC0A — JJ Con 2025 "JJ at Google" (description only)
- https://drive.google.com/file/d/1dVzug1lHoOxdbFu8gcCJCu-G_uVMUATI — slides of that talk (PDF -> `raw/jjcon2025-jj-at-google-slides.txt`)
- https://www.youtube.com/watch?v=bx_LGilOuE4 — Git Merge 2022 talk (description only)
- https://ersc.io/blog/martin-joins-ersc — ERSC CTO announcement, 2026-09-01

## Discussion indexes
- https://hn.algolia.com/api/v1/search?query=jujutsu&tags=story — HN stories (also query=jj-vcs, "jj vcs", "jujutsu google", "jujutsu git merge")
- https://hn.algolia.com/api/v1/items/{36952796,30398662,47763759,45083952,44641961,49525297,45759572,43021515,50712967} — HN threads (top-level comments)
- https://lobste.rs/t/vcs/page/1.json … page/28.json — lobste.rs vcs stories (titles, scores)

## Tried, not readable
- https://lobste.rs/search?q=jujutsu and https://lobste.rs/s/aupah1 (.json) — bot check / HTTP 429
- https://lore.kernel.org/git/CAESOdVAspxUJKGAA58i0tvks4ZOfoGf1Aa5gPr0FXzdcywqUUw@mail.gmail.com/ — HTTP 403 / bot check
- https://www.reddit.com/search.json?q=jujutsu — HTTP 403; reddit.com blocked for web search
