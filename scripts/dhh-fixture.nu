#!/usr/bin/env nu
# Build the DHHwasRight tree fixture: one local monorepo from the pinned
# repos of the public GitHub org DHHwasRight (fixtures/dhh/repos.toml).
#
#   DHHwasRight/                     org layer (the root of the tree)
#   DHHwasRight/<repo>/              one layer per repo
#   DHHwasRight/brocanth/crates/<c>/ one sub-layer per crate
#
# Each repo is a snapshot: its tree at the pinned commit, with no history.
# The fetch cache (<work>/cache.git) keeps the pinned commits with depth 1,
# so a second run is offline. The monorepo is one commit with fixed dates,
# so the same pins give the same commit ID. It goes to <work>/mono.git, a
# bare repo that serves partial clones (uploadpack.allowFilter).
#
# --history also builds <work>/mono-history.git: the same tip tree, with
# the real history of each repo replayed under its directory (see
# `history` below). --interleaved builds <work>/mono-interleaved.git: the
# same histories on one mainline in date order (see `interleaved`).
# Without the flags the output does not change.

use noindex.nu

def --wrapped git-in [dir: path, ...args: string] {
  ^git -C $dir ...$args
}

# The tree entries of type tree directly below `rev:dir`.
def subdirs [cache: path, rev: string, dir: string] {
  git-in $cache ls-tree -z -d --name-only $"($rev):($dir)"
  | split row (char nul)
  | where {|d| $d != "" }
}

def main [
  --work: path    # Work folder. Default: .work.noindex/dhh at the repo top
  --pins: path    # Pin file. Default: fixtures/dhh/repos.toml
  --offline       # Fail if a pinned commit is not in the cache
  --history       # Also build mono-history.git: the same tip with the real history of each repo
  --interleaved   # Also build mono-interleaved.git: the same histories on one interleaved mainline
] {
  let top = $env.FILE_PWD | path dirname
  let work = $work | default (noindex root $top | path join dhh) | path expand
  let pins = open ($pins | default ($top | path join fixtures dhh repos.toml))
  mkdir $work
  let cache = $work | path join cache.git
  if not ($cache | path exists) {
    ^git init -q --bare $cache
    touch ($cache | path join dhh-cache)
  }
  if not ($cache | path join dhh-cache | path exists) {
    error make {msg: $"($cache) exists and this script did not create it"}
  }

  # 1. Fetch each pinned commit that the cache does not have (depth 1).
  let repos = $pins.repos | transpose name sha
  for r in $repos {
    let have = (git-in $cache cat-file -e $"($r.sha)^{commit}" | complete).exit_code == 0
    if not $have {
      if $offline {
        error make {msg: $"($r.name) ($r.sha) is not in the cache: run without --offline"}
      }
      print $"fetch ($r.name) ($r.sha)"
      git-in $cache fetch -q --depth 1 --no-tags $"($pins.url)/($r.name).git" $r.sha
    }
    git-in $cache update-ref $"refs/dhh/pin-($r.name)" $r.sha
  }

  # 2. Build the monorepo tree in a temporary index of the cache.
  let index = $work | path join mono.index
  rm -f $index
  let org = $pins.org
  let layer_files = (
    [[path content];
     [$"($org)/LAYER.toml" $"# The org layer: the root of the tree of repos.\ninclude = []\n"]
     [$"($org)/README.md" $"# ($org)\n\nPublic repos of the GitHub org ($org), one layer each.\nPins: fixtures/dhh/repos.toml in layered-monorepo.\n"]]
    | append ($repos | each {|r|
      {path: $"($org)/($r.name)/LAYER.toml", content: $"# Repo ($r.name) at ($r.sha).\ninclude = []\n"}
    })
    | append ($pins.nested | each {|n|
      let repo = $n | path split | first
      let sha = $pins.repos | get $repo
      let rest = $n | path split | skip 1 | path join
      subdirs $cache $sha $rest | each {|d|
        {path: $"($org)/($n)/($d)/LAYER.toml", content: $"# Sub-layer ($n)/($d).\ninclude = []\n"}
      }
    } | flatten)
  )
  # read-tree and update-index want a work tree; they do not touch it.
  let empty = $work | path join empty-worktree
  mkdir $empty
  with-env {GIT_INDEX_FILE: $index, GIT_WORK_TREE: $empty} {
    for r in $repos {
      git-in $cache read-tree $"--prefix=($org)/($r.name)/" $"($r.sha)^{tree}"
    }
    for f in $layer_files {
      let oid = $f.content | git-in $cache hash-object -w --stdin | str trim
      git-in $cache update-index --add --cacheinfo $"100644,($oid),($f.path)"
    }
  }
  let tree = with-env {GIT_INDEX_FILE: $index} { git-in $cache write-tree | str trim }
  rm -f $index
  let msg = $"Import ($org) at the pins of fixtures/dhh/repos.toml\n\n($repos | each {|r| $'($r.name) ($r.sha)' } | str join "\n")\n"
  let commit = with-env {
    GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@example.invalid", GIT_AUTHOR_DATE: "2026-12-29T00:00:00Z"
    GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@example.invalid", GIT_COMMITTER_DATE: "2026-12-29T00:00:00Z"
  } { $msg | git-in $cache commit-tree $tree | str trim }
  git-in $cache update-ref refs/mono/main $commit

  # 3. The bare monorepo that clones read from. Rebuilt each run.
  let mono = $work | path join mono.git
  if ($mono | path exists) {
    if not ($mono | path join dhh-mono | path exists) {
      error make {msg: $"refusing to delete ($mono): this script did not create it"}
    }
    rm -r $mono
  }
  ^git init -q --bare -b main $mono
  touch ($mono | path join dhh-mono)
  git-in $mono config uploadpack.allowFilter "true"
  git-in $mono fetch -q $cache refs/mono/main:refs/heads/main

  let files = git-in $mono ls-tree -r --name-only main | lines | length
  print $"monorepo ($mono)"
  print $"commit ($commit), ($files) files, ($layer_files | where {|f| $f.path | str ends-with LAYER.toml } | length) layers"

  if $history or $interleaved {
    fetch-history $work $pins $repos $offline
  }
  if $history {
    history $work $pins $repos
  }
  if $interleaved {
    interleaved $work $pins $repos
  }
}


