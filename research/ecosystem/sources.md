# Sources

Fetched 2026-12-04. Tag in brackets = link label used in README.md.

## Meta
- [fb-sapling-2022] https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/ — Sapling launch post
- [gh-sapling] https://github.com/facebook/sapling — Sapling repo README (EdenFS/Mononoke support status)
- [sapling-releases] https://github.com/facebook/sapling/releases — release list
- [sapling-scale] https://sapling-scm.com/docs/scale/overview — scaling features timeline
- [sapling-sparse.py] https://github.com/facebook/sapling/blob/main/eden/scm/sapling/ext/sparse.py — sparse profile format (raw/sapling-sparse-docstring.py.txt)
- [fb-dir-branching-2025] https://engineering.fb.com/2025/10/16/developer-tools/branching-in-a-sapling-monorepo/ — directory branching
- [eden-overview] https://github.com/facebook/sapling/blob/main/eden/fs/docs/Overview.md — EdenFS overview
- [eden-glossary] https://github.com/facebook/sapling/blob/main/eden/fs/docs/Glossary.md — overlay definition (raw/edenfs-Glossary.md)
- [eden-inodestorage] https://github.com/facebook/sapling/blob/main/eden/fs/docs/InodeStorage.md — materialization (raw/edenfs-InodeStorage.md)
- [mononoke-readme] https://github.com/facebook/sapling/blob/main/eden/mononoke/README.md — Mononoke status
- [fb-hg-2014] https://engineering.fb.com/2014/01/07/core-infra/scaling-mercurial-at-facebook/ — Scaling Mercurial at Facebook
- [hg-narrow-import] https://lists.mercurial-scm.org/pipermail/mercurial-devel/2018-February/110545.html — narrow import from narrowhg (D1974)
- [hg-narrowclone-plan] https://wiki.mercurial-scm.org/NarrowClonePlan — narrow clone design plan

## Microsoft and Git
- [vfsforgit-readme] https://github.com/microsoft/VFSForGit — VFS for Git README (raw/vfsforgit-README.md)
- [scalar-readme] https://github.com/microsoft/scalar — Scalar "has moved" README (raw/microsoft-scalar-README.md)
- [scalar-intro] https://devblogs.microsoft.com/devops/introducing-scalar/ — Introducing Scalar
- [bharry-2017] https://devblogs.microsoft.com/bharry/the-largest-git-repo-on-the-planet/ — Windows repo numbers
- [git-scalar] https://git-scm.com/docs/scalar — scalar man page
- [gh-partial-clone] https://blog.github.com/open-source/git/get-up-to-speed-with-partial-clone-and-shallow-clone/ — partial vs shallow
- [git-rev-list] https://git-scm.com/docs/git-rev-list — `--filter` forms incl. sparse:oid
- [git-config-uploadpack] https://github.com/git/git/blob/master/Documentation/config/uploadpack.adoc — server filter config (raw/git-config-uploadpack.adoc)
- [git-sparse-checkout] https://git-scm.com/docs/sparse-checkout — sparse-checkout technical doc
- [gh-sparse-2020] https://blog.github.com/2020-01-17-bring-your-monorepo-down-to-size-with-sparse-checkout/ — cone mode
- [gh-sparse-index] https://blog.github.com/open-source/git/make-your-monorepo-feel-small-with-gits-sparse-index/ — sparse index
- [git-maintenance] https://git-scm.com/docs/git-maintenance — maintenance tasks

## Projection and sync tools
- [josh-readme] https://github.com/josh-project/josh — Josh README
- [josh-intro] https://github.com/josh-project/josh/blob/master/docs/src/intro.md — concept, incremental cache (raw/josh-intro.md)
- [josh-filters] https://github.com/josh-project/josh/blob/master/docs/src/reference/filters.md — filter DSL (raw/josh-filters.md)
- [josh-workspaces] https://github.com/josh-project/josh/blob/master/docs/src/guide/workspaces.md — workspaces guide (raw/josh-workspaces.md)
- [josh-workspace-ref] https://github.com/josh-project/josh/blob/master/docs/src/reference/workspace.md — workspace reference (raw/josh-workspace-ref.md)
- [josh-proxy] https://github.com/josh-project/josh/blob/master/docs/src/reference/proxy.md — proxy (raw/josh-proxy.md)
- [josh-usecases] https://github.com/josh-project/josh/blob/master/docs/src/usecases.md — use cases (raw/josh-usecases.md)
- [josh-faq] https://github.com/josh-project/josh/blob/master/docs/src/faq.md — vs sparse/partial/submodules/subtree/filter-repo (raw/josh-faq.md)
- [copybara-readme] https://github.com/google/copybara — Copybara README
- [copybara-reference] https://github.com/google/copybara/blob/master/docs/reference.md — workflow modes, GitOrigin-RevId
- [git-subtree] https://github.com/git/git/blob/master/contrib/subtree/git-subtree.adoc — git subtree doc
- [gitsubmodules] https://git-scm.com/docs/gitsubmodules — submodules
- [filter-repo] https://github.com/newren/git-filter-repo — git-filter-repo
- [repo-manifest] https://gerrit.googlesource.com/git-repo/+/HEAD/docs/manifest-format.md — repo manifest format
- [west-manifest] https://docs.zephyrproject.org/west/latest/manifest.html — west manifests
- [meta-readme] https://github.com/gitkb/meta — meta (was mateodelnorte/meta)
- [mani] https://github.com/alajmo/mani — mani
- [splitsh-lite] https://github.com/splitsh/lite — splitsh-lite
- [laravel-split] https://github.com/laravel/framework/blob/13.x/bin/split.sh — Laravel split script (raw/laravel-split.sh.txt)
- [symfony-splitsh] https://github.com/symfony/symfony/blob/8.3/splitsh.json — Symfony split map (raw/symfony-splitsh.json)

