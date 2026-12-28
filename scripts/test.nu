#!/usr/bin/env nu
# Build all test binaries once, then run each one in parallel.
# `cargo test` runs test binaries one after the other; the slowest binary
# (the jj e2e tests) then decides the total time alone.

use noindex.nu

# Run the workspace tests, one process per test binary.
def main [
  --filter (-f): string = "" # Only run test binaries whose name contains this
  --jobs (-j): int = 3       # Binaries at the same time (0: all)
  --threads (-t): int = 0    # Test threads per binary (0: $RUST_TEST_THREADS, else 2)
  ...args: string            # Extra arguments for each test binary (after --)
] {
  let root = ($env.FILE_PWD | path dirname)
  cd $root
  let built = (
    ^cargo test --locked --workspace --no-run --message-format=json-render-diagnostics
    | lines
    | each {|l| $l | from json }
    | where reason == "compiler-artifact" and profile.test == true and executable != null
    | each {|a| {name: $"($a.target.name) \(($a.target.kind | str join ','))", exe: $a.executable, manifest: $a.manifest_path} }
  )
  let bins = ($built | where {|b| $b.name | str contains $filter })
  if ($bins | is-empty) {
    error make {msg: $"no test binary matches '($filter)'"}
  }
  let jobs = if $jobs > 0 { $jobs } else { $bins | length }
  # Each e2e test starts jj and git processes. One thread per CPU in each
  # binary made about 13 at once and stalled the disk; 2 per binary is enough.
  let threads = if $threads > 0 { $threads } else { $env.RUST_TEST_THREADS? | default "2" | into int }
  # Temp clones of the tests: in a folder that Spotlight skips.
  let tmp = noindex tmp $root
  print $"running ($bins | length) test binaries, ($jobs) at a time, ($threads) test threads each"
  let results = (
    $bins | par-each --threads $jobs {|b|
      let dir = ($b.manifest | path dirname)
      let out = (
        with-env {CARGO_MANIFEST_DIR: $dir, TMPDIR: $tmp, RUST_TEST_THREADS: ($threads | into string)} { cd $dir; ^$b.exe ...$args | complete }
      )
      let summary = (
        $out.stdout | lines | where {|l| $l | str starts-with "test result:" } | last 1 | get 0? | default ""
      )
      {
        binary: $b.name
        ok: ($out.exit_code == 0)
        passed: ($summary | parse --regex '(?<n>\d+) passed' | get n.0? | default "0" | into int)
        failed: ($summary | parse --regex '(?<n>\d+) failed' | get n.0? | default "0" | into int)
        time: ($summary | parse --regex 'finished in (?<t>\S+)' | get t.0? | default "")
        output: $"($out.stdout)\n($out.stderr)"
      }
    }
    | sort-by binary
  )
  for r in ($results | where not ok) {
    print $"==== ($r.binary) FAILED ====\n($r.output)"
  }
  print ($results | reject output)
  if ($results | any {|r| not $r.ok }) {
    error make {msg: "some test binaries failed"}
  }
}
