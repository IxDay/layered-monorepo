//! Thin wrapper over the `git` binary. All reads come from Git objects, not
//! from the working tree, so they work in a sparse checkout.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::model::{Blobs, Oid};

pub struct Git {
    dir: PathBuf,
}

const LAYER_GLOBS: [&str; 2] = [":(glob)LAYER.toml", ":(glob)**/LAYER.toml"];
const META_GLOBS: [&str; 4] = [
    ":(glob)LAYER.toml",
    ":(glob)**/LAYER.toml",
    ":(glob).layer/**",
    ":(glob)**/.layer/**",
];

/// A changed path for the hook rules. A non-UTF-8 path keeps its lossy
/// form only if its directories are UTF-8 and none is `.layer`: then its
/// owner is exact and it is no layer file, `.layer/` path or contribution.
/// Else it is an error (exit 2): a lossy directory name can match a layer,
/// a `.layer/` or a sealed entry that the real path is not.
fn changed_path(raw: &[u8]) -> Result<String> {
    if let Ok(s) = std::str::from_utf8(raw) {
        return Ok(s.to_string());
    }
    let lossy = String::from_utf8_lossy(raw).into_owned();
    let dir = raw.rsplitn(2, |b| *b == b'/').nth(1).unwrap_or_default();
    if std::str::from_utf8(dir).is_err() || lossy.split('/').any(|c| c == ".layer") {
        bail!("non-UTF-8 path {lossy:?}: a directory name is not UTF-8, or it is in .layer/");
    }
    Ok(lossy)
}

/// A `LAYER.toml` path of `layer_files` (glob `**/LAYER.toml`).
pub fn is_layer_toml(path: &str) -> bool {
    path.rsplit('/').next() == Some("LAYER.toml")
}

