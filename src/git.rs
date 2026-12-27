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
        let out = self.run(&["ls-tree", "-r", "-z", "--full-tree", rev])?;
        let mut files = BTreeMap::new();
        for entry in out.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let entry = std::str::from_utf8(entry).context("non-UTF-8 path")?;
            let (meta, path) = entry.split_once('\t').context("bad ls-tree line")?;
            let mut parts = meta.split(' ');
            let (_mode, kind, oid) = (parts.next(), parts.next(), parts.next());
            if kind == Some("blob") {
                files.insert(
                    path.to_string(),
                    oid.context("bad ls-tree line")?.to_string(),
                );
            }
        }
        Ok(files)
    }

    /// The `LAYER.toml` blobs of the tree at `rev` (with ones under
    /// `.layer/`, which `layer_file_id` drops). Git filters the tree walk,
    /// so a 1M-file tree costs a few hundred lines of output, not 1M.
    pub fn layer_files(&self, rev: &str) -> Result<BTreeMap<String, Oid>> {
        let empty = self.run(&["hash-object", "-t", "tree", "/dev/null"])?;
        let empty = std::str::from_utf8(&empty)?.trim();
        let mut cmd = self.cmd();
        for var in [
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
        ] {
            cmd.env_remove(var);
        }
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            empty,
            rev,
            "--",
            ":(glob)LAYER.toml",
            ":(glob)**/LAYER.toml",
        ];
        let out = cmd.args(args).output().context("run git")?;
        if !out.status.success() {
            bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        // `-z` raw output: `:<mode> <mode> <oid> <oid> A` NUL `<path>` NUL.
        let mut files = BTreeMap::new();
        let mut fields = out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty());
        while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
            let meta = std::str::from_utf8(meta).context("bad diff-tree line")?;
            let path = std::str::from_utf8(path).context("non-UTF-8 path")?;
            let parts: Vec<&str> = meta.split(' ').collect();
            let [_, mode, _, oid, _] = parts[..] else {
                bail!("bad diff-tree line {meta:?}");
            };
            // Blobs only, as `ls_tree`: skip a submodule (160000).
            if mode != "160000" {
                files.insert(path.to_string(), oid.to_string());
            }
        }
        Ok(files)
    }

    /// Paths staged for commit (added, changed or deleted).
    pub fn staged_paths(&self) -> Result<Vec<String>> {
        let out = self.run(&["diff", "--cached", "--name-only", "-z", "--no-renames"])?;
        Ok(out
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect())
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
        Ok(out
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect())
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
        let mut child = self
            .cmd()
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
