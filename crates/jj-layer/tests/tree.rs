//! `jj layer-enter`, `jj layer-leave` and `jj layer-ls` (spec §3.5,
//! docs/jj.md §8): a layer workspace that shows a set of entered layers,
//! kept in the operation log, and a partial Git clone behind it.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use common::*;
use layer::model::entered_id;

fn set(ids: &[&str]) -> String {
    entered_id(&ids.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

/// The entered layers in `layer_state` (one `layer` line, or `entered`
/// lines).
fn entered(ws: &Ws) -> BTreeSet<String> {
    let text = fs::read_to_string(ws.dir().join(".jj/working_copy/layer_state")).unwrap();
    text.lines()
        .filter_map(|l| l.strip_prefix("layer ").or(l.strip_prefix("entered ")))
        .map(str::to_string)
        .collect()
}

/// The disk shows the view of the entered layers `ids`, and
/// `layer_state` agrees.
fn assert_shows(ws: &Ws, ids: &[&str]) {
    let want: BTreeSet<String> = ids.iter().map(|s| s.to_string()).collect();
    assert_eq!(entered(ws), want);
    ws.assert_disk_is_view(&set(ids));
}

fn op(ws: &Ws) -> String {
    ws.ok(
        &ws.dir(),
        &["op", "log", "--no-graph", "-n1", "-T", "id ++ \"\\n\""],
    )
    .trim()
    .to_string()
}

/// The stderr of a command that fails with exit code 1.
fn fails(ws: &Ws, args: &[&str]) -> String {
    let out = ws.jj(&ws.dir(), args);
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "jj {args:?}: {err}");
    err
}

fn ls(ws: &Ws, args: &[&str]) -> String {
    ws.ok(&ws.dir(), &[&["layer-ls"], args].concat())
}

#[test]
fn enter_leave_and_ls() {
    let ws = Ws::new("platform");
    assert_eq!(
        ls(&ws, &[]),
        "closure\tcore\nentered\tplatform\nout\tplatform/web\nout\tproduct\nout\tvault\n"
    );
    // A layer that is not in the view has no directory.
    for dir in ["vault", "product", "platform/web"] {
        assert!(!ws.dir().join(dir).exists(), "{dir}");
    }
    assert_eq!(
        ls(&ws, &["platform"]),
        "entered\tplatform\nout\tplatform/web\n"
    );

    // The path need not exist.
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-enter", "vault/new/dir"]),
        "vault\n"
    );
    assert_shows(&ws, &["platform", "vault"]);
    assert_eq!(ls(&ws, &["vault"]), "entered\tvault\n");
    assert_eq!(ws.ok(&ws.dir(), &["layer-enter", "vault"]), "");
    // A layer of a closure: no new files, but it is entered now.
    assert_eq!(ws.ok(&ws.dir(), &["layer-enter", "core/conf.d"]), "");
    assert_eq!(ls(&ws, &["core"]), "entered\tcore\n");
    // A nested layer comes in under its parent.
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-enter", "platform/web"]),
        "platform/web\n"
    );
    assert_shows(&ws, &["core", "platform", "platform/web", "vault"]);
    // From a subdirectory, the path is relative to it.
    assert_eq!(
        ws.ok(&ws.dir().join("platform"), &["layer-leave", "web"]),
        "platform/web\n"
    );
    assert!(!ws.dir().join("platform/web").exists());

    assert_eq!(ws.ok(&ws.dir(), &["layer-leave", "vault"]), "vault\n");
    assert!(!ws.dir().join("vault").exists());
    assert_shows(&ws, &["core", "platform"]);
    assert_eq!(ws.ok(&ws.dir(), &["layer-leave", "core"]), "");
    let err = fails(&ws, &["layer-leave", "product"]);
    assert!(err.contains("layer product is not entered"), "{err}");
    let err = fails(&ws, &["layer-enter", "nowhere"]);
    assert!(err.contains("nowhere is in no layer"), "{err}");

    // No entered layer: an empty view. Then enter again.
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-leave", "platform"]),
        "core\nplatform\n"
    );
    assert_shows(&ws, &[]);
    assert!(ws.files().is_empty());
    assert_eq!(ls(&ws, &["platform"]), "out\tplatform\nout\tplatform/web\n");
    assert_eq!(
        ws.ok(&ws.dir(), &["layer-enter", "platform/web/app.txt"]),
        "core\nplatform\nplatform/web\n"
    );
    assert_shows(&ws, &["platform/web"]);
}

