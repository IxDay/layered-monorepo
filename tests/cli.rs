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
    let ok = Command::new(root().join("fixtures/build.sh"))
        .arg(&repo)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "fixtures/build.sh failed");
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
        ":[::core/:exclude[::core/.layer/],\
         ::platform/:exclude[::platform/.layer/,::platform/web/]]\n"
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
