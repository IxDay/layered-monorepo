//! `jj layer-add --from <workspace>`: a new layer workspace whose files are
//! an APFS clone of a clean layer workspace (docs/phase4.md §3.2). The
//! clone keeps each file's mtime and size, so the copied tree state of
//! the source stays valid and jj writes no file. Any other case falls back
//! to a normal check-out.

use std::fs;
use std::io::Write as _;
use std::path::Path;

use jj_cli::cli_util::CommandHelper;
use jj_cli::command_error::{CommandError, user_error};
use jj_cli::ui::Ui;
use jj_lib::commit::Commit;
use jj_lib::rewrite::merge_commit_trees;
use jj_lib::working_copy::CheckoutStats;
use jj_lib::workspace::Workspace;

use crate::wc::{self, ExtraStores, LayerWorkingCopy, LayerWorkingCopyFactory};

fn user(e: impl ToString) -> CommandError {
    user_error(e.to_string())
}

/// Clone each entry of `src` except `.jj` into `dst` with one
/// `clonefile(2)` call per entry (a directory clones as a whole). On an
/// error, remove the entries cloned so far.
#[cfg(target_os = "macos")]
fn clone_entries(src: &Path, dst: &Path) -> std::io::Result<usize> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    // <sys/clonefile.h>: do not follow a symlink at the source.
    const CLONE_NOFOLLOW: u32 = 0x0001;

    let mut done: Vec<std::path::PathBuf> = Vec::new();
    let result = (|| {
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            if entry.file_name() == ".jj" {
                continue;
            }
            let to = dst.join(entry.file_name());
            let c =
                |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(std::io::Error::other);
            let (from_c, to_c) = (c(&entry.path())?, c(&to)?);
            // SAFETY: both arguments are valid NUL-terminated paths.
            if unsafe { libc::clonefile(from_c.as_ptr(), to_c.as_ptr(), CLONE_NOFOLLOW) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            done.push(to);
        }
        Ok(done.len())
    })();
    if result.is_err() {
        for p in &done {
            let _ = if p.is_dir() && !p.is_symlink() {
                fs::remove_dir_all(p)
            } else {
                fs::remove_file(p)
            };
        }
    }
    result
}

#[cfg(not(target_os = "macos"))]
fn clone_entries(_src: &Path, _dst: &Path) -> std::io::Result<usize> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no directory clone on this platform",
    ))
}

fn same_volume(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(fs::metadata(a)?.dev() == fs::metadata(b)?.dev())
}

/// Why the source cannot be cloned, or `None` if it can.
fn refuse(src: &LayerWorkingCopy, src_root: &Path, dest: &Path, commit: &Commit) -> Option<String> {
    use jj_lib::working_copy::WorkingCopy as _;
    let tree = src.tree().ok()?;
    if tree.tree_ids_and_labels() != commit.tree().tree_ids_and_labels() {
        return Some("the source @ has changes: its tree is not the tree of the new @".into());
    }
    if !src.disk_is_view() {
        return Some("the source has refused edits".into());
    }
    match same_volume(src_root, dest) {
        Ok(true) => None,
        Ok(false) => Some("the source is on another volume".into()),
        Err(e) => Some(format!("cannot stat the source or destination: {e}")),
    }
}

