#!/usr/bin/env nu
# Verify several branches locally, in parallel. Each branch gets its own
# worktree and its own target dir, so no branch runs another branch's
# binaries. The target dir starts as an APFS clone (`cp -c`) of a warm
# target dir: it shares the built dependencies and costs little disk, and
# Cargo rebuilds only what the branch changed.

use noindex.nu

const MARKER = ".verify-branches"

# Run lint and the parallel tests of each branch; print one row per branch.
def main [
  ...branches: string       # Branches (or commits) to verify
  --jobs (-j): int = 2      # Branches at the same time (each links jj: RAM)
  --base-target: string = "" # Warm target dir to clone (default: ./target)
  --work: string = ""       # Work dir (default: .work.noindex/verify)
  --no-lint                 # Skip fmt and clippy
  --keep-target             # Keep each branch target dir (disk: about 1-2 GB each)
] {
  let root = ($env.FILE_PWD | path dirname)
  cd $root
  let work = if $work == "" { $root | path join .work.noindex verify } else { $work | path expand }
  let base = if $base_target == "" { $root | path join target } else { $base_target | path expand }
  mkdir $work
  touch ($work | path join $MARKER)
  let test_script = ($root | path join scripts test.nu)
  # Temp files of the tests: in a folder that Spotlight skips.
  let tmp = noindex tmp $root
  let results = (
    $branches | par-each --threads $jobs {|b|
      let name = ($b | str replace --all "/" "-")
      let wt = ($work | path join $name)
      let head = (^git rev-parse --verify $"($b)^{commit}" | str trim)
      if not ($wt | path exists) {
        ^git worktree add --detach $wt $head out+err> /dev/null
      } else {
        ^git -C $wt checkout --detach --force $head out+err> /dev/null
      }
      let target = ($wt | path join target)
      if not ($target | path exists) and ($base | path exists) {
        ^cp -c -R -p $base $target
      }
      let start = (date now)
      let env_vars = {CARGO_TARGET_DIR: $target, CARGO_BUILD_JOBS: "6", TMPDIR: $tmp}
      let lint = if $no_lint { {exit_code: 0, stdout: "", stderr: ""} } else {
        with-env $env_vars {
          cd $wt
          let fmt = (^cargo fmt --all --check | complete)
          let clippy = (^cargo clippy --locked --workspace --all-targets -- -D warnings | complete)
          {
            exit_code: ([$fmt.exit_code $clippy.exit_code] | math max)
            stdout: $"($fmt.stdout)($clippy.stdout)"
            stderr: $"($fmt.stderr)($clippy.stderr)"
          }
        }
      }
      # The branch may not have scripts/test.nu yet: run this checkout's copy
      # with the branch as its root.
      let test = (
        with-env $env_vars {
          cd $wt
          mkdir scripts
          if not ("scripts/test.nu" | path exists) {
            ^cp $test_script scripts/test.nu
            ^cp ($root | path join scripts noindex.nu) scripts/noindex.nu
          }
          ^nu scripts/test.nu | complete
        }
      )
      if not $keep_target { rm -r $target }
      {
        branch: $b
        commit: ($head | str substring 0..<9)
        lint: (if $lint.exit_code == 0 { "ok" } else { "FAIL" })
        tests: (if $test.exit_code == 0 { "ok" } else { "FAIL" })
        minutes: (((date now) - $start) / 1min | math round --precision 1)
        log: $"($lint.stdout)\n($lint.stderr)\n($test.stdout)\n($test.stderr)"
      }
    }
  )
  for r in ($results | where {|r| $r.lint != "ok" or $r.tests != "ok" }) {
    let f = ($work | path join $"($r.branch | str replace --all '/' '-').log")
    $r.log | save -f $f
    print $"($r.branch): see ($f)"
  }
  print ($results | reject log | sort-by branch)
  if ($results | any {|r| $r.lint != "ok" or $r.tests != "ok" }) {
    error make {msg: "some branches failed"}
  }
}

# Remove the worktrees and target dirs that `main` made.
def "main clean" [--work: string = ""] {
  let root = ($env.FILE_PWD | path dirname)
  cd $root
  let work = if $work == "" { $root | path join .work.noindex verify } else { $work | path expand }
  if not ($work | path join $MARKER | path exists) {
    error make {msg: $"($work) has no ($MARKER) marker: not made by this script"}
  }
  for d in (ls $work | where type == dir | get name) {
    ^git worktree remove --force $d
  }
  rm -r $work
}
