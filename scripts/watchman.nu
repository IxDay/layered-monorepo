# A private watchman daemon for one script run. Its socket, state and log
# are in a new temp directory: the default state directory needs root on
# macOS, and a Unix socket path must be short.

const MARKER = ".jj-watchman"

# Run the watchman CLI against the daemon in `dir`.
export def --wrapped wm [dir: path, ...args: string] {
  (^watchman -u ($dir | path join sock) --logfile ($dir | path join log)
    --pidfile ($dir | path join pid) --statefile ($dir | path join state)
    --no-save-state ...$args)
}

# Start a daemon and set WATCHMAN_SOCK for jj. Return its directory.
export def --env start [] {
  let dir = mktemp -d -t jj-watchman.XXXXXX
  touch ($dir | path join $MARKER)
  wm $dir get-pid | ignore
  $env.WATCHMAN_SOCK = $dir | path join sock
  $dir
}

# CPU time (s) and RSS (MB) of the daemon.
export def usage [dir: path] {
  let pid = wm $dir get-pid | from json | get pid
  let p = ps --long | where pid == $pid | first
  {cpu: ($p.cpu_time / 1sec | math round --precision 1), rss_mb: ($p.mem / 1MB | math round)}
}

# Remove all watches, stop the daemon and delete its directory.
export def stop [dir: path] {
  if not ($dir | path join $MARKER | path exists) { return }
  wm $dir watch-del-all | ignore
  wm $dir shutdown-server | ignore
  rm -r $dir
}
