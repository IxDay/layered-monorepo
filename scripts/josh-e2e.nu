#!/usr/bin/env nu
# Phase 2 experiments: Josh clone/push of layer views on the fixture repo.
# Results: docs/josh.md. Tools: `mise install` (josh-cli), and
# `cargo build --release` for `layer`.

def title [text: string] { print $"\n### ($text)" }

# Write text plus a newline, like `echo text >path`.
def write [path: path, text: string] { $"($text)\n" | save --force $path }

def print-lines [prefix: string, text: string] {
  $text | lines | each {|l| print $"($prefix)($l)" } | ignore
}

# New case dir with a bare copy of the fixture and a Josh clone. Pass a layer
# (and --overlay), or a ready --filter.
def fresh [work: path, log: path, layer?: string, --overlay, --filter: string] {
  let case = $work | path join $"c((glob ($work | path join 'c*') | length) + 1)"
  let mono = $case | path join mono.git
  ^git clone -q --bare ($work | path join fixture) $mono
  let filter = if $filter != null {
    $filter
  } else {
    let flags = if $overlay { [--overlay] } else { [] }
    ^layer --repo $mono josh-filter ...$flags $layer | str trim
  }
  let clone = $case | path join clone
  ^josh clone $"file://($mono)" $filter $clone o+e>> $log
  {case: $case, mono: $mono, clone: $clone, full: ($case | path join full), filter: $filter}
}

# Commit all changes in the current clone and push them with Josh.
def push [msg: string] {
  ^git add -A
  ^git commit -qm $msg
  let r = ^josh push origin main | complete
  if $r.exit_code != 0 { print $"  push: exit ($r.exit_code)" }
  print-lines "  push: " $"($r.stdout)($r.stderr)"
}

def landed [mono: path] {
  ^git -C $mono show --format='mono: %s' --stat main | lines | compact --empty | each { print $in } | ignore
}

def checked [mono: path] {
  let errors = ^layer --repo $mono check | complete | get stdout | lines | where ($it | str starts-with E)
  if ($errors | is-empty) { print "check: no errors" } else { $errors | each { print $in } | ignore }
}

# Blob ID and path of each file at HEAD.
def tree [dir: path] {
  ^git -C $dir ls-tree -r HEAD | lines | parse "{mode} {type} {oid}\t{path}" | select oid path
}

def compare [want: path, got: path] {
  let a = tree $want
  let b = tree $got
  if $a == $b {
    print "same tree"
  } else {
    print ($b | where {|r| $r not-in $a } | insert side clone | append ($a | where {|r| $r not-in $b } | insert side view))
  }
}

# Commit a view directory so that `tree` can read it.
def commit-dir [dir: path] {
  ^git -C $dir init -q
  ^git -C $dir add -A
  ^git -C $dir commit -qm v
}

