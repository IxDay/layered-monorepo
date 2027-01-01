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
    layer_env(repo, args, &[])
}

/// `layer` with more environment variables.
fn layer_env(repo: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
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
        .envs(env.iter().copied())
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
    for id in ["core", "platform", "platform/web", "product", "vault"] {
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

/// The fixture records of platform and product have no `from`: they are
/// old records, and `rebase_merges_stale_override` rebases one of them.
#[test]
fn override_of_a_middle_override_follows_the_middle_layer() {
    let (_tmp, repo) = fixture();
    // product sees core/config.yaml of platform (port 8080), not of core.
    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let out = layer(&repo, &["override", "core/config.yaml"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let mine = repo.join("product/.layer/tree/core/config.yaml");
    assert_eq!(
        fs::read_to_string(&mine).unwrap(),
        "log: json\nworkers: 4\nport: 8080\n"
    );
    let base = blob(&repo, "HEAD:platform/.layer/tree/core/config.yaml");
    let contrib = fs::read_to_string(repo.join("product/.layer/contrib.toml")).unwrap();
    let rec = format!(
        "[[override]]\npath = \"core/config.yaml\"\nfrom = \"platform\"\nbase = \"{base}\"\n"
    );
    assert!(contrib.starts_with(&rec), "{contrib}");
    fs::write(&mine, "log: debug\nworkers: 4\nport: 8080\n").unwrap();
    assert!(git(&repo, &["add", "-A"]).status.success());
    assert!(
        git(&repo, &["commit", "-qm", "product override"])
            .status
            .success()
    );
    // The change of core is below platform: only platform is stale.
    let check = stdout(&layer(&repo, &["check"]));
    assert_eq!(check, "W1\tplatform\tcore/config.yaml\tstale override\n");

    // platform takes the new port of core: now product is stale.
    assert!(layer(&repo, &["checkout", "platform"]).status.success());
    assert!(layer(&repo, &["rebase"]).status.success());
    assert!(
        git(&repo, &["commit", "-qam", "platform rebase"])
            .status
            .success()
    );
    let check = stdout(&layer(&repo, &["check"]));
    assert_eq!(check, "W1\tproduct\tcore/config.yaml\tstale override\n");
    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let out = layer(&repo, &["rebase"]);
    assert_eq!(
        stdout(&out),
        "merged\tcore/config.yaml\n",
        "{}",
        stderr(&out)
    );
    assert_eq!(
        fs::read_to_string(&mine).unwrap(),
        "log: debug\nworkers: 4\nport: 9090\n"
    );
    let base = blob(&repo, "HEAD:platform/.layer/tree/core/config.yaml");
    let contrib = fs::read_to_string(repo.join("product/.layer/contrib.toml")).unwrap();
    let rec = format!(
        "[[override]]\npath = \"core/config.yaml\"\nfrom = \"platform\"\nbase = \"{base}\"\n"
    );
    assert!(contrib.starts_with(&rec), "{contrib}");
    assert!(
        git(&repo, &["commit", "-qam", "product rebase"])
            .status
            .success()
    );
    let check = layer(&repo, &["check"]);
    assert_eq!(stdout(&check), "");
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
fn rebase_refreshes_a_stale_whiteout_only_with_accept() {
    let (_tmp, repo) = fixture();
    // core changes the file that product whites out (an old record).
    fs::write(repo.join("core/legacy.txt"), "old feature v2\n").unwrap();
    assert!(git(&repo, &["commit", "-qam", "core"]).status.success());
    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let file = repo.join("product/.layer/contrib.toml");
    let before = fs::read_to_string(&file).unwrap();
    let old = blob(&repo, "HEAD~:core/legacy.txt");
    let new = blob(&repo, "HEAD:core/legacy.txt");
    // Without --accept: W1 names the change, exit 1, no change.
    let out = layer(&repo, &["rebase"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        format!(
            "W1\tproduct\tcore/legacy.txt\tstale whiteout: the lower content changed from core \
             {} to core {}; review it, then rebase it with --accept\n",
            &old[..12],
            &new[..12]
        )
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
    // With --accept: the record follows the new file; it stays an old record.
    let out = layer(&repo, &["rebase", "--accept", "core/legacy.txt"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "accepted\tcore/legacy.txt\twhiteout now hides core {}\n",
            &new[..12]
        )
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        before.replace(&old, &new)
    );
    assert!(git(&repo, &["commit", "-qam", "accept"]).status.success());
    let check = stdout(&layer(&repo, &["check"]));
    // vault overrides core/legacy.txt too: the core change makes it stale.
    assert_eq!(
        check,
        "W1\tplatform\tcore/config.yaml\tstale override\n\
         W1\tvault\tcore/legacy.txt\tstale override\n"
    );
    let view = stdout(&layer(&repo, &["view", "product"]));
    assert!(!view.contains("core/legacy.txt"), "{view}");
    // A path with no record of the layer is an error.
    let out = layer(&repo, &["rebase", "core/LICENSE"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("product has no override or whiteout at core/LICENSE"));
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

fn blob(repo: &Path, rev_path: &str) -> String {
    stdout(&git(repo, &["rev-parse", rev_path]))
        .trim()
        .to_string()
}

#[test]
fn whiteout_creates_record_and_hides_file() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let out = layer(&repo, &["whiteout", "core/conf.d/10-core.conf"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = repo.join("product/.layer/contrib.toml");
    assert_eq!(
        stdout(&out),
        format!("whiteout\tcore/conf.d/10-core.conf\t{}\n", file.display())
    );
    let contrib = fs::read_to_string(&file).unwrap();
    let base = blob(&repo, "HEAD:core/conf.d/10-core.conf");
    assert!(
        contrib.ends_with(&format!(
            "[[whiteout]]\npath = \"core/conf.d/10-core.conf\"\nfrom = \"core\"\nbase = \"{base}\"\n"
        )),
        "{contrib}"
    );
    assert!(contrib.contains("path = \"core/legacy.txt\""), "{contrib}");
    assert!(git(&repo, &["commit", "-qam", "whiteout"]).status.success());
    let view = stdout(&layer(&repo, &["view", "product"]));
    assert!(!view.contains("core/conf.d/10-core.conf"), "{view}");
    let check = layer(&repo, &["check"]);
    assert_eq!(
        stdout(&check),
        fs::read_to_string(root().join("fixtures/expected/check.tsv")).unwrap()
    );
}

#[test]
fn whiteout_replaces_own_contribution() {
    let (_tmp, repo) = fixture();
    // platform overrides core/config.yaml: the whiteout replaces it.
    let out = layer(
        &repo,
        &["whiteout", "--layer", "platform", "core/config.yaml"],
    );
    assert!(out.status.success());
    assert!(!repo.join("platform/.layer/tree/core/config.yaml").exists());
    let contrib = fs::read_to_string(repo.join("platform/.layer/contrib.toml")).unwrap();
    let base = blob(&repo, "HEAD:core/config.yaml");
    assert_eq!(
        contrib,
        format!("[[whiteout]]\npath = \"core/config.yaml\"\nfrom = \"core\"\nbase = \"{base}\"\n")
    );
    // product: a whiteout of its slot fill, then an override of its
    // whiteout. The last record left goes, so contrib.toml goes too.
    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let out = layer(&repo, &["whiteout", "core/branding/logo.txt"]);
    assert!(out.status.success());
    assert!(
        !repo
            .join("product/.layer/tree/core/branding/logo.txt")
            .exists()
    );
    // The commands read contributions from HEAD: commit first.
    assert!(
        git(&repo, &["commit", "-qam", "whiteouts"])
            .status
            .success()
    );
    let out = layer(&repo, &["override", "core/legacy.txt"]);
    assert!(out.status.success());
    assert_eq!(
        fs::read_to_string(repo.join("product/.layer/tree/core/legacy.txt")).unwrap(),
        "old feature\n"
    );
    let out = layer(&repo, &["override", "core/branding/logo.txt"]);
    assert!(out.status.success());
    assert!(stdout(&out).starts_with("slot\tcore/branding/logo.txt\t"));
    let contrib = fs::read_to_string(repo.join("product/.layer/contrib.toml")).unwrap();
    assert!(!contrib.contains("whiteout"), "{contrib}");
    assert!(git(&repo, &["add", "-A"]).status.success());
    assert!(git(&repo, &["commit", "-qm", "swap"]).status.success());
    // The new whiteout has the current lower blob as base: no W1 left.
    let check = layer(&repo, &["check"]);
    assert!(check.status.success());
    assert_eq!(stdout(&check), "");
}

#[test]
fn whiteout_refusals() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let cases = [
        ("core/LICENSE", "E2\tproduct\tcore/LICENSE\t"),
        ("core/LAYER.toml", "E2\tproduct\tcore/LAYER.toml\t"),
        ("product/main.txt", "E1\tproduct\tproduct/main.txt\t"),
        ("core/nope.txt", "E5\tproduct\tcore/nope.txt\t"),
        // A drop-in of product itself has no lower file.
        (
            "core/conf.d/20-product.conf",
            "E5\tproduct\tcore/conf.d/20-product.conf\t",
        ),
        (
            "core/legacy.txt",
            "product already whites out core/legacy.txt",
        ),
    ];
    for (path, want) in cases {
        let out = layer(&repo, &["whiteout", path]);
        assert!(!out.status.success(), "{path}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with(&format!("layer: {want}")), "{path}: {err}");
    }
    assert!(stdout(&git(&repo, &["status", "--porcelain"])).is_empty());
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
    assert!(!clone.join("product/.layer").exists());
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
        ":[::core/,::platform/:exclude[::platform/web/]]\n"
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

#[test]
fn josh_filter_remap_puts_the_layer_at_the_root() {
    let (_tmp, repo) = fixture();
    let out = layer(&repo, &["josh-filter", "--remap", "product"]);
    assert!(out.status.success());
    assert_eq!(
        stdout(&out),
        ":[::core/,::platform/:exclude[::platform/web/],::platform/web/,:/product]\n"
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
    install_hook(&mono, "pre-receive", "exec layer hook pre-receive");
    install_hook(&mono, "post-receive", "exec layer hook post-receive");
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

/// Write the Git hook `name` of the bare repo `mono`: a shell script.
fn install_hook(mono: &Path, name: &str, script: &str) {
    let hook = mono.join("hooks").join(name);
    fs::write(&hook, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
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

/// Spec §4.1: a second record for one path is E8 at the path. The hook
/// refuses a push that adds one. A duplicate already on main keeps its
/// view and does not block other pushes; an equal copy is no duplicate.
#[test]
fn pre_receive_refuses_a_new_duplicate_record() {
    let (_tmp, mono, work) = server();
    let before = stdout(&git(&mono, &["rev-parse", "main"]));
    let file = work.join("platform/.layer/contrib.toml");
    let rec = fs::read_to_string(&file).unwrap();
    let base = blob(&work, "HEAD:core/config.yaml");
    let dup = format!(
        "{rec}\n[[override]]\npath = \"core/config.yaml\"\nfrom = \"core\"\nbase = \"{base}\"\n"
    );
    fs::write(&file, &dup).unwrap();
    let out = push_as(&work, "dup", "@platform-team");
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains(
            "E8\tplatform\tcore/config.yaml\t2 records for one path in \
             platform/.layer/contrib.toml (override, override): keep one"
        ),
        "{}",
        stderr(&out)
    );
    assert_eq!(stdout(&git(&mono, &["rev-parse", "main"])), before);

    // The same duplicate pushed with the hook off: it stays on main.
    let hook = mono.join("hooks/pre-receive");
    let off = mono.join("hooks/off");
    fs::rename(&hook, &off).unwrap();
    assert!(push_env(&work, "@platform-team").status.success());
    fs::rename(&off, &hook).unwrap();
    // The E8 takes the place of the W1; the view keeps the override.
    let check = layer(&work, &["check"]);
    assert_eq!(
        stdout(&check),
        "E8\tplatform\tcore/config.yaml\t2 records for one path in \
         platform/.layer/contrib.toml (override, override): keep one\n"
    );
    let view = stdout(&layer(&work, &["view", "platform"]));
    assert!(
        view.contains("core/config.yaml\tplatform\toverride\n"),
        "{view}"
    );
    // Other pushes pass, also one that adds an equal copy of a record.
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    let out = push_as(&work, "unrelated", "@platform-team");
    assert!(out.status.success(), "{}", stderr(&out));
    fs::write(&file, format!("{dup}{rec}")).unwrap();
    let out = push_as(&work, "equal copy", "@platform-team");
    assert!(out.status.success(), "{}", stderr(&out));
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

    fs::write(
        work.join("platform/LAYER.toml"),
        "include = [\"core\"]\nowners = [\"@platform-team\"]\n",
    )
    .unwrap();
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

/// Push a refspec; `env` sets (Some) or removes (None) variables.
fn push_ref(work: &Path, refspec: &str, env: &[(&str, Option<&str>)]) -> Output {
    let path = format!(
        "{}:{}",
        Path::new(BIN).parent().unwrap().display(),
        std::env::var("PATH").unwrap()
    );
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(work)
        .args(["push", "-q", "origin", refspec])
        .env("PATH", path);
    for (k, v) in env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    cmd.output().unwrap()
}

fn as_owner(o: &str) -> [(&str, Option<&str>); 1] {
    [("LAYER_OWNERS", Some(o))]
}

fn rev(work: &Path, r: &str) -> String {
    stdout(&git(work, &["rev-parse", r])).trim().to_string()
}

/// A merge commit with the current index as tree; returns its ID.
fn merge_commit(work: &Path, tree: &str, parents: &[&str]) -> String {
    let mut args = vec!["commit-tree", tree, "-m", "merge"];
    for p in parents {
        args.extend(["-p", p]);
    }
    stdout(&git(work, &args)).trim().to_string()
}

#[test]
fn pre_receive_orphan_commit_needs_owner() {
    let (_tmp, _mono, work) = server();
    assert!(
        git(&work, &["checkout", "-q", "--orphan", "o"])
            .status
            .success()
    );
    fs::write(work.join("core/LICENSE"), "orphan\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(git(&work, &["commit", "-qm", "orphan"]).status.success());
    for refspec in ["o:refs/heads/o", "+o:main"] {
        let out = push_ref(&work, refspec, &as_owner("@platform-team"));
        assert!(!out.status.success(), "{refspec}");
        assert!(
            stderr(&out).contains("E10\tcore\tcore/LICENSE\t"),
            "{}",
            stderr(&out)
        );
    }
    for refspec in ["o:refs/heads/o", "+o:main"] {
        let out = push_ref(&work, refspec, &as_owner("@core-team"));
        assert!(out.status.success(), "{refspec}: {}", stderr(&out));
    }
}

#[test]
fn pre_receive_merge_of_orphan_needs_owner() {
    let (_tmp, _mono, work) = server();
    let main = rev(&work, "main");
    assert!(
        git(&work, &["checkout", "-q", "--orphan", "o"])
            .status
            .success()
    );
    fs::write(work.join("core/LICENSE"), "orphan\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(git(&work, &["commit", "-qm", "orphan"]).status.success());
    let tree = rev(&work, "o^{tree}");
    let m = merge_commit(&work, &tree, &[&main, "o"]);
    let refspec = format!("{m}:refs/heads/main");
    let out = push_ref(&work, &refspec, &as_owner("@platform-team"));
    assert!(
        stderr(&out).contains("E10\tcore\tcore/LICENSE\t"),
        "{}",
        stderr(&out)
    );
    assert!(
        push_ref(&work, &refspec, &as_owner("@core-team"))
            .status
            .success()
    );
}

#[test]
fn pre_receive_merge_with_old_sealed_file_needs_owner() {
    let (_tmp, _mono, work) = server();
    fs::write(work.join("core/LICENSE"), "v2\n").unwrap();
    assert!(push_as(&work, "license v2", "@core-team").status.success());
    // Merge the old parent back and take its LICENSE.
    assert!(
        git(&work, &["checkout", "-q", "main~1", "--", "core/LICENSE"])
            .status
            .success()
    );
    let tree = stdout(&git(&work, &["write-tree"])).trim().to_string();
    let m = merge_commit(&work, &tree, &["main", "main~1"]);
    let refspec = format!("{m}:refs/heads/main");
    let out = push_ref(&work, &refspec, &as_owner("@platform-team"));
    assert!(
        stderr(&out).contains("E10\tcore\tcore/LICENSE\t"),
        "{}",
        stderr(&out)
    );
    assert!(
        push_ref(&work, &refspec, &as_owner("@core-team"))
            .status
            .success()
    );
}

#[test]
fn pre_receive_force_push_revert_needs_owner() {
    let (_tmp, _mono, work) = server();
    let toml = fs::read_to_string(work.join("core/LAYER.toml")).unwrap();
    fs::write(
        work.join("core/LAYER.toml"),
        toml.replace("[\"@core-team\"]", "[\"@core-team\", \"@ops\"]"),
    )
    .unwrap();
    assert!(push_as(&work, "add owner", "@core-team").status.success());
    // No new commit: the server already has main~1.
    let out = push_ref(&work, "+HEAD~1:main", &as_owner("@platform-team"));
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("E10\tcore\tcore/LAYER.toml\t"),
        "{}",
        stderr(&out)
    );
    assert!(
        push_ref(&work, "+HEAD~1:main", &as_owner("@ops"))
            .status
            .success()
    );
}

#[test]
fn pre_receive_owners_inherit_from_containing_layers() {
    let (_tmp, _mono, work) = server();
    fs::create_dir_all(work.join("core/sub")).unwrap();
    fs::write(work.join("core/sub/LAYER.toml"), "owners = []\n").unwrap();
    fs::write(work.join("core/sub/a.txt"), "a\n").unwrap();
    let out = push_as(&work, "new layer", "@core-team");
    assert!(out.status.success(), "{}", stderr(&out));
    fs::write(
        work.join("core/sub/LAYER.toml"),
        "owners = []\ninclude = []\n",
    )
    .unwrap();
    let out = push_as(&work, "edit layer", "@x");
    assert!(
        stderr(&out).contains("E10\tcore/sub\tcore/sub/LAYER.toml\t"),
        "{}",
        stderr(&out)
    );
    assert!(push_env(&work, "@core-team").status.success());
}

#[test]
fn pre_receive_fails_closed_without_owners_env() {
    let (_tmp, _mono, work) = server();
    fs::write(work.join("core/LICENSE"), "v2\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "license"]).status.success());
    let out = push_ref(&work, "HEAD:main", &[("LAYER_OWNERS", None)]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("LAYER_OWNERS not set"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn pre_receive_merge_of_main_keeps_errors_of_main() {
    let (_tmp, mono, work) = server();
    assert!(
        push_ref(&work, "main:refs/heads/b", &as_owner(""))
            .status
            .success()
    );
    // An error lands on main with the hook off.
    let hook = mono.join("hooks/pre-receive");
    let off = mono.join("hooks/off");
    fs::rename(&hook, &off).unwrap();
    fs::write(work.join("product/.layer/tree/core/new.txt"), "x\n").unwrap();
    assert!(push_as(&work, "e4", "").status.success());
    fs::rename(&off, &hook).unwrap();
    // Branch b merges main: the E4 comes from a parent, it is not new.
    assert!(
        git(&work, &["checkout", "-q", "-b", "b", "main~1"])
            .status
            .success()
    );
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "platform"]).status.success());
    assert!(
        git(&work, &["merge", "-q", "--no-edit", "main"])
            .status
            .success()
    );
    let out = push_ref(&work, "b:refs/heads/b", &as_owner("@product-team"));
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn pre_receive_refuses_default_branch_delete() {
    let (_tmp, _mono, work) = server();
    assert!(
        push_ref(&work, "main:refs/heads/b", &as_owner(""))
            .status
            .success()
    );
    assert!(
        push_ref(&work, ":refs/heads/b", &as_owner(""))
            .status
            .success()
    );
    let out = push_ref(&work, ":refs/heads/main", &as_owner("@core-team"));
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("default branch cannot be deleted"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn pre_receive_limits_full_checks() {
    let (_tmp, _mono, work) = server();
    for i in 0..3 {
        fs::write(
            work.join("product/.layer/tree/core/conf.d/20-product.conf"),
            format!("{i}\n"),
        )
        .unwrap();
        assert!(git(&work, &["commit", "-qam", "drop-in"]).status.success());
    }
    let env = [
        ("LAYER_OWNERS", Some("@product-team")),
        ("LAYER_MAX_CHECKS", Some("2")),
    ];
    let out = push_ref(&work, "HEAD:main", &env);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("push it in parts"),
        "{}",
        stderr(&out)
    );
    let env = [("LAYER_OWNERS", Some("@product-team"))];
    assert!(push_ref(&work, "HEAD:main", &env).status.success());
}

#[test]
fn setup_refuses_paths_the_josh_filter_drops() {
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
    let filter = stdout(&layer(&repo, &["josh-filter", "platform"]));
    let url = format!("http://127.0.0.1:1/mono.git{}.git", filter.trim());
    assert!(
        git(&clone, &["remote", "set-url", "origin", &url])
            .status
            .success()
    );
    assert!(layer(&clone, &["setup", "platform"]).status.success());
    assert_eq!(
        fs::read_to_string(clone.join(".git/layer-excluded")).unwrap(),
        "+core/\n+platform/\n-platform/web/\n"
    );
    fs::write(clone.join("platform/web/new.txt"), "x\n").unwrap();
    git(&clone, &["add", "-A"]);
    let out = git(&clone, &["commit", "-qm", "into web"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("E9\tplatform\tplatform/web/new.txt\tin platform/web/"),
        "{}",
        stderr(&out)
    );
}

#[test]
// Spec §3.3: the `.layer/` of each writable layer, not only of L.
fn pre_commit_allows_layer_dir_of_writable_layer() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "platform/web"]).status.success());
    fs::write(repo.join("platform/.layer/tree/core/config.yaml"), "x\n").unwrap();
    let out = git(&repo, &["commit", "-qam", "edit platform override"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn pre_commit_refuses_layer_dir_of_read_only_layer() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "platform"]).status.success());
    fs::create_dir_all(repo.join("core/.layer")).unwrap();
    fs::write(repo.join("core/.layer/contrib.toml"), "").unwrap();
    assert!(git(&repo, &["add", "-A"]).status.success());
    let out = git(&repo, &["commit", "-qm", "edit core .layer"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("not writable from platform"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn setup_allows_a_nested_layer_the_filter_includes() {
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
    let filter = stdout(&layer(&repo, &["josh-filter", "platform/web"]));
    let url = format!("http://127.0.0.1:1/mono.git{}.git", filter.trim());
    assert!(
        git(&clone, &["remote", "set-url", "origin", &url])
            .status
            .success()
    );
    assert!(layer(&clone, &["setup", "platform/web"]).status.success());
    fs::write(clone.join("platform/web/app.txt"), "v2\n").unwrap();
    fs::write(clone.join("platform/server.txt"), "v2\n").unwrap();
    let out = git(&clone, &["commit", "-qam", "web+platform"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

// Spec §3.3: the model A filter keeps the `.layer/` of every closure layer,
// so the hook allows a writable one and refuses a read-only one (E9).
#[test]
fn setup_allows_layer_dir_of_writable_included_layer() {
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
    let filter = stdout(&layer(&repo, &["josh-filter", "platform/web"]));
    let url = format!("http://127.0.0.1:1/mono.git{}.git", filter.trim());
    assert!(
        git(&clone, &["remote", "set-url", "origin", &url])
            .status
            .success()
    );
    assert!(layer(&clone, &["setup", "platform/web"]).status.success());
    assert_eq!(
        fs::read_to_string(clone.join(".git/layer-excluded")).unwrap(),
        "+core/\n+platform/\n-platform/web/\n+platform/web/\n"
    );
    fs::write(clone.join("platform/.layer/tree/core/config.yaml"), "x\n").unwrap();
    git(&clone, &["add", "-A"]);
    let out = git(&clone, &["commit", "-qm", "edit platform override"]);
    assert!(out.status.success(), "{}", stderr(&out));

    fs::create_dir_all(clone.join("core/.layer")).unwrap();
    fs::write(clone.join("core/.layer/contrib.toml"), "").unwrap();
    git(&clone, &["add", "-A"]);
    let out = git(&clone, &["commit", "-qm", "edit core .layer"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains(
            "E9\tplatform/web\tcore/.layer/contrib.toml\tnot writable from platform/web (owned by core)"
        ),
        "{}",
        stderr(&out)
    );
}

/// A clone with the tree that `josh-filter --remap product` gives (checked
/// with josh-filter 26.8.28): product's own files at the root, the other
/// layers at their layer IDs with their `.layer/`. Its origin URL has the
/// remap filter, as a josh-proxy clone would.
fn remapped_clone() -> (tempfile::TempDir, PathBuf, PathBuf) {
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
    git(&clone, &["config", "commit.gpgsign", "false"]);
    let mv = git(
        &clone,
        &[
            "mv",
            "product/LAYER.toml",
            "product/main.txt",
            "product/.layer",
            ".",
        ],
    );
    assert!(mv.status.success(), "{}", stderr(&mv));
    // vault is not in the closure of product: the filter drops it.
    let rm = git(&clone, &["rm", "-rq", "vault"]);
    assert!(rm.status.success(), "{}", stderr(&rm));
    assert!(git(&clone, &["commit", "-qm", "remap"]).status.success());
    let filter = stdout(&layer(&repo, &["josh-filter", "--remap", "product"]));
    let url = format!("http://127.0.0.1:1/mono.git{}.git", filter.trim());
    assert!(
        git(&clone, &["remote", "set-url", "origin", &url])
            .status
            .success()
    );
    (tmp, repo, clone)
}

#[test]
fn setup_checks_the_remapped_layout() {
    let (_tmp, repo, clone) = remapped_clone();
    let out = layer(&clone, &["setup", "product"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--remap"), "{}", stderr(&out));
    let out = layer(&repo, &["setup", "--remap", "product"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("has repo paths"), "{}", stderr(&out));

    let out = layer(&clone, &["setup", "--remap", "product"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(clone.join(".git/layer-remap")).unwrap(),
        "product\n"
    );
    assert_eq!(
        fs::read_to_string(clone.join(".git/layer-excluded")).unwrap(),
        "+core/\n+platform/\n-platform/web/\n+platform/web/\n+\n"
    );
}

#[test]
fn pre_commit_maps_remapped_clone_paths() {
    let (_tmp, _repo, clone) = remapped_clone();
    assert!(
        layer(&clone, &["setup", "--remap", "product"])
            .status
            .success()
    );
    // Own files at the root and a writable included layer.
    fs::write(clone.join("main.txt"), "v2\n").unwrap();
    fs::write(clone.join("platform/server.txt"), "v2\n").unwrap();
    fs::write(clone.join(".layer/tree/core/branding/logo.txt"), "v2\n").unwrap();
    let out = git(&clone, &["commit", "-qam", "product+platform"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // Read-only core: refused, reported with the clone path.
    fs::write(clone.join("core/LICENSE"), "changed\n").unwrap();
    let out = git(&clone, &["commit", "-qam", "edit core"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out)
            .contains("E9\tproduct\tcore/LICENSE\tnot writable from product (owned by core)"),
        "{}",
        stderr(&out)
    );
    git(&clone, &["checkout", "-q", "core/LICENSE"]);

    // The `.layer/` of an included layer: writable platform, read-only core.
    fs::write(clone.join("platform/.layer/tree/core/config.yaml"), "v2\n").unwrap();
    let out = git(&clone, &["commit", "-qam", "platform .layer"]);
    assert!(out.status.success(), "{}", stderr(&out));
    fs::create_dir_all(clone.join("core/.layer")).unwrap();
    fs::write(clone.join("core/.layer/contrib.toml"), "").unwrap();
    git(&clone, &["add", "-A"]);
    let out = git(&clone, &["commit", "-qm", "core .layer"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains(
            "E9\tproduct\tcore/.layer/contrib.toml\tnot writable from product (owned by core)"
        ),
        "{}",
        stderr(&out)
    );
}

#[test]
fn view_and_override_use_remapped_clone_paths() {
    let (_tmp, _repo, clone) = remapped_clone();
    assert!(
        layer(&clone, &["setup", "--remap", "product"])
            .status
            .success()
    );
    // The clone has the `.layer/` of every closure layer, so its view is
    // the full view (with the platform override), at clone paths.
    let view = stdout(&layer(&clone, &["view", "product"]));
    let expected = fs::read_to_string(root().join("fixtures/expected/views/product.tsv"))
        .unwrap()
        .replace("product/LAYER.toml", "LAYER.toml")
        .replace("product/main.txt", "main.txt");
    let sorted = |s: &str| {
        let mut l: Vec<String> = s.lines().map(str::to_string).collect();
        l.sort();
        l
    };
    assert_eq!(sorted(&view), sorted(&expected));

    let out = layer(&clone, &["override", "core/conf.d/10-core.conf"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(clone.join(".layer/tree/core/conf.d/10-core.conf")).unwrap(),
        "core=1\n"
    );
    let contrib = fs::read_to_string(clone.join(".layer/contrib.toml")).unwrap();
    assert!(
        contrib.contains("path = \"core/conf.d/10-core.conf\""),
        "{contrib}"
    );
    assert!(!clone.join("product/.layer").exists());
    git(&clone, &["add", "-A"]);
    let out = git(&clone, &["commit", "-qm", "override"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let view = stdout(&layer(&clone, &["view", "product"]));
    assert!(
        view.contains("core/conf.d/10-core.conf\tproduct\toverride\n"),
        "{view}"
    );

    // The lower content of core/config.yaml is the platform override, not
    // the file of core: the clone has `platform/.layer/`.
    let out = layer(&clone, &["override", "core/config.yaml"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(clone.join(".layer/tree/core/config.yaml")).unwrap(),
        "log: json\nworkers: 4\nport: 8080\n"
    );
    let contrib = fs::read_to_string(clone.join(".layer/contrib.toml")).unwrap();
    assert!(contrib.contains("from = \"platform\""), "{contrib}");

    // A writable included layer: its `.layer/` is at its layer ID.
    let out = layer(
        &clone,
        &[
            "override",
            "--layer",
            "platform",
            "core/conf.d/10-core.conf",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        clone
            .join("platform/.layer/tree/core/conf.d/10-core.conf")
            .exists()
    );
    let contrib = fs::read_to_string(clone.join("platform/.layer/contrib.toml")).unwrap();
    assert!(
        contrib.contains("path = \"core/conf.d/10-core.conf\""),
        "{contrib}"
    );
    let out = layer(&clone, &["checkout", "product"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("does not work in a remapped clone of product"),
        "{}",
        stderr(&out)
    );
}

/// A commit of core that reaches the clone (read-only for product, so
/// without the hook, as a pull would bring it).
fn commit_core(clone: &Path, path: &str, text: &str) {
    fs::write(clone.join(path), text).unwrap();
    let out = git(clone, &["commit", "-qam", "core", "--no-verify"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

/// A remapped clone of product with an override of
/// core/conf.d/10-core.conf (line `a` changed to `A`), made stale by a
/// change of core to `then`.
fn remapped_stale_override(then: &str) -> (tempfile::TempDir, PathBuf) {
    let (tmp, _repo, clone) = remapped_clone();
    assert!(
        layer(&clone, &["setup", "--remap", "product"])
            .status
            .success()
    );
    let conf = "core/conf.d/10-core.conf";
    commit_core(&clone, conf, "a\nb\nc\nd\n");
    let out = layer(&clone, &["override", conf]);
    assert!(out.status.success(), "{}", stderr(&out));
    fs::write(clone.join(".layer/tree").join(conf), "A\nb\nc\nd\n").unwrap();
    git(&clone, &["add", "-A"]);
    let out = git(&clone, &["commit", "-qm", "override"]);
    assert!(out.status.success(), "{}", stderr(&out));
    commit_core(&clone, conf, then);
    let check = stdout(&layer(&clone, &["check"]));
    assert!(
        check.contains(&format!("W1\tproduct\t{conf}\tstale override")),
        "{check}"
    );
    (tmp, clone)
}

#[test]
fn rebase_merges_a_stale_override_in_a_remapped_clone() {
    let (_tmp, clone) = remapped_stale_override("a\nb\nc\nD\n");
    let conf = "core/conf.d/10-core.conf";
    // `core` is an included layer: a directory argument keeps its path.
    let out = layer(&clone, &["rebase", "core"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), format!("merged\t{conf}\n"));
    assert_eq!(
        fs::read_to_string(clone.join(".layer/tree").join(conf)).unwrap(),
        "A\nb\nc\nD\n"
    );
    let base = blob(&clone, &format!("HEAD:{conf}"));
    let contrib = fs::read_to_string(clone.join(".layer/contrib.toml")).unwrap();
    assert!(
        contrib.contains(&format!(
            "path = \"{conf}\"\nfrom = \"core\"\nbase = \"{base}\"\n"
        )),
        "{contrib}"
    );
    assert!(!clone.join("product/.layer").exists());
    let out = git(&clone, &["commit", "-qam", "rebase"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let check = stdout(&layer(&clone, &["check"]));
    assert!(!check.contains(conf), "{check}");
}

#[test]
fn rebase_conflict_in_a_remapped_clone_keeps_markers() {
    let (_tmp, clone) = remapped_stale_override("X\nb\nc\nd\n");
    let conf = "core/conf.d/10-core.conf";
    let out = layer(&clone, &["rebase", "core/conf.d"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let file = clone.join(".layer/tree").join(conf);
    assert_eq!(
        stdout(&out),
        format!(
            "E7\tproduct\t{conf}\tconflict: resolve the markers in {}\n",
            file.display()
        )
    );
    let text = fs::read_to_string(&file).unwrap();
    assert!(
        text.starts_with("<<<<<<< override\nA\n=======\nX\n>>>>>>> lower\n"),
        "{text}"
    );
    // Another layer: the filter drops its `.layer/`.
    let out = layer(&clone, &["rebase", "--layer", "platform"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("remapped view of product"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn rebase_accepts_a_stale_whiteout_in_a_remapped_clone() {
    let (_tmp, _repo, clone) = remapped_clone();
    assert!(
        layer(&clone, &["setup", "--remap", "product"])
            .status
            .success()
    );
    let old = blob(&clone, "HEAD:core/legacy.txt");
    commit_core(&clone, "core/legacy.txt", "old feature v2\n");
    let new = blob(&clone, "HEAD:core/legacy.txt");
    let file = clone.join(".layer/contrib.toml");
    let before = fs::read_to_string(&file).unwrap();
    let out = layer(&clone, &["rebase"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        format!(
            "W1\tproduct\tcore/legacy.txt\tstale whiteout: the lower content changed from core \
             {} to core {}; review it, then rebase it with --accept\n",
            &old[..12],
            &new[..12]
        )
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
    let out = layer(&clone, &["rebase", "--accept", "core/legacy.txt"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "accepted\tcore/legacy.txt\twhiteout now hides core {}\n",
            &new[..12]
        )
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        before.replace(&old, &new)
    );
    let out = git(&clone, &["commit", "-qam", "accept"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let check = stdout(&layer(&clone, &["check"]));
    assert!(!check.contains("core/legacy.txt"), "{check}");
}

/// The plan comes from HEAD: a file it changes with an uncommitted change
/// stops the rebase before any write, with the path in the error.
#[test]
fn rebase_refuses_uncommitted_records_and_overrides() {
    let (_tmp, repo) = fixture();
    // A stale override of platform (fixture) and a stale whiteout of product.
    fs::write(repo.join("core/legacy.txt"), "old feature v2\n").unwrap();
    assert!(git(&repo, &["commit", "-qam", "core"]).status.success());

    assert!(layer(&repo, &["checkout", "product"]).status.success());
    let file = repo.join("product/.layer/contrib.toml");
    let old = blob(&repo, "HEAD~:core/legacy.txt");
    let dirty = fs::read_to_string(&file)
        .unwrap()
        .replace(&old, &"0".repeat(40));
    fs::write(&file, &dirty).unwrap();
    let out = layer(&repo, &["rebase", "--accept"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains(&format!("{} does not match HEAD", file.display())),
        "{}",
        stderr(&out)
    );
    assert!(
        stderr(&out).contains("whiteout record of core/legacy.txt"),
        "{}",
        stderr(&out)
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), dirty);
    git(&repo, &["checkout", "-q", "--", "."]);

    assert!(layer(&repo, &["checkout", "platform"]).status.success());
    let mine = repo.join("platform/.layer/tree/core/config.yaml");
    fs::write(&mine, "log: text\n").unwrap();
    let contrib = repo.join("platform/.layer/contrib.toml");
    let before = fs::read_to_string(&contrib).unwrap();
    let out = layer(&repo, &["rebase"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains(&format!("{} does not match HEAD", mine.display())),
        "{}",
        stderr(&out)
    );
    assert_eq!(fs::read_to_string(&mine).unwrap(), "log: text\n");
    assert_eq!(fs::read_to_string(&contrib).unwrap(), before);
}

/// Commit all changes in `repo`; returns the commit ID.
fn commit_all(repo: &Path, msg: &str) -> String {
    assert!(git(repo, &["add", "-A"]).status.success());
    assert!(git(repo, &["commit", "-qm", msg]).status.success());
    rev(repo, "HEAD")
}

/// `layer hook ci --base main --head HEAD` with extra args.
fn ci(repo: &Path, args: &[&str]) -> Output {
    let mut all = vec!["hook", "ci", "--base", "main", "--head", "HEAD"];
    all.extend(args);
    layer(repo, &all)
}

/// The fixture on a new branch `pr` from `main`.
fn pr_fixture() -> (tempfile::TempDir, PathBuf) {
    let (tmp, repo) = fixture();
    assert!(git(&repo, &["checkout", "-qb", "pr"]).status.success());
    (tmp, repo)
}

#[test]
fn ci_passes_a_clean_range() {
    let (_tmp, repo) = pr_fixture();
    fs::write(repo.join("platform/server.txt"), "v2\n").unwrap();
    fs::write(repo.join("platform/web/app.txt"), "v2\n").unwrap();
    commit_all(&repo, "platform+web");
    // Own files need no owner, so no owner names are needed.
    let out = ci(&repo, &[]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert_eq!(stdout(&out), "");
}

#[test]
fn ci_refuses_a_commit_that_adds_a_check_error() {
    let (_tmp, repo) = pr_fixture();
    fs::write(repo.join("platform/.layer/tree/core/new.txt"), "x\n").unwrap();
    let bad = commit_all(&repo, "bad");
    // A later fix does not hide the bad commit.
    assert!(
        git(&repo, &["rm", "-q", "platform/.layer/tree/core/new.txt"])
            .status
            .success()
    );
    commit_all(&repo, "fix");
    let out = ci(&repo, &["--author-owners", "@platform-team"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "E4\tplatform\tcore/new.txt\t{bad}\tnew file in core outside a drop-in directory\n"
        )
    );
}

#[test]
fn ci_refuses_a_non_owner_change_to_a_layer_file() {
    let (_tmp, repo) = pr_fixture();
    fs::write(
        repo.join("platform/LAYER.toml"),
        "include = [\"core\"]\nowners = [\"@platform-team\"]\n",
    )
    .unwrap();
    commit_all(&repo, "drop readonly");
    let out = ci(&repo, &["--author-owners", "@web-team,@alice"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        "E10\tplatform\tplatform/LAYER.toml\t\tlayer file needs an owner (@platform-team); author owns @alice,@web-team\n"
    );

    let out = ci(&repo, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).contains("no author owners given"),
        "{}",
        stdout(&out)
    );

    // --owners-from-env: unset fails closed; set to an owner passes.
    let run = |val: Option<&str>| {
        let mut cmd = Command::new(BIN);
        cmd.arg("--repo").arg(&repo);
        cmd.args(["hook", "ci", "--base", "main", "--head", "pr"]);
        cmd.args(["--owners-from-env", "PR_OWNERS"]);
        match val {
            Some(v) => cmd.env("PR_OWNERS", v),
            None => cmd.env_remove("PR_OWNERS"),
        };
        cmd.output().unwrap()
    };
    let out = run(None);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).contains("PR_OWNERS not set"),
        "{}",
        stdout(&out)
    );
    let out = run(Some("@alice @platform-team"));
    assert!(out.status.success(), "{}", stdout(&out));
}

#[test]
fn ci_reads_owners_from_base_not_head() {
    let (_tmp, repo) = pr_fixture();
    // The PR makes its author an owner, then uses that ownership.
    fs::write(
        repo.join("platform/LAYER.toml"),
        "include  = [\"core\"]\nreadonly = [\"core\"]\nowners   = [\"@platform-team\", \"@mallory\"]\n",
    )
    .unwrap();
    commit_all(&repo, "add owner");
    fs::write(
        repo.join("platform/.layer/tree/core/config.yaml"),
        "log: json\nworkers: 8\nport: 8080\n",
    )
    .unwrap();
    commit_all(&repo, "edit override");
    let out = ci(&repo, &["--author-owners", "@mallory"]);
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(
        text.contains(
            "E10\tplatform\tplatform/LAYER.toml\t\tlayer file needs an owner (@platform-team);"
        ),
        "{text}"
    );
    assert!(
        text.contains("E10\tplatform\tplatform/.layer/tree/core/config.yaml\t\t.layer/ path needs an owner (@platform-team);"),
        "{text}"
    );

    // Once an owner merges the first commit, the base grants it.
    assert!(
        git(&repo, &["branch", "-f", "main", "HEAD~1"])
            .status
            .success()
    );
    let out = ci(&repo, &["--author-owners", "@mallory"]);
    assert!(out.status.success(), "{}", stdout(&out));
}

#[test]
fn ci_compares_with_the_merge_base() {
    let (_tmp, repo) = pr_fixture();
    fs::write(repo.join("platform/server.txt"), "v2\n").unwrap();
    commit_all(&repo, "platform");
    // main moves on with an owner change to a sealed path. The PR does not
    // have it, but does not change that path.
    assert!(git(&repo, &["checkout", "-q", "main"]).status.success());
    fs::write(repo.join("core/LICENSE"), "v2\n").unwrap();
    commit_all(&repo, "license");
    let args = ["hook", "ci", "--base", "main", "--head", "pr"];
    let out = layer(&repo, &args);
    assert!(out.status.success(), "{}", stdout(&out));
}

#[test]
fn ci_github_format() {
    let (_tmp, repo) = pr_fixture();
    fs::write(repo.join("core/LICENSE"), "v2\n").unwrap();
    commit_all(&repo, "license");
    fs::write(repo.join("product/.layer/tree/core/new.txt"), "x\n").unwrap();
    let bad = commit_all(&repo, "e4");
    let out = ci(
        &repo,
        &["--author-owners", "@product-team", "--format", "github"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        format!(
            "::error file=core/LICENSE,title=E10 core::sealed path needs an owner (@core-team); author owns @product-team\n\
             ::error file=core/new.txt,title=E4 product::new file in core outside a drop-in directory (commit {})\n",
            &bad[..12]
        )
    );
}

#[test]
fn ci_github_format_escapes() {
    let (_tmp, repo) = pr_fixture();
    fs::create_dir_all(repo.join("core/a,b:c")).unwrap();
    fs::write(repo.join("core/a,b:c/LAYER.toml"), "owners = []\n").unwrap();
    commit_all(&repo, "new layer");
    let out = ci(&repo, &["--author-owners", "50%", "--format", "github"]);
    assert_eq!(
        stdout(&out),
        "::error file=core/a%2Cb%3Ac/LAYER.toml,title=E10 core::new layer inside needs an owner (@core-team); author owns 50%25\n\
         ::error file=core/a%2Cb%3Ac/LAYER.toml,title=E10 core/a%2Cb%3Ac::layer file needs an owner (@core-team); author owns 50%25\n"
    );
}

#[test]
fn acl_lists_filters_of_readable_closures() {
    let (_tmp, repo) = fixture();
    let filters = |names: &str| {
        let out = layer(&repo, &["acl", names, "--url", "/mono.git"]);
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out)
    };
    let public = filters("");
    assert_eq!(public.lines().count(), 4, "{public}");
    assert!(public.lines().all(|l| l.starts_with("/mono.git:[")));
    assert!(public.lines().all(|l| l.ends_with("].git")));
    assert!(!public.contains("vault"), "{public}");
    let p = stdout(&layer(&repo, &["josh-filter", "platform"]));
    assert!(public.contains(&format!("/mono.git{}.git\n", p.trim())));
    let reader = filters("alice, @vault-team");
    assert_eq!(
        reader.strip_prefix(&public).unwrap(),
        "/mono.git:[::core/,::vault/].git\n"
    );
    let ids = stdout(&layer(&repo, &["acl", "@vault-team", "--ids"]));
    assert_eq!(ids.lines().count(), 5, "{ids}");
    assert!(ids.contains("vault\t:[::core/,::vault/]\n"), "{ids}");
    assert!(ids.contains(&format!("platform\t{}", p)), "{ids}");
}

#[test]
fn acl_finds_layer_files_at_any_depth_only() {
    let (_tmp, repo) = fixture();
    for (path, text) in [
        ("LAYER.toml", ""),
        ("deep/a/b/LAYER.toml", ""),
        ("core/notLAYER.toml", ""),
        ("core/.layer/tree/x/LAYER.toml", ""),
        (".layer/tree/y/LAYER.toml", ""),
    ] {
        fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
        fs::write(repo.join(path), text).unwrap();
    }
    assert!(git(&repo, &["add", "-A"]).status.success());
    assert!(
        git(&repo, &["commit", "-qm", "layers", "--no-verify"])
            .status
            .success()
    );
    // Pathspec settings of the caller must not change the layer list.
    let out = Command::new(BIN)
        .arg("--repo")
        .arg(&repo)
        .args(["acl", "", "--ids"])
        .env("GIT_LITERAL_PATHSPECS", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let ids: Vec<String> = stdout(&out)
        .lines()
        .map(|l| l.split('\t').next().unwrap().to_string())
        .collect();
    assert_eq!(
        ids,
        [
            ".",
            "core",
            "deep/a/b",
            "platform",
            "platform/web",
            "product"
        ]
    );
    assert!(
        stdout(&out).contains("deep/a/b\t:[::deep/a/b/]\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn check_reports_public_layer_that_includes_secret_layer() {
    let (_tmp, repo) = fixture();
    fs::create_dir_all(repo.join("open")).unwrap();
    fs::write(repo.join("open/LAYER.toml"), "include = [\"vault\"]\n").unwrap();
    assert!(git(&repo, &["add", "-A"]).status.success());
    assert!(git(&repo, &["commit", "-qm", "open"]).status.success());
    let out = layer(&repo, &["check"]);
    assert!(!out.status.success());
    assert!(
        stdout(&out)
            .contains("E11\topen\topen/LAYER.toml\tpublic layer includes secret layer vault"),
        "{}",
        stdout(&out)
    );
    let acl = stdout(&layer(&repo, &["acl", ""]));
    assert!(!acl.contains("vault"), "{acl}");
}

/// Push a refspec as a pusher with these owner and reader names; `None`
/// readers: the variable is not set.
fn push_reader(work: &Path, refspec: &str, owners: &str, readers: Option<&str>) -> Output {
    push_ref(
        work,
        refspec,
        &[("LAYER_OWNERS", Some(owners)), ("LAYER_READERS", readers)],
    )
}

/// The hook output names no hidden layer or path.
fn assert_redacted(out: &Output) {
    let err = stderr(out);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("E12\t"), "{err}");
    assert!(!err.contains("vault"), "{err}");
}

#[test]
fn pre_receive_hidden_change_needs_a_reader() {
    let (_tmp, _mono, work) = server();
    fs::write(work.join("vault/keys.txt"), "leaked\n").unwrap();
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(git(&work, &["commit", "-qm", "edit"]).status.success());
    for readers in [None, Some(""), Some("@platform-team")] {
        assert_redacted(&push_reader(&work, "HEAD:main", "@platform-team", readers));
    }
    let out = push_reader(&work, "HEAD:main", "@platform-team", Some("@vault-team"));
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn pre_receive_public_push_keeps_hidden_layers() {
    let (_tmp, _mono, work) = server();
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "platform"]).status.success());
    let out = push_reader(&work, "HEAD:main", "@platform-team", None);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn pre_receive_hidden_errors_are_redacted() {
    let (_tmp, _mono, work) = server();
    // A protected path of the hidden layer: E10 and E12, both redacted.
    let toml = fs::read_to_string(work.join("vault/LAYER.toml")).unwrap();
    fs::write(work.join("vault/LAYER.toml"), toml.replace("readers", "#")).unwrap();
    assert!(
        git(&work, &["commit", "-qam", "open vault"])
            .status
            .success()
    );
    let out = push_reader(&work, "HEAD:main", "@platform-team", None);
    assert_redacted(&out);
    assert!(stderr(&out).contains("E10\t\t\terror in a hidden layer"));
}

#[test]
fn pre_receive_hidden_bad_commit_then_revert_is_refused() {
    let (_tmp, _mono, work) = server();
    fs::write(work.join("vault/keys.txt"), "x\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "change"]).status.success());
    assert!(
        git(&work, &["revert", "--no-edit", "HEAD"])
            .status
            .success()
    );
    assert_redacted(&push_reader(&work, "HEAD:main", "", None));
}

#[test]
fn pre_receive_hidden_force_push_revert_is_refused() {
    let (_tmp, _mono, work) = server();
    fs::write(work.join("vault/keys.txt"), "v2\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "vault v2"]).status.success());
    let out = push_reader(&work, "HEAD:main", "", Some("@vault-team"));
    assert!(out.status.success(), "{}", stderr(&out));
    // No new commit: the server already has main~1.
    let out = push_reader(&work, "+HEAD~1:main", "", None);
    assert_redacted(&out);
    assert!(stderr(&out).contains("not a fast-forward"));
}

#[test]
fn pre_receive_hidden_root_commit_takes_the_base() {
    let (_tmp, _mono, work) = server();
    assert!(
        git(&work, &["checkout", "-q", "--orphan", "o"])
            .status
            .success()
    );
    assert!(git(&work, &["commit", "-qm", "same tree"]).status.success());
    let out = push_reader(&work, "o:refs/heads/o", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    fs::write(work.join("vault/keys.txt"), "x\n").unwrap();
    assert!(
        git(&work, &["commit", "-q", "--amend", "-am", "crafted"])
            .status
            .success()
    );
    assert_redacted(&push_reader(&work, "+o:refs/heads/o", "", None));
}

/// main gets a reader's vault change; branch b (from main~1) a platform
/// change. Returns (main, b).
fn hidden_fork(work: &Path) -> (String, String) {
    fs::write(work.join("vault/keys.txt"), "v2\n").unwrap();
    assert!(git(work, &["commit", "-qam", "vault v2"]).status.success());
    let out = push_reader(work, "HEAD:main", "", Some("@vault-team"));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        git(work, &["checkout", "-q", "-b", "b", "HEAD~1"])
            .status
            .success()
    );
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    assert!(git(work, &["commit", "-qam", "platform"]).status.success());
    (rev(work, "main"), rev(work, "b"))
}

#[test]
fn pre_receive_hidden_merge_keeps_both_parents() {
    let (_tmp, _mono, work) = server();
    let (main, b) = hidden_fork(&work);
    // A merge that takes the old vault of b drops the change of main.
    let tree = rev(&work, "b^{tree}");
    let m = merge_commit(&work, &tree, &[&main, &b]);
    assert_redacted(&push_reader(&work, &format!("{m}:main"), "", None));
    // A real merge keeps both.
    assert!(
        git(&work, &["merge", "-q", "--no-edit", "main"])
            .status
            .success()
    );
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn pre_receive_hidden_merge_conflict_is_refused() {
    let (_tmp, _mono, work) = server();
    let (main, _) = hidden_fork(&work);
    // b also changes vault (pushed by a reader): the merge conflicts there.
    fs::write(work.join("vault/keys.txt"), "v3\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "vault v3"]).status.success());
    let out = push_reader(&work, "b:refs/heads/b", "", Some("@vault-team"));
    assert!(out.status.success(), "{}", stderr(&out));
    let b = rev(&work, "b");
    for side in [&main, &b] {
        let tree = rev(&work, &format!("{side}^{{tree}}"));
        let m = merge_commit(&work, &tree, &[&main, &b]);
        assert_redacted(&push_reader(&work, &format!("{m}:main"), "", None));
    }
}

/// A commit on `parent` that adds a file at `path` (raw bytes, can be
/// non-UTF-8). Returns its ID.
fn raw_commit(repo: &Path, parent: &str, path: &[u8], text: &str) -> String {
    use std::io::Write;
    use std::process::Stdio;
    let idx = repo.join(".git/raw-index");
    let run = |args: &[&str], input: &[u8]| {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_INDEX_FILE", &idx)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    run(&["read-tree", parent], b"");
    let oid = run(&["hash-object", "-w", "--stdin"], text.as_bytes());
    let mut info = format!("100644 {oid}\t").into_bytes();
    info.extend_from_slice(path);
    info.push(0);
    run(&["update-index", "-z", "--index-info"], &info);
    let tree = run(&["write-tree"], b"");
    run(&["commit-tree", &tree, "-p", parent, "-m", "raw"], b"")
}

/// `core/LAYER.toml` with the directory `core/secret` sealed.
fn sealed_dir_layer(repo: &Path) -> String {
    let text = stdout(&git(repo, &["show", "main:core/LAYER.toml"]));
    let out = text.replace(
        "sealed   = [\"core/LICENSE\"]",
        "sealed   = [\"core/LICENSE\", \"core/secret\"]",
    );
    assert_ne!(out, text);
    out
}

/// Non-UTF-8 paths, pushed by `@platform-team`: (name, path, passes). Only
/// a non-UTF-8 file name in a UTF-8 directory that is not `.layer` passes:
/// its owner is exact. Case `c` runs on a base that seals `core/secret`.
const NON_UTF8: [(&str, &[u8], bool); 7] = [
    ("a: in .layer/tree", b"core/.layer/tree/x\xff", false),
    ("b1: .layer<ff> dir", b"core/.layer\xff/x", false),
    ("b2: core<ff>/LAYER.toml", b"core\xff/LAYER.toml", false),
    (
        "b3: own dir sub<ff>/LAYER.toml",
        b"platform/sub\xff/LAYER.toml",
        false,
    ),
    ("c: in a sealed dir", b"core/secret/x\xff", false),
    ("e: own file in a non-UTF-8 dir", b"platform/d\xff/x", false),
    ("d: own file name", b"platform/x\xff", true),
];

#[test]
fn pre_receive_refuses_unclear_non_utf8_paths() {
    for (name, path, passes) in NON_UTF8 {
        let (_tmp, _mono, work) = server();
        let mut base = rev(&work, "HEAD");
        if name.starts_with("c:") {
            let layer = sealed_dir_layer(&work);
            base = raw_commit(&work, &base, b"core/LAYER.toml", &layer);
            let out = push_ref(&work, &format!("{base}:main"), &as_owner("@core-team"));
            assert!(out.status.success(), "{}", stderr(&out));
        }
        let c = raw_commit(&work, &base, path, "x\n");
        let out = push_ref(&work, &format!("{c}:main"), &as_owner("@platform-team"));
        eprintln!(
            "pre-receive {name}: {:?}\n{}",
            out.status.code(),
            stderr(&out)
        );
        assert_eq!(out.status.success(), passes, "{name}: {}", stderr(&out));
    }
}

#[test]
fn ci_refuses_unclear_non_utf8_paths() {
    for (name, path, passes) in NON_UTF8 {
        let (_tmp, repo) = fixture();
        if name.starts_with("c:") {
            let main = rev(&repo, "main");
            let c = raw_commit(&repo, &main, b"core/LAYER.toml", &sealed_dir_layer(&repo));
            assert!(
                git(&repo, &["update-ref", "refs/heads/main", &c])
                    .status
                    .success()
            );
        }
        let c = raw_commit(&repo, &rev(&repo, "main"), path, "x\n");
        let out = layer(
            &repo,
            &[
                "hook",
                "ci",
                "--base",
                "main",
                "--head",
                &c,
                "--author-owners",
                "@platform-team",
            ],
        );
        eprintln!(
            "ci {name}: {:?}\n{}{}",
            out.status.code(),
            stdout(&out),
            stderr(&out)
        );
        assert_eq!(out.status.success(), passes, "{name}: {}", stderr(&out));
    }
}

/// `layer check` on a tree with a non-UTF-8 path: (name, path, index in
/// the message). The full load refuses each tree (exit 2), so the partial
/// load must too, with the same message. Case `c` seals `core/secret`.
const CHECK_NON_UTF8: [(&str, &[u8], usize); 11] = [
    ("dir name", b"platform/d\xff/x", 63),
    ("file name", b"platform/x\xff", 63),
    ("in .layer/tree", b"core/.layer/tree/x\xff", 71),
    (
        "contribution target",
        b"platform/.layer/tree/core/conf.d/x\xff",
        87,
    ),
    ("c: in a sealed dir", b"core/secret/x\xff", 66),
    ("nested new layer", b"platform/sub\xff/LAYER.toml", 65),
    ("layer dir", b"core\xff/LAYER.toml", 57),
    ("LAYER.toml at depth", b"a/b\xff/c/LAYER.toml", 56),
    (
        "LAYER.toml in .layer<ff>",
        b"core/.layer\xff/LAYER.toml",
        64,
    ),
    (
        "LAYER.toml<ff> in .layer",
        b"core/.layer/LAYER.toml\xff",
        75,
    ),
    ("root .layer<ff>", b".layer\xff/x", 59),
];

/// Environments that change how Git reads pathspecs.
const PATHSPEC_ENVS: [&[(&str, &str)]; 3] = [
    &[],
    &[("GIT_LITERAL_PATHSPECS", "1")],
    &[("GIT_ICASE_PATHSPECS", "1")],
];

fn check_at(repo: &Path, rev: &str, env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("--repo").arg(repo).args(["--rev", rev, "check"]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn check_refuses_unclear_non_utf8_paths() {
    let (_tmp, repo) = fixture();
    let main = rev(&repo, "main");
    let sealed = raw_commit(&repo, &main, b"core/LAYER.toml", &sealed_dir_layer(&repo));
    for (name, path, index) in CHECK_NON_UTF8 {
        let base = if name.starts_with("c:") {
            &sealed
        } else {
            &main
        };
        let c = raw_commit(&repo, base, path, "x\n");
        for env in PATHSPEC_ENVS {
            let out = check_at(&repo, &c, env);
            assert_eq!(out.status.code(), Some(2), "{name} {env:?}");
            assert_eq!(stdout(&out), "", "{name} {env:?}");
            assert_eq!(
                stderr(&out),
                format!(
                    "layer: non-UTF-8 path: invalid utf-8 sequence of 1 bytes from index {index}\n"
                ),
                "{name} {env:?}"
            );
        }
    }
}

#[test]
fn check_ignores_layer_files_under_dot_layer() {
    let (_tmp, repo) = fixture();
    let mut c = rev(&repo, "main");
    for path in [
        "core/.layer/LAYER.toml",
        ".layer/LAYER.toml",
        "platform/.layer/x/LAYER.toml",
    ] {
        c = raw_commit(&repo, &c, path.as_bytes(), "bad = [");
    }
    let want = fs::read_to_string(root().join("fixtures/expected/check.tsv")).unwrap();
    for env in PATHSPEC_ENVS {
        let out = check_at(&repo, &c, env);
        assert!(out.status.success(), "{env:?}: {}", stderr(&out));
        assert_eq!(stdout(&out), want, "{env:?}");
    }
}

#[test]
fn check_reads_non_ascii_targets_and_deep_layers() {
    let (_tmp, repo) = fixture();
    let mut c = rev(&repo, "main");
    for (path, text) in [
        ("core/café.txt", "c"),
        ("platform/.layer/tree/core/café.txt", "x"),
        ("a/b/c/d/LAYER.toml", "include = [\"core\"]"),
        ("a/b/c/d/.layer/tree/core/ünknown.txt", "x"),
    ] {
        c = raw_commit(&repo, &c, path.as_bytes(), text);
    }
    for env in PATHSPEC_ENVS {
        let out = check_at(&repo, &c, env);
        assert_eq!(out.status.code(), Some(1), "{env:?}: {}", stderr(&out));
        assert_eq!(
            stdout(&out),
            "E3\tplatform\tcore/café.txt\toverride without a record\n\
             E4\ta/b/c/d\tcore/ünknown.txt\tnew file in core outside a drop-in directory\n\
             W1\tplatform\tcore/config.yaml\tstale override\n",
            "{env:?}"
        );
    }
}

#[test]
fn check_reports_e5_for_a_nul_whiteout_path() {
    let (_tmp, repo) = fixture();
    let contrib = stdout(&git(&repo, &["show", "main:platform/.layer/contrib.toml"]));
    let text = format!("{contrib}\n[[whiteout]]\npath = \"core/a\\u0000b\"\nbase = \"x\"\n");
    let c = raw_commit(
        &repo,
        &rev(&repo, "main"),
        b"platform/.layer/contrib.toml",
        &text,
    );
    let out = check_at(&repo, &c, &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "E5\tplatform\tcore/a\0b\twhiteout of a path that does not exist\n\
         W1\tplatform\tcore/config.yaml\tstale override\n"
    );
}

fn ok(out: &Output) -> String {
    assert!(out.status.success(), "{}", stderr(out));
    stdout(out)
}

#[test]
fn status_groups_changes_at_view_paths() {
    let (_tmp, repo) = fixture();
    ok(&layer(&repo, &["checkout", "product"]));
    assert_eq!(
        ok(&layer(&repo, &["status"])),
        "Layer: product (checkout)\nNo changes.\n\
         Stale contributions (W1, `layer rebase`):\n\
         core/config.yaml\toverride\tplatform\n"
    );
    fs::write(repo.join("product/main.txt"), "v2\n").unwrap();
    fs::write(repo.join("platform/server.txt"), "v2\n").unwrap();
    fs::write(repo.join("platform/.layer/tree/core/config.yaml"), "v2\n").unwrap();
    ok(&layer(&repo, &["override", "core/config.yaml"]));
    ok(&layer(&repo, &["whiteout", "core/conf.d/10-core.conf"]));
    fs::write(repo.join("core/LICENSE"), "changed\n").unwrap();
    fs::create_dir_all(repo.join("vault")).unwrap();
    fs::write(repo.join("vault/x.txt"), "x\n").unwrap();
    // The new product record has the base of HEAD, but the platform
    // override changed in the working tree: product is stale too.
    assert_eq!(
        ok(&layer(&repo, &["status"])),
        "Layer: product (checkout)\n\
         Own files:\n\
         M platform/server.txt\tplatform\n\
         M product/main.txt\tproduct\n\
         Contributions (view paths):\n\
         M core/config.yaml\toverride\tplatform\thidden by product\n\
         A core/conf.d/10-core.conf\twhiteout\tproduct\n\
         A core/config.yaml\toverride\tproduct\n\
         Refused by the pre-commit hook:\n\
         M core/LICENSE\tnot writable from product (owned by core)\n\
         A vault/x.txt\tnot writable from product (owned by vault); outside the closure of product\n\
         Stale contributions (W1, `layer rebase`):\n\
         core/config.yaml\toverride\tplatform\n\
         core/config.yaml\toverride\tproduct\n"
    );
}

#[test]
fn status_uses_clone_paths_in_a_remapped_clone() {
    let (_tmp, _repo, clone) = remapped_clone();
    ok(&layer(&clone, &["setup", "--remap", "product"]));
    fs::write(clone.join("main.txt"), "v2\n").unwrap();
    ok(&layer(&clone, &["override", "core/config.yaml"]));
    fs::write(clone.join("core/LICENSE"), "changed\n").unwrap();
    fs::remove_file(clone.join(".layer/tree/core/conf.d/20-product.conf")).unwrap();
    assert_eq!(
        ok(&layer(&clone, &["status"])),
        "Layer: product (remapped Josh clone)\n\
         Own files:\n\
         M main.txt\tproduct\n\
         Contributions (view paths):\n\
         D core/conf.d/20-product.conf\tdropin\tproduct\n\
         A core/config.yaml\toverride\tproduct\n\
         Refused by the pre-commit hook:\n\
         M core/LICENSE\tnot writable from product (owned by core)\n\
         Stale contributions (W1, `layer rebase`):\n\
         core/config.yaml\toverride\tplatform\n"
    );
}

#[test]
fn diff_shows_the_view_at_view_paths() {
    let (_tmp, repo) = fixture();
    ok(&layer(&repo, &["checkout", "product"]));
    // Commit 2 changes core/config.yaml, but platform overrides it: the
    // view of product does not change.
    assert_eq!(ok(&layer(&repo, &["diff", "HEAD~1", "HEAD"])), "");
    ok(&layer(&repo, &["override", "core/config.yaml"]));
    let mine = repo.join("product/.layer/tree/core/config.yaml");
    fs::write(&mine, "log: json\nworkers: 4\nport: 7070\n").unwrap();
    ok(&layer(&repo, &["whiteout", "core/conf.d/10-core.conf"]));
    assert_eq!(
        ok(&layer(&repo, &["diff", "--name-status"])),
        "D\tcore/conf.d/10-core.conf\nM\tcore/config.yaml\n"
    );
    let full = ok(&layer(&repo, &["diff"]));
    assert!(
        full.contains("--- a/core/config.yaml\n+++ b/core/config.yaml\n"),
        "{full}"
    );
    assert!(full.contains("-port: 8080\n+port: 7070\n"), "{full}");
    assert!(!full.contains(".layer"), "{full}");
    let stat = ok(&layer(&repo, &["diff", "--stat"]));
    assert!(stat.contains("2 files changed"), "{stat}");
    assert_eq!(
        ok(&layer(
            &repo,
            &["diff", "--name-only", "--", "core/config.yaml"]
        )),
        "core/config.yaml\n"
    );
    git(&repo, &["add", "-A"]);
    ok(&git(&repo, &["commit", "-qm", "product override"]));
    assert_eq!(ok(&layer(&repo, &["diff", "--name-only"])), "");
    assert_eq!(
        ok(&layer(&repo, &["diff", "--name-status", "HEAD~1", "HEAD"])),
        "D\tcore/conf.d/10-core.conf\nM\tcore/config.yaml\n"
    );
}

#[test]
fn diff_uses_clone_paths_in_a_remapped_clone() {
    let (_tmp, _repo, clone) = remapped_clone();
    ok(&layer(&clone, &["setup", "--remap", "product"]));
    fs::write(clone.join("main.txt"), "v2\n").unwrap();
    ok(&layer(&clone, &["override", "core/config.yaml"]));
    fs::write(clone.join(".layer/tree/core/config.yaml"), "x\n").unwrap();
    assert_eq!(
        ok(&layer(&clone, &["diff", "--name-status"])),
        "M\tcore/config.yaml\nM\tmain.txt\n"
    );
}

#[test]
fn switch_changes_the_sparse_checkout_and_the_hook_layer() {
    let (_tmp, repo) = fixture();
    let out = layer(&repo, &["switch", "product"]);
    assert!(
        stderr(&out).contains("no current layer"),
        "{}",
        stderr(&out)
    );
    ok(&layer(&repo, &["checkout", "platform"]));
    let out = layer(&repo, &["switch", "product"]);
    assert_eq!(ok(&out), "/core/\n/platform/\n/product/\n/platform/web/\n");
    assert_eq!(stderr(&out), "layer: switched from platform to product\n");
    assert_eq!(
        fs::read_to_string(repo.join(".git/layer")).unwrap(),
        "product\n"
    );
    assert!(repo.join("product/main.txt").exists());

    // A change in product would stay behind: refused.
    fs::write(repo.join("product/main.txt"), "v2\n").unwrap();
    let out = layer(&repo, &["switch", "platform"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out)
            .contains("product/main.txt\towned by product, outside the closure of platform"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        fs::read_to_string(repo.join(".git/layer")).unwrap(),
        "product\n"
    );

    // A change in the new closure stays.
    git(&repo, &["checkout", "-q", "product/main.txt"]);
    fs::write(repo.join("platform/server.txt"), "v2\n").unwrap();
    ok(&layer(&repo, &["switch", "platform"]));
    assert!(!repo.join("product").exists());
    assert_eq!(
        fs::read_to_string(repo.join("platform/server.txt")).unwrap(),
        "v2\n"
    );
    // The hook checks the new layer.
    fs::write(repo.join("core/LICENSE"), "changed\n").unwrap();
    let out = git(&repo, &["commit", "-qam", "edit core"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("E9\tplatform\tcore/LICENSE"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn switch_refuses_a_josh_clone() {
    let (tmp, repo, clone) = remapped_clone();
    ok(&layer(&clone, &["setup", "--remap", "product"]));
    let out = layer(&clone, &["switch", "platform"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("does not work in a Josh clone"),
        "{}",
        stderr(&out)
    );

    // A Josh clone with repo paths: its filter excludes directories.
    let filter = stdout(&layer(&repo, &["josh-filter", "platform"]));
    let url = format!("http://127.0.0.1:1/mono.git{}.git", filter.trim());
    let plain = tmp.path().join("plain");
    ok(&git(
        tmp.path(),
        &["clone", "-q", repo.to_str().unwrap(), "plain"],
    ));
    ok(&git(&plain, &["remote", "set-url", "origin", &url]));
    ok(&layer(&plain, &["setup", "platform"]));
    let out = layer(&plain, &["switch", "product"]);
    assert!(
        stderr(&out).contains("does not work in a Josh clone"),
        "{}",
        stderr(&out)
    );
}

/// Stage a file at a raw (maybe non-UTF-8) path, with no file on disk.
fn stage_raw(repo: &Path, path: &[u8]) {
    let c = raw_commit(repo, &rev(repo, "HEAD"), path, "x\n");
    ok(&git(repo, &["read-tree", &c]));
}

/// Undo the staged and working tree changes of a case.
fn reset_case(repo: &Path) {
    ok(&git(repo, &["reset", "-q"]));
    ok(&git(repo, &["clean", "-fdq"]));
    ok(&git(repo, &["checkout", "-q", "HEAD", "--", "."]));
}

/// A pre-commit case: name, staging, exit code, stderr.
type HookCase<'a> = (&'a str, &'a dyn Fn(&Path), i32, &'a str);

/// The exit code and stderr of `layer hook pre-commit` for each case. The
/// expected output is the one from before `Rules`, byte for byte.
fn assert_pre_commit(repo: &Path, cases: &[HookCase]) {
    for (name, stage, code, want) in cases {
        reset_case(repo);
        stage(repo);
        let out = layer(repo, &["hook", "pre-commit"]);
        assert_eq!(out.status.code(), Some(*code), "{name}: {}", stderr(&out));
        assert_eq!(stderr(&out), *want, "{name}");
    }
}

fn edit_and_add(paths: &'static [&'static str]) -> impl Fn(&Path) {
    move |repo: &Path| {
        for p in paths {
            let f = repo.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "changed\n").unwrap();
        }
        let mut args = vec!["add", "--sparse"];
        args.extend(paths.iter());
        ok(&git(repo, &args));
    }
}

#[test]
fn pre_commit_refusals_keep_their_output() {
    let (_tmp, repo) = fixture();
    ok(&layer(&repo, &["checkout", "platform"]));
    let e9 = |p: &str, o: &str| {
        format!("E9\tplatform\t{p}\tnot writable from platform (owned by {o})\n")
    };
    let many = edit_and_add(&[
        "core/n01", "core/n02", "core/n03", "core/n04", "core/n05", "core/n06", "core/n07",
        "core/n08", "core/n09", "core/n10", "core/n11", "core/n12", "core/n13", "core/n14",
        "core/n15", "core/n16", "core/n17", "core/n18", "core/n19", "core/n20", "core/n21",
        "core/n22",
    ]);
    let many_out = (1..=20)
        .map(|i| e9(&format!("core/n{i:02}"), "core"))
        .collect::<String>()
        + "E9\tplatform\t\t2 more paths not shown\n";
    assert_pre_commit(
        &repo,
        &[
            (
                "outside the closure",
                &edit_and_add(&["platform/web/app.txt", "product/main.txt", "vault/x.txt"]),
                1,
                &(e9("platform/web/app.txt", "platform/web")
                    + &e9("product/main.txt", "product")
                    + &e9("vault/x.txt", "vault")),
            ),
            (
                "new file in a read-only layer",
                &edit_and_add(&["core/new.txt"]),
                1,
                &e9("core/new.txt", "core"),
            ),
            (
                "staged delete",
                &|r: &Path| {
                    ok(&git(r, &["rm", "-q", "core/legacy.txt"]));
                },
                1,
                &e9("core/legacy.txt", "core"),
            ),
            (
                "rename across layers",
                &|r: &Path| {
                    ok(&git(r, &["mv", "platform/server.txt", "core/server.txt"]));
                    ok(&git(r, &["mv", "core/LICENSE", "platform/LICENSE"]));
                },
                1,
                &(e9("core/LICENSE", "core") + &e9("core/server.txt", "core")),
            ),
            (
                "non-UTF-8 dir",
                &|r: &Path| stage_raw(r, b"platform/d\xff/x"),
                2,
                "layer: non-UTF-8 path \"platform/d\u{fffd}/x\": a directory name is not \
                 UTF-8, or it is in .layer/\n",
            ),
            (
                "non-UTF-8 own file",
                &|r: &Path| stage_raw(r, b"platform/x\xff"),
                0,
                "",
            ),
            (
                "non-UTF-8 read-only file",
                &|r: &Path| stage_raw(r, b"core/x\xff"),
                1,
                &e9("core/x\u{fffd}", "core"),
            ),
            (
                "non-UTF-8 in .layer",
                &|r: &Path| stage_raw(r, b"platform/.layer/x\xff"),
                2,
                "layer: non-UTF-8 path \"platform/.layer/x\u{fffd}\": a directory name is \
                 not UTF-8, or it is in .layer/\n",
            ),
            ("more than 20 paths", &many, 1, &many_out),
        ],
    );

    // The same rules with clone paths.
    let (_tmp, _repo, clone) = remapped_clone();
    ok(&layer(&clone, &["setup", "--remap", "product"]));
    let e9 = |p: &str| format!("E9\tproduct\t{p}\tnot writable from product (owned by core)\n");
    assert_pre_commit(
        &clone,
        &[
            (
                "new file in a read-only layer",
                &edit_and_add(&["core/new.txt"]),
                1,
                &e9("core/new.txt"),
            ),
            (
                "staged delete",
                &|r: &Path| {
                    ok(&git(r, &["rm", "-q", "core/legacy.txt"]));
                },
                1,
                &e9("core/legacy.txt"),
            ),
            (
                "rename across layers",
                &|r: &Path| {
                    ok(&git(r, &["mv", "main.txt", "core/main.txt"]));
                    ok(&git(r, &["mv", "core/LICENSE", "LICENSE"]));
                },
                1,
                &(e9("core/LICENSE") + &e9("core/main.txt")),
            ),
            (
                "non-UTF-8 dir",
                &|r: &Path| stage_raw(r, b"d\xff/x"),
                2,
                "layer: non-UTF-8 path \"d\u{fffd}/x\": a directory name is not UTF-8, or it \
                 is in .layer/\n",
            ),
            (
                "non-UTF-8 read-only file",
                &|r: &Path| stage_raw(r, b"core/x\xff"),
                1,
                &e9("core/x\u{fffd}"),
            ),
        ],
    );
}

#[test]
fn trees_at_matches_tree_at() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    assert!(git(repo, &["init", "-q"]).status.success());
    for (p, text) in [("a/b/f", "x\n"), ("a b/é/g", "y\n"), ("file", "z\n")] {
        let path = repo.join(p);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    assert!(git(repo, &["add", "-A"]).status.success());
    let gitlink = "160000,1234567890123456789012345678901234567890,sub";
    let out = git(repo, &["update-index", "--add", "--cacheinfo", gitlink]);
    assert!(out.status.success());
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
    let out = git(repo, &[&id[..], &["commit", "-qm", "x"]].concat());
    assert!(out.status.success());
    let g = layer::git::Git::new(repo);
    let dirs = [".", "a", "a/b", "a b/é", "file", "sub", "nope", "a/nope"].map(String::from);
    let want: Vec<Option<String>> = dirs.iter().map(|d| g.tree_at("HEAD", d)).collect();
    assert_eq!(g.trees_at("HEAD", &dirs).unwrap(), want);
    assert_eq!(want.iter().filter(|t| t.is_none()).count(), 2);
    assert_eq!(
        want[5].as_deref(),
        Some("1234567890123456789012345678901234567890")
    );
}

#[test]
fn pre_receive_hidden_dir_replaced_by_a_gitlink_is_refused() {
    let (_tmp, _mono, work) = server();
    assert!(git(&work, &["rm", "-rq", "vault"]).status.success());
    let gitlink = "160000,1234567890123456789012345678901234567890,vault";
    let out = git(&work, &["update-index", "--add", "--cacheinfo", gitlink]);
    assert!(out.status.success());
    assert!(git(&work, &["commit", "-qm", "gitlink"]).status.success());
    assert_redacted(&push_reader(&work, "HEAD:main", "@platform-team", None));
}

/// A 3-level tree of layers (spec §3.5), like an org of repos with crates:
/// `org` (root of the tree), `org/a` (leaf), `org/b` (middle, with
/// `crates/c1` and `crates/c2`; c2 includes c1 read-only).
const TREE: &[(&str, &str)] = &[
    ("org/LAYER.toml", ""),
    ("org/README.md", "org\n"),
    ("org/a/LAYER.toml", ""),
    ("org/a/a.txt", "a\n"),
    ("org/b/LAYER.toml", ""),
    ("org/b/.gitignore", "*.log\n"),
    ("org/b/b.txt", "b\n"),
    ("org/b/crates/README.md", "crates of b\n"),
    ("org/b/crates/c1/LAYER.toml", ""),
    ("org/b/crates/c1/lib.rs", "// c1\n"),
    (
        "org/b/crates/c2/LAYER.toml",
        "include = [\"org/b/crates/c1\"]\nreadonly = [\"org/b/crates/c1\"]\n",
    ),
    ("org/b/crates/c2/lib.rs", "// c2\n"),
];

const ID: [&str; 6] = [
    "-c",
    "user.name=t",
    "-c",
    "user.email=t@example.invalid",
    "-c",
    "commit.gpgsign=false",
];

/// Write `files` in `dir` and commit them.
fn commit_files(dir: &Path, files: &[(&str, &str)], msg: &str) {
    for (path, text) in files {
        let p = dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    assert!(git(dir, &["add", "-A"]).status.success());
    let out = git(dir, &[&ID[..], &["commit", "-qm", msg]].concat());
    assert!(out.status.success(), "{}", stderr(&out));
}

/// A source repo with `files`, and a tree clone of it made with `layer
/// clone` over file://. Returns the temp dir, the source and the clone.
fn tree_clone_of(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    assert!(git(&src, &["init", "-q", "-b", "main"]).status.success());
    commit_files(&src, files, "tree");
    git(&src, &["config", "uploadpack.allowFilter", "true"]);
    let clone = tmp.path().join("clone");
    let url = format!("file://{}", src.display());
    let out = layer(
        tmp.path(),
        &["clone", "--no-fsmonitor", &url, clone.to_str().unwrap()],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    (tmp, src, clone)
}

fn tree_clone() -> (tempfile::TempDir, PathBuf) {
    let (tmp, _src, clone) = tree_clone_of(TREE);
    (tmp, clone)
}

/// The blob IDs in the local object store of a partial clone.
fn local_blobs(repo: &Path) -> Vec<String> {
    let out = git(
        repo,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objecttype) %(objectname)",
        ],
    );
    let mut blobs: Vec<String> = stdout(&out)
        .lines()
        .filter_map(|l| l.strip_prefix("blob "))
        .map(str::to_string)
        .collect();
    blobs.sort();
    blobs
}

/// The blob IDs of these paths at HEAD.
fn blobs_of(repo: &Path, paths: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = paths
        .iter()
        .map(|p| blob(repo, &format!("HEAD:{p}")))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Files and directories in a directory, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

/// A layer that is not checked out: no directory on disk.
fn assert_out(dir: &Path) {
    assert!(!dir.exists(), "{} is on disk", dir.display());
}

fn assert_clean(repo: &Path) {
    let st = git(repo, &["status", "--porcelain", "--untracked-files=all"]);
    assert!(st.status.success(), "{}", stderr(&st));
    assert_eq!(stdout(&st), "", "git status is not clean");
}

/// The `entered` lines of the tree clone state of a worktree.
fn entered(repo: &Path) -> Vec<String> {
    let path = stdout(&git(
        repo,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "layer-entered",
        ],
    ));
    fs::read_to_string(path.trim())
        .unwrap()
        .lines()
        .filter_map(|l| l.strip_prefix("entered "))
        .map(str::to_string)
        .collect()
}

fn enter(repo: &Path, path: &str) -> Output {
    let out = layer(repo, &["enter", repo.join(path).to_str().unwrap()]);
    assert!(out.status.success(), "enter {path}: {}", stderr(&out));
    out
}

/// The sparse directory entries of the index (`git ls-files --sparse`).
/// None when Git expanded the index.
fn sparse_dirs(repo: &Path) -> Vec<String> {
    let out = git(repo, &["ls-files", "--sparse"]);
    assert!(out.status.success(), "{}", stderr(&out));
    stdout(&out)
        .lines()
        .filter(|l| l.ends_with('/'))
        .map(str::to_string)
        .collect()
}

/// Run `git` (or `layer`, if `is_layer`) with Git's trace2 performance log,
/// and refuse it if a Git process of the command (hooks too) expanded the
/// sparse index: Git logs the region `ensure_full_index` then.
fn sparse_run(repo: &Path, is_layer: bool, args: &[&str]) -> Output {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (prog, flag) = if is_layer {
        (BIN, "--repo")
    } else {
        ("git", "-C")
    };
    let path = format!(
        "{}:{}",
        Path::new(BIN).parent().unwrap().display(),
        std::env::var("PATH").unwrap()
    );
    let out = Command::new(prog)
        .arg(flag)
        .arg(repo)
        .args(args)
        .env("PATH", path)
        .env("GIT_TRACE2_PERF", log.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    let text = fs::read_to_string(log.path()).unwrap();
    let full: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("ensure_full_index"))
        .collect();
    assert!(
        full.is_empty(),
        "{args:?} expanded the sparse index:\n{}",
        full.join("\n")
    );
    out
}

/// Cone mode shows the direct files of each directory above a shown one.
const ORG_FILES: &[&str] = &["org/LAYER.toml", "org/README.md"];

#[test]
fn tree_clone_has_no_layer_directory() {
    let (_tmp, clone) = tree_clone();
    // No file at the top of TREE: only the Git directory.
    assert_eq!(entries(&clone), [".git"]);
    assert_eq!(local_blobs(&clone), Vec::<String>::new());
    assert_clean(&clone);
    assert!(git(&clone, &["add", "-A"]).status.success());
    assert_eq!(
        stdout(&git(&clone, &["diff", "--cached", "--name-only"])),
        ""
    );
    // Cone mode, sparse index, and the settings of a large repo.
    let get = |k: &str| {
        stdout(&git(&clone, &["config", "--get", k]))
            .trim()
            .to_string()
    };
    assert_eq!(get("core.sparseCheckoutCone"), "true");
    assert_eq!(get("index.sparse"), "true");
    // Git's default: with the sparse index, its check is cheap.
    assert_eq!(get("sparse.expectFilesOutsideOfPatterns"), "");
    assert_eq!(get("extensions.worktreeConfig"), "true");
    assert_eq!(get("core.untrackedCache"), "true");
    assert_eq!(get("index.version"), "4");
    assert_eq!(get("maintenance.strategy"), "incremental");
    assert_eq!(get("core.fsmonitor"), "", "--no-fsmonitor");
    // One sparse directory entry holds the whole tree.
    assert_eq!(sparse_dirs(&clone), ["org/"]);
    let exclude = fs::read_to_string(clone.join(".git/info/exclude")).unwrap_or_default();
    assert!(!exclude.contains("LAYER_NOT_ENTERED"), "{exclude}");
    for h in ["pre-commit", "post-checkout", "post-merge", "post-rewrite"] {
        assert!(clone.join(".git/hooks").join(h).exists(), "{h}");
    }
}

#[test]
fn enter_a_leaf_fetches_only_its_blobs() {
    let (_tmp, clone) = tree_clone();
    let out = enter(&clone, "org/a");
    assert_eq!(stdout(&out), "org/a\n");
    assert_eq!(entries(&clone.join("org/a")), ["LAYER.toml", "a.txt"]);
    // The direct files of org come with cone mode; org/b stays out.
    assert_eq!(
        entries(&clone.join("org")),
        ["LAYER.toml", "README.md", "a"]
    );
    let want = [ORG_FILES, &["org/a/LAYER.toml", "org/a/a.txt"]].concat();
    assert_eq!(local_blobs(&clone), blobs_of(&clone, &want));
    assert_clean(&clone);
    assert_eq!(entered(&clone), ["org/a"]);
    assert_eq!(sparse_dirs(&clone), ["org/b/"]);
}

#[test]
fn enter_a_middle_layer_keeps_its_sub_layers_out() {
    let (_tmp, clone) = tree_clone();
    // A path below the layer directory that is not on disk yet.
    let out = enter(&clone, "org/b/b.txt");
    assert_eq!(stdout(&out), "org/b\n");
    assert_eq!(
        entries(&clone.join("org/b")),
        [".gitignore", "LAYER.toml", "b.txt", "crates"]
    );
    // crates/ has no subdirectory but the nested layers: a parent
    // directory of the cone, so its own file comes.
    assert_eq!(entries(&clone.join("org/b/crates")), ["README.md"]);
    let want = [
        ORG_FILES,
        &[
            "org/b/.gitignore",
            "org/b/LAYER.toml",
            "org/b/b.txt",
            "org/b/crates/README.md",
        ],
    ]
    .concat();
    assert_eq!(local_blobs(&clone), blobs_of(&clone, &want));
    assert_clean(&clone);
    let sparse = fs::read_to_string(clone.join(".git/info/sparse-checkout")).unwrap();
    assert_eq!(
        sparse,
        "/*\n!/*/\n/org/\n!/org/*/\n/org/b/\n!/org/b/*/\n/org/b/crates/\n!/org/b/crates/*/\n"
    );
    assert_eq!(
        sparse_dirs(&clone),
        ["org/a/", "org/b/crates/c1/", "org/b/crates/c2/"]
    );
}

#[test]
fn enter_a_sub_layer_brings_its_closure() {
    let (_tmp, clone) = tree_clone();
    enter(&clone, "org/b");
    let out = enter(&clone, "org/b/crates/c2");
    assert_eq!(stdout(&out), "org/b/crates/c1\norg/b/crates/c2\n");
    assert_eq!(
        entries(&clone.join("org/b/crates/c1")),
        ["LAYER.toml", "lib.rs"]
    );
    assert_eq!(
        entries(&clone.join("org/b/crates/c2")),
        ["LAYER.toml", "lib.rs"]
    );
    assert_out(&clone.join("org/a"));
    // No nested layer of org/b is left out: one recursive directory.
    let sparse = fs::read_to_string(clone.join(".git/info/sparse-checkout")).unwrap();
    assert_eq!(sparse, "/*\n!/*/\n/org/\n!/org/*/\n/org/b/\n");
    assert_clean(&clone);
    // Enter again: nothing changes.
    let out = layer(
        &clone,
        &["enter", clone.join("org/b/crates/c2").to_str().unwrap()],
    );
    assert!(out.status.success());
    assert_eq!(stdout(&out), "");
    assert!(stderr(&out).contains("already entered"));
}

/// Run `layer` with Git's trace2 event log. Returns the number of `git
/// fetch` processes that it started: one per request to the remote.
fn requests(repo: &Path, args: &[&str]) -> usize {
    let log = tempfile::NamedTempFile::new().unwrap();
    let out = layer_env(repo, args, &[("GIT_TRACE2_EVENT", log.path())]);
    assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    fs::read_to_string(log.path())
        .unwrap()
        .lines()
        .filter(|l| l.contains(r#""event":"cmd_name""#) && l.contains(r#""name":"fetch""#))
        .count()
}

fn enter_requests(repo: &Path, path: &str) -> usize {
    requests(repo, &["enter", repo.join(path).to_str().unwrap()])
}

#[test]
fn enter_fetches_a_layer_toml_with_the_files_of_its_layer() {
    // A leaf: one request takes its LAYER.toml and its files.
    let (_tmp, clone) = tree_clone();
    assert_eq!(enter_requests(&clone, "org/a"), 1);
    let want = [ORG_FILES, &["org/a/LAYER.toml", "org/a/a.txt"]].concat();
    assert_eq!(local_blobs(&clone), blobs_of(&clone, &want));
    let a = clone.join("org/a");
    assert_eq!(requests(&clone, &["leave", a.to_str().unwrap()]), 0);

    // An include level whose LAYER.toml is not local: one more request.
    let (_tmp, clone) = tree_clone();
    assert_eq!(enter_requests(&clone, "org/b/crates/c2"), 2);
    let want = [
        ORG_FILES,
        &[
            "org/b/.gitignore",
            "org/b/LAYER.toml",
            "org/b/b.txt",
            "org/b/crates/README.md",
            "org/b/crates/c1/LAYER.toml",
            "org/b/crates/c1/lib.rs",
            "org/b/crates/c2/LAYER.toml",
            "org/b/crates/c2/lib.rs",
        ],
    ]
    .concat();
    assert_eq!(local_blobs(&clone), blobs_of(&clone, &want));

    // A nested layer whose includes are local: one request.
    let (_tmp, clone) = tree_clone();
    assert_eq!(enter_requests(&clone, "org/b/crates/c1"), 1);
    assert_eq!(enter_requests(&clone, "org/b/crates/c2"), 1);
    assert_eq!(local_blobs(&clone), blobs_of(&clone, &want));
    // Nothing is missing: no request.
    assert_eq!(enter_requests(&clone, "org/b"), 0);
}

#[test]
fn enter_of_the_top_layer_fetches_no_nested_layer_toml() {
    let (_tmp, clone) = tree_clone();
    assert_eq!(enter_requests(&clone, "org"), 1);
    // The nested layers stay out, with their LAYER.toml.
    assert_eq!(local_blobs(&clone), blobs_of(&clone, ORG_FILES));
}

#[test]
fn enter_a_path_that_is_not_on_disk() {
    let (_tmp, clone) = tree_clone();
    // A directory deep in c1 that is in no tree, relative to the top.
    let out = Command::new(BIN)
        .args(["enter", "org/b/crates/c1/src/deep"])
        .current_dir(&clone)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "org/b/crates/c1\n");
    assert!(clone.join("org/b/crates/c1/lib.rs").exists());
    // From a directory that exists, with `..` through one that does not.
    let out = Command::new(BIN)
        .args(["enter", "../../a/x/../a.txt"])
        .current_dir(clone.join("org/b/crates"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "org/a\n");
    // A path in no layer.
    let out = layer(&clone, &["enter", clone.join("nope/x").to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("in no layer"), "{}", stderr(&out));
    assert_eq!(entered(&clone), ["org/b/crates/c1", "org/a"]);
    assert_clean(&clone);
}

#[test]
fn layer_ls_lists_the_layers_and_their_state() {
    let (_tmp, clone) = tree_clone();
    let ls = |dir: &Path, args: &[&str]| {
        let out = Command::new(BIN)
            .arg("ls")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out)
    };
    assert_eq!(
        ls(&clone, &[]),
        "out\torg\nout\torg/a\nout\torg/b\nout\torg/b/crates/c1\nout\torg/b/crates/c2\n"
    );
    enter(&clone, "org/b/crates/c2");
    assert_eq!(
        ls(&clone, &[]),
        "out\torg\nout\torg/a\nout\torg/b\nclosure\torg/b/crates/c1\nentered\torg/b/crates/c2\n"
    );
    // A path that is not on disk, and one inside a layer.
    assert_eq!(ls(&clone, &["org/b"]), ls(&clone, &["org/b/"]));
    assert_eq!(
        ls(&clone, &["org/b"]),
        "out\torg/b\nclosure\torg/b/crates/c1\nentered\torg/b/crates/c2\n"
    );
    assert_eq!(
        ls(&clone.join("org/b/crates"), &[]),
        "closure\torg/b/crates/c1\nentered\torg/b/crates/c2\n"
    );
    assert_eq!(ls(&clone, &["org/a/x"]), "");
    assert_eq!(ls(&clone, &["org/b/crates/c"]), "");
    // Not a tree clone.
    let (_tmp2, repo) = fixture();
    let out = layer(&repo, &["ls"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("not a tree clone"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn leave_removes_the_files_and_the_directory() {
    let (_tmp, clone) = tree_clone();
    let c2 = clone.join("org/b/crates/c2");
    enter(&clone, "org/b/crates/c2");
    enter(&clone, "org/a");

    // c1 is entered only through c2: leave refuses it.
    let out = layer(
        &clone,
        &["leave", clone.join("org/b/crates/c1").to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("not entered"), "{}", stderr(&out));

    // A local change in a layer that leaves: refused, nothing changes.
    fs::write(clone.join("org/b/crates/c1/new.rs"), "x\n").unwrap();
    let out = layer(&clone, &["leave", c2.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("org/b/crates/c1/new.rs"),
        "{}",
        stderr(&out)
    );
    assert!(c2.join("lib.rs").exists());
    fs::remove_file(clone.join("org/b/crates/c1/new.rs")).unwrap();
    // A change in a file of a directory above (cone mode) that leaves too.
    fs::write(clone.join("org/b/b.txt"), "changed\n").unwrap();
    let out = layer(&clone, &["leave", c2.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("org/b/b.txt"), "{}", stderr(&out));
    assert!(
        git(&clone, &["checkout", "--", "org/b/b.txt"])
            .status
            .success()
    );

    let out = layer(&clone, &["leave", c2.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "org/b/crates/c1\norg/b/crates/c2\n");
    assert_out(&clone.join("org/b"));
    assert!(clone.join("org/a/a.txt").exists());
    assert_clean(&clone);
    assert_eq!(entered(&clone), ["org/a"]);
    assert_eq!(sparse_dirs(&clone), ["org/b/"]);
}

#[test]
fn leave_removes_a_directory_with_only_ignored_files() {
    let (_tmp, clone) = tree_clone();
    let b = clone.join("org/b");
    enter(&clone, "org/b/crates/c2");
    // Build output: ignored by org/b/.gitignore.
    fs::create_dir_all(b.join("crates/c2/target")).unwrap();
    fs::write(b.join("crates/c2/target/out.log"), "x\n").unwrap();
    fs::write(b.join("build.log"), "x\n").unwrap();
    assert_clean(&clone);
    // Git expands the index once here, to look for untracked files in
    // the directory before it removes it.
    let out = layer(&clone, &["leave", b.join("crates/c2").to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "org/b/crates/c1\norg/b/crates/c2\n");
    // As in Git's cone mode: a directory outside the cone with only
    // ignored files goes, so no directory is inside a sparse entry.
    assert_out(&b);
    assert_eq!(sparse_dirs(&clone), ["org/"]);
    sparse_run(&clone, false, &["status", "--porcelain"]);
    assert_clean(&clone);
    // An untracked file: `leave` refuses.
    enter(&clone, "org/b");
    fs::write(b.join("new.txt"), "x\n").unwrap();
    let out = layer(&clone, &["leave", b.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("org/b/new.txt"), "{}", stderr(&out));
}

#[test]
fn sparse_index_stays_sparse_in_each_flow() {
    let (_tmp, src, clone) = tree_clone_of(TREE);
    let g = |args: &[&str]| sparse_run(&clone, false, args);
    let l = |args: &[&str]| sparse_run(&clone, true, args);
    let commit = |msg: &'static str| [&ID[..], &["commit", "-qm", msg]].concat();
    let b = clone.join("org/b");
    l(&["enter", b.to_str().unwrap()]);
    assert_eq!(
        sparse_dirs(&clone),
        ["org/a/", "org/b/crates/c1/", "org/b/crates/c2/"]
    );
    l(&["ls", clone.to_str().unwrap()]);
    g(&["status", "--porcelain", "--untracked-files=all"]);
    // A commit: `git add -A` and the pre-commit hook.
    fs::write(b.join("b.txt"), "local\n").unwrap();
    g(&["add", "-A"]);
    g(&commit("edit b"));
    // A stash and its pop.
    fs::write(b.join("b.txt"), "wip\n").unwrap();
    g(&["stash", "push", "-q"]);
    g(&["stash", "pop", "-q"]);
    g(&["checkout", "-q", "--", "org/b/b.txt"]);
    // Upstream: org/a goes, org/new comes, org/b includes c1.
    fs::remove_dir_all(src.join("org/a")).unwrap();
    commit_files(
        &src,
        &[
            ("org/b/LAYER.toml", "include = [\"org/b/crates/c1\"]\n"),
            ("org/new/LAYER.toml", ""),
            ("org/new/n.txt", "n\n"),
        ],
        "drop org/a, add org/new, include c1",
    );
    // A pull with a rebase of the local commit (post-rewrite hook).
    g(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "pull",
        "-q",
        "--rebase",
    ]);
    assert!(b.join("crates/c1/lib.rs").exists(), "c1 came in");
    assert_eq!(sparse_dirs(&clone), ["org/b/crates/c2/", "org/new/"]);
    assert_clean(&clone);
    // A checkout of the commit before: org/a is back, c1 leaves.
    g(&["checkout", "-q", "HEAD~2"]);
    assert_out(&b.join("crates/c1"));
    assert_out(&clone.join("org/new"));
    assert_eq!(
        sparse_dirs(&clone),
        ["org/a/", "org/b/crates/c1/", "org/b/crates/c2/"]
    );
    g(&["status", "--porcelain"]);
    assert_clean(&clone);
    l(&["leave", b.to_str().unwrap()]);
    assert_eq!(sparse_dirs(&clone), ["org/"]);
    assert_out(&clone.join("org"));
    assert_clean(&clone);
}

#[test]
fn enter_keeps_an_untracked_file_in_the_way() {
    let (_tmp, clone) = tree_clone();
    // A file on disk in the way of a file of the layer: Git keeps it and
    // shows it as a change. (Git sees it before the enter, as a file
    // outside the cone that exists: `sparse.expectFilesOutsideOfPatterns`
    // is false. It expands the index once and takes the file in.)
    fs::create_dir_all(clone.join("org/a")).unwrap();
    fs::write(clone.join("org/a/a.txt"), "mine\n").unwrap();
    enter(&clone, "org/a");
    assert_eq!(entered(&clone), ["org/a"]);
    assert_eq!(
        fs::read_to_string(clone.join("org/a/a.txt")).unwrap(),
        "mine\n"
    );
    let st = git(&clone, &["status", "--porcelain"]);
    assert_eq!(stdout(&st), " M org/a/a.txt\n");
}

#[test]
fn pre_commit_refuses_e9_in_a_tree_clone() {
    let (_tmp, clone) = tree_clone();
    enter(&clone, "org/b/crates/c2");
    let commit = |paths: &[&str]| {
        for p in paths {
            let p2 = clone.join(p);
            fs::create_dir_all(p2.parent().unwrap()).unwrap();
            fs::write(p2, "edit\n").unwrap();
            let out = git(&clone, &["add", "--sparse", p]);
            assert!(out.status.success(), "{}", stderr(&out));
        }
        let out = git(&clone, &[&ID[..], &["commit", "-qm", "edit"]].concat());
        if !out.status.success() {
            assert!(git(&clone, &["reset", "-q", "--hard"]).status.success());
            if clone.join("org/a").exists() {
                fs::remove_dir_all(clone.join("org/a")).unwrap();
            }
        }
        out
    };
    // The entered layer: writable.
    let out = commit(&["org/b/crates/c2/lib.rs"]);
    assert!(out.status.success(), "{}", stderr(&out));
    // c1 came in only through c2, which includes it read-only.
    let out = commit(&["org/b/crates/c1/lib.rs"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("E9\torg/b/crates/c1\torg/b/crates/c1/lib.rs"),
        "{err}"
    );
    assert!(err.contains("read-only"), "{err}");
    // A direct file of a directory above (cone mode), and a new file in a
    // layer that is not entered.
    let out = commit(&["org/README.md", "org/a/new.txt"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(err.contains("E9\torg\torg/README.md"), "{err}");
    assert!(err.contains("E9\torg/a\torg/a/new.txt"), "{err}");
    assert!(err.contains("not entered"), "{err}");
    // Enter c1 yourself: now writable.
    enter(&clone, "org/b/crates/c1");
    let out = commit(&["org/b/crates/c1/lib.rs"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_clean(&clone);
}

#[test]
fn worktrees_have_their_own_entered_layers() {
    let (tmp, clone) = tree_clone();
    enter(&clone, "org/a");
    let wt = tmp.path().join("wt");
    let out = git(
        &clone,
        &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    // The post-checkout hook starts the new worktree with no layer.
    assert_out(&wt.join("org"));
    assert_clean(&wt);
    enter(&wt, "org/b/crates/c1");
    assert!(wt.join("org/b/crates/c1/lib.rs").exists());
    assert_out(&wt.join("org/a"));
    assert_eq!(entered(&wt), ["org/b/crates/c1"]);
    assert!(!sparse_dirs(&wt).is_empty());
    // The first worktree did not change.
    assert_eq!(entered(&clone), ["org/a"]);
    assert!(clone.join("org/a/a.txt").exists());
    assert_out(&clone.join("org/b"));
    assert_clean(&clone);
    assert_clean(&wt);
}

#[test]
fn concurrent_enters_keep_both_layers() {
    let (_tmp, clone) = tree_clone();
    let spawn = |p: &str| {
        Command::new(BIN)
            .arg("--repo")
            .arg(&clone)
            .args(["enter", clone.join(p).to_str().unwrap()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    for _ in 0..3 {
        let (a, b) = (spawn("org/a"), spawn("org/b/crates/c2"));
        for c in [a, b] {
            let out = c.wait_with_output().unwrap();
            assert!(out.status.success(), "{}", stderr(&out));
        }
        assert_eq!(entered(&clone).len(), 2, "{:?}", entered(&clone));
        assert!(clone.join("org/a/a.txt").exists());
        assert!(clone.join("org/b/crates/c2/lib.rs").exists());
        assert_clean(&clone);
        for p in ["org/a", "org/b/crates/c2"] {
            let out = layer(&clone, &["leave", clone.join(p).to_str().unwrap()]);
            assert!(out.status.success(), "{}", stderr(&out));
        }
    }
}

#[test]
fn glob_characters_in_a_layer_name_are_literal() {
    let files = [
        ("org/LAYER.toml", ""),
        ("org/we*rd/LAYER.toml", ""),
        ("org/we*rd/f.txt", "f\n"),
        ("org/weXrd/LAYER.toml", ""),
        ("org/weXrd/g.txt", "g\n"),
        ("org/q[1]/LAYER.toml", ""),
        ("org/q1/LAYER.toml", ""),
    ];
    let (_tmp, _src, clone) = tree_clone_of(&files);
    enter(&clone, "org/we*rd");
    enter(&clone, "org/q[1]");
    assert!(clone.join("org/we*rd/f.txt").exists());
    assert_out(&clone.join("org/weXrd"));
    assert_out(&clone.join("org/q1"));
    let sparse = fs::read_to_string(clone.join(".git/info/sparse-checkout")).unwrap();
    assert!(sparse.contains("/org/we\\*rd/\n"), "{sparse}");
    assert!(sparse.contains("/org/q\\[1]/\n"), "{sparse}");
    assert_clean(&clone);
}

#[test]
fn pull_refreshes_the_closure() {
    let (_tmp, src, clone) = tree_clone_of(TREE);
    enter(&clone, "org/a");
    // Upstream: org/a now includes c1, and a new layer org/new.
    let next = [
        ("org/a/LAYER.toml", "include = [\"org/b/crates/c1\"]\n"),
        ("org/new/LAYER.toml", ""),
        ("org/new/n.txt", "n\n"),
    ];
    commit_files(&src, &next, "include c1, add org/new");
    // A pull with a rebase and no local commit: a fast-forward.
    let out = git(&clone, &["pull", "-q", "--rebase"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(clone.join("org/b/crates/c1/lib.rs").exists(), "c1 came in");
    assert_out(&clone.join("org/new"));
    assert_out(&clone.join("org/b/crates/c2"));
    let out = layer(&clone, &["ls", clone.join("org/new").to_str().unwrap()]);
    assert_eq!(stdout(&out), "out\torg/new\n");
    assert_clean(&clone);
    // A checkout of the old commit takes c1 out again.
    let out = git(&clone, &["checkout", "-q", "HEAD~1"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_out(&clone.join("org/b"));
    assert!(clone.join("org/a/a.txt").exists());
    assert_clean(&clone);
}

#[test]
fn clone_sets_fsmonitor_when_git_has_it() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    assert!(git(&src, &["init", "-q", "-b", "main"]).status.success());
    commit_files(&src, &[("a/LAYER.toml", "")], "tree");
    git(&src, &["config", "uploadpack.allowFilter", "true"]);
    let clone = tmp.path().join("clone");
    let url = format!("file://{}", src.display());
    let out = layer(tmp.path(), &["clone", &url, clone.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    let build = stdout(&git(tmp.path(), &["version", "--build-options"]));
    let want = if build.contains("fsmonitor--daemon") {
        "true\n"
    } else {
        ""
    };
    assert_eq!(
        stdout(&git(&clone, &["config", "--get", "core.fsmonitor"])),
        want
    );
    // Stop the daemon before the temp dir goes.
    git(&clone, &["fsmonitor--daemon", "stop"]);
}

#[test]
fn clone_removes_the_directory_it_made_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("clone");
    // Not a repo: git clone fails. A URL that starts with `-` is a URL.
    let out = layer(
        tmp.path(),
        &["clone", "--no-fsmonitor", "-nope", dir.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(!dir.exists());
    // A repo with no commit: `layer clone` fails after `git clone`.
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    assert!(git(&src, &["init", "-q"]).status.success());
    let url = format!("file://{}", src.display());
    let out = layer(
        tmp.path(),
        &["clone", "--no-fsmonitor", &url, dir.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(!dir.exists(), "the half-made clone is gone");
    // A directory that was there before stays.
    fs::create_dir_all(&dir).unwrap();
    let out = layer(
        tmp.path(),
        &["clone", "--no-fsmonitor", &url, dir.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(dir.exists());
}

#[test]
fn tree_clone_refuses_checkout_and_enter_needs_a_tree_clone() {
    let (_tmp, clone) = tree_clone();
    let out = layer(&clone, &["checkout", "org/a"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("tree clone"), "{}", stderr(&out));

    let (_tmp2, repo) = fixture();
    let out = layer(&repo, &["enter", repo.join("core").to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("not a tree clone"),
        "{}",
        stderr(&out)
    );
}

/// `layer notify <args>` on `mono` with these reader names (`None`: the
/// variable is not set).
fn notify(mono: &Path, args: &[&str], readers: Option<&str>) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("--repo").arg(mono).arg("notify").args(args);
    match readers {
        Some(r) => cmd.env("LAYER_READERS", r),
        None => cmd.env_remove("LAYER_READERS"),
    };
    cmd.output().unwrap()
}

/// Lines of `layer notify list` for a reader of vault.
fn vault_records(mono: &Path, all: bool) -> Vec<String> {
    let args: &[&str] = if all { &["list", "--all"] } else { &["list"] };
    let out = notify(mono, args, Some("@vault-team"));
    assert!(out.status.success(), "{}", stderr(&out));
    stdout(&out).lines().map(str::to_string).collect()
}

/// Add `core/extra.txt` and a vault override of it, not committed.
fn add_vault_override(dir: &Path) {
    fs::write(dir.join("core/extra.txt"), "extra\n").unwrap();
    let blob = stdout(&git(dir, &["hash-object", "core/extra.txt"]))
        .trim()
        .to_string();
    fs::create_dir_all(dir.join("vault/.layer/tree/core")).unwrap();
    fs::write(dir.join("vault/.layer/tree/core/extra.txt"), "vault\n").unwrap();
    let contrib = dir.join("vault/.layer/contrib.toml");
    let mut text = fs::read_to_string(&contrib).unwrap();
    text +=
        &format!("\n[[override]]\npath = \"core/extra.txt\"\nfrom = \"core\"\nbase = \"{blob}\"\n");
    fs::write(&contrib, text).unwrap();
}

/// A reader of vault pushes `add_vault_override`. Returns the output.
fn vault_overrides_extra(work: &Path) -> Output {
    add_vault_override(work);
    assert!(git(work, &["add", "-A"]).status.success());
    assert!(
        git(work, &["commit", "-qm", "vault overrides extra"])
            .status
            .success()
    );
    let out = push_reader(work, "HEAD:main", "@vault-team", Some("@vault-team"));
    assert!(out.status.success(), "{}", stderr(&out));
    out
}

/// Commit the delete of `core/extra.txt`: only the vault override breaks
/// (E4 in vault). Returns the commit.
fn break_vault(work: &Path, msg: &str) -> String {
    assert!(git(work, &["rm", "-q", "core/extra.txt"]).status.success());
    assert!(git(work, &["commit", "-qm", msg]).status.success());
    rev(work, "HEAD")
}

/// The pusher's output shows nothing of a hidden layer.
fn assert_quiet(out: &Output) {
    let err = stderr(out);
    for word in ["vault", "hidden", "E4", "W2", "refused"] {
        assert!(!err.contains(word), "{word}: {err}");
    }
}

#[test]
fn pre_receive_accepts_a_push_that_breaks_only_a_hidden_layer() {
    for readers in [None, Some(""), Some("@platform-team")] {
        let (_tmp, mono, work) = server();
        vault_overrides_extra(&work);
        let bad = break_vault(&work, "drop extra");
        let out = push_reader(&work, "HEAD:main", "", readers);
        assert!(out.status.success(), "{readers:?}: {}", stderr(&out));
        assert_quiet(&out);
        assert_eq!(rev(&mono, "main"), bad);
        // The error is in the tree: the full check shows it.
        let check = stdout(&layer(&mono, &["check"]));
        assert!(check.contains("E4\tvault\tcore/extra.txt\t"), "{check}");

        // Two errors in vault: E4 at the target, E8 at its record.
        let lines = vault_records(&mono, false);
        let fields: Vec<Vec<&str>> = lines.iter().map(|l| l.split('\t').collect()).collect();
        let want = [
            [
                "1",
                "refs/heads/main",
                &bad,
                "E4",
                "vault",
                "core/extra.txt",
            ],
            [
                "2",
                "refs/heads/main",
                &bad,
                "E8",
                "vault",
                "vault/.layer/contrib.toml",
            ],
        ];
        assert_eq!(fields.len(), want.len(), "{lines:?}");
        for (f, w) in fields.iter().zip(want) {
            assert_eq!(f.len(), 9, "{lines:?}");
            assert_eq!([f[0], f[2], f[3], f[4], f[5], f[6]], w, "{lines:?}");
            assert_eq!(f[7], "@vault-team");
        }
        // Others see no record, and their acks change nothing.
        for r in [None, Some(""), Some("@platform-team @core-team")] {
            for args in [
                &["list"][..],
                &["list", "--all"],
                &["list", "--layer", "vault"],
                &["ack"],
                &["ack", "--layer", "vault"],
            ] {
                let out = notify(&mono, args, r);
                assert!(out.status.success(), "{args:?}: {}", stderr(&out));
                assert_eq!(stdout(&out), "", "{args:?}");
                assert_eq!(stderr(&out), "", "{args:?}");
            }
        }
        assert_eq!(vault_records(&mono, false), lines);
    }
}

#[test]
fn notify_ack_then_later_pushes_and_a_fix_add_no_record() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    break_vault(&work, "drop extra");
    assert!(push_reader(&work, "HEAD:main", "", None).status.success());
    // The next push keeps the error of its parent: no new record.
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "platform"]).status.success());
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    assert_eq!(vault_records(&mono, false).len(), 2);

    let vault = Some("@vault-team");
    let out = notify(&mono, &["ack", "--upto", "0"], vault);
    assert_eq!(stdout(&out), "");
    assert_eq!(vault_records(&mono, false).len(), 2);
    let out = notify(&mono, &["ack", "--layer", "vault"], vault);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "vault\t2\n");
    assert_eq!(vault_records(&mono, false).len(), 0);
    assert_eq!(vault_records(&mono, true).len(), 2);

    // A push that fixes the hidden error: accepted, quiet, no record.
    fs::write(work.join("core/extra.txt"), "extra\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(
        git(&work, &["commit", "-qm", "extra back"])
            .status
            .success()
    );
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    let check = stdout(&layer(&mono, &["check"]));
    assert!(!check.contains("E4\tvault"), "{check}");
    assert_eq!(vault_records(&mono, true).len(), 2);
}

#[test]
fn pre_receive_refuses_a_visible_error_and_shows_only_it() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let before = rev(&mono, "main");
    assert!(git(&work, &["rm", "-q", "core/extra.txt"]).status.success());
    fs::write(work.join("platform/.layer/tree/core/new.txt"), "x\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(git(&work, &["commit", "-qm", "both"]).status.success());
    let out = push_reader(&work, "HEAD:main", "@platform-team", None);
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("E4\tplatform\tcore/new.txt\t"), "{err}");
    assert!(!err.contains("vault") && !err.contains("hidden"), "{err}");
    assert!(err.contains("push refused: 1 errors"), "{err}");
    assert_eq!(rev(&mono, "main"), before);
    assert!(!mono.join("layer-notify.log").exists());
}

#[test]
fn pre_receive_refuses_a_reader_who_breaks_the_layer() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    break_vault(&work, "drop extra");
    let out = push_reader(&work, "HEAD:main", "", Some("@vault-team"));
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("E4\tvault\tcore/extra.txt\t"), "{err}");
    assert!(!mono.join("layer-notify.log").exists());
}

#[test]
fn pre_receive_secret_root_layer_refuses_and_names_nothing() {
    let (_tmp, mono, work) = server();
    fs::write(
        work.join("LAYER.toml"),
        "owners = [\"@root-team\"]\nreaders = [\"@root-team\"]\n",
    )
    .unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(git(&work, &["commit", "-qm", "root"]).status.success());
    let all = Some("@root-team @vault-team");
    let out = push_reader(&work, "HEAD:main", "@root-team", all);
    assert!(out.status.success(), "{}", stderr(&out));
    // Each layer is under the root, so each is hidden from this pusher.
    // The delete breaks product (E5) and vault (E4); S3 refuses it.
    assert!(
        git(&work, &["rm", "-q", "core/legacy.txt"])
            .status
            .success()
    );
    assert!(
        git(&work, &["commit", "-qm", "drop legacy"])
            .status
            .success()
    );
    let out = push_reader(&work, "HEAD:main", "", Some("@vault-team"));
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("E12\t"), "{err}");
    for word in ["vault", "core", "product", "legacy", "E4", "E5"] {
        assert!(!err.contains(word), "{word}: {err}");
    }
    assert_no_broken_record(&mono);
}

#[test]
fn pre_receive_include_cycle_through_a_hidden_layer_stays_refused() {
    let (_tmp, mono, work) = server();
    let toml = fs::read_to_string(work.join("core/LAYER.toml")).unwrap();
    let cyc = toml.replace("include  = []", "include  = [\"vault\"]");
    assert_ne!(cyc, toml);
    fs::write(work.join("core/LAYER.toml"), cyc).unwrap();
    assert!(git(&work, &["commit", "-qam", "cycle"]).status.success());
    let out = push_reader(&work, "HEAD:main", "@core-team", None);
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("error in a hidden layer"), "{err}");
    assert!(!err.contains("vault"), "{err}");
    assert_no_broken_record(&mono);
}

#[test]
fn pre_receive_concurrent_notifications_keep_every_record() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let n = 6;
    let mut commits = Vec::new();
    for i in 0..n {
        let b = format!("b{i}");
        assert!(
            git(&work, &["checkout", "-qb", &b, "main"])
                .status
                .success()
        );
        commits.push(break_vault(&work, &format!("drop extra {i}")));
    }
    let pushes: Vec<_> = (0..n)
        .map(|i| {
            let work = work.clone();
            std::thread::spawn(move || {
                push_reader(&work, &format!("b{i}:refs/heads/b{i}"), "", None)
            })
        })
        .collect();
    for p in pushes {
        let out = p.join().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        assert_quiet(&out);
    }
    let lines = vault_records(&mono, false);
    assert!(
        lines.iter().all(|l| l.split('\t').count() == 9),
        "{lines:?}"
    );
    // Two records (E4, E8) per push.
    let mut got: Vec<String> = lines
        .iter()
        .map(|l| l.split('\t').nth(3).unwrap().to_string())
        .collect();
    got.sort();
    let mut want: Vec<String> = commits
        .iter()
        .flat_map(|c| [c.clone(), c.clone()])
        .collect();
    want.sort();
    assert_eq!(got, want);
}

#[test]
fn notify_append_keeps_lines_whole_under_concurrency() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("log");
    // Lines longer than a pipe buffer: only the lock keeps them whole.
    let writers: Vec<_> = (0..8)
        .map(|t| {
            let log = log.clone();
            std::thread::spawn(move || {
                for i in 0..40 {
                    let line = format!("{t}:{i}:{}", "x".repeat(20_000));
                    layer::notify::append(&log, &[line.clone(), line]).unwrap();
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    let text = layer::notify::read(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 8 * 40 * 2);
    for l in lines {
        let (head, xs) = l.rsplit_once(':').unwrap();
        assert_eq!(xs.len(), 20_000, "{head}");
        assert!(xs.bytes().all(|b| b == b'x'), "{head}");
    }
}

#[test]
fn pre_receive_runs_the_notify_hook_and_never_fails_on_it() {
    let (tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let got = tmp.path().join("hook-input");
    let cmd = format!(
        "cat > '{}.tmp' && mv '{0}.tmp' '{0}'; echo noise; echo noise >&2; exit 3",
        got.display()
    );
    assert!(
        git(&mono, &["config", "layer.notifyHook", &cmd])
            .status
            .success()
    );
    let bad = break_vault(&work, "drop extra");
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    assert!(!stderr(&out).contains("noise"));
    // The hook runs on after the push: wait for its file.
    for _ in 0..100 {
        if got.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let text = fs::read_to_string(&got).unwrap();
    assert!(text.starts_with("error\t"), "{text}");
    assert!(
        text.contains(&format!(
            "\trefs/heads/main\t{bad}\tE4\tvault\tcore/extra.txt\t@vault-team\t"
        )),
        "{text}"
    );

    // A command that cannot run fails nothing; the record still lands.
    let none = "/nonexistent/notify-hook";
    assert!(
        git(&mono, &["config", "layer.notifyHook", none])
            .status
            .success()
    );
    fs::write(work.join("core/extra.txt"), "extra\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(
        git(&work, &["commit", "-qm", "extra back"])
            .status
            .success()
    );
    assert!(push_reader(&work, "HEAD:main", "", None).status.success());
    break_vault(&work, "drop extra again");
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    assert_eq!(vault_records(&mono, false).len(), 4);
}

#[test]
fn notify_has_no_record_when_another_hook_refuses_the_push() {
    let (tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let got = tmp.path().join("hook-input");
    let cmd = format!("cat >> '{}'", got.display());
    assert!(
        git(&mono, &["config", "layer.notifyHook", &cmd])
            .status
            .success()
    );
    // The layer hook accepts the push, then another check refuses it.
    install_hook(
        &mono,
        "pre-receive",
        "layer hook pre-receive || exit; exit 1",
    );
    let before = rev(&mono, "main");
    let bad = break_vault(&work, "drop extra");
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(!out.status.success(), "{}", stderr(&out));
    assert_eq!(rev(&mono, "main"), before);
    assert_eq!(vault_records(&mono, true), Vec::<String>::new());
    assert_no_broken_record(&mono);

    // A non-atomic push of two refs: the update hook refuses one. Only
    // the ref that lands gets records.
    install_hook(&mono, "pre-receive", "exec layer hook pre-receive");
    install_hook(
        &mono,
        "update",
        "[ \"$1\" = refs/heads/x ] && exit 1; exit 0",
    );
    let out = push_refs(&work, &["HEAD:main", "HEAD:refs/heads/x"], "", None);
    assert!(!out.status.success(), "{}", stderr(&out));
    assert_eq!(rev(&mono, "main"), bad);
    let lines = vault_records(&mono, false);
    let refs: Vec<(&str, &str)> = lines
        .iter()
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f[2], f[3])
        })
        .collect();
    // One record per error: the refused push of the same update left
    // pending records, and they do not show twice.
    assert_eq!(
        refs,
        [("refs/heads/main", bad.as_str()), ("refs/heads/main", &bad)],
        "{lines:?}"
    );
    // The notify hook got the records of the push that landed only.
    for _ in 0..100 {
        if fs::read_to_string(&got).is_ok_and(|t| t.lines().count() == 2) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let text = fs::read_to_string(&got).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
}

#[test]
fn notify_keeps_the_records_of_a_commit_whose_other_ref_lands() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let bad = break_vault(&work, "drop extra");
    // The commit goes to main and x in one push; the update hook refuses
    // main. The layer hook checks the commit once, under main.
    install_hook(
        &mono,
        "update",
        "[ \"$1\" = refs/heads/main ] && exit 1; exit 0",
    );
    let out = push_refs(&work, &["HEAD:main", "HEAD:refs/heads/x"], "", None);
    assert!(!out.status.success(), "{}", stderr(&out));
    assert_eq!(rev(&mono, "x"), bad);
    let got = |mono: &Path| -> Vec<(String, String, String)> {
        vault_records(mono, true)
            .iter()
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                (f[2].to_string(), f[3].to_string(), f[4].to_string())
            })
            .collect()
    };
    let x = |code: &str| ("refs/heads/x".to_string(), bad.clone(), code.to_string());
    assert_eq!(got(&mono), [x("E4"), x("E8")]);

    // Both refs land: one record per error, under the first ref.
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let bad = break_vault(&work, "drop extra");
    let out = push_refs(&work, &["HEAD:main", "HEAD:refs/heads/x"], "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    let main = |code: &str| ("refs/heads/main".to_string(), bad.clone(), code.to_string());
    assert_eq!(got(&mono), [main("E4"), main("E8")]);
}

#[test]
fn notify_loses_no_record_while_the_log_lock_is_held() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let n = 10;
    let mut commits = Vec::new();
    for i in 0..n {
        let b = format!("b{i}");
        assert!(
            git(&work, &["checkout", "-qb", &b, "main"])
                .status
                .success()
        );
        commits.push(break_vault(&work, &format!("drop extra {i}")));
    }
    // Hold the log lock longer than any bounded wait of the notify step
    // while all pushes run.
    let held = fs::File::create(mono.join("layer-notify.log")).unwrap();
    held.lock().unwrap();
    let pushes: Vec<_> = (0..n)
        .map(|i| {
            let work = work.clone();
            std::thread::spawn(move || {
                push_reader(&work, &format!("b{i}:refs/heads/b{i}"), "", None)
            })
        })
        .collect();
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert!(!mono.join("layer-notify.pending").exists());
    held.unlock().unwrap();
    for p in pushes {
        let out = p.join().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        assert_quiet(&out);
    }
    let mut got: Vec<String> = vault_records(&mono, false)
        .iter()
        .map(|l| l.split('\t').nth(3).unwrap().to_string())
        .collect();
    got.sort();
    let mut want: Vec<String> = commits
        .iter()
        .flat_map(|c| [c.clone(), c.clone()])
        .collect();
    want.sort();
    assert_eq!(got, want);
    let err = fs::read_to_string(mono.join("layer-notify.err")).unwrap_or_default();
    assert_eq!(err, "");
}

#[test]
fn notify_has_no_record_when_the_ref_update_loses_a_race() {
    let (tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let old = rev(&mono, "main");
    let other = rev(&mono, "main~1");
    // After the layer hook accepts the push, another push moves main
    // (once): the ref update of this push then fails.
    let flag = tmp.path().join("race");
    fs::write(&flag, "").unwrap();
    install_hook(
        &mono,
        "pre-receive",
        &format!(
            "layer hook pre-receive || exit\n\
             if [ -e '{f}' ]; then rm '{f}'; env -u GIT_QUARANTINE_PATH -u GIT_OBJECT_DIRECTORY \
             -u GIT_ALTERNATE_OBJECT_DIRECTORIES git update-ref refs/heads/main {other}; fi",
            f = flag.display()
        ),
    );
    let bad = break_vault(&work, "drop extra");
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(!out.status.success(), "{}", stderr(&out));
    assert!(!flag.exists());
    assert_eq!(rev(&mono, "main"), other);
    assert_eq!(vault_records(&mono, true), Vec::<String>::new());

    // The other push goes away; the same update lands now: one record per
    // error, not two.
    assert!(
        git(&mono, &["update-ref", "refs/heads/main", &old])
            .status
            .success()
    );
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    assert_eq!(rev(&mono, "main"), bad);
    let lines = vault_records(&mono, true);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines.iter().all(|l| l.split('\t').nth(3) == Some(&bad)));
}

/// `layer notify health` on `mono` for these reader names.
fn health(mono: &Path, readers: Option<&str>) -> Output {
    notify(mono, &["health"], readers)
}

#[test]
fn notify_hook_processes_do_not_hold_the_push() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    // The hook leaves a process that runs on, with stdin, stdout and
    // stderr closed: only an inherited descriptor could make Git wait.
    let cmd = "sleep 30 </dev/null >/dev/null 2>&1 &";
    assert!(
        git(&mono, &["config", "layer.notifyHook", cmd])
            .status
            .success()
    );
    break_vault(&work, "drop extra");
    let start = std::time::Instant::now();
    let out = push_reader(&work, "HEAD:main", "", None);
    let took = start.elapsed();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    assert_eq!(vault_records(&mono, false).len(), 2);
}

#[test]
fn notify_health_shows_hook_failures_to_admins_only() {
    let (_tmp, mono, work) = server();
    vault_overrides_extra(&work);
    let out = health(&mono, Some("@vault-team"));
    assert_eq!((out.status.code(), stdout(&out)), (Some(0), String::new()));
    assert!(
        git(&mono, &["config", "layer.notifyHook", "echo noise; exit 3"])
            .status
            .success()
    );
    break_vault(&work, "drop extra");
    let out = push_reader(&work, "HEAD:main", "", None);
    // The push succeeds and shows nothing of the hook.
    assert!(out.status.success(), "{}", stderr(&out));
    assert_quiet(&out);
    assert!(!stderr(&out).contains("noise"));
    assert_eq!(vault_records(&mono, false).len(), 2);
    // The hook runs on after the push: wait for its failure.
    let mut out = health(&mono, Some("@vault-team"));
    for _ in 0..100 {
        if out.status.code() == Some(1) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        out = health(&mono, Some("@vault-team"));
    }
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    let f: Vec<&str> = text.trim_end().split('\t').collect();
    assert_eq!(f.len(), 4, "{text}");
    assert_eq!(
        [f[0], f[1], f[3]],
        ["hook", "1", "notifyHook: exit status 3 (2 records)"]
    );
    assert_eq!(text.lines().count(), 1, "{text}");
    // Others may not read vault: the same output as a healthy server.
    for r in [None, Some(""), Some("@platform-team @core-team")] {
        let out = health(&mono, r);
        assert_eq!(out.status.code(), Some(0), "{r:?}");
        assert_eq!(stdout(&out), "", "{r:?}");
        assert_eq!(stderr(&out), "", "{r:?}");
    }
    // `--since` leaves out old lines.
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let out = notify(&mono, &["health", "--since", "1"], Some("@vault-team"));
    assert_eq!((out.status.code(), stdout(&out)), (Some(0), String::new()));

    // A hook that hangs is killed after the timeout, and the push still
    // succeeds.
    for (k, v) in [
        ("layer.notifyHook", "sleep 30"),
        ("layer.notifyHookTimeout", "1"),
    ] {
        assert!(git(&mono, &["config", k, v]).status.success());
    }
    fs::write(work.join("core/extra.txt"), "extra\n").unwrap();
    assert!(git(&work, &["add", "-A"]).status.success());
    assert!(git(&work, &["commit", "-qm", "back"]).status.success());
    assert!(push_reader(&work, "HEAD:main", "", None).status.success());
    break_vault(&work, "drop extra again");
    let start = std::time::Instant::now();
    let out = push_reader(&work, "HEAD:main", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
    let mut text = String::new();
    for _ in 0..100 {
        text = stdout(&health(&mono, Some("@vault-team")));
        if text.contains("timeout") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        text.contains("hook\t2\t")
            && text.contains("notifyHook: killed after a timeout of 1 s (2 records)"),
        "{text}"
    );
}

#[test]
fn ci_hides_errors_in_layers_the_author_may_not_read() {
    let (tmp, repo) = fixture();
    add_vault_override(&repo);
    commit_all(&repo, "vault overrides extra");
    assert!(git(&repo, &["checkout", "-qb", "pr"]).status.success());
    let bad = break_vault(&repo, "drop extra");
    let out = ci(&repo, &[]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert_eq!(stdout(&out), "");
    assert_eq!(stderr(&out), "");

    let notes = tmp.path().join("notes");
    let out = ci(&repo, &["--notify-out", notes.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stdout(&out));
    let text = fs::read_to_string(&notes).unwrap();
    assert!(
        text.contains(&format!(
            "\t{bad}\tE4\tvault\tcore/extra.txt\t@vault-team\t"
        )),
        "{text}"
    );

    let out = ci(&repo, &["--author-readers", "@vault-team"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stdout(&out).starts_with(&format!("E4\tvault\tcore/extra.txt\t{bad}\t")),
        "{}",
        stdout(&out)
    );

    // E10 on a hidden layer: the check fails, with no name in the output.
    let toml = fs::read_to_string(repo.join("vault/LAYER.toml")).unwrap();
    fs::write(repo.join("vault/LAYER.toml"), toml + "# x\n").unwrap();
    commit_all(&repo, "edit vault layer file");
    let out = ci(&repo, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "E10\t\t\t\terror in a hidden layer\n");
    let out = ci(&repo, &["--format", "github"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "::error title=E10::error in a hidden layer\n");
    assert!(!stderr(&out).contains("vault"));
}

#[test]
fn pre_commit_warns_on_a_commit_over_a_secret_and_a_public_layer() {
    let (_tmp, repo) = fixture();
    assert!(layer(&repo, &["checkout", "vault"]).status.success());
    let edit = |text: &str| {
        fs::write(repo.join("vault/keys.txt"), text).unwrap();
        fs::write(repo.join("core/legacy.txt"), text).unwrap();
    };
    edit("v2\n");
    let out = git(&repo, &["commit", "-qam", "both"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains(
            "W2\tvault\t\tThis commit changes a secret layer and a public layer (core). \
             All readers of the public layer can read the message, the author and the date \
             of this commit."
        ),
        "{}",
        stderr(&out)
    );
    fs::write(repo.join("vault/keys.txt"), "v3\n").unwrap();
    let out = git(&repo, &["commit", "-qam", "vault only"]);
    assert!(out.status.success());
    assert!(!stderr(&out).contains("W2"), "{}", stderr(&out));

    assert!(
        git(&repo, &["config", "layer.warnCrossSecret", "false"])
            .status
            .success()
    );
    edit("v4\n");
    let out = git(&repo, &["commit", "-qam", "both, off"]);
    assert!(out.status.success());
    assert!(!stderr(&out).contains("W2"), "{}", stderr(&out));
}

#[test]
fn tree_pre_commit_warns_on_a_commit_over_a_secret_and_a_public_layer() {
    let (_tmp, _src, clone) = tree_clone_of(&[
        ("pub/LAYER.toml", ""),
        ("pub/a.txt", "a\n"),
        (
            "sec/LAYER.toml",
            "include = [\"pub\"]\nreaders = [\"@s\"]\n",
        ),
        ("sec/s.txt", "s\n"),
    ]);
    enter(&clone, "sec");
    fs::write(clone.join("pub/a.txt"), "a2\n").unwrap();
    fs::write(clone.join("sec/s.txt"), "s2\n").unwrap();
    let out = git(&clone, &[&ID[..], &["commit", "-qam", "both"]].concat());
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out)
            .contains("W2\tsec\t\tThis commit changes a secret layer and a public layer (pub)."),
        "{}",
        stderr(&out)
    );
    fs::write(clone.join("pub/a.txt"), "a3\n").unwrap();
    let out = git(&clone, &[&ID[..], &["commit", "-qam", "pub only"]].concat());
    assert!(out.status.success());
    assert!(!stderr(&out).contains("W2"), "{}", stderr(&out));
}

#[test]
fn pre_receive_warns_only_readers_of_the_secret_layer() {
    let (_tmp, mono, work) = server();
    let out = vault_overrides_extra(&work);
    let c = rev(&work, "HEAD");
    let want = format!(
        "W2\t\t\tCommit {} in refs/heads/main changes a secret layer and a public layer. \
         All readers of the public layer can read the message, the author and the date of \
         this commit.",
        &c[..12]
    );
    assert!(stderr(&out).contains(&want), "{}", stderr(&out));

    // A root commit with the same tree, by a pusher who may not read
    // vault: no warning, so no hint of the secret layer.
    assert!(
        git(&work, &["checkout", "-q", "--orphan", "o"])
            .status
            .success()
    );
    assert!(git(&work, &["commit", "-qm", "same tree"]).status.success());
    let out = push_reader(&work, "o:refs/heads/o", "", None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stderr(&out), "");

    // Off on the server.
    assert!(git(&work, &["checkout", "-q", "main"]).status.success());
    assert!(
        git(&mono, &["config", "layer.warnCrossSecret", "false"])
            .status
            .success()
    );
    fs::write(work.join("vault/keys.txt"), "v2\n").unwrap();
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    assert!(git(&work, &["commit", "-qam", "both"]).status.success());
    let out = push_reader(&work, "HEAD:main", "", Some("@vault-team"));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stderr(&out).contains("W2"), "{}", stderr(&out));
}

/// The whole stderr of a push, with the remote URL as `MONO`: the bytes
/// that the pusher sees.
fn pusher_sees(work: &Path, out: &Output) -> String {
    let url = stdout(&git(work, &["remote", "get-url", "origin"]));
    stderr(out).replace(url.trim(), "MONO")
}

/// One line of hook output, as the pusher sees it.
fn remote(line: &str) -> String {
    format!("remote: {line}        \n")
}

/// The end of the output of a push that the hook refused.
fn refused_tail(n: usize, update: &str) -> String {
    format!(
        "{}To MONO\n ! [remote rejected] {update} (pre-receive hook declined)\n\
         error: failed to push some refs to 'MONO'\n",
        remote(&format!("layer: push refused: {n} errors (spec §8)"))
    )
}

const E12_LINE: &str = "E12\t\t\tpush changes a layer the pusher may not read";

/// Commit `vault/LAYER.toml` without its readers: E10 and E12.
fn open_vault(work: &Path) -> String {
    let toml = fs::read_to_string(work.join("vault/LAYER.toml")).unwrap();
    fs::write(work.join("vault/LAYER.toml"), toml.replace("readers", "#")).unwrap();
    assert!(
        git(work, &["commit", "-qam", "open vault"])
            .status
            .success()
    );
    rev(work, "HEAD")
}

#[test]
fn parity_redacted_e10_and_e12_output_is_unchanged() {
    for readers in [None, Some(""), Some("@platform-team")] {
        let (_tmp, _mono, work) = server();
        let c = open_vault(&work);
        let out = push_reader(&work, "HEAD:main", "@platform-team", readers);
        assert!(!out.status.success());
        let want = format!(
            "{}{}{}",
            remote("E10\t\t\terror in a hidden layer; in refs/heads/main"),
            remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &c[..12])),
            refused_tail(2, "HEAD -> main")
        );
        assert_eq!(pusher_sees(&work, &out), want, "{readers:?}");
    }
}

/// Commit a change to `vault/keys.txt` and `platform/server.txt`.
fn edit_vault_and_platform(work: &Path) -> String {
    fs::write(work.join("vault/keys.txt"), "leaked\n").unwrap();
    fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
    assert!(git(work, &["add", "-A"]).status.success());
    assert!(git(work, &["commit", "-qm", "edit"]).status.success());
    rev(work, "HEAD")
}

#[test]
fn parity_hidden_change_output_is_unchanged_for_restricted_and_reader() {
    for readers in [None, Some(""), Some("@platform-team")] {
        let (_tmp, _mono, work) = server();
        let c = edit_vault_and_platform(&work);
        let out = push_reader(&work, "HEAD:main", "@platform-team", readers);
        assert!(!out.status.success());
        let want = format!(
            "{}{}",
            remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &c[..12])),
            refused_tail(1, "HEAD -> main")
        );
        assert_eq!(pusher_sees(&work, &out), want, "{readers:?}");
        // A reader of vault: accepted, with W2 only.
        let out = push_reader(&work, "HEAD:main", "@platform-team", Some("@vault-team"));
        assert!(out.status.success());
        let want = remote(&format!(
            "W2\t\t\tCommit {} in refs/heads/main changes a secret layer and a public \
             layer. All readers of the public layer can read the message, the author and the \
             date of this commit.",
            &c[..12]
        ));
        assert_eq!(pusher_sees(&work, &out), want);
    }
}

#[test]
fn parity_merge_and_force_push_output_is_unchanged() {
    let (_tmp, _mono, work) = server();
    let (main, b) = hidden_fork(&work);
    let tree = rev(&work, "b^{tree}");
    let m = merge_commit(&work, &tree, &[&main, &b]);
    let out = push_reader(&work, &format!("{m}:main"), "", None);
    let want = format!(
        "{}{}",
        remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &m[..12])),
        refused_tail(1, &format!("{m} -> main"))
    );
    assert_eq!(pusher_sees(&work, &out), want);
    // No new commit: main~1 is on the server.
    let out = push_reader(&work, &format!("+{main}~1:main"), "", None);
    let want = format!(
        "{}{}",
        remote(&format!(
            "{E12_LINE}\t(net change of refs/heads/main, not a fast-forward)"
        )),
        refused_tail(1, &format!("{main}~1 -> main"))
    );
    assert_eq!(pusher_sees(&work, &out), want);
}

/// Make the root layer secret (pushed by a reader of all), then commit
/// the delete of `core/legacy.txt`. Returns the commit.
fn secret_root_drop_legacy(work: &Path) -> String {
    fs::write(
        work.join("LAYER.toml"),
        "owners = [\"@root-team\"]\nreaders = [\"@root-team\"]\n",
    )
    .unwrap();
    assert!(git(work, &["add", "-A"]).status.success());
    assert!(git(work, &["commit", "-qm", "root"]).status.success());
    let all = Some("@root-team @vault-team");
    assert!(
        push_reader(work, "HEAD:main", "@root-team", all)
            .status
            .success()
    );
    assert!(git(work, &["rm", "-q", "core/legacy.txt"]).status.success());
    assert!(
        git(work, &["commit", "-qm", "drop legacy"])
            .status
            .success()
    );
    rev(work, "HEAD")
}

/// Commit an include of vault in core: E11 in core (its text names
/// vault) and an include cycle (E8 in core).
fn core_includes_vault(work: &Path) -> String {
    let toml = fs::read_to_string(work.join("core/LAYER.toml")).unwrap();
    let cyc = toml.replace("include  = []", "include  = [\"vault\"]");
    assert_ne!(cyc, toml);
    fs::write(work.join("core/LAYER.toml"), cyc).unwrap();
    assert!(git(work, &["commit", "-qam", "cycle"]).status.success());
    rev(work, "HEAD")
}

#[test]
fn parity_secret_root_and_include_cycle_output_is_unchanged() {
    let (_tmp, _mono, work) = server();
    let c = secret_root_drop_legacy(&work);
    let out = push_reader(&work, "HEAD:main", "", Some("@vault-team"));
    let want = format!(
        "{}{}",
        remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &c[..12])),
        refused_tail(1, "HEAD -> main")
    );
    assert_eq!(pusher_sees(&work, &out), want);

    let (_tmp, _mono, work) = server();
    let c = core_includes_vault(&work);
    let out = push_reader(&work, "HEAD:main", "@core-team", None);
    let want = format!(
        "{}{}{}",
        remote(&format!(
            "E11\t\t\terror in a hidden layer\t({} in refs/heads/main)",
            &c[..12]
        )),
        remote(&format!(
            "E8\tcore\tcore/LAYER.toml\tinclude cycle\t({} in refs/heads/main)",
            &c[..12]
        )),
        refused_tail(2, "HEAD -> main")
    );
    assert_eq!(pusher_sees(&work, &out), want);
}

/// The log has no record of rule 10 (an accepted push that breaks a
/// hidden layer).
fn assert_no_broken_record(mono: &Path) {
    let text = fs::read_to_string(mono.join("layer-notify.log")).unwrap_or_default();
    assert!(!text.lines().any(|l| l.starts_with("error\t")), "{text}");
}

/// `layer notify list <args>` for these readers, each line split at tabs.
fn listed(mono: &Path, args: &[&str], readers: Option<&str>) -> Vec<Vec<String>> {
    let out = notify(mono, &[&["list"][..], args].concat(), readers);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stderr(&out), "");
    stdout(&out)
        .lines()
        .map(|l| l.split('\t').map(str::to_string).collect())
        .collect()
}

/// These principals see no record and their acks change nothing.
fn assert_unseen(mono: &Path, who: &[Option<&str>]) {
    let before = fs::read_to_string(mono.join("layer-notify.log")).unwrap();
    for r in who {
        for args in [
            &["list"][..],
            &["list", "--all"],
            &["list", "--kind", "refused"],
            &["list", "--kind", "broken"],
            &["list", "--layer", "vault"],
            &["list", "--layer", "core"],
            &["ack"],
            &["ack", "--layer", "vault"],
            &["ack", "--layer", "core"],
        ] {
            let out = notify(mono, args, *r);
            assert!(out.status.success(), "{r:?} {args:?}: {}", stderr(&out));
            assert_eq!(stdout(&out), "", "{r:?} {args:?}");
            assert_eq!(stderr(&out), "", "{r:?} {args:?}");
        }
    }
    let after = fs::read_to_string(mono.join("layer-notify.log")).unwrap();
    assert_eq!(before, after);
}

/// A listed refusal: (code, layer, path, commit, message), checked for
/// its shape. Its ref is main, or `b<N>` for a commit on that branch.
fn refusal_of(f: &[String]) -> (&str, &str, &str, &str, &str) {
    assert_eq!(f.len(), 10, "{f:?}");
    assert!(
        f[2] == "refs/heads/main" || f[2].starts_with("refs/heads/b"),
        "{f:?}"
    );
    assert_eq!(f[9], "refused", "{f:?}");
    (&f[4], &f[5], &f[6], &f[3], &f[8])
}

#[test]
fn refused_e10_and_e12_are_logged_for_readers_of_the_layer_only() {
    let (_tmp, mono, work) = server();
    let c = open_vault(&work);
    let out = push_reader(&work, "HEAD:main", "@platform-team", None);
    assert!(!out.status.success());
    assert!(!stderr(&out).contains("vault"));
    let vault = Some("@vault-team");
    let lines = listed(&mono, &[], vault);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let (code, layer, path, commit, msg) = refusal_of(&lines[0]);
    assert_eq!(
        (code, layer, path, commit),
        ("E10", "vault", "vault/LAYER.toml", &*c)
    );
    assert!(
        msg.starts_with("layer file needs an owner (@vault-team)"),
        "{msg}"
    );
    assert!(msg.ends_with("pusher owns @platform-team"), "{msg}");
    assert_eq!(lines[0][7], "@vault-team");
    let (code, layer, path, commit, msg) = refusal_of(&lines[1]);
    assert_eq!((code, layer, path, commit), ("E12", "vault", "vault", &*c));
    assert_eq!(msg, "commit changes the layer; pusher owns @platform-team");
    assert_eq!(listed(&mono, &["--kind", "refused"], vault), lines);
    assert!(listed(&mono, &["--kind", "broken"], vault).is_empty());
    assert!(listed(&mono, &["--layer", "core"], vault).is_empty());

    assert_unseen(&mono, &[None, Some(""), Some("@platform-team @core-team")]);
    let out = notify(&mono, &["ack", "--layer", "vault"], vault);
    assert_eq!(stdout(&out), "vault\t2\n");
    assert!(listed(&mono, &[], vault).is_empty());
    assert_eq!(listed(&mono, &["--all"], vault), lines);
}

#[test]
fn refused_text_that_names_another_secret_layer_shows_redacted_to_others() {
    let (_tmp, mono, work) = server();
    let c = core_includes_vault(&work);
    assert!(
        !push_reader(&work, "HEAD:main", "@core-team", None)
            .status
            .success()
    );
    // E11 in core names vault; the plain E8 is not logged.
    let log = fs::read_to_string(mono.join("layer-notify.log")).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.starts_with("refused\t"), "{log}");
    assert!(log.ends_with("\tvault\n"), "{log}");
    let vault = Some("@vault-team");
    let lines = listed(&mono, &[], vault);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let full = (
        "E11",
        "core",
        "core/LAYER.toml",
        &*c,
        "public layer includes secret layer vault",
    );
    assert_eq!(refusal_of(&lines[0]), full);
    // Core is public, but the text names vault: others see what the
    // pusher saw.
    for r in [None, Some(""), Some("@core-team")] {
        let lines = listed(&mono, &[], r);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(!lines[0].join("\t").contains("vault"), "{lines:?}");
        let short = ("E11", "core", "", &*c, "error in a hidden layer");
        assert_eq!(refusal_of(&lines[0]), short);
    }
    // An ack covers only records that its caller saw.
    let out = notify(&mono, &["ack", "--layer", "core"], None);
    assert_eq!(stdout(&out), "core\t1\n");
    assert!(listed(&mono, &[], vault).is_empty());
    assert_eq!(refusal_of(&listed(&mono, &["--all"], vault)[0]), full);
}

#[test]
fn refused_push_never_waits_long_for_the_log_lock() {
    let (_tmp, mono, work) = server();
    let log = fs::File::create(mono.join("layer-notify.log")).unwrap();
    log.lock().unwrap();
    let c = open_vault(&work);
    let start = std::time::Instant::now();
    let out = push_reader(&work, "HEAD:main", "@platform-team", None);
    let took = start.elapsed();
    let want = format!(
        "{}{}{}",
        remote("E10\t\t\terror in a hidden layer; in refs/heads/main"),
        remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &c[..12])),
        refused_tail(2, "HEAD -> main")
    );
    assert_eq!(pusher_sees(&work, &out), want);
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    let err = fs::read_to_string(mono.join("layer-notify.err")).unwrap();
    assert!(err.contains("not free"), "{err}");
    log.unlock().unwrap();
    assert_eq!(
        fs::read_to_string(mono.join("layer-notify.log")).unwrap(),
        ""
    );
}

/// Push several refspecs at once.
fn push_refs(work: &Path, refspecs: &[&str], owners: &str, readers: Option<&str>) -> Output {
    let path = format!(
        "{}:{}",
        Path::new(BIN).parent().unwrap().display(),
        std::env::var("PATH").unwrap()
    );
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(work)
        .args(["push", "-q", "origin"])
        .args(refspecs)
        .env("PATH", path)
        .env("LAYER_OWNERS", owners);
    match readers {
        Some(r) => cmd.env("LAYER_READERS", r),
        None => cmd.env_remove("LAYER_READERS"),
    };
    cmd.output().unwrap()
}

#[test]
fn parity_two_refs_in_one_push_output_is_unchanged() {
    let (_tmp, _mono, work) = server();
    let c = edit_vault_and_platform(&work);
    let out = push_refs(&work, &["HEAD:main", "HEAD:refs/heads/x"], "", None);
    let line = |r: &str| remote(&format!("{E12_LINE}\t({} in refs/heads/{r})", &c[..12]));
    let want = format!(
        "{}{}{}To MONO\n ! [remote rejected] HEAD -> main (pre-receive hook declined)\n \
         ! [remote rejected] HEAD -> x (pre-receive hook declined)\n\
         error: failed to push some refs to 'MONO'\n",
        line("main"),
        line("x"),
        remote("layer: push refused: 2 errors (spec §8)"),
    );
    assert_eq!(pusher_sees(&work, &out), want);
}

#[test]
fn refused_push_under_a_secret_root_is_logged_for_root_readers() {
    let (_tmp, mono, work) = server();
    let c = secret_root_drop_legacy(&work);
    assert!(
        !push_reader(&work, "HEAD:main", "", Some("@vault-team"))
            .status
            .success()
    );
    assert_unseen(&mono, &[None, Some("@vault-team @core-team")]);
    let lines = listed(&mono, &[], Some("@root-team"));
    let got: Vec<_> = lines.iter().map(|f| refusal_of(f)).collect();
    let why = "commit changes the layer; pusher owns ";
    assert_eq!(
        got,
        [
            ("E12", ".", ".", &*c, why),
            ("E12", "core", "core", &*c, why)
        ]
    );
    assert_no_broken_record(&mono);
}

#[test]
fn refused_merge_and_force_push_log_the_reason() {
    let (_tmp, mono, work) = server();
    let (main, b) = hidden_fork(&work);
    let tree = rev(&work, "b^{tree}");
    let m = merge_commit(&work, &tree, &[&main, &b]);
    assert!(
        !push_reader(&work, &format!("{m}:main"), "", None)
            .status
            .success()
    );
    let old = rev(&work, &format!("{main}~1"));
    let out = push_reader(&work, &format!("+{main}~1:main"), "", None);
    assert!(!out.status.success());
    let lines = listed(&mono, &[], Some("@vault-team"));
    let got: Vec<_> = lines.iter().map(|f| refusal_of(f)).collect();
    let owns = "pusher owns ";
    assert_eq!(
        got,
        [
            (
                "E12",
                "vault",
                "vault",
                &*m,
                &*format!("merge differs from the server merge in the layer; {owns}")
            ),
            (
                "E12",
                "vault",
                "vault",
                &*old,
                &*format!("push is not a fast-forward and changes the layer; {owns}")
            ),
        ]
    );
    assert_unseen(&mono, &[None, Some("@platform-team")]);
}

#[test]
fn refused_log_errors_never_change_the_refusal() {
    let (_tmp, mono, work) = server();
    fs::create_dir(mono.join("layer-notify.log")).unwrap();
    let c = open_vault(&work);
    let out = push_reader(&work, "HEAD:main", "@platform-team", None);
    let want = format!(
        "{}{}{}",
        remote("E10\t\t\terror in a hidden layer; in refs/heads/main"),
        remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &c[..12])),
        refused_tail(2, "HEAD -> main")
    );
    assert_eq!(pusher_sees(&work, &out), want);
    let err = fs::read_to_string(mono.join("layer-notify.err")).unwrap();
    assert!(err.contains("layer-notify.log"), "{err}");
}

#[test]
fn refused_concurrent_pushes_keep_every_record_whole() {
    let (_tmp, mono, work) = server();
    // A broken (rule 10) record first: the kinds list apart.
    vault_overrides_extra(&work);
    break_vault(&work, "drop extra");
    assert!(push_reader(&work, "HEAD:main", "", None).status.success());
    let n = 6;
    let mut commits = Vec::new();
    for i in 0..n {
        let b = format!("b{i}");
        assert!(
            git(&work, &["checkout", "-qb", &b, "main"])
                .status
                .success()
        );
        fs::write(work.join("vault/keys.txt"), format!("{i}\n")).unwrap();
        assert!(git(&work, &["commit", "-qam", &b]).status.success());
        commits.push(rev(&work, "HEAD"));
    }
    let pushes: Vec<_> = (0..n)
        .map(|i| {
            let work = work.clone();
            std::thread::spawn(move || {
                push_reader(&work, &format!("b{i}:refs/heads/b{i}"), "", None)
            })
        })
        .collect();
    for p in pushes {
        let out = p.join().unwrap();
        assert!(!out.status.success());
        assert!(!stderr(&out).contains("vault"), "{}", stderr(&out));
    }
    let vault = Some("@vault-team");
    assert_eq!(listed(&mono, &["--kind", "broken"], vault).len(), 2);
    let lines = listed(&mono, &["--kind", "refused"], vault);
    let mut got: Vec<(String, String)> = lines
        .iter()
        .map(|f| (f[2].clone(), refusal_of(f).3.to_string()))
        .collect();
    got.sort();
    let want: Vec<(String, String)> = (0..n)
        .map(|i| (format!("refs/heads/b{i}"), commits[i].clone()))
        .collect();
    assert_eq!(got, want);
    assert_eq!(listed(&mono, &[], vault).len(), 2 + n);
}

/// A notify log line without its time and ref fields.
fn masked(line: &str) -> String {
    line.split('\t')
        .enumerate()
        .filter(|(i, _)| *i != 1 && *i != 2)
        .map(|(_, f)| f)
        .collect::<Vec<_>>()
        .join("\t")
}

#[test]
fn ci_notify_out_logs_redacted_errors_as_the_hook_does() {
    let (tmp, mono, work) = server();
    let c = core_includes_vault(&work);
    assert!(
        !push_reader(&work, "HEAD:main", "@core-team", None)
            .status
            .success()
    );
    let hook = fs::read_to_string(mono.join("layer-notify.log")).unwrap();
    let base = [
        "hook",
        "ci",
        "--base",
        "origin/main",
        "--head",
        "HEAD",
        "--author-owners",
        "@core-team",
    ];
    let notes = tmp.path().join("notes");
    let out_arg = ["--notify-out", notes.to_str().unwrap()];
    for format in ["plain", "github"] {
        let args = [&base[..], &["--format", format]].concat();
        let plain = layer(&work, &args);
        let _ = fs::remove_file(&notes);
        let with = layer(&work, &[&args[..], &out_arg].concat());
        // The output does not change.
        assert_eq!(plain.status.code(), Some(1));
        assert_eq!(with.status.code(), plain.status.code());
        assert_eq!(with.stdout, plain.stdout);
        assert_eq!(with.stderr, plain.stderr);
        assert!(!stdout(&with).contains("vault"), "{}", stdout(&with));
        // The same record as the hook: E11 in core names vault. The E8
        // in vault is a rule 10 record, as before.
        let text = fs::read_to_string(&notes).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].starts_with("error\t"), "{text}");
        assert!(lines[0].contains(&format!("\t{c}\tE8\tvault\t")), "{text}");
        assert_eq!(masked(lines[1]), masked(hook.trim_end()));
        assert!(lines[1].contains(&format!("\t{c}\tE11\tcore\t")), "{text}");
        assert!(lines[1].starts_with("refused\t"), "{text}");
    }
    // A reader of vault sees the errors: no record.
    let _ = fs::remove_file(&notes);
    let out = layer(
        &work,
        &[&base[..], &["--author-readers", "@vault-team"], &out_arg].concat(),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(!notes.exists());

    // E10 on the net change: the commit is the head.
    let (tmp, _mono, work) = server();
    let c = open_vault(&work);
    let args = [
        "hook",
        "ci",
        "--base",
        "origin/main",
        "--head",
        "HEAD",
        "--author-owners",
        "@platform-team",
    ];
    let notes = tmp.path().join("notes");
    let plain = layer(&work, &args);
    let with = layer(
        &work,
        &[&args[..], &["--notify-out", notes.to_str().unwrap()]].concat(),
    );
    assert_eq!(stdout(&plain), "E10\t\t\t\terror in a hidden layer\n");
    assert_eq!(with.stdout, plain.stdout);
    assert_eq!(with.stderr, plain.stderr);
    assert_eq!(with.status.code(), Some(1));
    let text = fs::read_to_string(&notes).unwrap();
    let f: Vec<&str> = text.trim_end().split('\t').collect();
    assert_eq!(
        (f[0], f[2], f[3], f[4], f[5], f[6], f[7]),
        (
            "refused",
            "HEAD",
            &*c,
            "E10",
            "vault",
            "vault/LAYER.toml",
            "@vault-team"
        )
    );
    assert!(f[8].ends_with("author owns @platform-team"), "{text}");
}

/// The pusher output of `open_vault` pushed by @platform-team.
fn open_vault_refusal(c: &str) -> String {
    format!(
        "{}{}{}",
        remote("E10\t\t\terror in a hidden layer; in refs/heads/main"),
        remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &c[..12])),
        refused_tail(2, "HEAD -> main")
    )
}

/// Set a Git setting of the server.
fn server_config(mono: &Path, key: &str, value: &str) {
    assert!(git(mono, &["config", key, value]).status.success());
}

/// Let the cap windows end: a 1 s window, then wait for it.
fn end_cap_windows(mono: &Path) {
    server_config(mono, "layer.notifyCapSecs", "1");
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

/// The summary part of a message: the text in its last parentheses.
fn summary_of(msg: &str) -> &str {
    msg.rsplit_once(" (").map_or("", |(_, s)| s)
}

#[test]
fn refused_repeats_are_capped_and_summed_up() {
    let (_tmp, mono, work) = server();
    let c = open_vault(&work);
    let vault = Some("@vault-team");
    let mut commits = vec![c.clone()];
    for i in 0..3 {
        let c = commits.last().unwrap().clone();
        let out = push_reader(&work, "HEAD:main", "@platform-team", None);
        assert_eq!(pusher_sees(&work, &out), open_vault_refusal(&c), "{i}");
        // The same text from a new commit.
        assert!(
            git(
                &work,
                &["commit", "-q", "--amend", "-m", &format!("try {i}")]
            )
            .status
            .success()
        );
        commits.push(rev(&work, "HEAD"));
    }
    let lines = listed(&mono, &[], vault);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(refusal_of(&lines[0]).3, c);
    // Another pusher identity has its own cap.
    let last = commits.last().unwrap();
    let out = push_reader(&work, "HEAD:main", "@platform-team", Some("@core-team"));
    assert_eq!(pusher_sees(&work, &out), open_vault_refusal(last));
    assert_eq!(listed(&mono, &[], vault).len(), 4);

    end_cap_windows(&mono);
    let lines = listed(&mono, &[], vault);
    assert_eq!(lines.len(), 6, "{lines:?}");
    for (f, code) in [(&lines[4], "E10"), (&lines[5], "E12")] {
        let (got, layer, _, commit, msg) = refusal_of(f);
        assert_eq!((got, layer, commit), (code, "vault", &*commits[2]));
        let n = summary_of(msg);
        assert!(n.starts_with("2 more refusals not logged from "), "{msg}");
        assert!(n.ends_with(": same text as an earlier record)"), "{msg}");
    }
    assert_unseen(&mono, &[None, Some(""), Some("@platform-team @core-team")]);
    // The summaries are written once.
    assert_eq!(listed(&mono, &[], vault).len(), 6);
    let out = notify(&mono, &["ack", "--layer", "vault"], vault);
    assert_eq!(stdout(&out), "vault\t6\n");
    assert_no_broken_record(&mono);
}

#[test]
fn refused_concurrent_duplicate_pushes_log_one_record_and_a_count() {
    let (_tmp, mono, work) = server();
    let c = edit_vault_and_platform(&work);
    let n = 6;
    let pushes: Vec<_> = (0..n)
        .map(|_| {
            let work = work.clone();
            std::thread::spawn(move || push_reader(&work, "HEAD:main", "", None))
        })
        .collect();
    let want = format!(
        "{}{}",
        remote(&format!("{E12_LINE}\t({} in refs/heads/main)", &c[..12])),
        refused_tail(1, "HEAD -> main")
    );
    for p in pushes {
        let out = p.join().unwrap();
        assert_eq!(pusher_sees(&work, &out), want);
    }
    let vault = Some("@vault-team");
    let lines = listed(&mono, &[], vault);
    assert_eq!(lines.len(), 1, "{lines:?}");
    end_cap_windows(&mono);
    let lines = listed(&mono, &[], vault);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let (code, layer, path, commit, msg) = refusal_of(&lines[1]);
    assert_eq!((code, layer, path, commit), ("E12", "vault", "vault", &*c));
    assert!(
        msg.starts_with(&format!(
            "commit changes the layer; pusher owns  ({} more refusals not logged from ",
            n - 1
        )),
        "{msg}\nlayer-notify.err: {}",
        fs::read_to_string(mono.join("layer-notify.err")).unwrap_or_default()
    );
    let log = fs::read_to_string(mono.join("layer-notify.log")).unwrap();
    assert!(log.lines().all(|l| l.starts_with("refused\t")), "{log}");
}

#[test]
fn refused_cap_per_layer_and_settings() {
    let (_tmp, mono, work) = server();
    let c = edit_vault_and_platform(&work);
    server_config(&mono, "layer.notifyCapMax", "1");
    let line = |r: &str| remote(&format!("{E12_LINE}\t({} in refs/heads/{r})", &c[..12]));
    for i in 0..4 {
        let r = format!("b{i}");
        let out = push_reader(&work, &format!("HEAD:refs/heads/{r}"), "", None);
        let want = format!("{}{}", line(&r), refused_tail(1, &format!("HEAD -> {r}")));
        assert_eq!(pusher_sees(&work, &out), want);
    }
    let vault = Some("@vault-team");
    assert_eq!(listed(&mono, &[], vault).len(), 1);
    end_cap_windows(&mono);
    let lines = listed(&mono, &[], vault);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let msg = refusal_of(&lines[1]).4;
    assert!(
        msg.ends_with(": more than 1 records of this pusher in this layer in 1 s)"),
        "{msg}"
    );
    assert!(msg.contains("(3 more refusals not logged from "), "{msg}");
    assert_eq!(lines[1][2], "refs/heads/b3");

    // Off: each refusal is logged. A bad value: the default, and a note.
    server_config(&mono, "layer.notifyCapSecs", "0");
    for _ in 0..2 {
        push_reader(&work, "HEAD:main", "", None);
    }
    assert_eq!(listed(&mono, &[], vault).len(), 4);
    server_config(&mono, "layer.notifyCapSecs", "-5");
    let out = push_reader(&work, "HEAD:main", "", None);
    let want = format!("{}{}", line("main"), refused_tail(1, "HEAD -> main"));
    assert_eq!(pusher_sees(&work, &out), want);
    assert_eq!(listed(&mono, &[], vault).len(), 5);
    let err = fs::read_to_string(mono.join("layer-notify.err")).unwrap();
    assert!(err.contains("layer.notifyCapSecs=-5"), "{err}");
}

// ------------------------------------------ bad LAYER.toml (spec §2 rule 9)

/// `vault/LAYER.toml` of `dir` broken three ways: invalid TOML, a byte
/// that is not UTF-8 (in a comment), a field of the wrong type.
fn bad_vault_configs(dir: &Path) -> [(&'static str, Vec<u8>); 3] {
    let ok = fs::read(dir.join("vault/LAYER.toml")).unwrap();
    let mut toml = ok.clone();
    toml.extend(b"\nsealed = [\"vault/keys.txt\"\n");
    let mut byte = b"# vault \xff\n".to_vec();
    byte.extend(&ok);
    let mut typed = ok.clone();
    typed.extend(b"\nsealed = \"vault/keys.txt\"\n");
    [
        ("invalid TOML", toml),
        ("non-UTF-8 byte", byte),
        ("wrong type", typed),
    ]
}

/// An operator puts the commit `HEAD` of `work` on `main` of `mono`
/// without the hooks (imported history, a server without the hook).
fn operator_sets_main(mono: &Path, work: &Path) {
    let out = git(
        mono,
        &[
            "fetch",
            "-q",
            work.to_str().unwrap(),
            "+HEAD:refs/heads/main",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
}

/// The layer IDs of `layer acl <names> --ids`.
fn acl_ids(repo: &Path, names: &str) -> Vec<String> {
    let out = layer(repo, &["acl", names, "--ids"]);
    assert!(out.status.success(), "{}", stderr(&out));
    stdout(&out)
        .lines()
        .map(|l| l.split('\t').next().unwrap().to_string())
        .collect()
}

const ALL_NAMES: &str = "@vault-team @core-team @platform-team @web-team @product-team";

/// A secret layer whose `LAYER.toml` is already bad on the upstream: no
/// principal may read it. `layer acl` (the mirror build) leaves it out,
/// `notify list` and `health` show its records to nobody, the hooks
/// redact it and refuse each change in it (E12), and a push or a pull
/// request elsewhere passes and names nothing of it.
#[test]
fn bad_secret_config_is_read_by_nobody() {
    let (_tmp, repo) = fixture();
    for (how, bad) in bad_vault_configs(&repo) {
        let (_tmp, mono, work) = server();
        // Two records for vault (rule 10), then the operator breaks its
        // config.
        vault_overrides_extra(&work);
        break_vault(&work, "drop extra");
        assert!(push_reader(&work, "HEAD:main", "", None).status.success());
        assert_eq!(vault_records(&mono, false).len(), 2, "{how}");
        let good = fs::read(work.join("vault/LAYER.toml")).unwrap();
        fs::write(work.join("vault/LAYER.toml"), &bad).unwrap();
        assert!(git(&work, &["commit", "-qam", "break"]).status.success());
        operator_sets_main(&mono, &work);

        let check = stdout(&layer(&mono, &["check"]));
        assert!(
            check.contains("E8\tvault\tvault/LAYER.toml\t"),
            "{how}: {check}"
        );
        // The mirror build: no audience gets vault.
        let public = ["core", "platform", "platform/web", "product"];
        for names in ["", "@vault-team", ALL_NAMES] {
            assert_eq!(acl_ids(&mono, names), public, "{how} {names:?}");
        }
        // Notify: the records of vault show to nobody, and an ack of
        // them does nothing.
        for r in [None, Some(""), Some("@vault-team"), Some(ALL_NAMES)] {
            for args in [&["list", "--all"][..], &["ack"]] {
                let out = notify(&mono, args, r);
                assert!(out.status.success(), "{how} {args:?}: {}", stderr(&out));
                assert_eq!(stdout(&out), "", "{how} {r:?} {args:?}");
            }
        }
        fs::write(mono.join("layer-notify.err"), "2027-01-01T00:00:00Z\tx\n").unwrap();
        let out = notify(&mono, &["health", "--since", "0"], Some(ALL_NAMES));
        assert_eq!(stdout(&out), "", "{how}");
        fs::remove_file(mono.join("layer-notify.err")).unwrap();

        // A push elsewhere keeps the old E8: accepted, and it names
        // nothing of vault.
        fs::write(work.join("platform/server.txt"), "v2\n").unwrap();
        assert!(git(&work, &["commit", "-qam", "platform"]).status.success());
        for readers in [None, Some("@vault-team")] {
            let out = push_reader(&work, "HEAD:main", "@platform-team", readers);
            assert!(out.status.success(), "{how}: {}", stderr(&out));
            assert!(!stderr(&out).contains("vault"), "{how}: {}", stderr(&out));
        }
        // A change in vault, also its fix by its old readers and owners:
        // nobody may read vault, so E12. An operator fixes it.
        fs::write(work.join("vault/LAYER.toml"), &good).unwrap();
        assert!(git(&work, &["commit", "-qam", "fix"]).status.success());
        for readers in [None, Some("@vault-team"), Some(ALL_NAMES)] {
            assert_redacted(&push_reader(&work, "HEAD:main", ALL_NAMES, readers));
        }
        // A pull request elsewhere passes and names nothing of vault.
        assert!(
            git(&work, &["checkout", "-qb", "pr", "HEAD~1"])
                .status
                .success()
        );
        fs::write(work.join("platform/server.txt"), "v3\n").unwrap();
        commit_all(&work, "platform v3");
        for readers in ["", "@vault-team"] {
            let out = layer(
                &work,
                &[
                    "hook",
                    "ci",
                    "--base",
                    "origin/main",
                    "--head",
                    "HEAD",
                    "--author-readers",
                    readers,
                ],
            );
            let text = format!("{}{}", stdout(&out), stderr(&out));
            assert!(out.status.success(), "{how}: {text}");
            assert!(!text.contains("vault"), "{how}: {text}");
        }

        // The operator fix: vault and its records are back.
        assert!(git(&work, &["checkout", "-q", "main"]).status.success());
        operator_sets_main(&mono, &work);
        assert_eq!(acl_ids(&mono, "@vault-team").len(), 5, "{how}");
        assert_eq!(acl_ids(&mono, ""), public, "{how}");
        // The two records, and the refusals of the three fix pushes.
        let records = vault_records(&mono, false);
        let (refused, broken): (Vec<_>, Vec<_>) =
            records.iter().partition(|l| l.ends_with("\trefused"));
        assert_eq!(broken.len(), 2, "{how}: {records:?}");
        assert!(!refused.is_empty(), "{how}: {records:?}");
    }
}

/// Spec §2 rule 9 and §8: a push that breaks a `LAYER.toml` is refused.
/// The readers of the layer at the base see the E8; others see only
/// that a hidden layer has an error.
#[test]
fn pre_receive_refuses_a_push_that_breaks_a_layer_file() {
    let (_tmp, repo) = fixture();
    for (how, bad) in bad_vault_configs(&repo) {
        let (_tmp, mono, work) = server();
        let before = rev(&mono, "main");
        fs::write(work.join("vault/LAYER.toml"), &bad).unwrap();
        assert!(git(&work, &["commit", "-qam", "break"]).status.success());
        let out = push_reader(&work, "HEAD:main", "@vault-team", Some("@vault-team"));
        assert!(!out.status.success(), "{how}");
        assert!(
            stderr(&out).contains("E8\tvault\tvault/LAYER.toml\t"),
            "{how}: {}",
            stderr(&out)
        );
        assert!(!stderr(&out).contains("E12"), "{how}: {}", stderr(&out));
        for readers in [None, Some(""), Some("@platform-team")] {
            let out = push_reader(&work, "HEAD:main", "@vault-team", readers);
            assert_redacted(&out);
            assert!(
                stderr(&out).contains("E8\t\t\terror in a hidden layer"),
                "{how}: {}",
                stderr(&out)
            );
        }
        assert_eq!(rev(&mono, "main"), before, "{how}");
        // No record of the bad config is pending.
        let pending = fs::read_to_string(mono.join("layer-notify.pending")).unwrap_or_default();
        assert_eq!(pending, "", "{how}");
    }
}

/// The pull request check has no S3, so rule 10 alone must not accept
/// a bad config in a hidden layer: it fails, redacted for a non-reader.
#[test]
fn ci_refuses_a_commit_that_breaks_a_layer_file() {
    let (_tmp, repo) = fixture();
    for (how, bad) in bad_vault_configs(&repo) {
        let (_tmp, repo) = pr_fixture();
        fs::write(repo.join("vault/LAYER.toml"), &bad).unwrap();
        let c = commit_all(&repo, "break");
        let notes = repo.join(".git/notes.log");
        let notes_arg = format!("--notify-out={}", notes.display());
        let base = ["--author-owners", "@vault-team"];
        let out = ci(
            &repo,
            &[&base[..], &["--author-readers", "@vault-team"]].concat(),
        );
        assert_eq!(out.status.code(), Some(1), "{how}: {}", stderr(&out));
        // The default config has no include, so the contributions of
        // vault also give errors.
        assert!(
            stdout(&out)
                .lines()
                .any(|l| l.starts_with(&format!("E8\tvault\tvault/LAYER.toml\t{c}\t"))),
            "{how}: {}",
            stdout(&out)
        );
        let others: [&[&str]; 2] = [&[], &["--author-readers", "@platform-team"]];
        for readers in others {
            let out = ci(&repo, &[&base[..], readers, &[notes_arg.as_str()]].concat());
            assert_eq!(out.status.code(), Some(1), "{how}: {}", stderr(&out));
            assert_eq!(
                stdout(&out),
                format!("E8\t\t\t{c}\terror in a hidden layer\n"),
                "{how}"
            );
        }
        // The notify file has the refusal of the bad config for the
        // readers, never an accepted error record of it. The other errors
        // of vault are accepted (rule 10).
        let text = fs::read_to_string(&notes).unwrap();
        let of_config = |l: &&str| l.contains("\tvault/LAYER.toml\t");
        assert!(text.lines().any(|l| of_config(&l)), "{how}: {text}");
        assert!(
            text.lines()
                .filter(of_config)
                .all(|l| l.starts_with("refused\t")),
            "{how}: {text}"
        );
    }
}

/// A tree clone of an upstream whose vault config is bad: `enter` of
/// vault is refused (E8) and checks out nothing of it. Other layers
/// still enter.
#[test]
fn tree_clone_refuses_to_enter_a_bad_config() {
    let (_tmp, repo) = fixture();
    for (how, bad) in bad_vault_configs(&repo) {
        let (tmp, src) = fixture();
        fs::write(src.join("vault/LAYER.toml"), &bad).unwrap();
        assert!(git(&src, &["commit", "-qam", "break"]).status.success());
        git(&src, &["config", "uploadpack.allowFilter", "true"]);
        let clone = tmp.path().join("clone");
        let url = format!("file://{}", src.display());
        let out = layer(
            tmp.path(),
            &["clone", "--no-fsmonitor", &url, clone.to_str().unwrap()],
        );
        assert!(out.status.success(), "{how}: {}", stderr(&out));
        let out = layer(&clone, &["enter", clone.join("vault").to_str().unwrap()]);
        assert!(!out.status.success(), "{how}");
        assert!(
            stderr(&out).contains("E8 vault: "),
            "{how}: {}",
            stderr(&out)
        );
        assert_out(&clone.join("vault"));
        enter(&clone, "platform");
        assert_out(&clone.join("vault"));
    }
}
