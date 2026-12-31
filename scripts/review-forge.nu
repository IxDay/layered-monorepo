#!/usr/bin/env nu
# Forgejo for the forge mode of the audience mirror (docs/review-forge.md):
# a native build for the e2e group F on macOS, where Forgejo publishes no
# binary. Linux hosts use the official binary or container, pinned by
# digest (docs/review-forge.md §6).
#
#   build   download the Forgejo source (pinned version and SHA-256),
#           check it, and build <repo>/.work.noindex/forge/bin/forgejo
#           with Go from mise
#
# All files live under <repo>/.work.noindex/forge (marker file
# .review-forge).

const FORGEJO_VERSION = "17.0.5"
# SHA-256 of forgejo-src-<version>.tar.gz, from the .sha256 file of the
# Forgejo release. Bump it together with FORGEJO_VERSION.
const FORGEJO_SRC_SHA256 = "aa6c032454423cd4d462b5e76ad019903ba0c8ef0beee242a1db1fa3df34c7aa"
# Go from mise (installed with its checksum). go.mod asks for go 1.26.0;
# GOTOOLCHAIN=local keeps Go from fetching the newer toolchain of go.mod.
const GO_VERSION = "1.26.11"
const MARK = ".review-forge"

def forge-dir [] { $env.FILE_PWD | path dirname | path join .work.noindex forge }

# A directory that this script owns: made with the marker, or refused.
def own-dir [dir: path] {
  if ($dir | path exists) {
    if not ($dir | path join $MARK | path exists) { error make {msg: $"($dir) exists and this script did not create it"} }
  } else {
    mkdir $dir
    touch ($dir | path join $MARK)
  }
}

# Shared machine: wait while the load is high, stop when the disk is low.
def budget-check [] {
  loop {
    let load = (^uptime | parse -r 'load averages?: (?<a>[0-9.]+)' | get 0.a | into float)
    let free = ^df -k /System/Volumes/Data | lines | last | split row -r '\s+' | get 3 | into int
    if $free < (50 * 1024 * 1024) { error make {msg: $"disk: ($free / 1024 / 1024) GiB free, under 50 GiB"} }
    if $load < 12 { return }
    print -e $"budget: load ($load), waiting 60 s"
    sleep 60sec
  }
}

# Download the Forgejo source, check its SHA-256 against the pinned value
# (and against the release's .sha256 file), extract it, and build the
# binary. The download goes to a file first; tar runs only after the
# check. A binary of the pinned version stops here (use --force to build
# again). The source and the Go caches are deleted after the build.
def "main build" [
  --jobs: int = 2 # go build -p (and GOMAXPROCS)
  --force # Build again even if the binary exists
  --sha256: string # Override the pinned hash (to test that a wrong hash fails)
] {
  let dir = forge-dir
  mkdir ($dir | path dirname)
  own-dir $dir
  let out = $dir | path join bin forgejo
  if (not $force) and ($out | path exists) and ((^$out --version | complete | get stdout) =~ $"version ($FORGEJO_VERSION) ") {
    print $"build: ($out) is ($FORGEJO_VERSION)"
    return
  }
  let dl = $dir | path join dl
  mkdir $dl
  let name = $"forgejo-src-($FORGEJO_VERSION).tar.gz"
  let tar = $dl | path join $name
  let url = $"https://codeberg.org/forgejo/forgejo/releases/download/v($FORGEJO_VERSION)/($name)"
  if not ($tar | path exists) {
    ^curl -fsSL -A forge-build/1.0 -o $"($tar).part" $url
    mv $"($tar).part" $tar
  }
  let want = $sha256 | default $FORGEJO_SRC_SHA256
  let up = ^curl -fsSL -A forge-build/1.0 $"($url).sha256" | split row " " | first
  if $up != $FORGEJO_SRC_SHA256 { error make {msg: $"the release .sha256 ($up) differs from the pinned hash"} }
  let c = $"($want)  ($name)\n" | ^sh -c $"cd '($dl)' && shasum -a 256 -c -" | complete
  if $c.exit_code != 0 { error make {msg: $"($name): SHA-256 check failed: ($c.stdout | str trim)"} }
  print $"build: ($name): SHA-256 OK"
  let src = $dir | path join src
  if ($src | path exists) { rm -r $src }
  mkdir $src
  ^tar -xzf $tar -C $src
  let top = $src | path join $"forgejo-src-($FORGEJO_VERSION)"
  budget-check
  mkdir ($out | path dirname)
  let t0 = date now
  let cache = {GOCACHE: ($dir | path join gocache), GOPATH: ($dir | path join gopath)}
  with-env ($cache | merge {GOTOOLCHAIN: local, GOFLAGS: "-mod=vendor", GOMAXPROCS: ($jobs | into string), CGO_CFLAGS: "-DSQLITE_MAX_VARIABLE_NUMBER=32766"}) {
    cd $top
    ^mise x $"go@($GO_VERSION)" -- go build -p $jobs -trimpath -tags "bindata sqlite sqlite_unlock_notify" -ldflags $"-X main.Version=($FORGEJO_VERSION) -X main.ForgejoVersion=($FORGEJO_VERSION)" -o $out .
  }
  print $"build: ($out) in ((date now) - $t0)"
  # Go makes its module cache read-only; GOPATH may not exist (-mod=vendor).
  let tmp = [$src ($dir | path join gocache) ($dir | path join gopath)] | where ($it | path exists)
  ^chmod -R u+w ...$tmp
  rm -r ...$tmp
  ^$out --version
}

def main [] { print "usage: nu scripts/review-forge.nu build [--jobs N] [--force]" }
