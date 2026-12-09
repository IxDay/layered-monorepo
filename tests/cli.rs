//! End-to-end tests: build the fixture repo, run the `layer` binary on it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_layer");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ok = Command::new("nu")
        .arg(root().join("fixtures/build.nu"))
        .arg(&repo)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "fixtures/build.nu failed");
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    (tmp, repo)
}

fn layer(repo: &Path, args: &[&str]) -> Output {
    // The pre-commit hook runs `layer`, so the binary must be on PATH.
    let path = format!(
        "{}:{}",
        Path::new(BIN).parent().unwrap().display(),
        std::env::var("PATH").unwrap()
    );
    Command::new(BIN)
        .arg("--repo")
        .arg(repo)
        .args(args)
        .env("PATH", path)
        .output()
        .unwrap()
}

fn git(repo: &Path, args: &[&str]) -> Output {
    let path = format!(
        "{}:{}",
        Path::new(BIN).parent().unwrap().display(),
        std::env::var("PATH").unwrap()
    );
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("PATH", path)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn views_match_expected() {
    let (_tmp, repo) = fixture();
    for id in ["core", "platform", "platform/web", "product"] {
        let out = layer(&repo, &["view", id]);
        assert!(out.status.success(), "view {id}");
        let want =
            fs::read_to_string(root().join(format!("fixtures/expected/views/{id}.tsv"))).unwrap();
        assert_eq!(stdout(&out), want, "view {id}");
    }
}

#[test]
fn check_matches_expected() {
    let (_tmp, repo) = fixture();
    let out = layer(&repo, &["check"]);
    assert!(out.status.success());
    let want = fs::read_to_string(root().join("fixtures/expected/check.tsv")).unwrap();
    assert_eq!(stdout(&out), want);
}

#[test]
fn view_out_writes_resolved_files() {
    let (tmp, repo) = fixture();
    let dir = tmp.path().join("view");
    assert!(
        layer(&repo, &["view", "product", "--out", dir.to_str().unwrap()])
            .status
            .success()
    );
    let read = |p: &str| fs::read_to_string(dir.join(p)).unwrap();
    assert_eq!(read("core/branding/logo.txt"), "product logo\n");
    assert_eq!(
        read("core/config.yaml"),
        "log: json\nworkers: 4\nport: 8080\n"
    );
    assert_eq!(read("core/conf.d/20-product.conf"), "product=1\n");
    assert!(!dir.join("core/legacy.txt").exists());
    assert!(!dir.join("product/.layer").exists());
}

#[test]
fn checkout_sets_sparse_patterns() {
    let (_tmp, repo) = fixture();
    let out = layer(&repo, &["checkout", "platform"]);
    assert!(out.status.success());
    assert_eq!(stdout(&out), "/core/\n/platform/\n!/platform/web/\n");
    assert!(repo.join("core/config.yaml").exists());
    assert!(repo.join("platform/server.txt").exists());
    assert!(!repo.join("platform/web/app.txt").exists());
    assert!(!repo.join("product").exists());
}

#[test]
fn hook_refuses_read_only_layer() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "platform"]).status.success());
    fs::write(repo.join("core/LICENSE"), "changed\n").unwrap();
    let out = git(&repo, &["commit", "-qam", "edit core"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("E9\tplatform\tcore/LICENSE"));

    git(&repo, &["checkout", "-q", "core/LICENSE"]);
    fs::write(repo.join("platform/server.txt"), "changed\n").unwrap();
    assert!(
        git(&repo, &["commit", "-qam", "edit platform"])
            .status
            .success()
    );
}

#[test]
fn rebase_merges_stale_override() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "platform"]).status.success());
    let out = layer(&repo, &["rebase"]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert_eq!(stdout(&out), "merged\tcore/config.yaml\n");
    let merged = fs::read_to_string(repo.join("platform/.layer/tree/core/config.yaml")).unwrap();
    assert_eq!(merged, "log: json\nworkers: 4\nport: 9090\n");
    assert!(git(&repo, &["commit", "-qam", "rebase"]).status.success());
    let check = layer(&repo, &["check"]);
    assert!(check.status.success());
    assert_eq!(stdout(&check), "", "no W1 after rebase");
}

