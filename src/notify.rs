//! Notifications for the owners of hidden layers (spec §8 rules 10, 12).
//!
//! The pre-receive hook accepts a push whose new errors are only in layers
//! that the pusher may not read. It appends one record per error to a log
//! file in the Git directory. A push that the hook refuses with a redacted
//! error appends the full text of that error to the same file. Git never
//! serves that file, so no fetch shows it. Each write holds an exclusive
//! lock on the file, so concurrent pushes append whole lines. `layer
//! notify` reads it. A cap (`append_refused`) bounds the refused records
//! that one pusher can add.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::durable;

/// The log file, in the Git directory.
pub const LOG: &str = "layer-notify.log";
/// Errors of the notify step, in the Git directory. Never shown to the
/// pusher: the text can name a hidden layer.
pub const ERR: &str = "layer-notify.err";

/// One error that a push added in a hidden layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub time: String,
    pub refname: String,
    pub commit: String,
    pub code: String,
    pub layer: String,
    pub path: String,
    /// Resolved owners of the layer at the new tip, comma separated.
    pub owners: String,
    pub msg: String,
}

impl Record {
    /// The log line, without the newline. Tabs and newlines in a field
    /// become spaces.
    pub fn line(&self) -> String {
        self.with_kind("error")
    }

    /// The log line of a redacted refusal (rule 12). `also`: the other
    /// secret layers that its text names.
    pub fn refused_line(&self, also: &[String]) -> String {
        let mut line = self.with_kind("refused");
        for a in also {
            line.push('\t');
            line.push_str(&clean(a));
        }
        line
    }

    fn with_kind(&self, kind: &str) -> String {
        let f = [
            kind,
            &self.time,
            &self.refname,
            &self.commit,
            &self.code,
            &self.layer,
            &self.path,
            &self.owners,
            &self.msg,
        ];
        f.map(clean).join("\t")
    }
}

/// One line of the log, with its ID (line number, from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Error(usize, Record),
    /// A refusal that the pusher saw redacted (rule 12), with the other
    /// secret layers that its text names: a principal must read each.
    Refused(usize, Record, Vec<String>),
    /// The records of `layer` up to ID `upto` are read.
    Ack {
        layer: String,
        upto: usize,
    },
}

/// Control characters (tab, newline, terminal escapes) become spaces.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The ack line for the records of `layer` up to ID `upto`.
pub fn ack_line(time: &str, layer: &str, upto: usize) -> String {
    format!("ack\t{}\t{}\t{upto}", clean(time), clean(layer))
}

/// Marks a line that is not whole. `clean` replaces it in each field.
const BAD: char = '\u{7f}';

/// Written before the lines of an append when the file does not end with
/// a newline: it ends the torn line of a writer that stopped and marks it
/// bad, so the torn line never merges with a new line and never parses
/// (`whole_lines`).
const END_TORN: &str = "\u{7f}\n";

/// The lines of the log or the pending file that a writer wrote whole,
/// with their IDs (line numbers, from 1). Not whole: a last line with no
/// newline (a torn write), or a line with `BAD` (a torn line that
/// `END_TORN` ended, or a line that is not UTF-8, see `decode`).
fn whole_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let last = if text.ends_with('\n') {
        usize::MAX
    } else {
        text.lines().count()
    };
    text.lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .filter(move |(id, l)| *id != last && !l.contains(BAD))
}

/// The text of a file, with each line that is not UTF-8 (a torn write
/// can cut a character) replaced by `BAD`: it keeps its ID, but gives no
/// entry.
fn decode(bytes: &[u8]) -> String {
    let lines: Vec<std::borrow::Cow<str>> = bytes
        .split(|b| *b == b'\n')
        .map(|l| match std::str::from_utf8(l) {
            Ok(s) => s.into(),
            Err(_) => BAD.to_string().into(),
        })
        .collect();
    lines.join("\n")
}

