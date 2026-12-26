//! Parallel first check-out (docs/phase4.md §3.4). jj-lib 0.48 writes the
//! files of a check-out on one thread. For the first check-out of a fresh
//! workspace, this module writes the view files with a pool of threads,
//! then gives jj a tree state that records each file's mtime and size, as
//! `layer-add --from` does after a clone. Any doubt gives `Err(reason)`,
//! and the caller runs jj's own check-out.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::{AsyncReadExt as _, StreamExt as _};
use jj_lib::backend::TreeValue;
use jj_lib::gitignore::GitIgnoreFile;
use jj_lib::local_working_copy::EolConversionMode;
use jj_lib::local_working_copy::{TreeState, TreeStateSettings};
use jj_lib::matchers::{EverythingMatcher, NothingMatcher};
use jj_lib::merged_tree::MergedTree;
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::store::Store;
use jj_lib::working_copy::SnapshotOptions;
use jj_local_working_copy::protos::local_working_copy as proto;
use prost::Message as _;

use crate::wc::BoxError;

/// The temporary state directory in `.jj/working_copy/`. `finish` moves
/// its `tree_state` into place after jj commits the operation.
pub(crate) const DIR: &str = "parallel_checkout";

/// Default thread count. APFS file creation scales to about 8 threads
/// (docs/phase4.md §3.3).
const MAX_THREADS: usize = 8;

/// Writer threads: `JJ_LAYER_CHECKOUT_THREADS`, else the CPU count up to
/// `MAX_THREADS`. 0 or 1 turns the parallel path off.
fn threads() -> usize {
    std::env::var("JJ_LAYER_CHECKOUT_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(MAX_THREADS)
        })
}

/// A file of the view, in the order of the tree state.
struct Entry {
    path: RepoPathBuf,
    value: TreeValue,
    /// From the tree state that `reset` built, so jj's exec policy applies.
    executable: bool,
}

pub(crate) struct Adopted {
    /// Tree state of the view, with the state of each written file. Its
    /// state path is `dir`.
    pub(crate) tree_state: TreeState,
    pub(crate) dir: PathBuf,
    pub(crate) files: usize,
}

/// A first check-out: jj's tree state has the empty tree and no files.
pub(crate) fn is_first(current: &TreeState) -> bool {
    let store = current.current_tree().store();
    current.current_tree().tree_ids().as_resolved() == Some(store.empty_tree_id())
        && current.file_states().is_empty()
}

/// Why a plain first check-out is safer, or `None`. The directory must
/// have only `.jj`, and the view only resolved files and symlinks.
fn refuse(current: &TreeState, settings: &TreeStateSettings, view: &MergedTree) -> Option<String> {
    if !cfg!(unix) {
        return Some("not a Unix platform".into());
    }
    let n = threads();
    if n < 2 {
        return Some(format!("{n} thread"));
    }
    if current.sparse_patterns() != &[RepoPathBuf::root()] {
        return Some("sparse patterns".into());
    }
    if settings.eol_conversion_mode != EolConversionMode::None {
        return Some("EOL conversion".into());
    }
    if !view.tree_ids().is_resolved() {
        return Some("the view has a conflict".into());
    }
    let wc = current.working_copy_path();
    match fs::read_dir(wc) {
        Ok(mut dir) => {
            if dir.any(|e| e.map_or(true, |e| e.file_name() != ".jj")) {
                return Some("the directory has files".into());
            }
        }
        Err(e) => return Some(format!("read the directory: {e}")),
    }
    None
}

/// A name that git or jj reads as its own directory. APFS and NTFS ignore
/// case, so compare without case.
fn reserved(path: &RepoPath) -> bool {
    path.components().any(|c| {
        let c = c.as_internal_str();
        c.eq_ignore_ascii_case(".git") || c.eq_ignore_ascii_case(".jj")
    })
}