#[test]
fn rebase_conflict_reports_e7() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "platform"]).status.success());
    fs::write(
        repo.join("platform/.layer/tree/core/config.yaml"),
        "log: json\nworkers: 4\nport: 7070\n",
    )
    .unwrap();
    assert!(
        git(&repo, &["commit", "-qam", "change port"])
            .status
            .success()
    );
    let out = layer(&repo, &["rebase"]);
    assert!(!out.status.success());
    assert!(stdout(&out).starts_with("E7\tplatform\tcore/config.yaml"));
    assert!(git(&repo, &["commit", "-qam", "conflict"]).status.success());
    let check = layer(&repo, &["check"]);
    assert!(!check.status.success());
    assert!(stdout(&check).contains("E7\tplatform\tcore/config.yaml\tunresolved conflict"));
}

#[test]
fn override_creates_record_and_wins() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let out = layer(&repo, &["override", "core/conf.d/10-core.conf"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::write(
        repo.join("product/.layer/tree/core/conf.d/10-core.conf"),
        "core=2\n",
    )
    .unwrap();
    assert!(git(&repo, &["add", "-A"]).status.success());
    assert!(git(&repo, &["commit", "-qm", "override"]).status.success());
    let view = stdout(&layer(&repo, &["view", "product"]));
    assert!(
        view.contains("core/conf.d/10-core.conf\tproduct\toverride\n"),
        "{view}"
    );

    let sealed = layer(&repo, &["override", "core/LICENSE"]);
    assert!(!sealed.status.success());
    assert!(String::from_utf8_lossy(&sealed.stderr).contains("E2"));
}

#[test]
fn checkout_fills_a_no_checkout_clone() {
    let (tmp, repo) = fixture();
    let clone = tmp.path().join("clone");
    let out = Command::new("git")
        .args(["clone", "-q", "--no-checkout"])
        .arg(&repo)
        .arg(&clone)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(layer(&clone, &["checkout", "platform"]).status.success());
    assert!(clone.join("platform/server.txt").exists());
    assert!(!clone.join("product").exists());
    let staged = git(&clone, &["diff", "--cached", "--name-only"]);
    assert_eq!(stdout(&staged), "", "nothing staged after checkout");
}

#[test]
fn josh_filter_selects_own_files_of_closure() {
    let (_tmp, repo) = fixture();
    let out = layer(&repo, &["josh-filter", "platform"]);
    assert!(out.status.success());
    assert_eq!(
        stdout(&out),
        ":[::core/:exclude[::core/.layer/],::platform/:exclude[::platform/web/]]\n"
    );
}

#[test]
fn josh_filter_overlay_maps_contributions_onto_targets() {
    let (_tmp, repo) = fixture();
    let out = layer(&repo, &["josh-filter", "--overlay", "product"]);
    assert!(out.status.success());
    assert_eq!(
        stdout(&out),
        ":[::core/:exclude[::core/.layer/,::core/branding/logo.txt,\
         ::core/conf.d/20-product.conf,::core/config.yaml,::core/legacy.txt],\
         ::platform/:exclude[::platform/.layer/,::platform/web/],\
         ::platform/web/:exclude[::platform/web/.layer/],\
         ::product/:exclude[::product/.layer/],\
         ::core/branding/logo.txt=product/.layer/tree/core/branding/logo.txt,\
         ::core/conf.d/20-product.conf=product/.layer/tree/core/conf.d/20-product.conf,\
         ::core/config.yaml=platform/.layer/tree/core/config.yaml]\n"
    );
}

/// Bare copy of the fixture with the pre-receive hook, and a work clone.
fn server() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (tmp, repo) = fixture();
    let mono = tmp.path().join("mono.git");
    let work = tmp.path().join("work");
    assert!(
        git(
            tmp.path(),
            &["clone", "-q", "--bare", repo.to_str().unwrap(), "mono.git"]
        )
        .status
        .success()
    );
    let hook = mono.join("hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\nexec layer hook pre-receive\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(
        git(tmp.path(), &["clone", "-q", "mono.git", "work"])
            .status
            .success()
    );
    git(&work, &["config", "user.name", "t"]);
    git(&work, &["config", "user.email", "t@example.invalid"]);
    git(&work, &["config", "commit.gpgsign", "false"]);
    (tmp, mono, work)
}