/// `decode` of a file. No file: empty.
fn read_text(path: &Path) -> std::io::Result<String> {
    match fs::read(path) {
        Ok(b) => Ok(decode(&b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Parse the log. Lines that do not parse keep their ID, but give no entry.
pub fn parse(text: &str) -> Vec<Entry> {
    let record = |f: &[&str]| Record {
        time: f[0].into(),
        refname: f[1].into(),
        commit: f[2].into(),
        code: f[3].into(),
        layer: f[4].into(),
        path: f[5].into(),
        owners: f[6].into(),
        msg: f[7].into(),
    };
    let mut out = Vec::new();
    for (id, line) in whole_lines(text) {
        let f: Vec<&str> = line.split('\t').collect();
        match f[..] {
            ["error", ref rest @ ..] if rest.len() == 8 => out.push(Entry::Error(id, record(rest))),
            ["refused", ref rest @ ..] if rest.len() >= 8 => {
                let also = rest[8..].iter().map(|a| a.to_string()).collect();
                out.push(Entry::Refused(id, record(rest), also))
            }
            ["ack", _, layer, upto] => {
                if let Ok(upto) = upto.parse() {
                    out.push(Entry::Ack {
                        layer: layer.into(),
                        upto,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// One record of `listed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed<'a> {
    pub id: usize,
    pub record: &'a Record,
    /// `Some`: a refusal (rule 12), with the other secret layers that its
    /// text names. `None`: an error in a hidden layer (rule 10).
    pub refused: Option<&'a [String]>,
}

/// The records of rule 10, in log order. Without `all`, only those that
/// no ack of their layer covers.
pub fn records(entries: &[Entry], all: bool) -> Vec<(usize, &Record)> {
    listed(entries, all)
        .into_iter()
        .filter(|l| l.refused.is_none())
        .map(|l| (l.id, l.record))
        .collect()
}

/// The records of both kinds, as `records`.
pub fn listed(entries: &[Entry], all: bool) -> Vec<Listed<'_>> {
    let mut acked: std::collections::BTreeMap<&str, usize> = Default::default();
    for e in entries {
        if let Entry::Ack { layer, upto } = e {
            let a = acked.entry(layer).or_default();
            *a = (*a).max(*upto);
        }
    }
    entries
        .iter()
        .filter_map(|e| match e {
            Entry::Error(id, record) => Some(Listed {
                id: *id,
                record,
                refused: None,
            }),
            Entry::Refused(id, record, also) => Some(Listed {
                id: *id,
                record,
                refused: Some(also),
            }),
            Entry::Ack { .. } => None,
        })
        .filter(|l| all || acked.get(l.record.layer.as_str()).is_none_or(|a| l.id > *a))
        .collect()
}

/// The `layer notify list` line of `l` (`id<TAB>time<TAB>...`), or `None`
/// when the principal may not read its layer. `readable`: the principal
/// may read a layer at the current tip. A refusal whose text names a
/// layer that the principal may not read shows as the pusher saw it.
pub fn list_line(l: &Listed, readable: impl Fn(&str) -> bool) -> Option<String> {
    if !readable(&l.record.layer) {
        return None;
    }
    let line = match l.refused {
        None => l.record.line(),
        Some(also) if also.iter().all(|a| readable(a)) => l.record.line() + "\trefused",
        Some(_) => {
            Record {
                path: String::new(),
                msg: "error in a hidden layer".to_string(),
                ..l.record.clone()
            }
            .line()
                + "\trefused"
        }
    };
    let rest = line.split_once('\t').map_or("", |(_, rest)| rest);
    Some(format!("{}\t{rest}", l.id))
}

/// Append lines to the log, under an exclusive lock.
pub fn append(log: &Path, lines: &[String]) -> Result<()> {
    append_within(log, lines, None)
}

/// `append`, but give up after `wait` for the lock (`None`: wait for it).
pub fn append_within(log: &Path, lines: &[String], wait: Option<Duration>) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let f = lock(log, wait)?;
    write_lines(&f, log, lines)
}

/// Borrows `f` (the log at `log`): the caller keeps the lock, for example
/// until it has written the cap state.
fn write_lines(f: &File, log: &Path, lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    append_whole(f, log, &text)
}

/// Append `text` to a file open for read and append, under the log lock.
/// If the file does not end with a newline (a writer stopped in a line),
/// `END_TORN` comes first, in the same write. Synced before the caller
/// drops the lock: a record must survive a crash once the hook returns.
fn append_whole(mut f: &File, path: &Path, text: &str) -> Result<()> {
    use std::os::unix::fs::FileExt;
    let len = f.metadata()?.len();
    let mut last = *b"\n";
    if len > 0 {
        f.read_exact_at(&mut last, len - 1)?;
    }
    if last[0] == b'\n' {
        f.write_all(text.as_bytes())?;
    } else {
        f.write_all(format!("{END_TORN}{text}").as_bytes())?;
    }
    durable::sync_data(f, path)
}

/// Open the log for append and take its exclusive lock.
fn lock(log: &Path, wait: Option<Duration>) -> Result<File> {
    let f = durable::open_append(log)?;
    match wait {
        None => f.lock()?,
        Some(wait) => {
            let end = Instant::now() + wait;
            loop {
                match f.try_lock() {
                    Ok(()) => break,
                    Err(TryLockError::WouldBlock) if Instant::now() < end => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(TryLockError::WouldBlock) => {
                        bail!("lock {}: not free after {wait:?}", log.display())
                    }
                    Err(TryLockError::Error(e)) => return Err(e.into()),
                }
            }
        }
    }
    Ok(f)
}

/// Read the log under a shared lock. No log: empty.
pub fn read(log: &Path) -> Result<String> {
    let mut f = match File::open(log) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e).with_context(|| format!("open {}", log.display())),
    };
    f.lock_shared()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    Ok(decode(&bytes))
}

/// The state of the cap on refused records (rule 12), in the Git
/// directory: the windows that are open. Only a holder of the log lock
/// reads or writes it.
pub const CAP: &str = "layer-notify.cap";
/// The most entries in the cap state. Past it, a record that needs a new
/// entry counts as a drop: the state, and so the time under the lock,
/// stays small.
const CAP_ENTRIES: usize = 2000;

/// The cap on refused records (spec §8 rule 12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cap {
    /// Window in seconds. 0: no cap.
    pub window: u64,
    /// Most records per pusher and layer in a window. 0: no limit.
    pub max: usize,
    /// The identity of the pusher, as the hook got it.
    pub pusher: String,
}

/// One open window of the cap state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Window {
    since: u64,
    written: usize,
    dropped: usize,
    first: u64,
    last: u64,
    /// The last dropped line, else the first written line.
    line: String,
}

/// The cap state: per pusher, the windows of each record text (`Same`)
/// and of each layer (`Layer`).
#[derive(Debug, Default)]
struct CapState {
    map: std::collections::BTreeMap<(String, Slot), Window>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    /// The refused line without its time and commit.
    Same(String),
    Layer(String),
}

/// The key of a refused line: all fields but the time and the commit.
fn same_key(line: &str) -> String {
    line.split('\t')
        .enumerate()
        .filter(|(i, _)| *i != 1 && *i != 3)
        .map(|(_, f)| f)
        .collect::<Vec<_>>()
        .join("\t")
}

fn field(line: &str, i: usize) -> &str {
    line.split('\t').nth(i).unwrap_or("")
}

impl CapState {
    /// Parse the state. Lines that do not parse are dropped.
    fn parse(text: &str) -> Self {
        let mut map = std::collections::BTreeMap::new();
        for l in text.lines() {
            let f: Vec<&str> = l.splitn(9, '\t').collect();
            if f.len() < 9 {
                continue;
            }
            let n: Vec<u64> = f[3..8].iter().filter_map(|s| s.parse().ok()).collect();
            let [since, written, dropped, first, last] = n[..] else {
                continue;
            };
            let (kind, pusher, layer, line) = (f[0], f[1], f[2], f[8]);
            let slot = match kind {
                "same" => Slot::Same(same_key(line)),
                "layer" => Slot::Layer(layer.to_string()),
                _ => continue,
            };
            let w = Window {
                since,
                written: written as usize,
                dropped: dropped as usize,
                first,
                last,
                line: line.to_string(),
            };
            map.insert((pusher.to_string(), slot), w);
        }
        CapState { map }
    }

    fn text(&self) -> String {
        let mut out = String::new();
        for ((pusher, slot), w) in &self.map {
            let (kind, layer) = match slot {
                Slot::Same(_) => ("same", ""),
                Slot::Layer(l) => ("layer", l.as_str()),
            };
            out.push_str(&format!(
                "{kind}\t{pusher}\t{layer}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                w.since, w.written, w.dropped, w.first, w.last, w.line
            ));
        }
        out
    }

    /// Remove the windows that ended at `now` (or start after it: the
    /// clock went back). Returns a summary line for each with drops.
    fn flush(&mut self, now: u64, cap: &Cap) -> Vec<String> {
        let mut out = Vec::new();
        self.map.retain(|(_, slot), w| {
            let open = now >= w.since && now - w.since < cap.window;
            if !open && w.dropped > 0 {
                out.push(summary(w, slot, now, cap));
            }
            open
        });
        out
    }
}

/// The summary of the drops of a window: the last dropped record with
/// the count and the reason added to its message.
fn summary(w: &Window, slot: &Slot, now: u64, cap: &Cap) -> String {
    let mut f: Vec<String> = w.line.split('\t').map(str::to_string).collect();
    if f.len() < 9 {
        f.resize(9, String::new());
    }
    let n = w.dropped;
    let what = if n == 1 { "refusal" } else { "refusals" };
    let why = match slot {
        Slot::Same(_) => "same text as an earlier record".to_string(),
        Slot::Layer(_) => format!(
            "more than {} records of this pusher in this layer in {} s",
            cap.max, cap.window
        ),
    };
    f[1] = rfc3339(now);
    f[8] = format!(
        "{} ({n} more {what} not logged from {} to {}: {why})",
        f[8],
        rfc3339(w.first),
        rfc3339(w.last)
    );
    f.join("\t")
}

/// Append refused records (rule 12) to the log, with the cap: a record
/// whose text an earlier push of the same pusher logged in the open
/// window is dropped, and so is each record past `cap.max` per pusher and
/// layer in the window. A window that ends with drops gives one summary
/// record. Waits at most `wait` for the lock. The state is written only
/// after the log.
pub fn append_refused(
    log: &Path,
    state: &Path,
    lines: &[String],
    cap: &Cap,
    now: u64,
    wait: Duration,
) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let f = lock(log, Some(wait))?;
    if cap.window == 0 {
        return write_lines(&f, log, lines);
    }
    let mut st = read_state(state);
    let mut out = st.flush(now, cap);
    let pusher = clean(&cap.pusher);
    // Only earlier pushes: one push keeps one record per error.
    let earlier: BTreeSet<String> = st
        .map
        .keys()
        .filter(|(p, _)| *p == pusher)
        .filter_map(|(_, s)| match s {
            Slot::Same(k) => Some(k.clone()),
            Slot::Layer(_) => None,
        })
        .collect();
    for line in lines {
        let key = same_key(line);
        let count = |w: &mut Window| {
            if w.dropped == 0 {
                w.first = now;
            }
            w.dropped = w.dropped.saturating_add(1);
            w.last = now;
            w.line = line.clone();
        };
        if earlier.contains(&key) {
            let w = st.map.get_mut(&(pusher.clone(), Slot::Same(key)));
            count(w.expect("an earlier window"));
            continue;
        }
        let same = (pusher.clone(), Slot::Same(key));
        // A layer window is always kept: layers come from the repo, not
        // from the pusher.
        let new_same = !st.map.contains_key(&same) && st.map.len() >= CAP_ENTRIES;
        let layer = Slot::Layer(field(line, 5).to_string());
        let w = st
            .map
            .entry((pusher.clone(), layer))
            .or_insert_with(|| Window {
                since: now,
                written: 0,
                dropped: 0,
                first: 0,
                last: 0,
                line: String::new(),
            });
        if (cap.max > 0 && w.written >= cap.max) || new_same {
            count(w);
            continue;
        }
        w.written = w.written.saturating_add(1);
        st.map.entry(same).or_insert_with(|| Window {
            since: now,
            written: 1,
            dropped: 0,
            first: 0,
            last: 0,
            line: line.clone(),
        });
        out.push(line.clone());
    }
    write_lines(&f, log, &out)?;
    write_state(state, &st)?;
    // The state is part of the locked step: another push reads it.
    drop(f);
    Ok(())
}

/// Write the summaries of the windows that ended, under the log lock
/// (no cap on the wait). For `layer notify`: the owners see the counts
/// without a later refused push.
pub fn flush_cap(log: &Path, state: &Path, cap: &Cap, now: u64) -> Result<()> {
    if cap.window == 0 || !state.exists() {
        return Ok(());
    }
    let f = lock(log, None)?;
    let mut st = read_state(state);
    let out = st.flush(now, cap);
    if out.is_empty() {
        return Ok(());
    }
    write_lines(&f, log, &out)?;
    write_state(state, &st)?;
    drop(f);
    Ok(())
}

/// The cap state. Missing or bad: empty (the cap restarts).
fn read_state(state: &Path) -> CapState {
    fs::read_to_string(state)
        .map(|t| CapState::parse(&t))
        .unwrap_or_default()
}

/// Write the cap state. The caller holds the log lock, so the temp name
/// is fixed. No sync: a crash can reset the cap (`read_state`), which
/// logs more records, never fewer, and a sync would hold the lock longer
/// in a storm of refused pushes.
fn write_state(state: &Path, st: &CapState) -> Result<()> {
    let tmp = state.with_extension("cap.tmp");
    fs::write(&tmp, st.text()).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, state).with_context(|| format!("rename to {}", state.display()))?;
    Ok(())
}

/// Rule 10 records of pushes whose ref update has not been seen yet, in
/// the Git directory. One line per record:
/// `push<TAB>ref<TAB>old<TAB>new<TAB><log line>`, where `push` is the
/// time of the pre-receive hook in nanoseconds. Only a holder of the log
/// lock reads or writes it.
pub const PENDING: &str = "layer-notify.pending";
/// A pending entry older than this (seconds) that no post-receive hook
/// confirmed is checked against its ref: the post-receive hook is
/// missing, or the server stopped between the ref update and the hook.
pub const PENDING_GRACE: u64 = 600;
/// A pending entry older than this (seconds) whose commit is not on its
/// ref is dropped: its push never landed.
pub const PENDING_MAX_AGE: u64 = 86_400;

/// One ref update that Git made (post-receive input).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Landed {
    pub refname: String,
    pub old: String,
    pub new: String,
}

/// One line of the pending file.
#[derive(Debug, Clone)]
struct Pending {
    push: u128,
    key: Landed,
    line: String,
}

impl Pending {
    fn parse(l: &str) -> Option<Self> {
        let f: Vec<&str> = l.splitn(5, '\t').collect();
        let [push, refname, old, new, line] = f[..] else {
            return None;
        };
        Some(Pending {
            push: push.parse().ok()?,
            key: Landed {
                refname: refname.into(),
                old: old.into(),
                new: new.into(),
            },
            line: line.into(),
        })
    }

    fn text(&self) -> String {
        let k = &self.key;
        format!(
            "{}\t{}\t{}\t{}\t{}\n",
            self.push,
            clean(&k.refname),
            clean(&k.old),
            clean(&k.new),
            self.line
        )
    }

    fn secs(&self) -> u64 {
        (self.push / 1_000_000_000) as u64
    }
}

/// The current time in nanoseconds: the ID of a push in the pending file.
pub fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// The whole entries of the pending file. An entry that a hook did not
/// write whole is dropped: that hook failed, so Git refused its push.
fn read_pending(pending: &Path) -> Result<Vec<Pending>> {
    let text = read_text(pending).with_context(|| format!("read {}", pending.display()))?;
    Ok(whole_lines(&text)
        .filter_map(|(_, l)| Pending::parse(l))
        .collect())
}

/// Write the pending file, with a sync of its directory before the
/// caller drops the lock: the next pre-receive hook appends to the new
/// file, and a lost rename would lose that append.
fn write_pending(pending: &Path, entries: &[Pending]) -> Result<()> {
    let text: String = entries.iter().map(Pending::text).collect();
    durable::write_atomic(pending, text.as_bytes())
}

/// Rule 10, pre-receive: keep the records of an accepted push as pending,
/// each with the ref update that must land: `(ref, old, new, log line)`.
/// `push`: the ID of the push (`now_nanos`). Waits for the log lock with
/// no limit, as the log write of rule 10 always did: these records are
/// the only notice to the owners, so none is dropped. No size limit: an
/// entry leaves at its confirm or after `PENDING_MAX_AGE`.
pub fn add_pending(
    log: &Path,
    pending: &Path,
    push: u128,
    records: &[(Landed, String)],
) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let f = lock(log, None)?;
    let text: String = records
        .iter()
        .map(|(key, line)| {
            Pending {
                push,
                key: key.clone(),
                line: line.clone(),
            }
            .text()
        })
        .collect();
    let p = durable::open_append(pending)?;
    append_whole(&p, pending, &text).with_context(|| format!("write {}", pending.display()))?;
    drop(f);
    Ok(())
}