/// `jj layer-ls` keeps a layer index keyed by the tree ID: a full walk
/// the first time, then the diff of the old and the new tree.
#[test]
fn ls_index_follows_the_commit() {
    let ws = Ws::new("platform");
    let index = ws.dir().join(".jj/working_copy/layer_index");
    let index_log = |ws: &Ws| -> Vec<String> {
        ws.view_log()
            .into_iter()
            .filter(|l| l.starts_with("layer index:"))
            .collect()
    };
    index_log(&ws);
    let before = "closure\tcore\nentered\tplatform\nout\tplatform/web\nout\tproduct\nout\tvault\n";
    assert_eq!(ls(&ws, &[]), before);
    assert_eq!(index_log(&ws), ["layer index: walk"]);
    let text = fs::read_to_string(&index).unwrap();
    assert!(text.starts_with("tree "), "{text}");
    assert!(text.contains(" platform/web/LAYER.toml\n"), "{text}");
    assert_eq!(
        ls(&ws, &["platform"]),
        "entered\tplatform\nout\tplatform/web\n"
    );
    assert_eq!(index_log(&ws), ["layer index: same tree"]);

    // A commit adds a layer and removes one. It also changes the
    // `LAYER.toml` of a nested layer outside the closure: the view update
    // stays incremental and reads no blob of it.
    let mono = ws.mono();
    ws.ok(&mono, &["new", "main", "-m", "layers"]);
    fs::create_dir_all(mono.join("tools")).unwrap();
    fs::write(mono.join("tools/LAYER.toml"), "include = []\n").unwrap();
    fs::remove_file(mono.join("product/LAYER.toml")).unwrap();
    fs::write(mono.join("platform/web/LAYER.toml"), "include = []\n").unwrap();
    let id = ws.id(&mono, "@");
    ws.view_log();
    ws.ok(&ws.dir(), &["new", &id]);
    let log = ws.view_log();
    assert!(log.contains(&"view incremental".to_string()), "{log:?}");
    let after = "closure\tcore\nentered\tplatform\nout\tplatform/web\nout\ttools\nout\tvault\n";
    assert_eq!(ls(&ws, &[]), after);
    assert_eq!(index_log(&ws), ["layer index: diff"]);
    // The same lines as a full walk.
    fs::remove_file(&index).unwrap();
    assert_eq!(ls(&ws, &[]), after);
    assert_eq!(index_log(&ws), ["layer index: walk"]);
    // `--ignore-working-copy` does not write the index.
    ws.ok(&ws.dir(), &["new", "main"]);
    let text = fs::read_to_string(&index).unwrap();
    assert_eq!(ls(&ws, &["--ignore-working-copy"]), before);
    assert_eq!(fs::read_to_string(&index).unwrap(), text);
}

#[test]
fn undo_redo_and_op_restore_bring_back_the_entered_layers() {
    let ws = Ws::new("platform");
    let before = op(&ws);
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    assert_shows(&ws, &["platform", "vault"]);
    ws.ok(&ws.dir(), &["undo"]);
    assert_shows(&ws, &["platform"]);
    assert!(!ws.dir().join("vault").exists());
    ws.ok(&ws.dir(), &["redo"]);
    assert_shows(&ws, &["platform", "vault"]);
    ws.ok(&ws.dir(), &["layer-enter", "platform/web"]);
    ws.ok(&ws.dir(), &["layer-leave", "platform"]);
    assert_shows(&ws, &["platform/web", "vault"]);
    ws.ok(&ws.dir(), &["op", "restore", &before]);
    assert_shows(&ws, &["platform"]);
    // `layer-switch` sets one layer; its undo brings back the set.
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    ws.ok(&ws.dir(), &["layer-switch", "product"]);
    assert_shows(&ws, &["product"]);
    ws.ok(&ws.dir(), &["undo"]);
    assert_shows(&ws, &["platform", "vault"]);
}