# The fast-import commands that replay the history of one repo under
# <org>/<repo>/ on the ref `ref`: the same commit graph and dates, the test
# identity, and the message "<repo> <original commit>" (original messages
# can carry e-mail addresses). Each commit sets the directory to the tree
# of the original commit, so no blob data goes through the stream.
def replay [hist: path, org: string, repo: string, sha: string, ref: string, mark0: int] {
  let log = (
    git-in $hist log --topo-order --reverse --date=raw "--format=%H %T %ad%x09%cd%x09%P" $sha
    | lines
    | parse --regex '^(?<sha>[0-9a-f]+) (?<tree>[0-9a-f]+) (?<ad>[^\t]+)\t(?<cd>[^\t]+)\t(?<parents>.*)$'
  )
  let marks = $log | enumerate | reduce --fold {} {|it, acc| $acc | insert $it.item.sha ($mark0 + $it.index) }
  let stream = $log | enumerate | each {|it|
    let c = $it.item
    let parents = $c.parents | split row " " | where {|p| $p != "" }
    let reset = if ($parents | is-empty) { $"reset ($ref)\n" } else { "" }
    let from = $parents | enumerate | each {|p|
      let kw = if $p.index == 0 { "from" } else { "merge" }
      $"($kw) :($marks | get $p.item)\n"
    } | str join
    let msg = $"($repo) ($c.sha)\n"
    $"($reset)commit ($ref)\nmark :($mark0 + $it.index)\nauthor t <t@example.invalid> ($c.ad)\ncommitter t <t@example.invalid> ($c.cd)\ndata ($msg | str length)\n($msg)($from)M 040000 ($c.tree) ($org)/($repo)\n\n"
  } | str join
  {stream: $stream, commits: ($log | length), tip: ($mark0 + ($log | length) - 1), tree: ($log | last | get tree)}
}

