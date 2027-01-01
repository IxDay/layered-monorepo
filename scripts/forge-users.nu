#!/usr/bin/env nu
# The two OS users of the forge group F on Linux (docs/review-forge.md §6
# item 1), for the CI job e2e-forge: `lmforge` runs Forgejo and its hooks,
# `lmsvc` runs the mirror service. The group `lmspool` (both users) owns
# the spool. The calling user (the test harness) joins all three groups,
# so it can read and write both sides; neither side user is in the
# other's group. Needs sudo; changes the machine, so CI only.

const FORGE = "lmforge"
const SVC = "lmsvc"
const SPOOL = "lmspool"

def main [
  --harness: string # User of the test harness. Default: the calling user
] {
  if $nu.os-info.name != linux { error make {msg: "forge-users.nu is for Linux CI only"} }
  let me = $harness | default (^id -un | str trim)
  let groups = ^getent group | lines | each { split row ":" | first }
  if $SPOOL not-in $groups { ^sudo -n groupadd $SPOOL }
  let users = ^getent passwd | lines | each { split row ":" | first }
  for u in [$FORGE $SVC] {
    if $u not-in $users { ^sudo -n useradd --system --user-group --no-create-home --shell /usr/sbin/nologin $u }
    ^sudo -n usermod -aG $SPOOL $u
  }
  ^sudo -n usermod -aG ([$FORGE $SVC $SPOOL] | str join ",") $me
  # The side users run the harness's binaries (nu, layer, josh-filter,
  # Forgejo) under its home: they need to pass through it.
  let home = ^getent passwd $me | split row ":" | get 5
  ^chmod o+x $home
  for u in [$FORGE $SVC $me] { print $"($u): (^id $u | str trim)" }
}
