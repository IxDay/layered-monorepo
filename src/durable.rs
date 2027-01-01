//! Crash-safe file writes. `File::sync_all` and `sync_data` are fsync(2)
//! and fdatasync(2) on Linux and `F_FULLFSYNC` on macOS: a plain fsync
//! there does not flush the drive cache. A new name (create or rename)
//! survives a crash only after a sync of its directory.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};

/// Sync the data of `f` (at `path`): an append survives a crash.
pub fn sync_data(f: &File, path: &Path) -> Result<()> {
    f.sync_data()
        .with_context(|| format!("sync {}", path.display()))?;
    record(path);
    Ok(())
}

/// Sync the directory that holds `path`: a create or rename of `path`
/// survives a crash.
pub fn sync_parent(path: &Path) -> Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("sync {}", dir.display()))?;
    record(dir);
    Ok(())
}

/// Open `path` for read and append. When the open creates the file, sync
/// its directory: else a crash can lose the file and all appends to it.
pub fn open_append(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).append(true);
    match opts.open(path) {
        Ok(f) => return Ok(f),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
    }
    let f = opts
        .create(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    sync_parent(path)?;
    Ok(f)
}

/// Replace a file: write a temporary file, sync it, rename it. A crash
/// leaves the old file or the new one, never a cut one, but can lose the
/// rename (the old file stays). For state whose old version is valid.
pub fn replace(path: &Path, data: &[u8]) -> Result<()> {
    replace_with(path, |f| f.write_all(data))
}

/// `replace`, then sync the directory: the new file survives a crash.
/// For state that another writer appends to after the rename.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    replace(path, data)?;
    sync_parent(path)
}

/// `replace`, but `fill` writes the temporary file. When `fill` fails,
/// the old file stays and the temporary file goes.
pub fn replace_with(
    path: &Path,
    fill: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> Result<()> {
    let tmp = tmp_path(path);
    let done = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("create {}", tmp.display()))?;
        fill(&mut f).with_context(|| format!("write {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("sync {}", tmp.display()))?;
        record(&tmp);
        fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))
    })();
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// `<name>.tmp<pid>-<n>` next to `path`: unique per process and thread,
/// and distinct for two files that differ only in their extension.
fn tmp_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(format!(".tmp{}-{n}", std::process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
thread_local! {
    static SYNCED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tests: the paths that this thread synced, in order.
fn record(_path: &Path) {
    #[cfg(test)]
    SYNCED.with(|s| s.borrow_mut().push(_path.to_path_buf()));
}

/// Tests: take the paths that this thread synced since the last call.
#[cfg(test)]
pub(crate) fn take_synced() -> Vec<PathBuf> {
    SYNCED.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_crash_before_the_rename_keeps_the_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state");
        write_atomic(&path, b"old\n").unwrap();
        // The writer stops in the middle of the new text.
        let err = replace_with(&path, |f| {
            f.write_all(b"ne")?;
            Err(std::io::Error::other("crash"))
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("crash"), "{err:#}");
        assert_eq!(fs::read(&path).unwrap(), b"old\n");
        assert_eq!(names(tmp.path()), ["state"]);
        write_atomic(&path, b"new\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new\n");
    }

    #[test]
    fn write_atomic_syncs_the_file_then_its_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.pending");
        take_synced();
        write_atomic(&path, b"x\n").unwrap();
        let synced = take_synced();
        assert_eq!(synced.len(), 2, "{synced:?}");
        assert!(
            synced[0].to_string_lossy().contains("a.pending.tmp"),
            "{synced:?}"
        );
        assert_eq!(synced[1], tmp.path());
        replace(&path, b"y\n").unwrap();
        assert_eq!(take_synced().len(), 1);
    }

    #[test]
    fn temp_names_keep_the_extension() {
        let a = tmp_path(Path::new("d/layer-notify.pending"));
        let b = tmp_path(Path::new("d/layer-notify.cap"));
        assert!(
            a.to_string_lossy()
                .starts_with("d/layer-notify.pending.tmp")
        );
        assert!(b.to_string_lossy().starts_with("d/layer-notify.cap.tmp"));
        assert_ne!(tmp_path(Path::new("x")), tmp_path(Path::new("x")));
    }

    #[test]
    fn open_append_syncs_the_directory_only_when_it_creates_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log");
        take_synced();
        let mut f = open_append(&path).unwrap();
        f.write_all(b"a\n").unwrap();
        assert_eq!(take_synced(), [tmp.path().to_path_buf()]);
        drop(f);
        let mut f = open_append(&path).unwrap();
        f.write_all(b"b\n").unwrap();
        assert_eq!(take_synced(), Vec::<PathBuf>::new());
        assert_eq!(fs::read(&path).unwrap(), b"a\nb\n");
    }
}