#[test]
fn concurrent_operations_merge_the_entered_layers() {
    let ws = Ws::new("platform");
    let start = op(&ws);
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    // A sibling of the enter: it writes only the operation.
    let out = ws.ok(
        &ws.dir(),
        &["--at-op", &start, "layer-enter", "platform/web"],
    );
    assert_eq!(out, "platform/web\n");
    assert_eq!(entered(&ws), set_of(&["platform", "vault"]));
    // The next command merges the two operations: both enters stay.
    assert!(ws.summary().is_empty());
    let parents = ws.ok(
        &ws.dir(),
        &["op", "log", "--no-graph", "-n1", "-T", "parents.len()"],
    );
    assert_eq!(parents.trim(), "2", "the head is a merge");
    assert_shows(&ws, &["platform", "platform/web", "vault"]);

    // A leave and an enter at the same time: base minus the leave, plus
    // the enter.
    let start = op(&ws);
    ws.ok(&ws.dir(), &["layer-leave", "vault"]);
    ws.ok(&ws.dir(), &["--at-op", &start, "layer-enter", "core"]);
    assert!(ws.summary().is_empty());
    assert_shows(&ws, &["core", "platform", "platform/web"]);
}

fn wc_commit(ws: &Ws) -> String {
    ws.ok(
        &ws.dir(),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    )
}

/// The stderr of a command that succeeds.
fn stderr(ws: &Ws, args: &[&str]) -> String {
    let out = ws.jj(&ws.dir(), args);
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "jj {args:?}: {err}");
    err
}

const DROPPED: &str = "Warning: Concurrent operations changed the layers of workspace ws.";

#[test]
fn concurrent_switches_follow_the_kept_working_copy() {
    let ws = Ws::new("product");
    let start = op(&ws);
    ws.ok(&ws.dir(), &["layer-switch", "platform"]);
    let platform_wc = wc_commit(&ws);
    // A sibling switch: it writes only the operation.
    ws.ok(&ws.dir(), &["--at-op", &start, "layer-switch", "core"]);
    assert_eq!(entered(&ws), set_of(&["platform"]));
    // jj keeps the `@` of the older operation (its first merge parent),
    // and the selection follows that `@`: platform, not {core, platform}.
    let err = stderr(&ws, &["diff", "--summary"]);
    assert_eq!(err.matches(DROPPED).count(), 1, "{err}");
    assert!(err.contains("It shows layer platform,"), "{err}");
    assert!(err.contains("Dropped: layer core."), "{err}");
    assert!(err.contains("`jj layer-switch <layer>`"), "{err}");
    assert_eq!(wc_commit(&ws), platform_wc);
    assert_shows(&ws, &["platform"]);
    // The warning shows once.
    let err = stderr(&ws, &["diff", "--summary"]);
    assert!(!err.contains(DROPPED), "{err}");
    // core stays read-only (E9): the union would make it writable.
    ws.write("core/LICENSE", "mine");
    let err = stderr(&ws, &["diff", "--summary"]);
    assert!(err.contains("E9 core/LICENSE"), "{err}");
    assert!(ws.summary().is_empty());
}

#[test]
fn concurrent_enters_with_a_conflict_follow_the_kept_working_copy() {
    // Each enter alone has no E6. Together, vault (an override) and
    // product (a whiteout) contribute to core/legacy.txt (E6).
    let ws = Ws::new("platform");
    let start = op(&ws);
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    ws.ok(&ws.dir(), &["--at-op", &start, "layer-enter", "product"]);
    let err = stderr(&ws, &["diff", "--summary"]);
    assert_eq!(err.matches(DROPPED).count(), 1, "{err}");
    assert!(err.contains("contribution conflict (E6)"), "{err}");
    assert!(err.contains("core/legacy.txt"), "{err}");
    assert!(err.contains("It shows layers platform, vault,"), "{err}");
    assert!(err.contains("Dropped: layers platform, product."), "{err}");
    assert_shows(&ws, &["platform", "vault"]);
}