/// `std::time::SystemTime` as jj's file states store it.
fn millis(t: std::time::SystemTime) -> Option<i64> {
    i64::try_from(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// Write one file or symlink with `create_new` (never over a file, never
/// through a symlink) and return its mtime and size as jj records them.
#[cfg(unix)]
fn write_one(store: &Store, wc: &Path, e: &Entry) -> Result<(i64, u64), BoxError> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let disk = e.path.to_fs_path(wc)?;

    let meta = match &e.value {
        TreeValue::File { id, .. } => {
            let mut data = Vec::new();
            futures::executor::block_on(async {
                store
                    .read_file(&e.path, id)
                    .await?
                    .read_to_end(&mut data)
                    .await?;
                Ok::<_, BoxError>(())
            })?;
            let mode = if e.executable { 0o755 } else { 0o644 };
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&disk)?;
            let mut fill = || -> Result<fs::Metadata, BoxError> {
                f.write_all(&data)?;
                // As jj: the mode does not depend on the umask.
                f.set_permissions(fs::Permissions::from_mode(mode))?;
                let m = f.metadata()?;
                if m.len() != data.len() as u64 {
                    return Err(format!("{}: short write", disk.display()).into());
                }
                Ok(m)
            };
            // This call made the file: remove it on an error.
            fill().inspect_err(|_| {
                let _ = fs::remove_file(&disk);
            })?
        }
        TreeValue::Symlink(id) => {
            let target = futures::executor::block_on(store.read_symlink(&e.path, id))?;
            std::os::unix::fs::symlink(target, &disk)?;
            disk.symlink_metadata().inspect_err(|_| {
                let _ = fs::remove_file(&disk);
            })?
        }
        _ => unreachable!("checked in collect"),
    };
    let mtime = millis(meta.modified()?).ok_or("mtime out of range")?;
    Ok((mtime, meta.len()))
}

#[cfg(not(unix))]
fn write_one(_: &Store, _: &Path, _: &Entry) -> Result<(i64, u64), BoxError> {
    Err("not a Unix platform".into())
}

/// Run `f` on each item with `threads` threads. Stop at the first error.
fn par_each<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    f: impl Fn(&T) -> Result<R, BoxError> + Sync,
) -> Result<Vec<R>, BoxError> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let first_err: Mutex<Option<BoxError>> = Mutex::new(None);
    let out: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|s| {
        for _ in 0..threads.min(items.len()) {
            s.spawn(|| {
                let mut mine = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    match f(item) {
                        Ok(r) => mine.push((i, r)),
                        Err(e) => {
                            stop.store(true, Ordering::Relaxed);
                            first_err.lock().unwrap().get_or_insert(e);
                            break;
                        }
                    }
                }
                out.lock().unwrap().extend(mine);
            });
        }
    });
    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }
    let mut out = out.into_inner().unwrap();
    out.sort_unstable_by_key(|(i, _)| *i);
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

/// Create the parent directories of `entries`, then the files, with
/// `threads` threads. A directory level is done before the next starts, so
/// each parent is a directory that this call made, and `create_dir` and
/// `create_new` fail on any name that exists (also on a name that differs
/// only in case on a file system that ignores case).
fn write_all(
    store: &Store,
    wc: &Path,
    entries: &[Entry],
    threads: usize,
    created: &Mutex<Vec<PathBuf>>,
) -> Result<Vec<(i64, u64)>, BoxError> {
    let mut levels: BTreeMap<usize, BTreeSet<&RepoPath>> = BTreeMap::new();
    for e in entries {
        for dir in e.path.ancestors().skip(1).filter(|d| !d.is_root()) {
            levels
                .entry(dir.components().count())
                .or_default()
                .insert(dir);
        }
    }
    let top = |p: &RepoPath, disk: PathBuf| {
        if p.components().count() == 1 {
            created.lock().unwrap().push(disk);
        }
    };
    let at = |p: &RepoPath| {
        let p = p.as_internal_file_string().to_string();
        move |e: BoxError| -> BoxError { format!("{p}: {e}").into() }
    };
    for dirs in levels.values() {
        let dirs: Vec<&RepoPath> = dirs.iter().copied().collect();
        par_each(&dirs, threads, |d| {
            let disk = d.to_fs_path(wc)?;
            fs::create_dir(&disk).map_err(|e| at(d)(e.into()))?;
            top(d, disk);
            Ok(())
        })?;
    }
    par_each(entries, threads, |e| {
        let r = write_one(store, wc, e).map_err(at(&e.path))?;
        top(&e.path, e.path.to_fs_path_unchecked(wc));
        Ok(r)
    })
}

/// Remove the top-level entries that `write_all` made.
fn clean_up(created: Vec<PathBuf>) -> Result<(), BoxError> {
    for p in created {
        let m = p.symlink_metadata()?;
        if m.is_dir() {
            fs::remove_dir_all(&p)?;
        } else {
            fs::remove_file(&p)?;
        }
    }
    Ok(())
}