# The history variant (docs/josh.md §10): <work>/mono-history.git, with the
# same tip tree as mono.git. The full history of each repo (fetched at its
# pin into <work>/history.git, a cache next to cache.git) is replayed under
# <org>/<repo>/, then a chain of 2-parent merges joins the repos, as an
# import with subtree merges would. The last merge takes the snapshot tree,
# so it adds the LAYER.toml files.
def history [work: path, pins: record, repos: table] {
  let hist = $work | path join history.git

  # Fresh refs for the replay: fast-import --force moves them.
  let main = "refs/dhh/history-main"
  mut mark = 1
  mut parts = []
  for r in $repos {
    let p = replay $hist $pins.org $r.name $r.sha $"refs/dhh/replay-($r.name)" $mark
    $mark = $p.tip + 1
    $parts = $parts | append ($p | insert repo $r.name)
  }
  let org_tree = git-in $hist rev-parse $"refs/dhh/snapshot:($pins.org)" | str trim
  let parts = $parts
  let m0 = $mark
  let first = $parts | first
  let date = 1798502400  # 2026-12-29T00:00:00Z
  let joins = $parts | skip 1 | enumerate | each {|it|
    let from = if $it.index == 0 { $":($first.tip)" } else { $":($m0 + $it.index - 1)" }
    let last = $it.index == ($parts | length) - 2
    let msg = if $last { $"Join ($it.item.repo); add the layer files\n" } else { $"Join ($it.item.repo)\n" }
    let files = if $last { $"deleteall\nM 040000 ($org_tree) ($pins.org)\n" } else { $"M 040000 ($it.item.tree) ($pins.org)/($it.item.repo)\n" }
    $"commit ($main)\nmark :($m0 + $it.index)\nauthor t <t@example.invalid> ($date) +0000\ncommitter t <t@example.invalid> ($date) +0000\ndata ($msg | str length)\n($msg)from ($from)\nmerge :($it.item.tip)\n($files)\n"
  } | str join
  ($parts | get stream | str join) + $joins | git-in $hist fast-import --quiet --force
  publish $work $main mono-history.git $"($parts | get commits | math sum) replayed"
}

# The full history of each repo at its pin, in <work>/history.git (a cache
# next to cache.git), and the snapshot commit as refs/dhh/snapshot.
def fetch-history [work: path, pins: record, repos: table, offline: bool] {
  let hist = $work | path join history.git
  if not ($hist | path exists) {
    ^git init -q --bare $hist
    touch ($hist | path join dhh-history)
  }
  if not ($hist | path join dhh-history | path exists) {
    error make {msg: $"($hist) exists and this script did not create it"}
  }
  for r in $repos {
    let have = (git-in $hist cat-file -e $"($r.sha)^{commit}" | complete).exit_code == 0
    let shallow = $hist | path join shallow | path exists
    if not $have {
      if $offline {
        error make {msg: $"($r.name) history is not in ($hist): run without --offline"}
      }
      print $"fetch history ($r.name) ($r.sha)"
      # Git checks each object by its ID: the pin needs no other hash.
      git-in $hist fetch -q --no-tags $"($pins.url)/($r.name).git" $"+($r.sha):refs/dhh/full-($r.name)"
    }
    if $shallow { error make {msg: $"($hist) is shallow: the replay needs full history"} }
  }
  git-in $hist fetch -q ($work | path join cache.git) $"+refs/mono/main:refs/dhh/snapshot"
}

