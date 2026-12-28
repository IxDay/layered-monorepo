# Fixtures

`build.nu [dir]` builds a small Git repo that uses every rule of
`spec/layers.md`. Default output: `.work.noindex/fixture` (gitignored). The build is
deterministic: HEAD is always `97f8462`.

| Layer | Includes | Shows |
|---|---|---|
| `core` | none | slot, drop-in directory, sealed file |
| `platform` | `core` (read-only) | override of `core/config.yaml`, stale after commit 2 |
| `platform/web` | `platform` | nested layer, not in the `platform` view |
| `product` | `platform/web` | slot fill, drop-in, whiteout |
| `vault` | `core` | secret layer (`readers`), override of `core/legacy.txt` |

`expected/views/<layer>.tsv`: the view of each layer (spec §4.3), one line
per file: `path, source layer, kind[, stale]`.
`expected/check.tsv`: what `layer check` must report.

The CLI tests compare their output with these files.

`mise run gen-large <dir> [--files N] [--layers N] [--seed N]` generates a large
layered repo for scale tests (deterministic for a seed; nushell). Results:
`docs/scale.md`.