/// Commit all changes and push them as a pusher who owns `owners`.
fn push_as(work: &Path, msg: &str, owners: &str) -> Output {
    assert!(git(work, &["add", "-A"]).status.success());
    assert!(git(work, &["commit", "-qm", msg]).status.success());
    push_env(work, owners)
}

fn push_env(work: &Path, owners: &str) -> Output {
    let path = format!(
        "{}:{}",
        Path::new(BIN).parent().unwrap().display(),
        std::env::var("PATH").unwrap()
    );
    Command::new("git")
        .arg("-C")
        .arg(work)
        .args(["push", "-q", "origin", "HEAD:main"])
        .env("PATH", path)
        .env("LAYER_OWNERS", owners)
        .output()
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn pre_receive_accepts_cross_layer_push() {
    let (_tmp, mono, work) = server();
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    fs::write(work.join("platform/web/app.txt"), "v2\n").unwrap();
    let out = push_as(&work, "platform+web", "@platform-team");
    assert!(out.status.success(), "{}", stderr(&out));
    let main = git(&mono, &["log", "-1", "--format=%s", "main"]);
    assert_eq!(stdout(&main), "platform+web\n");
}

#[test]
fn pre_receive_refuses_new_check_error() {
    let (_tmp, mono, work) = server();
    let before = stdout(&git(&mono, &["rev-parse", "main"]));
    fs::write(work.join("platform/.layer/tree/core/new.txt"), "x\n").unwrap();
    let out = push_as(&work, "add into core", "@platform-team");
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("E4\tplatform\tcore/new.txt"),
        "{}",
        stderr(&out)
    );
    assert_eq!(stdout(&git(&mono, &["rev-parse", "main"])), before);
}

