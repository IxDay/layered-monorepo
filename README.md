# layered-monorepo

One Git repository, shaped as a tree of layers. A layer is a directory
with a `LAYER.toml`. It can include other layers (`core` ⊂ `platform` ⊂
`product`), and it can override files of the layers below it. A developer
checks out one layer and works as if it were a small repo. A change that
spans several layers stays one atomic commit.

## Status

| Client or part | Status | Doc |
|---|---|---|
| `layer` CLI, Phase 1 sparse Git checkout | Done (model A) | `spec/layers.md`, `docs/scale.md` |
| Josh per-layer clone, opt-in remap | Done for model A. Model B: use jj. | `docs/josh.md` |
| Git view commands: `layer status`, `layer diff`, `layer switch` | Done. `switch`: Phase 1 only. | `docs/usage.md` §3.4 |
| jj layer workspace (`jj-layer`) | Done (model B, live view) | `docs/jj.md` |
| Server rules: `hook pre-receive`, `hook ci` | Done | `docs/josh.md` §8 |
| Secret layers: mirror per audience | Go on the fixture | `docs/secret-layers.md` §8 |
| Scale: watchman, workspace clone, parallel check-out | Done. VFS not started. | `docs/phase4.md` |

`mise run cross-client` checks that the three clients agree on the
fixture (`docs/clients.md`).

## Quick start

```sh
mise install                          # pinned tools (see AGENT.md)
mise run release && mise run fixture  # binaries, test repo in .work.noindex/fixture
L=target/release/layer R=.work.noindex/fixture
$L --repo $R check                    # validate layers and contributions
$L --repo $R view product             # resolved view: path, source, kind
git clone -q --no-checkout $R .work.noindex/mono
$L --repo .work.noindex/mono checkout platform  # sparse checkout + pre-commit hook
mise run test                         # all tests
```

## Read more

- `docs/usage.md`: the usage guide, task by task (clients, overrides,
  server hooks, performance, mise tasks).
- `PLAN.md`: the goal, the phases and the open questions.
- `spec/layers.md`: the layer spec (models A and B, remap, errors,
  server rules).
- `AGENT.md`: rules for contributors (mise, nushell, tests).
- `research/`: prior art (jj, Google, Sapling, Josh, Perforce). Each
  `research/*/sources.md` has the URLs.
