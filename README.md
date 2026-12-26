# layered-monorepo

Research and plan for a monorepo shaped as a tree of layers, where each layer
can be checked out separately.

- `PLAN.md`: the plan, the open questions and the phases.
- `spec/layers.md`: the layer spec v0 (model A selection, model B contributions).
- `fixtures/`: a deterministic test repo and the expected views.
- `docs/`: scale results (`scale.md`) and the Josh experiments (`josh.md`).
- `research/jj/`: Jujutsu (jj-vcs.dev) design and community discussion.
- `research/google/`: Piper, CitC, Fig and related Google systems, plus papers.
- `research/ecosystem/`: Sapling/EdenFS, Scalar/VFS for Git, Josh, Copybara,
  splitters, Pijul, Perforce streams.

Research collected on 2026-12-04. Claims that could not be checked are marked
UNVERIFIED in the notes. Saved copies of the sources (pages, papers) are not
in the repo, for copyright: each `research/*/sources.md` has the URLs.

## The `layer` CLI (Phase 1)

```sh
mise install                               # pinned tools (see AGENT.md)
cargo build
mise run fixture                           # test repo in .work/fixture
L=target/debug/layer R=.work/fixture
$L --repo $R check                         # E1-E9 errors, W1 warnings
$L --repo $R view product                  # resolved view: path, source, kind
$L --repo $R view product --out /tmp/v     # write the view files
$L --repo $R checkout platform             # sparse checkout + pre-commit hook
$L --repo $R rebase                        # 3-way merge stale overrides
$L --repo $R override core/config.yaml     # copy what the view shows as an override
$L --repo $R josh-filter platform          # Josh filter of a layer (Phase 2)
$L --repo <josh clone> setup platform      # record the layer + pre-commit hook
```

On the monorepo server, `hooks/pre-receive` runs `layer hook pre-receive`
(see `docs/josh.md` §8). `mise run josh-proxy-e2e` shows a josh-proxy clone
and push end to end.

`mise run test` builds the fixture and checks every command against
`fixtures/expected/`, plus one test per spec rule.