impl Git {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new("git");
        c.arg("-C").arg(&self.dir);
        c
    }

    /// Run git, return stdout. Fails on a non-zero exit.
    pub fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self.cmd().args(args).output().context("run git")?;
        if !out.status.success() {
            bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(out.stdout)
    }

    /// Run git, return the exit code and stdout. Fails only if git cannot
    /// start or a signal kills it.
    pub fn run_code(&self, args: &[&str]) -> Result<(i32, Vec<u8>)> {
        let out = self.cmd().args(args).output().context("run git")?;
        let code = out.status.code().context("git killed by a signal")?;
        Ok((code, out.stdout))
    }

    pub fn run_stdin(&self, args: &[&str], input: &[u8]) -> Result<()> {
        let mut child = self
            .cmd()
            .args(args)
            .stdin(Stdio::piped())
            .spawn()
            .context("run git")?;
        child.stdin.take().unwrap().write_all(input)?;
        let status = child.wait()?;
        if !status.success() {
            bail!("git {} failed", args.join(" "));
        }
        Ok(())
    }

    /// All blobs of the tree at `rev`, keyed by repo-relative path.
    pub fn ls_tree(&self, rev: &str) -> Result<BTreeMap<String, Oid>> {
        self.ls_tree_where(rev, |_| true)
    }

    /// The blobs of `ls_tree` whose path passes `keep`. The output is
    /// streamed, so memory holds only the kept entries. Same errors as
    /// `ls_tree` on every path: first a failed git, then the first bad
    /// entry (for example a non-UTF-8 path).
    pub fn ls_tree_where(
        &self,
        rev: &str,
        keep: impl Fn(&str) -> bool,
    ) -> Result<BTreeMap<String, Oid>> {
        let args = ["ls-tree", "-r", "-z", "--full-tree", rev];
        let mut child = self
            .cmd()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("run git")?;
        let mut out = BufReader::with_capacity(1 << 16, child.stdout.take().unwrap());
        let mut files = BTreeMap::new();
        let mut bad = None;
        let mut entry = Vec::new();
        let mut add = |entry: &[u8]| -> Result<()> {
            let entry = std::str::from_utf8(entry).context("non-UTF-8 path")?;
            let (meta, path) = entry.split_once('\t').context("bad ls-tree line")?;
            let mut parts = meta.split(' ');
            let (_mode, kind, oid) = (parts.next(), parts.next(), parts.next());
            if kind == Some("blob") && keep(path) {
                files.insert(
                    path.to_string(),
                    oid.context("bad ls-tree line")?.to_string(),
                );
            }
            Ok(())
        };
        loop {
            entry.clear();
            if out.read_until(0, &mut entry)? == 0 {
                break;
            }
            if entry.last() == Some(&0) {
                entry.pop();
            }
            if !entry.is_empty() && bad.is_none() {
                bad = add(&entry).err();
            }
        }
        let status = child.wait_with_output()?;
        if !status.status.success() {
            bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&status.stderr).trim()
            );
        }
        match bad {
            Some(e) => Err(e),
            None => Ok(files),
        }
    }

    /// The `LAYER.toml` blobs of the tree at `rev` (with ones under
    /// `.layer/`, which `layer_file_id` drops). Git filters the tree walk,
    /// so a 1M-file tree costs a few hundred lines of output, not 1M.
    pub fn layer_files(&self, rev: &str) -> Result<BTreeMap<String, Oid>> {
        let mut files = BTreeMap::new();
        self.apply_diff(&mut files, None, rev, &LAYER_GLOBS)?;
        Ok(files)
    }

    /// `layer_files` of `rev`, given `files`, the `layer_files` of `from`:
    /// reads only the diff of the two trees.
    pub fn layer_files_since(
        &self,
        files: &mut BTreeMap<String, Oid>,
        from: &str,
        rev: &str,
    ) -> Result<()> {
        self.apply_diff(files, Some(from), rev, &LAYER_GLOBS)
    }

    /// The `LAYER.toml` and `.layer/` blobs of the tree at `rev`: all that
    /// `Repo::check` reads, except the targets of the contributions
    /// (`blobs_at`). With `from`, `files` holds them at commit `from`, and
    /// only the diff to `rev` is read: much less than a tree walk when the
    /// two commits are close.
    pub fn meta_files(
        &self,
        files: &mut BTreeMap<String, Oid>,
        from: Option<&str>,
        rev: &str,
    ) -> Result<()> {
        self.apply_diff(files, from, rev, &META_GLOBS)
    }

    /// Apply to `files` the blob changes from `from` (`None`: the empty
    /// tree) to `rev` at the paths that match a glob in `pathspecs`: one
    /// `git diff-tree`. Git filters the tree walk.
    fn apply_diff(
        &self,
        files: &mut BTreeMap<String, Oid>,
        from: Option<&str>,
        rev: &str,
        pathspecs: &[&str],
    ) -> Result<()> {
        let empty;
        let from = match from {
            Some(f) => f,
            None => {
                empty = self.run(&["hash-object", "-t", "tree", "/dev/null"])?;
                std::str::from_utf8(&empty)?.trim()
            }
        };
        let mut cmd = self.cmd();
        for var in [
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
        ] {
            cmd.env_remove(var);
        }
        let mut args = vec!["diff-tree", "-r", "-z", "--no-renames", from, rev, "--"];
        args.extend(pathspecs);
        let out = cmd.args(&args).output().context("run git")?;
        if !out.status.success() {
            bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        // `-z` raw output: `:<mode> <mode> <oid> <oid> <status>` NUL
        // `<path>` NUL.
        let mut fields = out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty());
        while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
            let meta = std::str::from_utf8(meta).context("bad diff-tree line")?;
            let path = std::str::from_utf8(path).context("non-UTF-8 path")?;
            let parts: Vec<&str> = meta.split(' ').collect();
            let [_, mode, _, oid, status] = parts[..] else {
                bail!("bad diff-tree line {meta:?}");
            };
            // Blobs only, as `ls_tree`: a submodule (160000) is none.
            if status == "D" || mode == "160000" {
                files.remove(path);
            } else {
                files.insert(path.to_string(), oid.to_string());
            }
        }
        Ok(())
    }

    /// The blobs at `paths` in the tree at `rev`, as `ls_tree` gives them:
    /// a path with no blob (none, a tree, a submodule) is left out.
    pub fn blobs_at(
        &self,
        rev: &str,
        paths: impl IntoIterator<Item = String>,
    ) -> Result<BTreeMap<String, Oid>> {
        // Git reads `<tree>:./x` relative to the current directory, and NUL
        // ends a `-Z` record. A tree entry has no such path, so do not ask
        // for it.
        let paths: Vec<String> = paths
            .into_iter()
            .filter(|p| {
                !p.is_empty()
                    && !p.contains('\0')
                    && p.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
            })
            .collect();
        let mut files = BTreeMap::new();
        if paths.is_empty() {
            return Ok(files);
        }
        let tree = self
            .tree_at(rev, ".")
            .with_context(|| format!("no tree at {rev}"))?;
        let mut input = Vec::new();
        for p in &paths {
            input.extend_from_slice(format!("{tree}:{p}").as_bytes());
            input.push(0);
        }
        let mut child = self
            .cmd()
            .args([
                "cat-file",
                "--batch-check=%(objectname) %(objecttype)",
                "-Z",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("run git cat-file")?;
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output()?;
        writer.join().expect("cat-file writer")?;
        if !out.status.success() {
            bail!("git cat-file --batch-check failed");
        }
        // One NUL-terminated record per input: `<oid> <type>`, or
        // `<input> missing`.
        let records: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
        if records.len() != paths.len() + 1 {
            bail!("git cat-file --batch-check: {} records", records.len());
        }
        for (path, rec) in paths.into_iter().zip(records) {
            let rec = std::str::from_utf8(rec).context("bad cat-file line")?;
            if let Some(oid) = rec.strip_suffix(" blob")
                && !oid.is_empty()
                && oid.bytes().all(|b| b.is_ascii_hexdigit())
            {
                files.insert(path, oid.to_string());
            }
        }
        Ok(files)
    }

    /// Paths staged for commit (added, changed or deleted).
    pub fn staged_paths(&self) -> Result<Vec<String>> {
        let out = self.run(&["diff", "--cached", "--name-only", "-z", "--no-renames"])?;
        out.split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .map(changed_path)
            .collect()
    }

    /// Paths that `git status` lists, relative to the top of the work
    /// tree: changes in the index or the working tree against HEAD, and
    /// untracked files. Ignored files and submodules are left out.
    pub fn status_paths(&self) -> Result<Vec<String>> {
        let out = self.run(&[
            "-c",
            "status.relativePaths=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
        ])?;
        // `XY <path>` NUL.
        out.split(|b| *b == 0)
            .filter(|e| e.len() > 3)
            .map(|e| changed_path(&e[3..]))
            .collect()
    }

    /// The top directory of the work tree.
    pub fn toplevel(&self) -> Result<PathBuf> {
        let out = self.run(&["rev-parse", "--show-toplevel"])?;
        Ok(PathBuf::from(String::from_utf8(out)?.trim()))
    }

    /// The blob IDs of working tree files (paths relative to the `-C`
    /// directory), with the clean filters of `git add`. With `write`, also
    /// store the blobs.
    pub fn hash_files(&self, paths: &[String], write: bool) -> Result<Vec<Oid>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(p) = paths.iter().find(|p| p.contains('\n')) {
            bail!("path {p:?} has a newline: not supported");
        }
        let mut args = vec!["hash-object", "--stdin-paths"];
        if write {
            args.push("-w");
        }
        let mut child = self
            .cmd()
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("run git hash-object")?;
        let input: Vec<u8> = paths
            .iter()
            .flat_map(|p| format!("{p}\n").into_bytes())
            .collect();
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output()?;
        writer.join().expect("hash-object writer")?;
        if !out.status.success() {
            bail!(
                "git hash-object: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let oids = lines(&out.stdout);
        if oids.len() != paths.len() {
            bail!(
                "git hash-object: {} IDs for {} paths",
                oids.len(),
                paths.len()
            );
        }
        Ok(oids)
    }

    /// Write a tree object with the blobs of `files` (mode 100644), through
    /// the temporary index file `index`. The blobs must exist.
    pub fn write_tree(&self, files: &BTreeMap<String, Oid>, index: &Path) -> Result<String> {
        let mut input = Vec::new();
        for (path, oid) in files {
            input.extend_from_slice(format!("100644 {oid}\t{path}").as_bytes());
            input.push(0);
        }
        let mut child = self
            .cmd()
            .args(["update-index", "-z", "--add", "--index-info"])
            .env("GIT_INDEX_FILE", index)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("run git update-index")?;
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output()?;
        writer.join().expect("update-index writer")?;
        if !out.status.success() {
            bail!(
                "git update-index: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let out = self
            .cmd()
            .arg("write-tree")
            .env("GIT_INDEX_FILE", index)
            .output()
            .context("run git write-tree")?;
        if !out.status.success() {
            bail!(
                "git write-tree: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8(out.stdout)?.trim().to_string())
    }

    /// Run git with the terminal as stdout and stderr (pager, colors), and
    /// return its exit code.
    pub fn run_inherit(&self, args: &[String]) -> Result<i32> {
        let st = self.cmd().args(args).status().context("run git")?;
        st.code().context("git killed by a signal")
    }

    /// Commits reachable from `tip` and from no ref, parents first. In a
    /// pre-receive hook these are the pushed commits.
    pub fn new_commits(&self, tip: &str) -> Result<Vec<String>> {
        let out = self.run(&[
            "rev-list",
            "--topo-order",
            "--reverse",
            tip,
            "--not",
            "--all",
        ])?;
        Ok(lines(&out))
    }

    /// Commits reachable from `tip` and not from `base`, parents first.
    pub fn commits_between(&self, base: &str, tip: &str) -> Result<Vec<String>> {
        let out = self.run(&["rev-list", "--topo-order", "--reverse", tip, "--not", base])?;
        Ok(lines(&out))
    }

    /// All best common ancestors of two commits. None: unrelated histories.
    pub fn merge_bases(&self, a: &str, b: &str) -> Result<Vec<String>> {
        let out = self.cmd().args(["merge-base", "--all", a, b]).output()?;
        match out.status.code() {
            Some(0) => Ok(lines(&out.stdout)),
            Some(1) if out.stderr.is_empty() => Ok(Vec::new()),
            _ => bail!(
                "git merge-base {a} {b}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        }
    }

    pub fn parents(&self, commit: &str) -> Result<Vec<String>> {
        let out = self.run(&["rev-list", "--parents", "-n1", commit])?;
        Ok(lines(&out).first().map_or_else(Vec::new, |l| {
            l.split(' ').skip(1).map(str::to_string).collect()
        }))
    }

    /// Paths that differ between two commits.
    pub fn diff_paths(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let out = self.run(&["diff", "--name-only", "--no-renames", "-z", from, to, "--"])?;
        out.split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .map(changed_path)
            .collect()
    }

    /// The commit a rev names, or `None` if it does not exist.
    pub fn resolve(&self, rev: &str) -> Option<String> {
        let out = self
            .run(&["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")])
            .ok()?;
        Some(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// The ID of the tree or blob at `dir` in a commit or tree (`.`: the
    /// root tree), or `None` if there is none.
    pub fn tree_at(&self, rev: &str, dir: &str) -> Option<String> {
        let spec = if dir == "." {
            format!("{rev}^{{tree}}")
        } else {
            format!("{rev}:{dir}")
        };
        let out = self.run(&["rev-parse", "--verify", "-q", &spec]).ok()?;
        Some(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// `tree_at` for many directories, with one `git cat-file` process.
    pub fn trees_at(&self, rev: &str, dirs: &[String]) -> Result<Vec<Option<String>>> {
        if dirs.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = Vec::new();
        for d in dirs {
            if d.contains('\0') {
                bail!("NUL in directory name {d:?}");
            }
            let spec = if d == "." {
                format!("{rev}^{{tree}}")
            } else {
                format!("{rev}:{d}")
            };
            input.extend_from_slice(spec.as_bytes());
            input.push(0);
        }
        let mut child = self
            .cmd()
            .args(["cat-file", "--batch-check=%(objectname)", "-Z"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("run git cat-file")?;
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output()?;
        writer.join().expect("cat-file writer")?;
        if !out.status.success() {
            bail!("git cat-file --batch-check failed");
        }
        // One NUL-terminated record per input: `<oid>`, `<oid> submodule`
        // (a gitlink; older Git: `<oid> missing`), or `<input> missing` /
        // `<input> ambiguous`. An input has `:` or `^`, so a record that
        // starts with a bare object ID names a found entry, as `rev-parse`
        // gives it.
        let records: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
        if records.len() != dirs.len() + 1 {
            bail!("git cat-file --batch-check: {} records", records.len());
        }
        Ok(records[..dirs.len()]
            .iter()
            .map(|rec| {
                let first = rec.split(|b| *b == b' ').next().unwrap_or_default();
                let hex =
                    matches!(first.len(), 40 | 64) && first.iter().all(|b| b.is_ascii_hexdigit());
                hex.then(|| String::from_utf8_lossy(first).into_owned())
            })
            .collect())
    }

    /// The objects of `oids` that are not in the local object store. No
    /// lazy fetch from a promisor remote.
    pub fn missing(&self, oids: &[String]) -> Result<Vec<String>> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let input: Vec<u8> = oids
            .iter()
            .flat_map(|o| format!("{o}\n").into_bytes())
            .collect();
        let mut child = self
            .cmd()
            .args(["cat-file", "--batch-check=%(objecttype)"])
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("run git cat-file")?;
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output()?;
        writer.join().expect("cat-file writer")?;
        if !out.status.success() {
            bail!("git cat-file --batch-check failed");
        }
        let records = lines(&out.stdout);
        if records.len() != oids.len() {
            bail!("git cat-file --batch-check: {} records", records.len());
        }
        Ok(oids
            .iter()
            .zip(records)
            .filter(|(_, r)| r.ends_with(" missing"))
            .map(|(o, _)| o.clone())
            .collect())
    }

    /// Fetch the missing objects of `oids` from the promisor remote in one
    /// request, as Git's own lazy fetch does for one object.
    pub fn prefetch(&self, oids: &[String]) -> Result<()> {
        let missing = self.missing(oids)?;
        if missing.is_empty() {
            return Ok(());
        }
        // `remote.<name>.promisor`; older Git: `extensions.partialClone`.
        let (_, out) = self.run_code(&["config", "--get-regexp", r"^remote\..*\.promisor$"])?;
        let promisor = String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|l| l.strip_suffix(".promisor true"))
            .find_map(|k| k.strip_prefix("remote."))
            .map(str::to_string);
        let remote = match promisor {
            Some(r) => r,
            None => {
                let (_, out) = self.run_code(&["config", "--get", "extensions.partialClone"])?;
                String::from_utf8_lossy(&out).trim().to_string()
            }
        };
        if remote.is_empty() {
            bail!(
                "{} objects are missing and no promisor remote is set",
                missing.len()
            );
        }
        let input: Vec<u8> = missing
            .iter()
            .flat_map(|o| format!("{o}\n").into_bytes())
            .collect();
        self.run_stdin(
            &[
                "-c",
                "fetch.negotiationAlgorithm=noop",
                "fetch",
                "-q",
                &remote,
                "--no-tags",
                "--no-write-fetch-head",
                "--recurse-submodules=no",
                "--filter=blob:none",
                "--stdin",
            ],
            &input,
        )
    }

    /// `ancestor` is an ancestor of (or equal to) `commit`.
    pub fn is_ancestor(&self, ancestor: &str, commit: &str) -> Result<bool> {
        let st = self
            .cmd()
            .args(["merge-base", "--is-ancestor", ancestor, commit])
            .status()
            .context("run git")?;
        match st.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => bail!("git merge-base --is-ancestor {ancestor} {commit} failed"),
        }
    }

    /// The server's own 3-way merge of two commits: the result tree and the
    /// conflicted paths. `None` if Git refuses the merge (for example
    /// unrelated histories).
    pub fn merge_tree(&self, a: &str, b: &str) -> Result<Option<(String, Vec<String>)>> {
        let out = self
            .cmd()
            .args(["merge-tree", "--write-tree", "--name-only", "--no-messages"])
            .args(["-z", a, b])
            .output()
            .context("run git")?;
        if !matches!(out.status.code(), Some(0 | 1)) {
            return Ok(None);
        }
        let mut parts = out
            .stdout
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .map(|e| String::from_utf8_lossy(e).into_owned());
        let tree = parts.next().context("git merge-tree: no tree")?;
        Ok(Some((tree, parts.collect())))
    }

    /// The ref that HEAD points to (the default branch of a bare repo).
    pub fn head_ref(&self) -> Option<String> {
        let out = self.run(&["symbolic-ref", "-q", "HEAD"]).ok()?;
        Some(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// Absolute path of a file inside the git dir (works in worktrees).
    pub fn git_path(&self, name: &str) -> Result<PathBuf> {
        let out = self.run(&["rev-parse", "--git-path", name])?;
        let p = PathBuf::from(String::from_utf8(out)?.trim());
        Ok(if p.is_absolute() { p } else { self.dir.join(p) })
    }

    pub fn cat_file(&self) -> Result<CatFile> {
        self.cat_file_with(false)
    }

    /// A `cat-file --batch` that never fetches from a promisor remote: a
    /// missing object is `None`. For tree reads in a partial clone.
    pub fn trees(&self) -> Result<CatFile> {
        self.cat_file_with(true)
    }

    fn cat_file_with(&self, no_fetch: bool) -> Result<CatFile> {
        let mut cmd = self.cmd();
        if no_fetch {
            cmd.env("GIT_NO_LAZY_FETCH", "1");
        }
        let mut child = cmd
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("run git cat-file")?;
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Ok(CatFile {
            child,
            stdin,
            stdout,
        })
    }

    /// `blobs_at` from tree objects only: reads the tree of the directory
    /// of each path, never a blob. `blobs_at` asks `cat-file --batch-check`
    /// for the type of each blob, so a partial clone fetches each missing
    /// one, one request per blob.
    pub fn tree_blobs(
        &self,
        rev: &str,
        paths: impl IntoIterator<Item = String>,
    ) -> Result<BTreeMap<String, Oid>> {
        let mut by_dir: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for p in paths {
            let (dir, _) = p.rsplit_once('/').unwrap_or(("", &p));
            by_dir.entry(dir.to_string()).or_default().push(p.clone());
        }
        let mut out = BTreeMap::new();
        if by_dir.is_empty() {
            return Ok(out);
        }
        let tree = self
            .tree_at(rev, ".")
            .with_context(|| format!("no tree at {rev}"))?;
        let mut cat = self.trees()?;
        for (dir, paths) in by_dir {
            let spec = if dir.is_empty() {
                tree.clone()
            } else {
                format!("{tree}:{dir}")
            };
            let Some(entries) = cat.entries(&spec)? else {
                continue;
            };
            for p in paths {
                let name = p.rsplit('/').next().unwrap_or(&p);
                if let Some(e) = entries
                    .iter()
                    .find(|e| e.name == name.as_bytes() && e.is_blob())
                {
                    out.insert(p, e.oid.clone());
                }
            }
        }
        Ok(out)
    }
}

fn lines(out: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(out)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// One long-running `git cat-file --batch` process.
pub struct CatFile {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// An entry of a tree object.
pub struct TreeEntry {
    pub mode: String,
    pub name: Vec<u8>,
    pub oid: Oid,
}

impl TreeEntry {
    /// A file or a symlink, as `ls-tree` shows a blob.
    pub fn is_blob(&self) -> bool {
        self.mode.starts_with("100") || self.mode == "120000"
    }
}

impl CatFile {
    /// The entries of the tree `spec` (for example `<tree>:<dir>`). None
    /// if there is no such tree (missing, or not a tree).
    pub fn entries(&mut self, spec: &str) -> Result<Option<Vec<TreeEntry>>> {
        if spec.contains('\n') {
            bail!("newline in object name {spec:?}");
        }
        writeln!(self.stdin, "{spec}")?;
        self.stdin.flush()?;
        let mut header = String::new();
        self.stdout.read_line(&mut header)?;
        let parts: Vec<&str> = header.split_whitespace().collect();
        let [oid, kind, size] = parts[..] else {
            // `<spec> missing` or `<spec> ambiguous`.
            return Ok(None);
        };
        let size: usize = size.parse().context("bad cat-file header")?;
        let mut buf = vec![0; size + 1];
        self.stdout.read_exact(&mut buf)?;
        buf.pop();
        if kind != "tree" {
            return Ok(None);
        }
        // Entries: `<mode> <name>` NUL, then the raw object ID.
        let hash = oid.len() / 2;
        let mut out = Vec::new();
        let mut rest = &buf[..];
        while !rest.is_empty() {
            let nul = rest
                .iter()
                .position(|b| *b == 0)
                .context("bad tree object")?;
            let sp = rest[..nul]
                .iter()
                .position(|b| *b == b' ')
                .context("bad tree entry")?;
            let raw = rest
                .get(nul + 1..nul + 1 + hash)
                .context("bad tree object")?;
            out.push(TreeEntry {
                mode: String::from_utf8_lossy(&rest[..sp]).into_owned(),
                name: rest[sp + 1..nul].to_vec(),
                oid: raw.iter().map(|b| format!("{b:02x}")).collect(),
            });
            rest = &rest[nul + 1 + hash..];
        }
        Ok(Some(out))
    }

    /// The names of the subdirectories of the tree `spec`. None if there
    /// is no such tree.
    pub fn subdirs(&mut self, spec: &str) -> Result<Option<Vec<String>>> {
        let Some(entries) = self.entries(spec)? else {
            return Ok(None);
        };
        entries
            .into_iter()
            .filter(|e| e.mode == "40000")
            .map(|e| {
                String::from_utf8(e.name)
                    .with_context(|| format!("non-UTF-8 directory name in {spec}"))
            })
            .collect::<Result<_>>()
            .map(Some)
    }
}

impl Blobs for CatFile {
    fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        writeln!(self.stdin, "{oid}")?;
        self.stdin.flush()?;
        let mut header = String::new();
        self.stdout.read_line(&mut header)?;
        let mut parts = header.split_whitespace();
        let (_, kind, size) = (parts.next(), parts.next(), parts.next());
        if kind != Some("blob") {
            bail!("object {oid}: {}", header.trim());
        }
        let size: usize = size.context("bad cat-file header")?.parse()?;
        let mut buf = vec![0; size + 1];
        self.stdout.read_exact(&mut buf)?;
        buf.pop();
        Ok(buf)
    }
}

impl Drop for CatFile {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
