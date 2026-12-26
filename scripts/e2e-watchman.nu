#!/usr/bin/env nu
# Run the jj-layer e2e tests with fsmonitor.backend = "watchman", through a
# private watchman daemon (docs/phase4.md §3.1). The tests check each view
# with JJ_LAYER_VERIFY_VIEW=1 already.

use watchman.nu

def main [
  ...filter: string # Test name filter, passed to the test binary
] {
  let dir = watchman start
  $env.JJ_LAYER_TEST_WATCHMAN = "1"
  let r = ^cargo test --locked -p jj-layer --test e2e -- ...$filter | complete
  watchman stop $dir
  print $r.stdout
  print --stderr $r.stderr
  if $r.exit_code != 0 { error make {msg: "e2e tests failed with watchman"} }
}