#[test]
fn concurrent_leaves_of_the_last_layers_warn() {
    let ws = Ws::new("platform");
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    let start = op(&ws);
    ws.ok(&ws.dir(), &["layer-leave", "vault"]);
    ws.ok(&ws.dir(), &["--at-op", &start, "layer-leave", "platform"]);
    let err = stderr(&ws, &["diff", "--summary"]);
    assert!(
        err.contains("Warning: Concurrent operations left each entered layer of workspace ws."),
        "{err}"
    );
    assert_shows(&ws, &[]);
    let err = stderr(&ws, &["diff", "--summary"]);
    assert!(!err.contains("Concurrent operations"), "{err}");
}

fn set_of(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

/// `jj op log -T attributes` of the newest operation.
fn attributes(ws: &Ws) -> String {
    ws.ok(
        &ws.dir(),
        &["op", "log", "--no-graph", "-n1", "-T", "attributes"],
    )
}

#[test]
fn old_attribute_form_stays_readable() {
    // `layer-add` and `layer-switch` write the old form for one layer, as
    // before entered sets: older binaries read it, and this one too.
    let ws = Ws::new("platform");
    ws.ok(&ws.dir(), &["layer-switch", "core"]);
    let switch = op(&ws);
    assert!(
        attributes(&ws).contains("remap=false layer=core"),
        "{}",
        attributes(&ws)
    );
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    let attr = attributes(&ws);
    assert!(attr.contains("remap=false entered=core\nvault"), "{attr}");
    assert_shows(&ws, &["core", "vault"]);
    // The walk reads the old form at the switch.
    ws.ok(&ws.dir(), &["op", "restore", &switch]);
    assert_shows(&ws, &["core"]);
    ws.ok(&ws.dir(), &["undo"]);
    assert_shows(&ws, &["core", "vault"]);
}

#[test]
fn entered_layers_set_the_writable_layers() {
    // Spec §3.5, E9: each entered layer is writable; core is read-only,
    // because platform includes it read-only.
    let ws = Ws::new("platform");
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    ws.write("vault/keys.txt", "v2");
    ws.write("core/legacy.txt", "vault legacy 2");
    ws.write("core/config.yaml", "log: none");
    ws.write("platform/server.txt", "server 2");
    assert_eq!(
        ws.summary(),
        [
            "M platform/.layer/tree/core/config.yaml",
            "M platform/server.txt",
            "M vault/.layer/tree/core/legacy.txt",
            "M vault/keys.txt",
        ]
    );
    ws.write("core/LICENSE", "mine");
    ws.write("core/conf.d/30-new.conf", "new=1");
    let out = ws.jj(&ws.dir(), &["diff", "--summary"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("Warning: Layers platform, vault refused these edits"),
        "{err}"
    );
    assert!(err.contains("E9 core/LICENSE"), "{err}");
    // Both entered layers include core: which one adds the drop-in?
    assert!(
        err.contains("E4 core/conf.d/30-new.conf: new file at a slot or drop-in of core"),
        "{err}"
    );
    assert_eq!(ws.summary().len(), 4);
    // Enter and leave refuse while edits are refused.
    let err = fails(&ws, &["layer-leave", "vault"]);
    assert!(err.contains("refused edits"), "{err}");
    ws.ok(&ws.dir(), &["layer-restore"]);
    // A command that writes the contributions of one layer.
    let err = fails(&ws, &["layer-override", "core/LICENSE"]);
    assert!(
        err.contains("the workspace shows layers platform, vault"),
        "{err}"
    );
}

/// An entered layer drops its include: the closure of the set keeps core
/// (platform includes it), but the override of vault is no longer valid
/// (E1). The view update is incremental.
#[test]
fn include_change_of_an_entered_layer_patches_the_view() {
    let ws = Ws::new("platform");
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    assert_eq!(ws.read("core/legacy.txt").unwrap(), "vault legacy");
    ws.view_log();
    let toml = ws.read("vault/LAYER.toml").unwrap();
    ws.write("vault/LAYER.toml", &toml.replace("[\"core\"]", "[]"));
    assert_eq!(ws.summary(), ["M vault/LAYER.toml"]);
    let (log, patch) = ws.view_and_patch_log();
    assert_eq!(log, ["write-back incremental", "view incremental"]);
    assert_eq!(patch, ["view patch: 2 paths"]);
    assert_eq!(ws.read("core/legacy.txt").unwrap(), "old feature");
    assert_shows(&ws, &["platform", "vault"]);
}

#[test]
fn enter_refuses_a_contribution_conflict() {
    // product whites out core/legacy.txt, vault overrides it, and neither
    // includes the other (E6).
    let ws = Ws::new("product");
    let err = fails(&ws, &["layer-enter", "vault"]);
    assert!(err.contains("E6"), "{err}");
    assert!(err.contains("core/legacy.txt"), "{err}");
    assert!(err.contains("product, vault"), "{err}");
    assert_shows(&ws, &["product"]);
}

#[test]
fn enter_refuses_a_remapped_view() {
    let ws = Ws::remapped("platform");
    let err = fails(&ws, &["layer-enter", "vault"]);
    assert!(err.contains("remapped"), "{err}");
}

#[test]
fn leave_removes_a_directory_with_only_ignored_files() {
    let ws = Ws::new("platform");
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    ws.write("vault/.gitignore", "target/");
    ws.write("vault/target/out.o", "build output");
    assert_eq!(ws.summary(), ["A vault/.gitignore"]);
    assert_eq!(ws.ok(&ws.dir(), &["layer-leave", "vault"]), "vault\n");
    assert!(!ws.dir().join("vault").exists());
    assert_shows(&ws, &["platform"]);
    // The undo of an enter cleans up the same way.
    ws.ok(&ws.dir(), &["layer-enter", "vault"]);
    ws.write("vault/target/out.o", "build output");
    ws.ok(&ws.dir(), &["undo"]);
    assert!(!ws.dir().join("vault").exists());
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn has_object(dir: &Path, oid: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "-e", oid])
        .env("GIT_NO_LAZY_FETCH", "1")
        .status()
        .unwrap()
        .success()
}

/// A colocated jj repo `mono` on a partial Git clone of the fixture
/// (`--filter=blob:none`): no blob is local. The default workspace has no
/// sparse patterns, so it reads no blob. A layer workspace `ws` of
/// `platform` on `main@origin`.
fn partial() -> Ws {
    partial_of("platform").0
}

/// Run jj with Git's trace2 event log. Returns the number of `git fetch`
/// processes that it started: one per request to the remote.
fn requests(ws: &Ws, cwd: &Path, args: &[&str]) -> usize {
    let log = ws.tmp.path().join("trace2.json");
    let _ = fs::remove_file(&log);
    let env = [("GIT_TRACE2_EVENT", log.display().to_string())];
    let out = ws.jj_env(cwd, args, &env);
    assert!(
        out.status.success(),
        "jj {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(r#""event":"cmd_name""#) && l.contains(r#""name":"fetch""#))
        .count()
}

/// `partial` with a workspace of `layer`, and the number of fetch
/// requests of its first check-out.
fn partial_of(layer: &str) -> (Ws, usize) {
    let tmp = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture = tmp.path().join("fixture");
    let ok = Command::new("nu")
        .arg(root.join("fixtures/build.nu"))
        .arg(&fixture)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "fixtures/build.nu failed");
    git(&fixture, &["config", "uploadpack.allowFilter", "true"]);
    let config = "[user]\nname = \"t\"\nemail = \"t@example.invalid\"\n";
    fs::write(tmp.path().join("jj.toml"), config).unwrap();
    let mono = tmp.path().join("mono");
    fs::create_dir(&mono).unwrap();
    git(&mono, &["init", "-q", "-b", "main"]);
    let url = format!("file://{}", fixture.display());
    git(&mono, &["remote", "add", "origin", &url]);
    git(&mono, &["config", "remote.origin.promisor", "true"]);
    git(
        &mono,
        &["config", "remote.origin.partialclonefilter", "blob:none"],
    );
    git(&mono, &["fetch", "-q", "--filter=blob:none", "origin"]);
    let ws = Ws {
        tmp,
        name: std::cell::Cell::new("ws"),
    };
    ws.ok(&mono, &["git", "init", "--colocate"]);
    ws.ok(&mono, &["sparse", "set", "--clear"]);
    ws.ok(&mono, &["new", "main@origin"]);
    let n = requests(&ws, &mono, &["layer-add", "../ws", layer])
        + requests(&ws, &ws.dir(), &["new", "main@origin"]);
    (ws, n)
}

#[test]
fn partial_clone_fetches_the_blobs_of_an_entered_layer() {
    let ws = partial();
    let mono = ws.mono();
    let blob = |p: &str| {
        git(
            &ws.tmp.path().join("fixture"),
            &["rev-parse", &format!("main:{p}")],
        )
    };
    assert_eq!(ws.read("platform/server.txt").unwrap(), "platform server");
    assert_eq!(
        ws.read("core/config.yaml").unwrap(),
        "log: json\nworkers: 4\nport: 8080"
    );
    assert!(!has_object(&mono, &blob("vault/keys.txt")));
    // The view needs no metadata of a nested layer outside the closure.
    assert!(!has_object(&mono, &blob("platform/web/LAYER.toml")));
    // Limit: another jj read of a blob outside the entered layers fails.
    let out = ws.jj(
        &mono,
        &[
            "file",
            "show",
            "-r",
            "main@origin",
            "root-file:vault/keys.txt",
        ],
    );
    assert!(!out.status.success());
    ws.view_log();

    // One request takes the LAYER.toml of vault and its files; its
    // include (core) is local.
    assert_eq!(requests(&ws, &ws.dir(), &["layer-enter", "vault"]), 1);
    assert!(entered(&ws).contains("vault"));
    // gix reads the new pack in the same process: the view and the
    // check-out of vault need its blobs.
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
    assert_eq!(ws.read("core/legacy.txt").unwrap(), "vault legacy");
    assert!(has_object(&mono, &blob("vault/keys.txt")));
    // Layers that are not entered stay out.
    assert!(!has_object(&mono, &blob("product/main.txt")));
    assert!(!has_object(&mono, &blob("platform/web/app.txt")));

    // An edit, a commit and a new commit on top need no other blob.
    ws.write("vault/keys.txt", "v2");
    ws.ok(&ws.dir(), &["commit", "-m", "vault keys"]);
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "v2");
    // A check-out of another commit fetches what differs.
    ws.ok(&ws.dir(), &["new", "main@origin-"]);
    assert_eq!(
        ws.read("core/config.yaml").unwrap(),
        "log: json\nworkers: 4\nport: 8080"
    );
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
}