## Other VCS
- [pijul-why] https://pijul.org/manual/why_pijul.html — patch theory
- [pijul-partials-2020] https://pijul.org/posts/2020-12-19-partials — partial clones
- [pijul-monorepos-2022] https://pijul.org/posts/2022-01-07-monorepos — monorepo support
- [crates-pijul] https://crates.io/api/v1/crates/pijul — latest version 1.0.0-beta.26
- [p4-views] https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/views.html — view syntax (+, -, &)
- [p4-stream-paths] https://help.perforce.com/helix-core/server-apps/p4guide/current/Content/P4Guide/streams.paths.html — stream path types
- [p4-stream-components] https://help.perforce.com/helix-core/server-apps/p4guide/current/Content/P4Guide/stream-components.html — stream components
- [p4-workspace-view] https://help.perforce.com/helix-core/server-apps/p4guide/current/Content/P4Guide/configuration.workspace_view.html — workspace views
- [unity-xlinks] https://docs.unity.com/unity-version-control/xlinks — Plastic/UVCS Xlinks
- [unity-gluon-configure] https://docs.unity.com/en-us/unity-version-control/gluon/configure-workspace — Gluon configure (search summary only)
- [lfs-fetch] https://github.com/git-lfs/git-lfs/blob/main/docs/man/git-lfs-fetch.adoc — LFS fetch include/exclude

## Company write-ups
- [szorc-gitmerge-2015] https://gregoryszorc.com/blog/2015/05/12/notes-from-git-merge-2015 — Twitter/Google notes, Git Merge 2015
- [uber-gitfarm] https://www.uber.com/blog/gitfarm-as-a-service/ — Uber GitFarm
- [uber-submitqueue] https://eng.uber.com/blog/bypassing-large-diffs-in-submitqueue/ — Uber SubmitQueue (search summary)
- [canva-500k] https://www.canva.dev/blog/engineering/we-put-half-a-million-files-in-one-git-repository-heres-what-we-learned/ — Canva
- [shopify-mergequeue] https://shopify.engineering/introducing-the-merge-queue — Shopify merge queue (search summary)
- [stripe-ste] https://stripe.dev/blog/selective-test-execution-at-stripe-fast-ci-for-a-50m-line-ruby-monorepo — Stripe selective tests

## Affected-target tools
- [turbo-run] https://turborepo.dev/docs/crafting-your-repository/running-tasks — Turborepo filters
- [nx-affected] https://nx.dev/docs/features/ci-features/affected — nx affected
- [bazel-diff] https://github.com/Tinder/bazel-diff — bazel-diff

## Overlay / layers
- [kernel-overlayfs] https://www.kernel.org/doc/html/latest/filesystems/overlayfs.html — OverlayFS (search summary)
- [oci-layer] https://github.com/opencontainers/image-spec/blob/main/layer.md — OCI layer changesets/whiteouts
- [maw] https://docs.rs/crate/maw-workspaces/latest — maw-workspaces

## Repo metadata
- GitHub REST API `repos/<owner>/<repo>` and `.../releases/latest`, queried 2026-12-04, for: microsoft/VFSForGit, microsoft/scalar, microsoft/git, facebook/sapling (meta/sapling), josh-project/josh, google/copybara, newren/git-filter-repo, splitsh/lite, zephyrproject-rtos/west, mateodelnorte/meta (gitkb/meta), alajmo/mani, GerritCodeReview/git-repo, git-lfs/git-lfs, vercel/turborepo, nrwl/nx, bazelbuild/bazel, Tinder/bazel-diff.
