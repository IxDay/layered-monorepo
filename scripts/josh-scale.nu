#!/usr/bin/env nu
# Time josh-filter on a repo from fixtures/gen-large.nu. Works on copies; the
# input repo does not change. Results: docs/josh.md §5. Tools: `mise install`
# (josh-cli), and `cargo build --release` for `layer`.

use noindex.nu

# The filter for a layer. Exit 1 (E6) is a warning; another failure or an
# empty filter stops the script.
def gen [repo: path, layer: string, --overlay] {
  let flags = if $overlay { [--overlay] } else { [] }
  let r = ^layer --repo $repo josh-filter ...$flags $layer | complete
  let filter = $r.stdout | str trim
  if $r.exit_code > 1 or ($filter | is-empty) {
    error make {msg: $"layer josh-filter failed: ($r.stderr)"}
  }
  if $r.exit_code == 1 { print --stderr $"warning: ($r.stderr | str trim)" }
  $filter
}

# Wall time of a closure, in seconds.
def secs [run: closure] {
  (timeit $run) / 1sec | math round --precision 2
}

# Append n commits to main, each changing one of the first 50 files of the layer.
def commits [repo: path, layer: string, n: int, start: int] {
  let files = ^git -C $repo ls-tree -r --name-only main -- $"($layer)/"
    | lines
    | where not ($it | str contains /.layer/) and not ($it | str ends-with LAYER.toml)
    | first 50
  if ($files | is-empty) { error make {msg: $"no files in ($layer)"} }
  1..$n | each {|i|
    let f = $files | get ($i mod ($files | length))
    let data = $"edit ($i + $start) of ($f)"
    let from = if $i == 1 { "from refs/heads/main^0\n" } else { "" }
    let date = 1767400000 + $start + $i
    $"commit refs/heads/main\ncommitter t <t@example.invalid> ($date) +0000\ndata 4\nedit\n($from)M 100644 inline ($f)\ndata ($data | encode utf8 | bytes length)\n($data)\n"
  } | str join | ^git -C $repo fast-import --quiet
}

def main [
  src: path # Repo made by fixtures/gen-large.nu
  layer: string # Layer to measure, for example group0/l45
  extra: int = 0 # Commits to add to the history before timing
] {
  let root = $env.FILE_PWD | path dirname
  $env.PATH = $env.PATH | prepend ($root | path join target release)
  let src = $src | path expand
  let work = mktemp -d -p (noindex tmp $root) josh-scale.XXXXXX
  try {
    let rows = [A B] | each {|mode|
      let repo = $work | path join $mode
      ^git clone -q --bare $src $repo
      let filter = gen $repo $layer --overlay=($mode == B)
      if $extra > 0 { commits $repo $layer $extra 0 }
      let n = ^git -C $repo rev-list --count main | into int
      let run = {|| do { cd $repo; ^josh-filter $filter refs/heads/main --update refs/heads/filtered o+e>| ignore } }
      let first = secs $run
      let again = secs $run
      commits $repo $layer 1 $extra
      let plus1 = secs $run
      [
        [mode step value];
        [$mode filter-bytes ($filter | str length)]
        [$mode commits $n]
        [$mode first $first]
        [$mode again $again]
        [$mode "+1 commit" $plus1]
        [$mode filtered-commits (^git -C $repo rev-list --count refs/heads/filtered | into int)]
        [$mode filtered-files (^git -C $repo ls-tree -r refs/heads/filtered | lines | length)]
      ]
    } | flatten

    # End-to-end `josh clone` (model A) over file:// of copy A, which has the
    # extra commits, and what lands on disk.
    let mono = $work | path join A
    let clone = $work | path join clone
    let filter = gen $mono $layer
    let secs_clone = secs {|| ^josh clone $"file://($mono)" $filter $clone o+e>| ignore }
    let size = {|dir| ^du -sk $dir | split row "\t" | first | into int | $in * 1kb }
    $rows | append [
      [mode step value];
      [clone "josh clone" $secs_clone]
      [clone clone-.git (do $size ($clone | path join .git))]
      [clone mono-.git (do $size $mono)]
      [clone worktree-files (^git -C $clone ls-files | lines | length)]
    ] | print
  } catch {|e|
    rm -r $work
    error make {msg: $e.msg}
  }
  rm -r $work
}