/// What `confirm` moved into the log.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Confirmed {
    /// The new log lines, for `layer.notifyHook`.
    pub lines: Vec<String>,
    /// Of these, the lines that the sweep found on their ref, with no
    /// post-receive hook run for them.
    pub late: usize,
    /// Pending entries dropped: same record already in the log.
    pub dupes: usize,
}

/// The fields of a log line that make a record the same error: commit,
/// code, layer and path. Not the ref: a push that sends a commit to two
/// refs keeps a pending copy for each, and one record lands.
fn record_key(line: &str) -> String {
    line.split('\t')
        .enumerate()
        .filter(|(i, _)| (3..=6).contains(i))
        .map(|(_, f)| f)
        .collect::<Vec<_>>()
        .join("\t")
}

/// Rule 10, post-receive: move the pending records of the ref updates
/// that landed into the log. Then the sweep: a pending entry older than
/// `PENDING_GRACE` whose new tip is on its ref (`on_ref(new, ref)`) moves
/// too (counted in `late`); one older than `PENDING_MAX_AGE` that is not
/// on its ref is dropped. A record that is already in the log (same
/// fields but the time) is not written again: two pushes with the same
/// ref update, or a lost race whose commit lands later. Writes the log,
/// then the pending file, under the log lock: a crash leaves an entry
/// pending, and the dedup drops it later.
pub fn confirm(
    log: &Path,
    pending: &Path,
    landed: &[Landed],
    now: u64,
    on_ref: &dyn Fn(&str, &str) -> bool,
    wait: Option<Duration>,
) -> Result<Confirmed> {
    if !pending.exists() {
        return Ok(Confirmed::default());
    }
    let f = lock(log, wait)?;
    let entries = read_pending(pending)?;
    if entries.is_empty() {
        return Ok(Confirmed::default());
    }
    let landed: BTreeSet<&Landed> = landed.iter().collect();
    // Sweep decisions per ref update: one Git call each.
    let mut swept: std::collections::BTreeMap<&Landed, bool> = Default::default();
    let mut keep = Vec::new();
    let mut take = Vec::new();
    let mut late = 0;
    for e in &entries {
        let age = now.saturating_sub(e.secs());
        if landed.contains(&e.key) {
            take.push(e);
        } else if age >= PENDING_GRACE {
            let on = *swept
                .entry(&e.key)
                .or_insert_with(|| on_ref(&e.key.new, &e.key.refname));
            if on {
                take.push(e);
                late += 1;
            } else if age < PENDING_MAX_AGE {
                keep.push(e.clone());
            }
        } else {
            keep.push(e.clone());
        }
    }
    let mut out = Confirmed::default();
    if !take.is_empty() {
        // The log lock is held on another open file, so read it without
        // the shared lock of `read`.
        let text = read_text(log).with_context(|| format!("read {}", log.display()))?;
        // Only whole lines: a torn copy is no record, so its pending
        // entry lands again.
        let mut seen: BTreeSet<String> = whole_lines(&text)
            .map(|(_, l)| l)
            .filter(|l| l.starts_with("error\t"))
            .map(record_key)
            .collect();
        for e in take {
            if seen.insert(record_key(&e.line)) {
                out.lines.push(e.line.clone());
            } else {
                out.dupes += 1;
                late -= usize::from(!landed.contains(&e.key));
            }
        }
        out.late = late;
    }
    write_lines(&f, log, &out.lines)?;
    if keep.len() != entries.len() {
        write_pending(pending, &keep)?;
    }
    drop(f);
    Ok(out)
}

