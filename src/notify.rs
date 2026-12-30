//! Notifications for the owners of hidden layers (spec §8 rule 10).
//!
//! The pre-receive hook accepts a push whose new errors are only in layers
//! that the pusher may not read. It appends one record per error to a log
//! file in the Git directory. Git never serves that file, so no fetch
//! shows it. Each write holds an exclusive lock on the file, so concurrent
//! pushes append whole lines. `layer notify` reads it.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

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
        let f = [
            "error",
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
    /// The records of `layer` up to ID `upto` are read.
    Ack {
        layer: String,
        upto: usize,
    },
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// The ack line for the records of `layer` up to ID `upto`.
pub fn ack_line(time: &str, layer: &str, upto: usize) -> String {
    format!("ack\t{}\t{}\t{upto}", clean(time), clean(layer))
}

/// Parse the log. Lines that do not parse keep their ID, but give no entry.
pub fn parse(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let f: Vec<&str> = line.split('\t').collect();
        match f[..] {
            [
                "error",
                time,
                refname,
                commit,
                code,
                layer,
                path,
                owners,
                msg,
            ] => out.push(Entry::Error(
                i + 1,
                Record {
                    time: time.into(),
                    refname: refname.into(),
                    commit: commit.into(),
                    code: code.into(),
                    layer: layer.into(),
                    path: path.into(),
                    owners: owners.into(),
                    msg: msg.into(),
                },
            )),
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

/// The records, in log order. Without `all`, only those that no ack of
/// their layer covers.
pub fn records(entries: &[Entry], all: bool) -> Vec<(usize, &Record)> {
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
            Entry::Error(id, r) => Some((*id, r)),
            Entry::Ack { .. } => None,
        })
        .filter(|(id, r)| all || acked.get(r.layer.as_str()).is_none_or(|a| id > a))
        .collect()
}

/// Append lines to the log, under an exclusive lock.
pub fn append(log: &Path, lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .with_context(|| format!("open {}", log.display()))?;
    f.lock()?;
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    f.write_all(text.as_bytes())?;
    f.flush()?;
    Ok(())
}

/// Read the log under a shared lock. No log: empty.
pub fn read(log: &Path) -> Result<String> {
    let mut f = match File::open(log) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e).with_context(|| format!("open {}", log.display())),
    };
    f.lock_shared()?;
    let mut text = String::new();
    f.read_to_string(&mut text)?;
    Ok(text)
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

/// Run `cmd` with `sh -c`, with `input` on stdin. Does not wait for it,
/// and its output goes nowhere: the push must not wait for it, and its
/// text can name a hidden layer. `tmp` holds the input; it is deleted
/// once the command has it open.
pub fn spawn(cmd: &str, input: &str, tmp: &Path, dir: &Path) -> Result<()> {
    fs::write(tmp, input)?;
    let stdin = File::open(tmp);
    fs::remove_file(tmp)?;
    std::process::Command::new("sh")
        .args(["-c", cmd])
        .current_dir(dir)
        // Git sets these in a pre-receive hook for the quarantine of the
        // push. The command runs on after the hook, so it reads the repo.
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_QUARANTINE_PATH")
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
        .join("\n");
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
}