def main [
  work?: path # Work directory. Default: .work.noindex/josh-e2e
] {
  let root = $env.FILE_PWD | path dirname
  let work = $work | default ($root | path join .work.noindex josh-e2e) | path expand
  if ($work | path exists) {
    if not ($work | path join .josh-e2e | path exists) {
      error make {msg: $"refusing to delete ($work): this script did not create it"}
    }
    rm -r $work
  }
  mkdir $work
  touch ($work | path join .josh-e2e)
  let log = $work | path join josh.log
  $env.PATH = $env.PATH | prepend ($root | path join target release)
  for tool in [layer josh josh-filter] {
    if (which $tool | is-empty) { error make {msg: $"($tool) not on PATH: run `mise install` and `cargo build --release`"} }
  }
  ^nu ($root | path join fixtures build.nu) ($work | path join fixture) | ignore
  $env.GIT_AUTHOR_NAME = "t"
  $env.GIT_AUTHOR_EMAIL = "t@example.invalid"
  $env.GIT_COMMITTER_NAME = "t"
  $env.GIT_COMMITTER_EMAIL = "t@example.invalid"
  $env.GIT_CONFIG_COUNT = "1"
  $env.GIT_CONFIG_KEY_0 = "commit.gpgsign"
  $env.GIT_CONFIG_VALUE_0 = "false"

  title "A1 clone platform: files and history"
  let c = fresh $work $log platform
  cd $c.clone
  ^git ls-files
  ^git log --format='%h %s'
  title "A2 edit a writable file"
  write platform/server.txt 'platform server v2'
  push "platform: v2"
  landed $c.mono

  title "A3 one commit over three layers (from platform/web)"
  let c = fresh $work $log platform/web
  cd $c.clone
  write platform/web/app.txt 'web v2'
  write platform/server.txt 'server v2'
  write core/LICENSE 'license v2'
  push "web+platform+core"
  landed $c.mono

  title "A4 push from a stale clone, then fetch + rebase"
  let c = fresh $work $log platform
  cd $c.clone
  ^git clone -q $c.mono $c.full
  write ($c.full | path join platform/server.txt) 'server from elsewhere'
  ^git -C $c.full commit -qam "platform: from elsewhere"
  ^git -C $c.full push -q
  write core/LICENSE 'license v3'
  push "stale edit"
  ^josh fetch o+e>> $log
  ^git rebase -q origin/main
  ^josh push origin main o+e>> $log
  print "push after rebase: ok"
  landed $c.mono

  title "A5 pre-commit hook in a model A clone (needs .git/layer)"
  let c = fresh $work $log platform
  cd $c.clone
  write core/LICENSE 'license v2'
  ^git add -A
  ^layer hook pre-commit
  print "no .git/layer: hook passes"
  write .git/layer platform
  let r = ^layer hook pre-commit | complete
  print-lines "" $r.stderr
  print $"exit ($r.exit_code)"
  ls platform/.layer | get name | each { print $in } | ignore

  title "B0 overlay clone of product == layer view product"
  let c = fresh $work $log product --overlay
  cd $c.clone
  let view = $c.case | path join view
  ^layer --repo $c.mono view product --out $view | ignore
  commit-dir $view
  compare $view $c.clone
  ^git log --format='%h %s'

  let cases = [
    [name path op];
    ["B1 override" core/config.yaml edit]
    ["B2 slot fill" core/branding/logo.txt edit]
    ["B3 drop-in" core/conf.d/20-product.conf edit]
    ["B4 plain lower file (no contribution)" core/conf.d/10-core.conf edit]
    ["B5 new file in drop-in dir" core/conf.d/30-new.conf edit]
    ["B6 re-create whited-out file" core/legacy.txt edit]
    ["B7 delete overridden file" core/config.yaml rm]
    ["B8 delete slot fill" core/branding/logo.txt rm]
  ]
  for case in $cases {
    title $"($case.name): ($case.op) ($case.path)"
    let c = fresh $work $log product --overlay
    cd $c.clone
    if $case.op == rm { ^git rm -q $case.path } else { write $case.path "edited in clone" }
    push $case.name
    landed $c.mono
    checked $c.mono
    let name = $case.path | str replace core/ ''
    ^git -C $c.mono ls-tree -r --name-only main | lines | where ($it | str contains $name) | each { print $in } | ignore
    print "clone after fetch:"
    ^josh fetch o+e>> $log
    let seen = ^git ls-tree -r origin/main --name-only | lines | where ($it | str contains $name)
    if ($seen | is-empty) { print "(gone)" } else { $seen | each { print $in } | ignore }
  }

  title "B9 lower file changes upstream (override becomes stale)"
  let c = fresh $work $log product --overlay
  cd $c.clone
  ^git log --format='%h %s' -- core/config.yaml
  print "clone sees core/config.yaml:"
  print (open --raw core/config.yaml | str trim)

  title "B10 new override added in the monorepo, old filter"
  let c = fresh $work $log product --overlay
  cd $c.clone
  ^git clone -q $c.mono $c.full
  ^layer --repo $c.full override --layer product core/conf.d/10-core.conf | ignore
  write ($c.full | path join product/.layer/tree/core/conf.d/10-core.conf) 'core=product'
  ^git -C $c.full add -A
  ^git -C $c.full commit -qm "product: override 10-core.conf"
  ^git -C $c.full push -q
  ^josh fetch o+e>> $log
  print "old filter, clone sees:"
  ^git show origin/main:core/conf.d/10-core.conf
  let new = ^layer --repo $c.mono josh-filter --overlay product | str trim
  if $new != $c.filter { print "filter changed" }
  do {
    cd $c.mono
    ^josh-filter $c.filter refs/heads/main --update refs/old o+e>> $log
    ^josh-filter $new refs/heads/main --update refs/new o+e>> $log
  }
  print "old vs new filtered history (commit IDs):"
  let old_ids = ^git -C $c.mono log --format='%h %s' refs/old | lines
  let new_ids = ^git -C $c.mono log --format='%h' refs/new | lines
  print (0..<([($old_ids | length) ($new_ids | length)] | math max) | each {|i|
    {old: ($old_ids | get -o $i | default ''), new: ($new_ids | get -o $i | default '')}
  })

  title "B11 unordered contributions (E6)"
  let c = fresh $work $log product --overlay
  cd $c.clone
  ^git clone -q $c.mono $c.full
  mkdir ($c.full | path join extra)
  write ($c.full | path join extra/LAYER.toml) 'include = ["core"]'
  write ($c.full | path join product/LAYER.toml) 'include = ["platform/web", "extra"]'
  ^git -C $c.full add -A
  ^git -C $c.full commit -qm "extra layer, unordered with platform"
  ^layer --repo $c.full override --layer extra core/config.yaml | ignore
  write ($c.full | path join extra/.layer/tree/core/config.yaml) 'extra config'
  ^git -C $c.full add -A
  ^git -C $c.full commit -qm "extra: override core/config.yaml"
  ^git -C $c.full push -q
  let r = ^layer --repo $c.mono josh-filter --overlay product | complete
  $r.stdout | str trim | split row ',' | where ($it | str contains config) | each { print $in } | ignore
  print-lines "" $r.stderr
  print $"exit ($r.exit_code)"
  print "hand-made filter with both contributions, in both orders:"
  let p = '::core/config.yaml=platform/.layer/tree/core/config.yaml'
  let e = '::core/config.yaml=extra/.layer/tree/core/config.yaml'
  for f in [$":[($p),($e)]" $":[($e),($p)]"] {
    do { cd $c.mono; ^josh-filter $f refs/heads/main --update refs/both o+e>> $log }
    print $"($f) -> (^git -C $c.mono show refs/both:core/config.yaml | lines | first)"
  }

  title "B12 pre-commit hook in an overlay clone"
  let c = fresh $work $log product --overlay
  cd $c.clone
  write .git/layer product
  write core/config.yaml 'edited'
  ^git add -A
  let r = ^layer hook pre-commit | complete
  print-lines "" $r.stderr
  print $"exit ($r.exit_code)"

  title "B13 stored filter: product/.layer/view.josh, read per commit"
  let case = $work | path join $"c((glob ($work | path join 'c*') | length) + 1)"
  let mono = $case | path join mono.git
  let full = $case | path join full
  let clone = $case | path join clone
  let stored = $full | path join product/.layer/view.josh
  ^git clone -q --bare ($work | path join fixture) $mono
  ^git clone -q $mono $full
  ^layer --repo $full josh-filter --overlay product | save --force $stored
  ^git -C $full add -A
  ^git -C $full commit -qm "product: store view filter"
  ^git -C $full push -q
  ^josh clone $"file://($mono)" ":+product/.layer/view" $clone o+e>> $log
  cd $clone
  ^git log --format='%h %s'
  ^layer --repo $full override --layer product core/conf.d/10-core.conf | ignore
  write ($full | path join product/.layer/tree/core/conf.d/10-core.conf) 'core=product'
  ^git -C $full add -A
  ^git -C $full commit -qm "product: override 10-core.conf"
  ^layer --repo $full josh-filter --overlay product | save --force $stored
  ^git -C $full commit -qam "product: regenerate view filter"
  ^git -C $full push -q
  ^josh fetch o+e>> $log
  ^git merge -q --ff-only origin/main
  print "after the new override (old commit IDs unchanged?):"
  ^git log --format='%h %s'
  print $"core/conf.d/10-core.conf: (open --raw core/conf.d/10-core.conf | str trim)"
  write core/conf.d/10-core.conf 'core=product2'
  push "edit the new override"
  landed $mono

  title "N1 naive overlay: contributions last, targets not cut out of core"
  let own = '::core/:exclude[::core/.layer/,::core/legacy.txt],::platform/:exclude[::platform/.layer/,::platform/web/],::platform/web/:exclude[::platform/web/.layer/],::product/:exclude[::product/.layer/]'
  let con = '::core/branding/logo.txt=product/.layer/tree/core/branding/logo.txt,::core/conf.d/20-product.conf=product/.layer/tree/core/conf.d/20-product.conf,::core/config.yaml=platform/.layer/tree/core/config.yaml'
  let c = fresh $work $log --filter $":[($own),($con)]"
  cd $c.clone
  let view = $work | path join view
  ^layer --repo $c.mono view product --out $view | ignore
  commit-dir $view
  compare $view $c.clone
  write core/config.yaml "edited in clone"
  push "N1 edit override"
  landed $c.mono

  title "N2 naive overlay, contributions first"
  let c = fresh $work $log --filter $":[($con),($own)]"
  compare $view $c.clone
}
