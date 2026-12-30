//! The `Ws` harness of the end-to-end tests: a fixture repo, a jj clone
//! `mono` and a layer workspace `ws`, plus checks of the disk against the
//! view of `@`.

// Each test crate uses a part of the harness.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use layer::git::Git;
use layer::model::{Blobs, Repo};
use layer::remap::Remap;

/// The `jj` binary under test: `JJ_LAYER_TEST_BIN` (for example
/// `jj-layer-server`), else this crate's `jj-layer`.
pub fn bin() -> PathBuf {
    std::env::var_os("JJ_LAYER_TEST_BIN")
        .map_or_else(|| env!("CARGO_BIN_EXE_jj-layer").into(), PathBuf::from)
}

/// `JJ_LAYER_TEST_WATCHMAN=1` (scripts/e2e-watchman.nu): snapshot with
/// watchman.
pub fn watchman() -> bool {
    std::env::var_os("JJ_LAYER_TEST_WATCHMAN").is_some_and(|v| v == "1")
}

/// `JJ_LAYER_TEST_SERVER=<url>` and `JJ_LAYER_TEST_SERVER_CLI=<jj-server
/// CLI>` (`scripts/jj-server-spike.nu e2e`, with `JJ_LAYER_TEST_BIN` set to
/// `jj-layer-server`): the repo lives on a jj-server, not in a local Git
/// store.
pub fn server() -> Option<(String, String)> {
    let url = std::env::var("JJ_LAYER_TEST_SERVER").ok()?;
    let cli = std::env::var("JJ_LAYER_TEST_SERVER_CLI").expect("JJ_LAYER_TEST_SERVER_CLI");
    Some((url, cli))
}

pub struct Ws {
    pub tmp: tempfile::TempDir,
    /// The workspace that the helpers use: `ws`, or another one in `tmp`.
    pub name: std::cell::Cell<&'static str>,
}

impl Ws {
    /// Fixture repo -> jj clone `mono` -> layer workspace `ws` on `main`.
    pub fn new(layer: &str) -> Self {
        Self::with(layer, &[])
    }

    /// Same, with a remapped view (spec §4.6).
    pub fn remapped(layer: &str) -> Self {
        Self::with(layer, &["--remap"])
    }

