# PostgreSQL URLs for jj-server (docs/s3.md §9, "Connection parameters").
#
# jj-server answers `Internal` to a write on a standby (SQLSTATE 25006);
# the client does not retry it, and the connection stays in the pool.
# `target_session_attrs=read-write` makes the driver refuse a standby at
# connect. So each URL must have it, and the checks here refuse a URL
# without it. No error message holds the URL: it has the password.

# The parameter that refuses a standby at connect. The builder owns it.
export const PG_READ_WRITE = "target_session_attrs=read-write"

# The tested timing defaults. `deploy --pg-params` overrides each key;
# `deploy --pg-no-tuning` drops them (a control run).
export const PG_TUNING = "connect_timeout=5&keepalives_idle=5&keepalives_interval=2&keepalives_retries=3&tcp_user_timeout=10"

# The keys that `deploy --pg-params` may set. Others (host, hostaddr,
# port, user, password, dbname, sslmode, target_session_attrs) could reach
# another server, drop TLS or leak the password in a print.
export const PG_PARAM_KEYS = [connect_timeout keepalives keepalives_idle keepalives_interval keepalives_retries tcp_user_timeout application_name]

# "k=v&k=v" as a list of {key, value}. Refuses `%` (the driver decodes it,
# so an encoded key could hide), an entry with no `=`, an empty key and a
# key twice (the driver keeps the last value). `what` names the source.
def parse-params [query: string, what: string]: nothing -> list<record<key: string, value: string>> {
  if $query == "" { return [] }
  if ($query | str contains "%") { error make {msg: $"($what): `%` is not allowed in URL parameters"} }
  let pairs = $query | split row "&" | each {|e|
    if $e == "" { error make {msg: $"($what): empty URL parameter \(`&&` or a `&` at an end\)"} }
    let kv = $e | split row --number 2 "="
    if ($kv | length) != 2 or ($kv.0 == "") {
      error make {msg: $"($what): a URL parameter has no `key=value` form"}
    }
    {key: $kv.0, value: $kv.1}
  }
  let twice = $pairs | get key | uniq --repeated
  if ($twice | is-not-empty) { error make {msg: $"($what): URL parameter ($twice | str join ', ') is set twice"} }
  $pairs
}

# Check the extra parameters of `deploy --pg-params` (no password in it).
# Returns them as a list of {key, value}.
export def check-pg-params [extra: string]: nothing -> list<record<key: string, value: string>> {
  let pairs = parse-params $extra "--pg-params"
  let bad = $pairs | where key not-in $PG_PARAM_KEYS | get key
  if ($bad | is-not-empty) {
    error make {msg: $"--pg-params: ($bad | str join ', ') not allowed; allowed keys: ($PG_PARAM_KEYS | str join ', '). target_session_attrs=read-write is always set"}
  }
  $pairs
}

# The query of a jj-server URL: sslmode=verify-full, the tuning defaults
# (unless `no_tuning`), the extra parameters (each overrides a default)
# and target_session_attrs=read-write.
export def pg-query [extra: string, no_tuning: bool]: nothing -> string {
  let own = check-pg-params $extra
  let base = if $no_tuning { [] } else { parse-params $PG_TUNING "tuning" | where key not-in ($own | get key) }
  [sslmode=verify-full ...($base ++ $own | each {|p| $"($p.key)=($p.value)" }) $PG_READ_WRITE] | str join "&"
}

# Refuse a PostgreSQL URL that can reach a standby. `what` names the URL in
# the error; the URL itself is never in it. Rules: exactly one
# target_session_attrs, with the value read-write; one host, not a
# read-only Service (a first label that ends in -r or -ro, as CNPG names
# them). Returns nothing.
export def check-pg-url [url: string, what: string]: nothing -> nothing {
  let parts = $url | split row --number 2 "?"
  if ($parts | length) != 2 {
    error make {msg: $"($what): the PostgreSQL URL has no target_session_attrs=read-write \(it has no parameters\); a write on a standby would fail with Internal"}
  }
  let tsa = parse-params $parts.1 $what | where key == target_session_attrs
  if ($tsa | length) != 1 or ($tsa.0.value != "read-write") {
    error make {msg: $"($what): the PostgreSQL URL has no target_session_attrs=read-write; a write on a standby would fail with Internal"}
  }
  # scheme://user:password@host:port/db: the host part is after the last
  # `@` of the authority.
  let authority = $parts.0 | split row --number 2 "://" | last | split row "/" | first
  let host = $authority | split row "@" | last
  if ($host | str contains ",") {
    error make {msg: $"($what): the PostgreSQL URL has more than one host; use the read-write Service only"}
  }
  let label = $host | split row ":" | first | split row "." | first
  if ($label =~ '-(r|ro)$') {
    error make {msg: $"($what): the PostgreSQL URL host is a read-only Service \(-r or -ro\); use the -rw Service"}
  }
}