/// A check-out of a commit that changes an `include`: the prefetch takes
/// the blobs of the layer that comes into the closure, and the view update
/// is incremental. Both walk only the new layer.
#[test]
fn partial_clone_include_change_walks_only_the_new_layer() {
    let ws = partial();
    let (mono, fixture) = (ws.mono(), ws.tmp.path().join("fixture"));
    let toml = "include  = [\"core\", \"vault\"]\nreadonly = [\"core\"]\n";
    fs::write(fixture.join("platform/LAYER.toml"), toml).unwrap();
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
    git(
        &fixture,
        &[&id[..], &["commit", "-q", "-am", "vault"]].concat(),
    );
    git(&mono, &["fetch", "-q", "origin"]);
    ws.ok(&mono, &["git", "import"]);
    let blob = |p: &str| git(&fixture, &["rev-parse", &format!("main:{p}")]);
    assert!(!has_object(&mono, &blob("vault/keys.txt")));
    ws.full_log();
    ws.ok(&ws.dir(), &["new", "main@origin"]);
    let log = ws.full_log();
    // The full build of `JJ_LAYER_VERIFY_VIEW` walks the closure after the
    // incremental update.
    let walks: Vec<String> = log
        .iter()
        .take_while(|l| *l != "view incremental")
        .filter(|l| l.starts_with("closure walk:"))
        .cloned()
        .collect();
    assert_eq!(walked(&walks), ["vault"], "{log:?}");
    let views: Vec<&String> = log.iter().filter(|l| l.starts_with("view ")).collect();
    assert_eq!(views, ["view patch: 6 paths", "view incremental"]);
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
    assert_eq!(ws.read("core/legacy.txt").unwrap(), "vault legacy");
    assert!(!has_object(&mono, &blob("product/main.txt")));
    assert_eq!(ws.read("platform/server.txt").unwrap(), "platform server");

    // The same include change as an edit in the workspace: the snapshot
    // fetches the blobs of the new layer before it shows them.
    let ws = partial();
    assert!(!has_object(&ws.mono(), &blob("vault/keys.txt")));
    ws.view_log();
    ws.write("platform/LAYER.toml", toml.trim_end());
    assert_eq!(ws.summary(), ["M platform/LAYER.toml"]);
    let (log, patch) = ws.view_and_patch_log();
    assert_eq!(
        log,
        [
            "write-back incremental",
            "prefetch: 6 blobs, 4 missing, 2 requests",
            "view incremental"
        ]
    );
    assert_eq!(patch, ["view patch: 6 paths"]);
    assert_eq!(ws.read("vault/keys.txt").unwrap(), "vault keys");
    assert_eq!(ws.read("core/legacy.txt").unwrap(), "vault legacy");
}