/// The view files with the exec bit that jj's `reset` gives each one, and
/// the tree state proto of that reset (mtime 0 for each file).
async fn plan(
    store: &Arc<Store>,
    wc: &Path,
    dir: &Path,
    settings: &TreeStateSettings,
    view: &MergedTree,
) -> Result<Result<(Vec<Entry>, proto::TreeState), String>, BoxError> {
    let mut values = HashMap::new();
    let mut stream = view.entries();
    while let Some((path, value)) = stream.next().await {
        match value?.into_resolved() {
            Ok(Some(v @ (TreeValue::File { .. } | TreeValue::Symlink(_)))) if !reserved(&path) => {
                values.insert(path, v);
            }
            Ok(Some(TreeValue::File { .. } | TreeValue::Symlink(_))) => {
                return Ok(Err(format!(
                    "reserved name: {}",
                    path.as_internal_file_string()
                )));
            }
            _ => return Ok(Err("unsupported file type".into())),
        }
    }
    let mut ts = TreeState::init_without_saving(
        store.clone(),
        wc.to_path_buf(),
        dir.to_path_buf(),
        settings,
    );
    ts.reset(view).await?;
    ts.save()?;
    let state = proto::TreeState::decode(&*fs::read(dir.join("tree_state"))?)?;
    if state.file_states.len() != values.len() {
        return Ok(Err("the tree state does not list each file".into()));
    }
    let mut entries = Vec::with_capacity(values.len());
    for fs_entry in &state.file_states {
        let path = RepoPathBuf::from_internal_string(&fs_entry.path)?;
        let file_type = fs_entry.state.as_ref().map(|s| s.file_type());
        let Some(value) = values.remove(&path) else {
            return Ok(Err("the tree state lists another file".into()));
        };
        let executable = match (file_type, &value) {
            (Some(proto::FileType::Normal), TreeValue::File { .. }) => false,
            (Some(proto::FileType::Executable), TreeValue::File { .. }) => true,
            (Some(proto::FileType::Symlink), TreeValue::Symlink(_)) => false,
            _ => return Ok(Err("unexpected file type in the tree state".into())),
        };
        entries.push(Entry {
            path,
            value,
            executable,
        });
    }
    Ok(Ok((entries, state)))
}

/// Write `view` into the empty working copy of `current` (`is_first`) with
/// a pool of threads and return a tree state that records each file.
/// `Err(reason)` when jj's own check-out must run: then the disk is as
/// before.
pub(crate) async fn first_check_out(
    store: &Arc<Store>,
    state_path: &Path,
    settings: &TreeStateSettings,
    current: &TreeState,
    view: &MergedTree,
    verify: bool,
) -> Result<Result<Adopted, String>, BoxError> {
    if let Some(why) = refuse(current, settings, view) {
        return Ok(Err(why));
    }
    let wc = current.working_copy_path().to_path_buf();
    let dir = state_path.join(DIR);
    // A left-over of a failed command: this module made it.
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir(&dir)?;
    let (entries, mut state) = match plan(store, &wc, &dir, settings, view).await? {
        Ok(p) => p,
        Err(why) => {
            fs::remove_dir_all(&dir)?;
            return Ok(Err(why));
        }
    };

    let created = Mutex::new(Vec::new());
    let written = match write_all(store, &wc, &entries, threads(), &created) {
        Ok(w) => w,
        Err(e) => {
            // Put back the empty directory, then let jj check out.
            clean_up(created.into_inner().unwrap())?;
            fs::remove_dir_all(&dir)?;
            return Ok(Err(format!("write: {e}")));
        }
    };

    for (fs_entry, (mtime, size)) in state.file_states.iter_mut().zip(&written) {
        let s = fs_entry.state.as_mut().ok_or("no file state")?;
        s.mtime_millis_since_epoch = *mtime;
        s.size = *size;
    }
    let tmp = dir.join("tree_state.tmp");
    fs::write(&tmp, state.encode_to_vec())?;
    fs::rename(&tmp, dir.join("tree_state"))?;
    let mut tree_state = TreeState::load(store.clone(), wc.clone(), dir.clone(), settings)?;

    // The state lists each file with its stat, and the tree is the view.
    let recorded = tree_state
        .file_states()
        .iter()
        .filter(|(_, s)| s.mtime.0 != 0)
        .count();
    let same_tree = tree_state.current_tree().tree_ids_and_labels() == view.tree_ids_and_labels();
    if recorded != entries.len() || !same_tree {
        return Err(format!(
            "parallel check-out: the tree state records {recorded} of {} files",
            entries.len()
        )
        .into());
    }
    if verify {
        // jj's own snapshot of the disk must give the view.
        let options = SnapshotOptions {
            base_ignores: GitIgnoreFile::empty(),
            progress: None,
            start_tracking_matcher: &EverythingMatcher,
            force_tracking_matcher: &NothingMatcher,
            max_new_file_size: u64::MAX,
        };
        tree_state.snapshot(&options).await?;
        if tree_state.current_tree().tree_ids_and_labels() != view.tree_ids_and_labels() {
            return Err(format!(
                "JJ_LAYER_VERIFY_VIEW: the disk after the parallel check-out is {:?}, not the \
                 view {:?}",
                tree_state.current_tree().tree_ids(),
                view.tree_ids()
            )
            .into());
        }
    }
    Ok(Ok(Adopted {
        tree_state,
        dir,
        files: entries.len(),
    }))
}
