#!/usr/bin/env nu
# Generate a large layered repo for scale tests. Deterministic for a seed.
#
# Layers live at group<g>/l<i>; every 7th layer is nested in the one before.
# Each layer includes 1-3 lower layers (a DAG), some read-only. Each layer has
# a slot, a drop-in dir and a sealed file, and contributes slot fills,
# drop-ins, overrides (some stale) and whiteouts to the layers it includes.
# A target gets one contribution at most, so there is no E6.

# Deterministic number in [0, 1) for a seed and a key.
def rnd [seed: int, key: string] {
  ($"($seed)/($key)" | hash md5 --binary | bytes at 0..<4 | into int --endian big) / 4294967296
}

def own-path [lid: string, n: int] { $"($lid)/src/d($n mod 20)/f($n).txt" }

def own-content [path: string] { $"($path)\nline 2\nline 3\n" }

# One fast-import file entry with inline data.
def entry [path: string, data: string] {
  $"M 100644 inline ($path)\ndata ($data | encode utf8 | bytes length)\n($data)\n"
}

def commit-header [msg: string, date: int] {
  $"commit refs/heads/main\ncommitter gen <gen@example.invalid> ($date) +0000\ndata ($msg | str length)\n($msg)\n"
}

def main [
  out: path # Output directory; must not exist
  --files: int = 100000 # About this many own files in total
  --layers: int = 50 # Number of layers
  --seed: int = 1
] {
  let out = $out | path expand
  if ($out | path exists) { error make {msg: $"($out) exists; remove it first"} }

  mut ids = []
  for i in 0..<$layers {
    $ids = $ids | append (if $i mod 7 == 6 { $"($ids | last)/sub($i)" } else { $"group($i mod 5)/l($i)" })
  }
  let ids = $ids
  let per = [1 ($files // $layers)] | math max

  # Plan the contributions first: they are few, and the records need the
  # blob IDs of their targets.
  mut used = []
  mut layer_files = []   # [path content] of LAYER.toml, .layer/ files
  mut records = []       # {lid kind target}
  mut stale = []
  for i in 0..<$layers {
    let lid = $ids | get $i
    let includes = if $i == 0 { [] } else {
      let k = [$i (1 + (rnd $seed $"($i)/k" | $in * 3 | math floor))] | math min
      0..<$k | each {|j| $ids | get (rnd $seed $"($i)/inc/($j)" | $in * $i | math floor) } | uniq | sort
    }
    let readonly = $includes | where {|x| (rnd $seed $"($i)/ro/($x)") < 0.3 }
    let list = {|xs| $xs | each {|x| $'"($x)"' } | str join ', ' }
    $layer_files = $layer_files | append {
      path: $"($lid)/LAYER.toml"
      data: ([
        $"include  = [(do $list $includes)]"
        $"readonly = [(do $list $readonly)]"
        $'owners   = ["@team($i)"]'
        $'slots    = ["($lid)/slot.txt"]'
        $'dropins  = ["($lid)/conf.d"]'
        $'sealed   = ["($lid)/sealed.txt"]'
      ] | str join "\n" | $in + "\n")
    }
    for inc in $includes {
      if $"($inc)/slot.txt" not-in $used {
        $used = $used | append $"($inc)/slot.txt"
        $layer_files = $layer_files | append {path: $"($lid)/.layer/tree/($inc)/slot.txt", data: $"fill from ($lid)\n"}
      }
      $layer_files = $layer_files | append {path: $"($lid)/.layer/tree/($inc)/conf.d/50-l($i).conf", data: $"($lid)\n"}
      for j in 0..<5 {
        let target = own-path $inc (rnd $seed $"($i)/($inc)/t($j)" | $in * $per | math floor)
        if $target in $used { continue }
        $used = $used | append $target
        if (rnd $seed $"($i)/($target)/wo") < 0.2 {
          $records = $records | append {lid: $lid, kind: whiteout, target: $target}
          continue
        }
        $layer_files = $layer_files | append {
          path: $"($lid)/.layer/tree/($target)"
          data: (own-content $target | str replace "line 2" $"line 2 ($lid)")
        }
        $records = $records | append {lid: $lid, kind: override, target: $target}
        if (rnd $seed $"($i)/($target)/stale") < 0.1 { $stale = $stale | append $target }
      }
    }
  }

  mkdir $out
  ^git init -q -b main $out

  # Pass 1: the target blobs, to learn their IDs (nushell has no SHA-1).
  let marks = $out | path join .git gen-marks
  let targets = $records | get target
  $targets | enumerate | each {|t|
    let data = own-content $t.item
    $"blob\nmark :($t.index + 1)\ndata ($data | encode utf8 | bytes length)\n($data)\n"
  } | str join | ^git -C $out fast-import --quiet $"--export-marks=($marks)"
  let blob_ids = open $marks | lines | parse ":{mark} {oid}" | update mark { into int } | sort-by mark | get oid
  rm $marks
  let records = $records | merge ($blob_ids | wrap base)

  let contrib = $records | group-by lid | transpose lid recs | each {|g|
    let text = $g.recs | each {|r| $"[[($r.kind)]]\npath = \"($r.target)\"\nbase = \"($r.base)\"\n" } | str join "\n"
    {path: $"($g.lid)/.layer/contrib.toml", data: $text}
  }

  # Pass 2: the history. Commit 1 has everything; commit 2 changes the lower
  # file of some overrides, so they are stale (W1).
  let own = $ids | each {|lid|
    let src = 0..<$per | each {|n| let p = own-path $lid $n; entry $p (own-content $p) } | str join
    $src + (entry $"($lid)/slot.txt" "default\n") + (entry $"($lid)/sealed.txt" "sealed\n") + (entry $"($lid)/conf.d/00-base.conf" "base\n")
  } | str join
  let special = $layer_files | append $contrib | each {|f| entry $f.path $f.data } | str join
  let change = $stale | each {|p| entry $p (own-content $p | str replace "line 3" "line 3 v2") } | str join
  [
    (commit-header "gen: layers" 1767225600) $own $special
    (commit-header "gen: change lower files" 1767312000) $change
  ] | str join | ^git -C $out fast-import --quiet

  let total = $layers * ($per + 3) + ($layer_files | length) + ($contrib | length)
  print --stderr $"($out): ($total) files, ($layers) layers, ($stale | length) stale overrides"
}