/// The pending entries older than `PENDING_GRACE`: `(count, oldest time)`.
/// For `layer notify health`.
pub fn stale_pending(pending: &Path, now: u64) -> (usize, u64) {
    let old: Vec<u64> = read_pending(pending)
        .unwrap_or_default()
        .iter()
        .map(Pending::secs)
        .filter(|s| now.saturating_sub(*s) >= PENDING_GRACE)
        .collect();
    (old.len(), old.iter().copied().min().unwrap_or(0))
}

/// The open cap windows of one layer: `(layer, pushers, written,
/// dropped)`. For `layer notify health`.
pub fn cap_layers(state: &Path) -> Vec<(String, usize, usize, usize)> {
    let st = read_state(state);
    let mut out: std::collections::BTreeMap<String, (usize, usize, usize)> = Default::default();
    for ((_, slot), w) in &st.map {
        if let Slot::Layer(l) = slot {
            let e = out.entry(l.clone()).or_default();
            *e = (
                e.0 + 1,
                e.1.saturating_add(w.written),
                e.2.saturating_add(w.dropped),
            );
        }
    }
    out.into_iter().map(|(l, (p, w, d))| (l, p, w, d)).collect()
}

/// Close each inherited file descriptor above 2. Only for the helper
/// process of the notify hook (`layer notify run-hook`), at its start.
/// Git can give a hook extra descriptors without close-on-exec, for
/// example a copy of the pipe that receive-pack reads the hook output
/// from, until every copy is closed. A helper (or a process of the hook)
/// that kept one would make the push wait for it.
pub fn close_inherited_fds() {
    use std::os::fd::{FromRawFd, OwnedFd};
    // Collect first: the directory handle is closed when the list is done.
    let fds: Vec<i32> = match fs::read_dir("/dev/fd") {
        Ok(d) => d
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .filter(|fd| *fd > 2)
            .collect(),
        Err(_) => return,
    };
    for fd in fds {
        // Skip a descriptor that is not open (the directory handle).
        if fs::metadata(format!("/dev/fd/{fd}")).is_err() {
            continue;
        }
        // SAFETY: called at the start of the helper, before it opens any
        // file or starts a thread, so no Rust object owns these
        // descriptors; each is open (checked just above).
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }
}