    pub fn with(layer: &str, add_args: &[&str]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = tmp.path().join("fixture");
        let ok = Command::new("nu")
            .arg(root.join("fixtures/build.nu"))
            .arg(&fixture)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "fixtures/build.nu failed");
        let mut config = "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n".to_string();
        if watchman() {
            config.push_str("[fsmonitor]\nbackend = \"watchman\"\n");
        }
        fs::write(tmp.path().join("jj.toml"), config).unwrap();
        let ws = Self {
            tmp,
            name: std::cell::Cell::new("ws"),
        };
        let fx = fixture.to_str().unwrap();
        if let Some((url, cli)) = server() {
            let id = ws.repo_id();
            let repo = ["--server", &url, "--repo-id", &id];
            let import = ["server", "import-git", "--create", "--git-dir", fx];
            ws.server_cli(&cli, &[&import[..], &repo].concat());
            let init = ["server", "init", "--working-copy-type", "local"];
            ws.server_cli(&cli, &[&init[..], &repo, &["mono"]].concat());
            ws.ok(&ws.tmp.path().join("mono"), &["new", "main"]);
        } else {
            ws.ok(
                ws.tmp.path(),
                &["git", "clone", "--no-colocate", fx, "mono"],
            );
        }
        let mut add = vec!["layer-add", "../ws", layer];
        add.extend(add_args);
        ws.ok(&ws.tmp.path().join("mono"), &add);
        ws.ok(&ws.dir(), &["new", "main"]);
        if watchman() {
            // jj falls back to a full scan if the query fails.
            let out = ws.jj(&ws.dir(), &["--debug", "status"]);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success()
                    && err.contains("Querying Watchman for changed files")
                    && !err.contains("Failed to query filesystem monitor"),
                "watchman not used: {err}"
            );
        }
        ws
    }

    /// A repo ID on the server, unique per test.
    fn repo_id(&self) -> String {
        let name = self.tmp.path().file_name().unwrap().to_string_lossy();
        name.chars().filter(char::is_ascii_alphanumeric).collect()
    }

    fn server_cli(&self, cli: &str, args: &[&str]) {
        let out = Command::new(cli)
            .current_dir(self.tmp.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// A Git repo with `commit`: jj's Git store, or on a jj-server an
    /// export (through a bookmark, without a snapshot).
    pub fn git(&self, commit: &str) -> Git {
        let Some((url, cli)) = server() else {
            return Git::new(self.tmp.path().join("mono/.jj/repo/store/git"));
        };
        let set = ["--ignore-working-copy", "bookmark", "set", "e2e-oracle"];
        let mono = self.tmp.path().join("mono");
        self.ok(
            &mono,
            &[&set[..], &["--allow-backwards", "-r", commit]].concat(),
        );
        let export = self.tmp.path().join("oracle.git");
        let id = self.repo_id();
        let repo = ["--server", &url, "--repo-id", &id];
        let args = ["server", "export-git", "--bare", "--force", "--git-dir"];
        let export_str = export.to_str().unwrap();
        self.server_cli(&cli, &[&args[..], &[export_str], &repo].concat());
        Git::new(export)
    }

    pub fn dir(&self) -> PathBuf {
        self.tmp.path().join(self.name.get())
    }

    pub fn jj(&self, cwd: &Path, args: &[&str]) -> Output {
        self.jj_env(cwd, args, &[])
    }

    /// `jj` with more environment variables.
    pub fn jj_env(&self, cwd: &Path, args: &[&str], env: &[(&str, String)]) -> Output {
        Command::new(bin())
            .current_dir(cwd)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .env("JJ_CONFIG", self.tmp.path().join("jj.toml"))
            // Check each incremental view and write-back against a full build.
            .env("JJ_LAYER_VERIFY_VIEW", "1")
            .env("JJ_LAYER_VIEW_LOG", self.tmp.path().join("view.log"))
            .output()
            .unwrap()
    }

    pub fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.jj(cwd, args);
        assert!(
            out.status.success(),
            "jj {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    pub fn write(&self, path: &str, content: &str) {
        let p = self.dir().join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, format!("{content}\n")).unwrap();
    }

    pub fn rm(&self, path: &str) {
        fs::remove_file(self.dir().join(path)).unwrap();
    }

    pub fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.dir().join(path))
            .ok()
            .map(|s| s.trim_end().to_string())
    }

    /// Snapshot; return the repo paths that `@` changes.
    pub fn summary(&self) -> Vec<String> {
        self.ok(&self.dir(), &["diff", "--summary"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    pub fn show(&self, path: &str) -> String {
        self.ok(
            &self.dir(),
            &["file", "show", "-r", "@", &format!("root-file:{path}")],
        )
        .trim_end()
        .to_string()
    }

    /// Load the `@` commit from jj's Git store with the `layer` model.
    pub fn repo(&self) -> (Repo, impl Blobs) {
        let commit = self.ok(
            &self.dir(),
            &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
        );
        let git = self.git(commit.trim());
        let files = git.ls_tree(commit.trim()).unwrap();
        let mut blobs = git.cat_file().unwrap();
        let mut repo = Repo::load(files, &mut blobs).unwrap();
        repo.load_contribs(&mut blobs).unwrap();
        (repo, blobs)
    }

    pub fn check(&self) -> Vec<String> {
        let (repo, _) = self.repo();
        repo.check()
            .iter()
            .map(|d| format!("{} {} {}", d.code, d.layer, d.path))
            .collect()
    }

    /// The files on disk equal `layer view <layer>` of `@`.
    pub fn assert_disk_is_view(&self, layer: &str) {
        self.assert_disk_is(layer, Remap::identity());
    }

    /// The files on disk equal `layer view <layer>` of `@`, remapped.
    pub fn assert_disk_is_remapped_view(&self, layer: &str) {
        let (repo, _) = self.repo();
        self.assert_disk_is(layer, Remap::new(&repo, layer).unwrap());
    }

    /// `layer` can be an entered set (`layer::model::entered_id`).
    pub fn assert_disk_is(&self, layer: &str, remap: Remap) {
        let (mut repo, mut blobs) = self.repo();
        repo.add_entered(layer);
        let want: BTreeMap<String, String> = repo
            .view(layer, &mut Vec::new())
            .into_iter()
            .map(|(p, e)| {
                let content = String::from_utf8(blobs.read(&e.oid).unwrap()).unwrap();
                (remap.to_view(&p).unwrap(), content)
            })
            .collect();
        let mut got = BTreeMap::new();
        disk(&self.dir(), &self.dir(), &mut got);
        assert_eq!(got, want);
    }
}

pub fn disk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        // `layer-add` can write an untracked `.watchmanconfig` at the root.
        let name = p.file_name().unwrap();
        if name == ".jj" || (dir == root && name == ".watchmanconfig") {
            continue;
        }
        if p.is_dir() {
            disk(root, &p, out);
        } else {
            let rel = p.strip_prefix(root).unwrap().to_str().unwrap().to_string();
            out.insert(rel, fs::read_to_string(&p).unwrap());
        }
    }
}
impl Ws {
    pub fn mono(&self) -> PathBuf {
        self.tmp.path().join("mono")
    }

