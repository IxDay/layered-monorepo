# Agent and contributor guide

Rules for anyone (human or agent) who changes this repo. Read `PLAN.md` for
the goal and `spec/layers.md` for the layer model first.

## Tools: mise

- All tools come from mise: `mise.toml` pins each version, `mise.lock`
  pins the checksum of each download. Do not install a tool another way
  (no `brew`, no `curl | sh`, no `cargo install` outside mise).
- Set up: `mise install`. Run a tool: `mise x -- <cmd>`, or activate mise
  in your shell.
- Add or bump a tool: `mise use <tool>@<exact version>`, then `mise lock`.
  Commit `mise.toml` and `mise.lock` together. Never use a range or
  `latest`.
- Cargo tools build from source with their own `Cargo.lock`
  (`cargo.binstall = false`, `locked = true`).
- Run project commands through mise tasks (`mise tasks` lists them):
  `mise run test`, `mise run lint`, `mise run ci`.
- CI (`.github/workflows/ci.yml`) has four parallel jobs. `test` runs
  `mise run ci` (root workspace, script tests). `server` runs `mise run
  ci-server` (fmt, clippy and tests of `crates/jj-layer-server`, its own
  workspace). `e2e` runs `mise run audience-mirror-e2e` (all groups but
  the forge group F; josh-filter from mise). `e2e-forge` runs the forge
  group F on Linux: the official Forgejo binary (pinned by SHA-256 in
  `scripts/review-forge.nu`, with a wrong-hash step that must fail), two
  OS users from `scripts/forge-users.nu` in place of macOS
  `sandbox-exec`, and the e2e in a new login with umask 007
  (docs/review-forge.md D23). `mise run ci-all` runs the first three
  locally. Each job installs only its own tools
  (`MISE_TASK_RUN_AUTO_INSTALL=false`). Only main saves the caches of
  `server`, `e2e` and `e2e-forge`. The e2e mise cache key hashes
  `mise.lock`, so a task edit in `mise.toml` does not rebuild
  josh-filter; `e2e-forge` uses the same key, and the same release build
  cache as `e2e`.

## Scripts: nushell

- Write scripts in nushell (`.nu`), not bash. Nushell has structured data,
  typed parameters and real errors, so scripts are shorter and easier to
  read.
- A script starts with `#!/usr/bin/env nu` and defines `def main [...]`
  with typed, documented parameters, so `nu script.nu --help` works.
- Use structured data (`ls`, `open`, `from tsv`, tables) instead of text
  parsing with `grep`, `awk` and `sed`.
- An external command that fails stops the script. Use `complete` only
  when a failure is an expected result, and check `exit_code`.
- Tooling uses two languages only: Rust for the product, nushell for
  scripts. Do not add Python, bash or other script languages. If nushell
  seems to lack a feature, look for a way first (for example, let Git
  compute blob IDs; derive random numbers from a hash of a seed).
- A test server that nushell cannot provide is a Rust example in
  `examples/` (for example `git-http.rs`, the local Git HTTP upstream for
  josh-proxy). `mise run release` builds it.
- Never delete a directory that the script did not create. Check for a
  marker file before `rm -r`.

## Code

- Rust, edition 2024. Format with `cargo fmt`; `cargo clippy --all-targets
  -- -D warnings` must be clean.
- All reads of repo content come from Git objects, not the working tree, so
  commands work in a sparse checkout.
- Keep code comments short. Put the reasoning in the commit message.
- Each spec rule has a test: `tests/model.rs` for rules on in-memory trees,
  `tests/cli.rs` for commands on the fixture repo. Expected outputs live in
  `fixtures/expected/`.
- Prove a performance change with the same output before and after on the
  large repos (see `docs/scale.md`).

## Workflow

- Work on a branch and open a pull request. CI must be green before merge.
- Test commits use `t@example.invalid`. Never put a real email address in
  fixtures, scripts or test data.
- Commit messages: imperative subject, body explains why.
- Write prose (docs, PR bodies) in Simplified Technical English: short
  sentences, active voice, one fact per sentence.