/// The prefix of the notify hook failures in the error file.
pub const HOOK_FAILED: &str = "notifyHook: ";

/// Run `layer.notifyHook` and wait for it, with stdin inherited (the
/// records) and its output to /dev/null: its text can name a hidden
/// layer. A failure (exit status, signal, timeout after `timeout` seconds,
/// 0: none) goes to `err` with `HOOK_FAILED` first. For the helper
/// process that `spawn` starts. The command runs in its own process
/// group, and a timeout kills the whole group: a child that the shell
/// forked must not live on.
pub fn run_hook(cmd: &str, err: &Path, records: usize, timeout: u64) {
    use std::os::unix::process::CommandExt;
    let child = std::process::Command::new("sh")
        .args(["-c", cmd])
        .process_group(0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let what = format!("{records} record{}", if records == 1 { "" } else { "s" });
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return note(err, &format!("{HOOK_FAILED}cannot run sh: {e} ({what})")),
    };
    let end = (timeout > 0).then(|| Instant::now() + Duration::from_secs(timeout));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if end.is_some_and(|e| Instant::now() >= e) => {
                let group = format!("-{}", child.id());
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", "--", group.as_str()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                let _ = child.kill();
                let _ = child.wait();
                return note(
                    err,
                    &format!("{HOOK_FAILED}killed after a timeout of {timeout} s ({what})"),
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return note(err, &format!("{HOOK_FAILED}wait: {e} ({what})")),
        }
    };
    if status.success() {
        return;
    }
    use std::os::unix::process::ExitStatusExt;
    let why = match (status.code(), status.signal()) {
        (Some(c), _) => format!("exit status {c}"),
        (None, Some(s)) => format!("killed by signal {s}"),
        _ => "failed".to_string(),
    };
    note(err, &format!("{HOOK_FAILED}{why} ({what})"));
}

/// The current time in Unix seconds.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Append `text` to a file, best effort: for the errors of the notify
/// step, which must never fail a push.
pub fn note(file: &Path, text: &str) {
    let _ = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| writeln!(f, "{}\t{}", now(), clean(text)));
}

/// Start `layer notify run-hook` (this program) for `cmd`, with `input`
/// on stdin: it runs `cmd` with `sh -c`, waits for it and writes a
/// failure to the error file (`run_hook`). Does not wait for it, and its
/// output goes nowhere: the push must not wait for it, and its text can
/// name a hidden layer. It has its own process group, so a hangup of the
/// push session does not stop it. `tmp` holds the input; it is deleted
/// once the helper has it open.
pub fn spawn(
    cmd: &str,
    input: &str,
    tmp: &Path,
    dir: &Path,
    records: usize,
    timeout: u64,
) -> Result<()> {
    use std::os::unix::process::CommandExt;
    fs::write(tmp, input)?;
    let stdin = File::open(tmp);
    fs::remove_file(tmp)?;
    let exe = std::env::current_exe().context("find the layer program")?;
    std::process::Command::new(exe)
        .arg("--repo")
        .arg(dir)
        .args(["notify", "run-hook", "--records"])
        .arg(records.to_string())
        .arg("--timeout")
        .arg(timeout.to_string())
        .arg("--")
        .arg(cmd)
        .current_dir(dir)
        // Git sets these in a pre-receive hook for the quarantine of the
        // push. The command runs on after the hook, so it reads the repo.
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_QUARANTINE_PATH")
        .process_group(0)
        .stdin(stdin?)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("run {cmd}"))?;
    Ok(())
}

/// The current UTC time, RFC 3339, to the second.
pub fn now() -> String {
    let s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    rfc3339(s)
}

