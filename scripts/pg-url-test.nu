#!/usr/bin/env nu
# Tests of scripts/pg-url.nu: no cluster, no network. `mise run ci` runs
# them (task test-scripts).

use pg-url.nu [check-pg-url check-pg-params pg-query PG_READ_WRITE]

const PW = "Pw0rdThatMustNotLeak"

def url [host: string, query: string] { $"postgres://jj:($PW)@($host)/jj?($query)" }

# Run `body`; `ok` says whether it must pass. Returns a row.
def case [name: string, ok: bool, body: closure] {
  let r = try { do $body; {passed: true, msg: ""} } catch {|e| {passed: false, msg: $e.msg} }
  let leak = $r.msg | str contains $PW
  {case: $name, want: (if $ok { "accept" } else { "refuse" }), got: (if $r.passed { "accept" } else { "refuse" }), ok: ($r.passed == $ok and not $leak), message: $r.msg}
}

# Check the PostgreSQL URL rules of the jj-server scripts.
def main [] {
  let rw = "pg-rw.jj-server.svc.cluster.local:5432"
  let single = "postgres.jj-server.svc.cluster.local:5432"
  let defaults = pg-query "" false
  let rows = [
    (case "defaults: tuning and read-write" true { if $defaults != $"sslmode=verify-full&connect_timeout=5&keepalives_idle=5&keepalives_interval=2&keepalives_retries=3&tcp_user_timeout=10&($PG_READ_WRITE)" { error make {msg: $"unexpected query ($defaults)"} } })
    (case "--pg-params overrides one key" true { let q = pg-query "connect_timeout=10" false; if not ($q | str contains "connect_timeout=10&") or ($q | str contains "connect_timeout=5") { error make {msg: $"unexpected query ($q)"} } })
    (case "--pg-no-tuning keeps read-write" true { let q = pg-query "" true; if $q != $"sslmode=verify-full&($PG_READ_WRITE)" { error make {msg: $"unexpected query ($q)"} } })
    (case "built URL, single host" true { check-pg-url (url $single $defaults) "test" })
    (case "built URL, CNPG -rw host" true { check-pg-url (url $rw (pg-query "" true)) "test" })
    (case "built URL, Service IP (TLS test)" true { check-pg-url (url "10.96.0.12:5432" $defaults) "test" })
    (case "libpq canary URL" true { check-pg-url (url $rw $"sslmode=verify-full&sslrootcert=/etc/canary/ca.crt&connect_timeout=2&application_name=canary&($PG_READ_WRITE)") "test" })
    (case "URL with no parameters" false { check-pg-url $"postgres://jj:($PW)@($rw)/jj" "test" })
    (case "URL of an older script (no read-write)" false { check-pg-url (url $rw "sslmode=verify-full&connect_timeout=5") "test" })
    (case "target_session_attrs=any" false { check-pg-url (url $rw "sslmode=verify-full&target_session_attrs=any") "test" })
    (case "target_session_attrs=Read-Write" false { check-pg-url (url $rw "sslmode=verify-full&target_session_attrs=Read-Write") "test" })
    (case "target_session_attrs twice (last wins)" false { check-pg-url (url $rw $"($PG_READ_WRITE)&target_session_attrs=any") "test" })
    (case "percent-encoded key" false { check-pg-url (url $rw $"($PG_READ_WRITE)&target%5Fsession%5Fattrs=any") "test" })
    (case "key with no value" false { check-pg-url (url $rw $"($PG_READ_WRITE)&target_session_attrs") "test" })
    (case "CNPG -ro host" false { check-pg-url (url "pg-ro.jj-server.svc.cluster.local:5432" $PG_READ_WRITE) "test" })
    (case "CNPG -r host" false { check-pg-url (url "pg-r.jj-server.svc:5432" $PG_READ_WRITE) "test" })
    (case "two hosts" false { check-pg-url (url $"($rw),pg-ro:5432" $PG_READ_WRITE) "test" })
    (case "--pg-params target_session_attrs=any" false { check-pg-params "target_session_attrs=any" })
    (case "--pg-params target_session_attrs=read-write" false { check-pg-params $PG_READ_WRITE })
    (case "--pg-params host=" false { check-pg-params "host=pg-ro" })
    (case "--pg-params sslmode=disable" false { check-pg-params "sslmode=disable" })
    (case "--pg-params password= (no leak)" false { check-pg-params $"password=($PW)" })
    (case "--pg-params key twice" false { check-pg-params "connect_timeout=5&connect_timeout=9" })
    (case "--pg-params empty entry" false { check-pg-params "connect_timeout=5&" })
  ]
  print ($rows | reject message | table --index false)
  print "\nRefusals (each names the parameter; none holds the URL):"
  print ($rows | where got == refuse | select case message | table --index false)
  let bad = $rows | where not ok
  if ($bad | is-not-empty) { error make {msg: $"($bad | length) case\(s\) failed: ($bad | get case | str join ', ')"} }
  print $"\nall ($rows | length) cases pass"
}
