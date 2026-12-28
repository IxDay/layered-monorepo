# Work folders that Spotlight skips. On macOS, Spotlight, fseventsd and
# syspolicyd react to each new file; a folder whose name ends in .noindex
# is not indexed. All scripts share one work root at the repo top.

# The work root of `repo`: <repo>/.work.noindex.
export def root [repo: path] {
  $repo | path join .work.noindex
}

# A temp folder that Spotlight skips: TMPDIR when a part of its path ends
# in .noindex, else <repo>/.work.noindex/tmp (made if it is missing).
export def tmp [repo: path] {
  let t = $env.TMPDIR? | default ""
  if $t != "" and ($t | path expand | path split | any {|p| $p | str ends-with .noindex }) {
    return ($t | path expand)
  }
  let dir = root $repo | path join tmp
  mkdir $dir
  $dir
}