/// RFC 3339 UTC time of Unix seconds.
pub fn rfc3339(secs: u64) -> String {
    let (days, rem) = (secs / 86400, secs % 86400);
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_798_675_199), "2026-12-30T23:59:59Z");
    }

    #[test]
    fn acks_cover_their_layer_up_to_their_id() {
        let r = |layer: &str| Record {
            time: "t".into(),
            refname: "refs/heads/main".into(),
            commit: "c".into(),
            code: "E4".into(),
            layer: layer.into(),
            path: "p\tq".into(),
            owners: "@o".into(),
            msg: "m".into(),
        };
        let text = [
            r("a").line(),
            r("b").line(),
            ack_line("t", "a", 1),
            "junk".into(),
            r("a").line(),
        ]
        .join("\n")
            + "\n";
        let entries = parse(&text);
        let ids = |all| {
            records(&entries, all)
                .iter()
                .map(|(i, r)| (*i, r.layer.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(false), [(2, "b".into()), (5, "a".into())]);
        assert_eq!(ids(true).len(), 3);
        assert_eq!(records(&entries, true)[0].1.path, "p q");
    }

    #[test]
    fn refused_lines_keep_their_kind_and_extra_layers() {
        let r = Record {
            time: "t".into(),
            refname: "refs/heads/main".into(),
            commit: "c".into(),
            code: "E11".into(),
            layer: "core".into(),
            path: "core/LAYER.toml".into(),
            owners: "@o".into(),
            msg: "m\tn\u{1b}[31m".into(),
        };
        let none: [String; 0] = [];
        let text = [
            r.refused_line(&["vault".into(), "x\ty".into()]),
            r.refused_line(&none),
            r.line(),
            ack_line("t", "core", 1),
            // Too few fields: no entry.
            "refused\tt\tref\tc\tE10\tvault\tp\t@o".into(),
        ]
        .join("\n")
            + "\n";
        assert!(text.starts_with("refused\tt\trefs/heads/main\tc\tE11\tcore\t"));
        let entries = parse(&text);
        let got: Vec<_> = listed(&entries, true)
            .iter()
            .map(|l| (l.id, l.refused.map(<[String]>::to_vec)))
            .collect();
        let also = vec!["vault".to_string(), "x y".to_string()];
        assert_eq!(got, [(1, Some(also)), (2, Some(vec![])), (3, None)]);
        assert_eq!(listed(&entries, true)[0].record.msg, "m n [31m");
        let open: Vec<usize> = listed(&entries, false).iter().map(|l| l.id).collect();
        assert_eq!(open, [2, 3]);
        // `records` gives rule 10 records only.
        let ids: Vec<usize> = records(&entries, true).iter().map(|(i, _)| *i).collect();
        assert_eq!(ids, [3]);
    }

    /// A refused line of layer `layer` with commit `c`, path `p`.
    fn refused(c: &str, layer: &str, p: &str) -> String {
        Record {
            time: rfc3339(0),
            refname: "refs/heads/main".into(),
            commit: c.into(),
            code: "E12".into(),
            layer: layer.into(),
            path: p.into(),
            owners: "@o".into(),
            msg: "m".into(),
        }
        .refused_line(&["x".into()])
    }

    /// The log (lines) after these pushes at these times: (now, lines).
    fn capped(cap: &Cap, pushes: &[(u64, Vec<String>)]) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let (log, state) = (tmp.path().join("log"), tmp.path().join("cap"));
        let wait = Duration::from_secs(1);
        for (now, lines) in pushes {
            append_refused(&log, &state, lines, cap, *now, wait).unwrap();
        }
        read(&log).unwrap().lines().map(str::to_string).collect()
    }

    fn cap(window: u64, max: usize) -> Cap {
        Cap {
            window,
            max,
            pusher: "@p".into(),
        }
    }

    #[test]
    fn cap_drops_a_repeat_and_sums_it_up_when_the_window_ends() {
        let a = |c: &str| refused(c, "vault", "vault");
        let log = capped(
            &cap(600, 100),
            &[
                // One push keeps one record per error.
                (1000, vec![a("c1"), a("c2")]),
                (1100, vec![a("c3")]),
                (1599, vec![a("c4"), refused("c5", "vault", "other")]),
                // The window ends at 1600: a summary, then a new record.
                (1600, vec![a("c6")]),
            ],
        );
        assert_eq!(log.len(), 5, "{log:#?}");
        assert_eq!(log[0], a("c1"));
        assert_eq!(log[1], a("c2"));
        assert_eq!(log[2], refused("c5", "vault", "other"));
        let f: Vec<&str> = log[3].split('\t').collect();
        assert_eq!(
            (f[0], f[3], f[5], f[6]),
            ("refused", "c4", "vault", "vault")
        );
        assert_eq!(f[1], rfc3339(1600));
        assert_eq!(
            f[8],
            format!(
                "m (2 more refusals not logged from {} to {}: same text as an earlier record)",
                rfc3339(1100),
                rfc3339(1599)
            )
        );
        assert_eq!(f[9], "x");
        assert_eq!(log[4].split('\t').nth(3), Some("c6"));
        // The summary parses as a refusal with its extra layers.
        let e = parse(&log.join("\n"));
        assert!(matches!(&e[3], Entry::Refused(4, _, also) if also == &["x".to_string()]));
    }

    #[test]
    fn cap_limits_records_per_pusher_and_layer() {
        let p = |i: usize, layer: &str| refused(&format!("c{i}"), layer, &format!("{layer}/{i}"));
        let many: Vec<String> = (0..5).map(|i| p(i, "vault")).collect();
        let log = capped(
            &cap(600, 3),
            &[
                (10, many),
                (20, vec![p(9, "core")]),
                (30, vec![p(7, "vault")]),
                (700, vec![p(8, "core")]),
            ],
        );
        let ids: Vec<&str> = log.iter().map(|l| l.split('\t').nth(3).unwrap()).collect();
        assert_eq!(ids, ["c0", "c1", "c2", "c9", "c7", "c8"], "{log:#?}");
        let f: Vec<&str> = log[4].split('\t').collect();
        assert_eq!(f[5], "vault");
        assert!(
            f[8].ends_with(&format!(
                "(3 more refusals not logged from {} to {}: more than 3 records of this \
                 pusher in this layer in 600 s)",
                rfc3339(10),
                rfc3339(30)
            )),
            "{}",
            f[8]
        );
    }

    #[test]
    fn cap_is_per_pusher_and_off_with_a_zero_window() {
        let a = refused("c", "vault", "vault");
        let tmp = tempfile::tempdir().unwrap();
        let (log, state) = (tmp.path().join("log"), tmp.path().join("cap"));
        let w = Duration::from_secs(1);
        let other = Cap {
            pusher: "@q".into(),
            ..cap(600, 100)
        };
        for c in [cap(600, 100), other, cap(600, 100), cap(0, 1), cap(0, 1)] {
            append_refused(&log, &state, std::slice::from_ref(&a), &c, 5, w).unwrap();
        }
        assert_eq!(read(&log).unwrap().lines().count(), 4);
    }

    #[test]
    fn cap_window_ends_when_the_clock_goes_back() {
        let a = |c: &str| refused(c, "vault", "vault");
        let log = capped(
            &cap(600, 100),
            &[
                (1000, vec![a("c1")]),
                (1001, vec![a("c2")]),
                (900, vec![a("c3")]),
            ],
        );
        let ids: Vec<&str> = log.iter().map(|l| l.split('\t').nth(3).unwrap()).collect();
        assert_eq!(ids, ["c1", "c2", "c3"], "{log:#?}");
        assert!(log[1].contains("(1 more refusal not logged"), "{}", log[1]);
    }

    #[test]
    fn cap_state_stays_small_and_a_bad_state_restarts_the_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let (log, state) = (tmp.path().join("log"), tmp.path().join("cap"));
        let w = Duration::from_secs(1);
        let lines: Vec<String> = (0..CAP_ENTRIES + 10)
            .map(|i| refused("c", "vault", &format!("p{i}")))
            .collect();
        append_refused(&log, &state, &lines, &cap(600, 0), 1, w).unwrap();
        let st = fs::read_to_string(&state).unwrap();
        assert_eq!(st.lines().count(), CAP_ENTRIES);
        assert_eq!(read(&log).unwrap().lines().count(), CAP_ENTRIES - 1);
        // The drops show in the summary of the layer window.
        flush_cap(&log, &state, &cap(600, 0), 601).unwrap();
        let text = read(&log).unwrap();
        assert!(
            text.lines().last().unwrap().contains("(11 more refusals"),
            "{text}"
        );
        assert_eq!(fs::read_to_string(&state).unwrap(), "");

        fs::write(&state, "junk\nsame\tx\n").unwrap();
        let a = refused("c", "vault", "vault");
        append_refused(&log, &state, std::slice::from_ref(&a), &cap(600, 1), 700, w).unwrap();
        assert!(read(&log).unwrap().ends_with(&format!("{a}\n")));
        assert_eq!(fs::read_to_string(&state).unwrap().lines().count(), 2);
    }

    #[test]
    fn concurrent_repeats_count_every_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let (log, state) = (tmp.path().join("log"), tmp.path().join("cap"));
        let a = refused("c", "vault", "vault");
        let (threads, each) = (8, 25);
        let pushes: Vec<_> = (0..threads)
            .map(|_| {
                let (log, state, a) = (log.clone(), state.clone(), a.clone());
                std::thread::spawn(move || {
                    for _ in 0..each {
                        let w = Duration::from_secs(60);
                        append_refused(&log, &state, std::slice::from_ref(&a), &cap(600, 0), 1, w)
                            .unwrap();
                    }
                })
            })
            .collect();
        for p in pushes {
            p.join().unwrap();
        }
        flush_cap(&log, &state, &cap(600, 0), 601).unwrap();
        let text = read(&log).unwrap();
        let want = format!("({} more refusals", threads * each - 1);
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.lines().last().unwrap().contains(&want), "{text}");
    }

    fn key(r: &str, new: &str) -> Landed {
        Landed {
            refname: r.into(),
            old: "o".into(),
            new: new.into(),
        }
    }

    fn error_line(commit: &str, path: &str) -> String {
        Record {
            time: rfc3339(0),
            refname: "refs/heads/main".into(),
            commit: commit.into(),
            code: "E4".into(),
            layer: "vault".into(),
            path: path.into(),
            owners: "@o".into(),
            msg: "m".into(),
        }
        .line()
    }

    #[test]
    fn confirm_moves_only_landed_updates_and_drops_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let (log, pend) = (tmp.path().join("log"), tmp.path().join("pending"));
        let w = Duration::from_secs(1);
        let s = 1_000_000_000u128;
        let main = key("refs/heads/main", "n");
        let lost = key("refs/heads/main", "m");
        add_pending(
            &log,
            &pend,
            100 * s,
            &[(main.clone(), error_line("c", "a"))],
        )
        .unwrap();
        // The same update again (a retry): the same record.
        add_pending(
            &log,
            &pend,
            101 * s,
            &[(main.clone(), error_line("c", "a"))],
        )
        .unwrap();
        add_pending(
            &log,
            &pend,
            102 * s,
            &[(lost.clone(), error_line("d", "b"))],
        )
        .unwrap();
        let never = |_: &str, _: &str| -> bool { panic!("no sweep before the grace time") };
        let c = confirm(
            &log,
            &pend,
            std::slice::from_ref(&main),
            110,
            &never,
            Some(w),
        )
        .unwrap();
        assert_eq!(c.lines, [error_line("c", "a")]);
        assert_eq!((c.late, c.dupes), (0, 1));
        assert_eq!(read(&log).unwrap(), format!("{}\n", error_line("c", "a")));
        // Nothing landed: no change.
        let c = confirm(&log, &pend, &[], 110, &never, Some(w)).unwrap();
        assert_eq!(c, Confirmed::default());
        assert_eq!(read_pending(&pend).unwrap().len(), 1);
        assert_eq!(stale_pending(&pend, 110), (0, 0));
        assert_eq!(stale_pending(&pend, 102 + PENDING_GRACE), (1, 102));

        // After the grace time, a commit that is not on its ref stays
        // pending, until the max age drops it.
        let off = |_: &str, _: &str| false;
        let t = 102 + PENDING_GRACE;
        assert_eq!(
            confirm(&log, &pend, &[], t, &off, Some(w)).unwrap(),
            Confirmed::default()
        );
        assert_eq!(read_pending(&pend).unwrap().len(), 1);
        let t = 102 + PENDING_MAX_AGE;
        assert_eq!(
            confirm(&log, &pend, &[], t, &off, Some(w)).unwrap(),
            Confirmed::default()
        );
        assert_eq!(read_pending(&pend).unwrap().len(), 0);
        assert_eq!(read(&log).unwrap().lines().count(), 1);
    }

    #[test]
    fn confirm_sweeps_landed_records_that_no_post_receive_confirmed() {
        let tmp = tempfile::tempdir().unwrap();
        let (log, pend) = (tmp.path().join("log"), tmp.path().join("pending"));
        let s = 1_000_000_000u128;
        let a = key("refs/heads/a", "n1");
        let b = key("refs/heads/b", "n2");
        let lines = [
            (a.clone(), error_line("c1", "p")),
            (a.clone(), error_line("c1", "q")),
        ];
        add_pending(&log, &pend, 10 * s, &lines).unwrap();
        add_pending(&log, &pend, 20 * s, &[(b.clone(), error_line("c2", "p"))]).unwrap();
        // b's commit landed later through another push that logged it.
        append(&log, &[error_line("c2", "p")]).unwrap();
        let calls = std::cell::RefCell::new(Vec::new());
        let on = |new: &str, r: &str| {
            calls.borrow_mut().push((new.to_string(), r.to_string()));
            true
        };
        let c = confirm(&log, &pend, &[], 20 + PENDING_GRACE, &on, None).unwrap();
        assert_eq!(c.lines, [error_line("c1", "p"), error_line("c1", "q")]);
        assert_eq!((c.late, c.dupes), (2, 1));
        // One Git call per ref update.
        assert_eq!(calls.borrow().len(), 2);
        assert_eq!(read_pending(&pend).unwrap().len(), 0);
        assert_eq!(read(&log).unwrap().lines().count(), 3);
    }

    #[test]
    fn records_are_synced_before_the_lock_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let (log, pend) = (dir.join("log"), dir.join("pending"));
        let main = key("refs/heads/main", "n");
        let rec = |c: &str| [(main.clone(), error_line(c, "a"))];
        durable::take_synced();
        // New log and pending file: their directory entries, then the data.
        add_pending(&log, &pend, 1, &rec("c1")).unwrap();
        assert_eq!(
            durable::take_synced(),
            [dir.clone(), dir.clone(), pend.clone()]
        );
        add_pending(&log, &pend, 2, &rec("c2")).unwrap();
        assert_eq!(durable::take_synced(), std::slice::from_ref(&pend));
        // Confirm: the log first, then the new pending file and its
        // directory (the next pre-receive appends to the new file).
        let off = |_: &str, _: &str| false;
        let c = confirm(&log, &pend, std::slice::from_ref(&main), 2, &off, None).unwrap();
        assert_eq!(c.lines.len(), 2);
        let synced = durable::take_synced();
        assert_eq!(synced.len(), 3, "{synced:?}");
        assert_eq!(synced[0], log);
        assert!(
            synced[1].to_string_lossy().contains("pending.tmp"),
            "{synced:?}"
        );
        assert_eq!(synced[2], dir);
        // Refused records: the log only; the cap state has no sync.
        let state = dir.join("cap");
        let lines = [refused("c", "vault", "p")];
        append_refused(
            &log,
            &state,
            &lines,
            &cap(60, 5),
            10,
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(durable::take_synced(), std::slice::from_ref(&log));
        assert!(state.exists());
    }

    #[test]
    fn add_pending_waits_out_a_long_held_lock_and_loses_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (log, pend) = (tmp.path().join("log"), tmp.path().join("pending"));
        // Longer than any bounded wait of the other notify steps.
        let held = File::create(&log).unwrap();
        held.lock().unwrap();
        let (threads, each) = (8, 20);
        let writers: Vec<_> = (0..threads)
            .map(|t| {
                let (log, pend) = (log.clone(), pend.clone());
                std::thread::spawn(move || {
                    for i in 0..each {
                        let k = key(&format!("refs/heads/b{t}"), &format!("n{i}"));
                        let line = error_line(&format!("c{t}-{i}"), "p");
                        add_pending(&log, &pend, now_nanos(), &[(k, line)]).unwrap();
                    }
                })
            })
            .collect();
        std::thread::sleep(Duration::from_secs(3));
        assert!(!pend.exists(), "a writer did not wait for the lock");
        held.unlock().unwrap();
        for w in writers {
            w.join().unwrap();
        }
        let e = read_pending(&pend).unwrap();
        assert_eq!(e.len(), threads * each);
        let landed: Vec<Landed> = e.iter().map(|p| p.key.clone()).collect();
        let off = |_: &str, _: &str| false;
        let c = confirm(&log, &pend, &landed, now_secs(), &off, None).unwrap();
        assert_eq!(c.lines.len(), threads * each);
        assert_eq!(read_pending(&pend).unwrap().len(), 0);
    }

    #[test]
    fn run_hook_logs_a_failure_only() {
        let tmp = tempfile::tempdir().unwrap();
        let err = tmp.path().join("err");
        run_hook("exit 0", &err, 1, 0);
        assert!(!err.exists());
        run_hook("exit 4", &err, 1, 0);
        run_hook("kill -9 $$", &err, 3, 0);
        let text = fs::read_to_string(&err).unwrap();
        let msgs: Vec<&str> = text
            .lines()
            .map(|l| l.split_once('\t').unwrap().1)
            .collect();
        assert_eq!(
            msgs,
            [
                "notifyHook: exit status 4 (1 record)",
                "notifyHook: killed by signal 9 (3 records)"
            ]
        );
    }

    #[test]
    fn append_within_gives_up_on_a_held_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("log");
        let held = File::create(&log).unwrap();
        held.lock().unwrap();
        let wait = Some(Duration::from_millis(100));
        let start = Instant::now();
        let e = append_within(&log, &["x".into()], wait).unwrap_err();
        assert!(e.to_string().contains("not free"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(5));
        held.unlock().unwrap();
        append_within(&log, &["y".into()], wait).unwrap();
        assert_eq!(read(&log).unwrap(), "y\n");
    }
}