#[test]
fn partial_clone_fetches_a_layer_toml_with_the_files_of_its_layer() {
    // A leaf (core): one request takes its LAYER.toml and its files.
    let (ws, n) = partial_of("core");
    assert_eq!(n, 1);
    assert_eq!(ws.read("core/LICENSE").unwrap(), "core license");
    drop(ws);

    // An include level whose LAYER.toml is not local (platform/web):
    // one more request. platform and core are local.
    let ws = partial();
    let mono = ws.mono();
    let blob = |p: &str| {
        git(
            &ws.tmp.path().join("fixture"),
            &["rev-parse", &format!("main:{p}")],
        )
    };
    // The view of platform needs no metadata of a nested layer outside
    // the closure.
    for l in ["platform/web", "product", "vault"] {
        assert!(!has_object(&mono, &blob(&format!("{l}/LAYER.toml"))), "{l}");
    }
    assert_eq!(requests(&ws, &ws.dir(), &["layer-enter", "product"]), 2);
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
    assert_eq!(ws.read("platform/web/app.txt").unwrap(), "web app");
    assert!(!has_object(&mono, &blob("vault/LAYER.toml")));
    // A leave needs no blob.
    assert_eq!(requests(&ws, &ws.dir(), &["layer-leave", "product"]), 0);

    // A nested layer whose includes are local: one request.
    let ws = partial();
    assert_eq!(
        requests(&ws, &ws.dir(), &["layer-enter", "platform/web"]),
        1
    );
    assert_eq!(ws.read("platform/web/app.txt").unwrap(), "web app");
    assert_eq!(requests(&ws, &ws.dir(), &["layer-enter", "product"]), 1);
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
}