#[test]
fn pre_receive_allows_old_errors_and_new_warnings() {
    let (_tmp, mono, work) = server();
    // An error already on main (pushed with the hook off) does not block.
    let hook = mono.join("hooks/pre-receive");
    let off = mono.join("hooks/off");
    fs::rename(&hook, &off).unwrap();
    fs::write(work.join("product/.layer/tree/core/new.txt"), "x\n").unwrap();
    assert!(push_as(&work, "e4", "@product-team").status.success());
    fs::rename(&off, &hook).unwrap();
    fs::write(work.join("product/main.txt"), "v2\n").unwrap();
    let out = push_as(&work, "unrelated", "@product-team");
    assert!(out.status.success(), "{}", stderr(&out));

    // A lower-layer change that makes an override stale is a W1, not refused.
    fs::write(work.join("core/legacy.txt"), "old v2\n").unwrap();
    let out = push_as(&work, "core change", "");
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn pre_receive_sealed_and_layer_file_need_owner() {
    let (_tmp, _mono, work) = server();
    fs::write(work.join("core/LICENSE"), "v2\n").unwrap();
    let out = push_as(&work, "license", "@platform-team");
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(err.contains("E10\tcore\tcore/LICENSE\t"), "{err}");
    assert!(
        err.contains("sealed path needs an owner (@core-team)"),
        "{err}"
    );
    assert!(
        push_env(&work, "@platform-team @core-team")
            .status
            .success()
    );

    fs::write(work.join("platform/LAYER.toml"), "include = [\"core\"]\n").unwrap();
    let out = push_as(&work, "drop readonly", "@web-team");
    assert!(stderr(&out).contains("E10\tplatform\tplatform/LAYER.toml"));
    assert!(push_env(&work, "@platform-team").status.success());

    // A new layer inside core takes files from core: core's owners decide.
    fs::write(work.join("core/conf.d/LAYER.toml"), "owners = [\"@x\"]\n").unwrap();
    let out = push_as(&work, "new layer", "@x");
    assert!(stderr(&out).contains("E10\tcore\tcore/conf.d/LAYER.toml"));

    let out = push_env(&work, "");
    assert!(stderr(&out).contains("E10\tcore\tcore/conf.d/LAYER.toml"));
}

#[test]
fn pre_receive_merge_checks_only_its_own_changes() {
    let (tmp, _mono, work) = server();
    git(&work, &["branch", "feature"]);
    fs::write(work.join("core/LICENSE"), "v2\n").unwrap();
    assert!(push_as(&work, "license", "@core-team").status.success());

    let other = tmp.path().join("other");
    assert!(
        git(
            tmp.path(),
            &["clone", "-q", "-b", "main", "mono.git", "other"]
        )
        .status
        .success()
    );
    git(&other, &["config", "user.name", "t"]);
    git(&other, &["config", "user.email", "t@example.invalid"]);
    git(&other, &["reset", "-q", "--hard", "HEAD~1"]);
    fs::write(other.join("platform/server.txt"), "v2\n").unwrap();
    assert!(
        git(&other, &["commit", "-qam", "platform"])
            .status
            .success()
    );
    assert!(
        git(
            &other,
            &["pull", "-q", "--no-rebase", "--no-edit", "origin", "main"]
        )
        .status
        .success()
    );
    let out = push_env(&other, "@platform-team");
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn setup_records_layer_and_installs_hook() {
    let (tmp, repo) = fixture();
    let clone = tmp.path().join("clone");
    assert!(
        git(
            tmp.path(),
            &["clone", "-q", repo.to_str().unwrap(), "clone"]
        )
        .status
        .success()
    );
    git(&clone, &["config", "user.name", "t"]);
    git(&clone, &["config", "user.email", "t@example.invalid"]);
    assert!(!layer(&clone, &["setup", "nope"]).status.success());
    let out = layer(&clone, &["setup", "platform"]);
    assert!(out.status.success());
    assert_eq!(
        fs::read_to_string(clone.join(".git/layer")).unwrap(),
        "platform\n"
    );
    assert!(clone.join(".git/hooks/pre-commit").exists());
    assert!(
        clone.join("platform/web/app.txt").exists(),
        "no sparse-checkout"
    );
    fs::write(clone.join("core/LICENSE"), "changed\n").unwrap();
    let out = git(&clone, &["commit", "-qam", "edit core"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("E9\tplatform\tcore/LICENSE"));
}

#[test]
fn pre_receive_checks_every_commit() {
    let (_tmp, mono, work) = server();
    let before = stdout(&git(&mono, &["rev-parse", "main"]));
    fs::write(work.join("platform/.layer/tree/core/new.txt"), "x\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(git(&work, &["commit", "-qm", "bad"]).status.success());
    let bad = stdout(&git(&work, &["rev-parse", "--short=12", "HEAD"]));
    // The next commit fixes it: the tip has no error, the push is refused.
    assert!(
        git(&work, &["rm", "-q", "platform/.layer/tree/core/new.txt"])
            .status
            .success()
    );
    assert!(git(&work, &["commit", "-qm", "fix"]).status.success());
    let out = push_env(&work, "@platform-team");
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains(&format!("E4\tplatform\tcore/new.txt\tnew file in core outside a drop-in directory\t({} in refs/heads/main)", bad.trim())),
        "{err}"
    );
    assert_eq!(stdout(&git(&mono, &["rev-parse", "main"])), before);
}

#[test]
fn pre_receive_layer_dir_needs_owner() {
    let (_tmp, _mono, work) = server();
    fs::write(
        work.join("platform/.layer/tree/core/config.yaml"),
        "log: json\nworkers: 8\nport: 8080\n",
    )
    .unwrap();
    let out = push_as(&work, "edit platform override", "@product-team");
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("E10\tplatform\tplatform/.layer/tree/core/config.yaml\t"),
        "{err}"
    );
    assert!(
        err.contains(".layer/ path needs an owner (@platform-team)"),
        "{err}"
    );
    assert!(push_env(&work, "@platform-team").status.success());
}