/// `jj layer-add <dest> --from <src>`. The new `@` is a new commit on the
/// parents of the source `@`, as `jj workspace add` does. Layer and remap
/// come from the source; `layer` and `remap`, if given, must match.
#[allow(clippy::too_many_arguments)]
pub async fn layer_add_from(
    ui: &mut Ui,
    command: &CommandHelper,
    dest: &Path,
    name: &str,
    layer: Option<String>,
    remap: bool,
    from: &str,
    stores: ExtraStores,
) -> Result<(), CommandError> {
    let src_root = command.cwd().join(from);
    let src_ws = command.load_workspace_at(&src_root, command.settings())?;
    let repo = src_ws.load_at_head().await.map_err(user)?;
    let mut src = command.for_workable_repo(ui, src_ws, repo)?;
    // Like any command in the source: record its edits first.
    src.maybe_snapshot(ui).await?;
    let src_wc = src
        .working_copy()
        .downcast_ref::<LayerWorkingCopy>()
        .ok_or_else(|| user(format!("{from} is not a layer workspace")))?;
    let src_layer = src_wc.layer().to_string();
    if layer.as_ref().is_some_and(|l| *l != src_layer) {
        return Err(user(format!(
            "{from} shows layer {src_layer}, not {}",
            layer.unwrap()
        )));
    }
    if remap && !src_wc.remap() {
        return Err(user(format!("{from} has no remapped view")));
    }
    let src_commit = src
        .get_wc_commit()
        .await?
        .ok_or_else(|| user(format!("{from} has no working-copy commit")))?;
    let parents = src_commit.parents().await?;

    fs::create_dir_all(dest)?;
    let factory = LayerWorkingCopyFactory {
        layer: Some(src_layer.clone()),
        remap: src_wc.remap(),
        stores,
    };
    let (mut ws, repo) = Workspace::init_workspace_with_existing_repo(
        dest,
        src.repo_path(),
        src.repo(),
        &factory,
        name.into(),
        Some(src.workspace_name()),
    )
    .await?;
    let mut tx = repo.start_transaction();
    tx.set_workspace_name(src.workspace_name());
    let selection = wc::Selection {
        layer: src_layer.clone(),
        remap: src_wc.remap(),
    };
    wc::record_selection(&mut tx, ws.workspace_name(), &selection);
    let tree = merge_commit_trees(tx.repo(), &parents).await?;
    let parent_ids = parents.iter().map(|c| c.id().clone()).collect();
    let commit = tx.repo_mut().new_commit(parent_ids, tree).write().await?;
    tx.repo_mut()
        .edit(ws.workspace_name().to_owned(), &commit)
        .await
        .map_err(user)?;
    // `edit` abandons the commit of `init_workspace_with_existing_repo`.
    tx.repo_mut().rebase_descendants().await?;
    let repo = tx
        .commit(format!(
            "create initial working-copy commit in workspace {name}"
        ))
        .await
        .map_err(user)?;

    let dest = ws.workspace_root().to_path_buf();
    let cloned = match refuse(src_wc, src.workspace_root(), &dest, &commit) {
        Some(why) => Err(why),
        None => src_wc
            .with_lock(|wc| {
                // Re-check under the lock: a command may have run since.
                if !wc.same_state(src_wc) {
                    return Err("the source changed".to_string());
                }
                let n = clone_entries(src.workspace_root(), &dest)
                    .map_err(|e| format!("clonefile: {e}"))?;
                wc::adopt_state(wc, &dest.join(".jj").join("working_copy"))
                    .map_err(|e| format!("copy the tree state: {e}"))?;
                Ok(n)
            })
            .map_err(|e| e.to_string())
            .and_then(|r| r),
    };
    if cloned.is_ok() && wc::verify() {
        let want = wc::view_tree(
            &commit.tree(),
            &src_layer,
            src_wc.remap(),
            src_wc.view_store(),
        )
        .await
        .map_err(user)?;
        if want.tree_ids_and_labels() != src_wc.view().tree_ids_and_labels() {
            return Err(user(
                "JJ_LAYER_VERIFY_VIEW: the view of the source differs from a full build",
            ));
        }
    }

    // After a clone, the state equals the new commit and the view equals
    // the disk, so the check-out writes nothing.
    let mut locked = ws.start_working_copy_mutation().await?;
    if cloned.is_err() {
        // A clone copies the sparse patterns with the tree state. Copy
        // them here too, as `jj workspace add` does by default.
        use jj_lib::working_copy::WorkingCopy as _;
        let patterns = src_wc.sparse_patterns().map_err(user)?.to_vec();
        locked
            .locked_wc()
            .set_sparse_patterns(patterns)
            .await
            .map_err(user)?;
    }
    let stats = locked.locked_wc().check_out(&commit).await.map_err(user)?;
    locked.finish(repo.op_id().clone()).await?;
    if cloned.is_ok() && stats != CheckoutStats::default() {
        return Err(user(format!(
            "the check-out after the clone touched files: {stats:?}"
        )));
    }
    match cloned {
        Ok(n) => writeln!(
            ui.status(),
            "Created layer workspace in {} (cloned {n} entries of {})",
            dest.display(),
            src.workspace_root().display()
        )?,
        Err(why) => writeln!(
            ui.status(),
            "Created layer workspace in {} (checked out {} files; no clone: {why})",
            dest.display(),
            stats.added_files
        )?,
    }
    // After the clone: a cloned `.watchmanconfig` of the source stays.
    crate::write_watchmanconfig(ui, command.settings(), &dest)
}