#[test]
fn enter_and_leave_refuse_while_a_git_rebase_runs() {
    let ws = partial();
    let rebase = ws.mono().join(".git/rebase-merge");
    fs::create_dir(&rebase).unwrap();
    let err = fails(&ws, &["layer-enter", "vault"]);
    assert!(err.contains("a Git rebase runs"), "{err}");
    let err = fails(&ws, &["layer-leave", "platform"]);
    assert!(err.contains("a Git rebase runs"), "{err}");
    assert!(!ws.dir().join("vault").exists());
    fs::remove_dir(&rebase).unwrap();
    assert_eq!(ws.ok(&ws.dir(), &["layer-enter", "vault"]), "vault\n");
}

/// The view build walks no tree below a nested layer outside the closure
/// (docs/jj.md §8.6.3): deep content in `platform/web` does not change
/// the number of trees that an enter and a leave read for the view of
/// `platform`. A command walks each closure directory once (docs/jj.md
/// §8.6.4). Each test checks the view against a walk of all of the
/// closure directories (`JJ_LAYER_VERIFY_VIEW`).
#[test]
fn view_walk_skips_nested_layers() {
    let ws = Ws::new("platform");
    let enter_leave = |ws: &Ws| {
        ws.walk_log();
        ws.ok(&ws.dir(), &["layer-enter", "vault"]);
        let enter = ws.walk_log();
        ws.ok(&ws.dir(), &["layer-leave", "vault"]);
        (enter, ws.walk_log())
    };
    let before = enter_leave(&ws);
    // One walk per closure directory: the E6 check and the view of
    // `finish` share it.
    assert_eq!(walked(&before.0), ["core", "platform", "vault"]);
    assert_eq!(walked(&before.1), ["core", "platform"]);
    // platform/web is a nested layer: one tree, not its files.
    for l in before.0.iter().chain(&before.1) {
        let nested = if l.starts_with("closure walk: platform:") {
            1
        } else {
            0
        };
        assert!(
            l.ends_with(&format!(", {nested} nested layers")),
            "{before:?}"
        );
    }

    // Changes in a nested layer outside the closure only: an incremental
    // update with no target, also with a limit of one path.
    let mono = ws.mono();
    ws.ok(&mono, &["new", "main", "-m", "web"]);
    fs::create_dir_all(mono.join("platform/web/a")).unwrap();
    for f in ["1", "2", "3"] {
        fs::write(mono.join(format!("platform/web/a/{f}.txt")), f).unwrap();
    }
    let web = ws.id(&mono, "@");
    ws.view_log();
    let env = [("JJ_LAYER_PATCH_LIMIT", "1".to_string())];
    let out = ws.jj_env(&ws.dir(), &["new", &web], &env);
    assert!(out.status.success(), "{out:?}");
    let log = ws.view_log();
    assert!(log.contains(&"view incremental".to_string()), "{log:?}");
    assert_shows(&ws, &["platform"]);

    // Deep directories and a layer below `platform/web`.
    ws.ok(&mono, &["new", "main", "-m", "deep"]);
    for d in ["platform/web/a/b/c", "platform/web/deep/x/y"] {
        fs::create_dir_all(mono.join(d)).unwrap();
    }
    fs::write(mono.join("platform/web/a/b/c/f.txt"), "f").unwrap();
    fs::write(mono.join("platform/web/deep/LAYER.toml"), "include = []\n").unwrap();
    fs::write(mono.join("platform/web/deep/x/y/g.txt"), "g").unwrap();
    let deep = ws.id(&mono, "@");
    ws.ok(&ws.dir(), &["new", &deep]);
    assert_shows(&ws, &["platform"]);
    assert_eq!(enter_leave(&ws), before);

    // A closure layer with a nested layer below it: product includes
    // platform/web, and the deep layer stays out.
    ws.ok(&ws.dir(), &["layer-enter", "product"]);
    assert_shows(&ws, &["platform", "product"]);
    assert_eq!(ws.read("platform/web/a/b/c/f.txt").unwrap(), "f");
    assert!(!ws.dir().join("platform/web/deep/x").exists());
    // A layer below nested layers outside the closure.
    ws.ok(&ws.dir(), &["layer-switch", "platform/web/deep"]);
    assert_shows(&ws, &["platform/web/deep"]);
    assert_eq!(ws.read("platform/web/deep/x/y/g.txt").unwrap(), "g");

    // In a partial clone, the prefetch walks one include level at a time.
    // The view shares these walks, also of platform/web, which is a
    // nested layer of platform and a closure layer.
    let ws = partial();
    ws.walk_log();
    ws.ok(&ws.dir(), &["layer-enter", "product"]);
    assert_eq!(ws.read("product/main.txt").unwrap(), "product main");
    assert_eq!(
        walked(&ws.walk_log()),
        ["core", "platform", "platform/web", "product"]
    );
}

/// The directories of `closure walk:` lines, sorted. A directory walked
/// twice shows twice.
fn walked(lines: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = lines
        .iter()
        .map(|l| {
            let rest = l.strip_prefix("closure walk: ").unwrap();
            rest[..rest.find(": ").unwrap()].to_string()
        })
        .collect();
    dirs.sort();
    dirs
}