# Check the tip of `ref` in history.git against the snapshot tree, then
# serve it as the bare repo <work>/<name> (rebuilt each run).
def publish [work: path, ref: string, name: string, note: string] {
  let hist = $work | path join history.git
  let tip = git-in $hist rev-parse $ref | str trim
  let tree = git-in $hist rev-parse $"($tip)^{tree}" | str trim
  let want = git-in $hist rev-parse "refs/dhh/snapshot^{tree}" | str trim
  if $tree != $want {
    error make {msg: $"($name) tip tree ($tree) is not the snapshot tree ($want)"}
  }
  let mono = $work | path join $name
  let marker = $"dhh-($name | str replace -r '\.git$' '')"
  if ($mono | path exists) {
    if not ($mono | path join $marker | path exists) {
      error make {msg: $"refusing to delete ($mono): this script did not create it"}
    }
    rm -r $mono
  }
  ^git init -q --bare -b main $mono
  touch ($mono | path join $marker)
  git-in $mono config uploadpack.allowFilter "true"
  git-in $mono fetch -q $hist $"($ref):refs/heads/main"
  # One pack, as a served repo has after gc; fast-import packs are loose.
  git-in $mono repack -q -a -d -b
  let n = git-in $mono rev-list --count main | str trim
  print $"($name) ($mono)"
  print $"commit ($tip), ($n) commits \(($note)\), tree ($tree)"
}

# One fast-import commit command. `parents` are marks; none starts a new line.
def fi-commit [ref: string, mark: int, ad: string, cd: string, msg: string, parents: list, files: string] {
  let from = $parents | enumerate | each {|p|
    let kw = if $p.index == 0 { "from" } else { "merge" }
    $"($kw) :($p.item)\n"
  } | str join
  let reset = if ($parents | is-empty) { $"reset ($ref)\n" } else { "" }
  $"($reset)commit ($ref)\nmark :($mark)\nauthor t <t@example.invalid> ($ad)\ncommitter t <t@example.invalid> ($cd)\ndata ($msg | str length)\n($msg)($from)($files)\n"
}