    pub fn id(&self, cwd: &Path, rev: &str) -> String {
        self.ok(cwd, &["log", "--no-graph", "-r", rev, "-T", "change_id"])
    }

    /// In the full workspace `mono`: two commits on `main` write `files`
    /// (path, side A, side B), then B is rebased onto A. Returns B, a
    /// commit with a conflict at each path.
    pub fn conflict(&self, files: &[(&str, &str, &str)]) -> String {
        let mono = self.mono();
        let put = |side_a: bool| {
            for (path, a, b) in files {
                let content = if side_a { a } else { b };
                fs::write(mono.join(path), format!("{content}\n")).unwrap();
            }
        };
        self.ok(&mono, &["new", "main", "-m", "side A"]);
        let a = self.id(&mono, "@");
        put(true);
        self.ok(&mono, &["new", "main", "-m", "side B"]);
        let b = self.id(&mono, "@");
        put(false);
        self.ok(&mono, &["rebase", "-r", "@", "-o", &a]);
        b
    }

    /// Repo paths with a conflict in `@`.
    pub fn conflicts(&self) -> Vec<String> {
        let out = self.jj(&self.dir(), &["resolve", "--list"]);
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(str::to_string)
            .collect()
    }

    pub fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        disk(&self.dir(), &self.dir(), &mut files);
        files
    }
}
/// The prefix of the log line of a closure walk (`closure_entries`).
const WALK: &str = "closure walk:";
/// The prefix of the log line of an incremental view update (`patch_view`).
const PATCH: &str = "view patch:";

impl Ws {
    /// Lines of `JJ_LAYER_VIEW_LOG` since the last call: how each view
    /// update and write-back ran.
    pub fn view_log(&self) -> Vec<String> {
        self.view_and_patch_log().0
    }

    /// `view_log`, and the `view patch:` lines: the number of paths that
    /// each incremental view update re-resolved.
    pub fn view_and_patch_log(&self) -> (Vec<String>, Vec<String>) {
        let lines = self.full_log();
        lines
            .into_iter()
            .filter(|l| !l.starts_with(WALK))
            .partition(|l| !l.starts_with(PATCH))
    }

    /// The `closure walk:` lines of `JJ_LAYER_VIEW_LOG` since the last
    /// call: the trees that each walk of a closure read.
    pub fn walk_log(&self) -> Vec<String> {
        let mut lines = self.full_log();
        lines.retain(|l| l.starts_with(WALK));
        lines
    }

    /// All lines of `JJ_LAYER_VIEW_LOG` since the last call.
    pub fn full_log(&self) -> Vec<String> {
        let file = self.tmp.path().join("view.log");
        let text = fs::read_to_string(&file).unwrap_or_default();
        let _ = fs::remove_file(&file);
        text.lines().map(str::to_string).collect()
    }

    /// In the full workspace `mono`: a commit on `main` that writes
    /// `files`. Returns its change ID.
    pub fn commit_on_main(&self, msg: &str, files: &[(&str, &str)]) -> String {
        let mono = self.mono();
        self.ok(&mono, &["new", "main", "-m", msg]);
        for (path, content) in files {
            fs::write(mono.join(path), format!("{content}\n")).unwrap();
        }
        self.id(&mono, "@")
    }
}