# The interleaved variant (docs/josh.md §10.5): <work>/mono-interleaved.git,
# one mainline as a real monorepo has. The first-parent chains of the repos
# are merged by committer date (then author date, repo, chain position),
# and each repo keeps its own order. A mainline commit is the previous
# mainline commit with <org>/<repo> set to the original tree: it changes one
# repo and carries the others. A commit off the first-parent chain (a
# brocanth branch) gets the mono commits of its original parents and the
# tree of its first mono parent with <org>/<repo> set: the branch forks from
# the mainline state at its fork point. A mainline merge gets the previous
# mainline commit as first parent. The last commit adds the layer files, as
# in the merge-chain variant. Same identity and messages as `replay`.
def interleaved [work: path, pins: record, repos: table] {
  let hist = $work | path join history.git
  let org = $pins.org
  let all = $repos | each {|r|
    let fp = git-in $hist rev-list --first-parent --reverse $r.sha | lines
      | enumerate | reduce --fold {} {|it, acc| $acc | insert $it.item $it.index }
    git-in $hist log --date=raw "--format=%H %T %ad%x09%cd%x09%P" $r.sha
    | lines
    | parse --regex '^(?<sha>[0-9a-f]+) (?<tree>[0-9a-f]+) (?<ad>[^\t]+)\t(?<cd>[^\t]+)\t(?<parents>.*)$'
    | each {|c|
      $c | merge {
        repo: $r.name
        chain: ($fp | get -o $c.sha)
        csecs: ($c.cd | split row " " | first | into int)
        asecs: ($c.ad | split row " " | first | into int)
        parents: ($c.parents | split row " " | where {|p| $p != "" })
      }
    }
  } | flatten
  let by = $all | reduce --fold {} {|c, acc| $acc | insert $c.sha $c }

  # Stable k-way merge of the chains: take the head with the smallest key.
  let chains = $repos | each {|r| $all | where repo == $r.name and chain != null | sort-by chain }
  mut pos = $chains | each { 0 }
  mut mainline = []
  let total = $chains | each {|c| $c | length } | math sum
  while ($mainline | length) < $total {
    mut best: any = null
    for i in 0..<($chains | length) {
      let p = $pos | get $i
      if $p < ($chains | get $i | length) {
        let h = $chains | get $i | get $p
        let first = $best == null or $h.csecs < $best.c.csecs or ($h.csecs == $best.c.csecs and ($h.asecs < $best.c.asecs or ($h.asecs == $best.c.asecs and $h.repo < $best.c.repo)))
        if $first { $best = {i: $i, c: $h} }
      }
    }
    $mainline = $mainline | append $best.c
    $pos = $pos | update $best.i (($pos | get $best.i) + 1)
  }

  let main = "refs/dhh/interleaved-main"
  let side = "refs/dhh/interleaved-side"
  mut marks = {}
  mut stream = []
  mut n = 1
  mut prev: any = null
  for c in $mainline {
    # Write the branch commits this merge needs first, parents before children.
    mut stack = $c.parents | skip 1
    while not ($stack | is-empty) {
      let s = $stack | last
      if ($marks | get -o $s) != null { $stack = $stack | drop; continue }
      let sc = $by | get $s
      if $sc.chain != null { error make {msg: $"($sc.repo) ($s): mainline commit needed before its turn"} }
      if ($sc.parents | is-empty) { error make {msg: $"($sc.repo) ($s): a root off the first-parent chain"} }
      mut missing = []
      for p in $sc.parents { if ($marks | get -o $p) == null { $missing = $missing | append $p } }
      if ($missing | is-empty) {
        mut ps = []
        for p in $sc.parents { $ps = $ps | append ($marks | get $p) }
        $stream = $stream | append (fi-commit $side $n $sc.ad $sc.cd $"($sc.repo) ($sc.sha)\n" $ps $"M 040000 ($sc.tree) ($org)/($sc.repo)\n")
        $marks = $marks | insert $s $n
        $n += 1
        $stack = $stack | drop
      } else {
        $stack = $stack | append $missing
      }
    }
    mut ps = if $prev == null { [] } else { [$prev] }
    for p in ($c.parents | skip 1) { $ps = $ps | append ($marks | get $p) }
    $stream = $stream | append (fi-commit $main $n $c.ad $c.cd $"($c.repo) ($c.sha)\n" $ps $"M 040000 ($c.tree) ($org)/($c.repo)\n")
    $marks = $marks | insert $c.sha $n
    $prev = $n
    $n += 1
  }
  if ($marks | columns | length) != ($all | length) {
    error make {msg: $"interleaved: ($marks | columns | length) of ($all | length) commits written"}
  }
  let last_main = $prev
  let marks = $marks
  let org_tree = git-in $hist rev-parse $"refs/dhh/snapshot:($org)" | str trim
  let date = "1798502400 +0000"  # 2026-12-29T00:00:00Z
  $stream = $stream | append (fi-commit $main $n $date $date "Add the layer files\n" [$last_main] $"deleteall\nM 040000 ($org_tree) ($org)\n")
  let marks_file = $work | path join interleaved.marks
  $stream | str join | git-in $hist fast-import --quiet --force $"--export-marks=($marks_file)"

  # Check each commit: <org>/<repo> is the original tree. Then check the
  # last mainline commit: each repo at its pin, and nothing else.
  let ids = open --raw $marks_file | lines | parse ":{mark} {sha}" | reduce --fold {} {|m, acc| $acc | insert $m.mark $m.sha }
  rm $marks_file
  let probe = $all | each {|c| $"($ids | get ($marks | get $c.sha | into string)):($org)/($c.repo)" } | str join "\n"
  let got = $probe | git-in $hist cat-file '--batch-check=%(objectname)' | lines
  let bad = $all | zip $got | where {|p| $p.0.tree != $p.1 } | length
  if $bad > 0 { error make {msg: $"interleaved: ($bad) commits do not have the original tree"} }
  let end = $ids | get ($last_main | into string)
  let entries = git-in $hist ls-tree $"($end):($org)" | lines | parse "{mode} {type} {oid}\t{name}"
  let pinned = $repos | each {|r| {name: $r.name, oid: (git-in $hist rev-parse $"($r.sha)^{tree}" | str trim)} }
  if ($entries | select name oid | sort-by name) != ($pinned | sort-by name) {
    error make {msg: "interleaved: the last mainline commit is not the repos at their pins"}
  }
  let merges = $all | where {|c| ($c.parents | length) > 1 } | length
  publish $work $main mono-interleaved.git $"($all | length) replayed, ($mainline | length) on the mainline, ($merges) merges"
}
