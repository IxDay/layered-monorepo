//! Property tests of the parsers of untrusted input: `LAYER.toml`,
//! `contrib.toml`, the notify log, the pending file, the cap state, the
//! layer index, layer IDs in sparse patterns, and the name lists of
//! `LAYER_OWNERS` and `LAYER_READERS`. Each parser gets arbitrary input
//! (it must not panic), writer output (it must read it back), and
//! malformed input (it must give the documented result).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use layer::layer_index::LayerIndex;
use layer::model::{
    Blobs, ContribToml, LayerToml, Record, Repo, cone_for, entered_id, entered_of, glob_escape,
    layer_candidates, layer_file_id, name_set, prefix, sparse_rule, under,
};
use layer::notify::{self, Cap, Entry, Landed};
use proptest::prelude::*;

// ------------------------------------------------------------ helpers

/// Blobs by path: the blob ID of a file is its path.
struct Files(BTreeMap<String, Vec<u8>>);

impl Files {
    fn new(files: &[(&str, &[u8])]) -> Self {
        Self(
            files
                .iter()
                .map(|(p, c)| (p.to_string(), c.to_vec()))
                .collect(),
        )
    }

    fn repo(&mut self) -> Repo {
        let ids = self.0.keys().map(|p| (p.clone(), p.clone())).collect();
        let mut repo = Repo::load(ids, self).unwrap();
        repo.load_contribs(self).unwrap();
        repo
    }
}

impl Blobs for Files {
    fn read(&mut self, oid: &str) -> Result<Vec<u8>> {
        Ok(self.0.get(oid).cloned().unwrap_or_default())
    }
}

fn e8_at(repo: &Repo, path: &str) -> bool {
    repo.diags.iter().any(|d| d.code == "E8" && d.path == path)
}

/// Characters that break parsers: separators, control characters, glob
/// and TOML syntax, and non-ASCII.
const CHARS: &[char] = &[
    'a', 'b', 'z', 'A', '0', '9', '-', '_', '.', '/', ' ', '\t', '\n', '\r', '\0', '\x1b', '\x7f',
    '\u{85}', '\u{2028}', '\u{feff}', 'é', '日', '\u{fffd}', '😀', '*', '?', '[', ']', '\\', '!',
    '#', '"', '\'', '=', ',', ':', '{', '}',
];

fn chr() -> impl Strategy<Value = char> {
    prop_oneof![4 => prop::sample::select(CHARS), 1 => any::<char>()]
}

fn text(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(chr(), 0..max).prop_map(|v| v.into_iter().collect())
}

fn bytes(max: usize) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..max)
}

/// No control character but the tab: the log line of the writer.
fn is_clean(line: &str) -> bool {
    !line.chars().any(|c| c.is_control() && c != '\t')
}

fn config(cases: u32) -> ProptestConfig {
    ProptestConfig {
        // PROPTEST_CASES=<n> runs a deeper search.
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(cases),
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

// ------------------------------------------------------------ LAYER.toml

const FIELDS: [&str; 7] = [
    "include", "readonly", "owners", "slots", "dropins", "sealed", "readers",
];

/// TOML tokens, for text that is close to a `LAYER.toml`.
const TOKENS: &[&str] = &[
    "include",
    "readonly",
    "owners",
    "slots",
    "dropins",
    "sealed",
    "readers",
    "other",
    " = ",
    "=",
    "[",
    "]",
    "[[",
    "]]",
    "{",
    "}",
    "\"",
    "'",
    "\"\"\"",
    "'''",
    ",",
    "\n",
    "\r\n",
    " ",
    "\t",
    "#",
    "1",
    "-1",
    "1.5",
    "true",
    "1979-05-27",
    "\\",
    "\\u0000",
    "\\uD800",
    "\\U0010FFFF",
    "é",
    "\u{0}",
    "a.b",
    "\"x\"",
    "[x]",
    "inf",
    "nan",
];

fn toml_like() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::collection::vec(prop::sample::select(TOKENS), 0..40).prop_map(|v| v.concat()),
        // Deep nesting: the parser must not overflow its stack.
        (1usize..5000).prop_map(|n| format!("include = {}", "[".repeat(n))),
        (1usize..2000).prop_map(|n| format!("x = {}", "{a=".repeat(n))),
    ]
}

fn field_values() -> impl Strategy<Value = Vec<Option<Vec<String>>>> {
    prop::collection::vec(
        prop::option::of(prop::collection::vec(text(12), 0..4)),
        FIELDS.len(),
    )
}

fn layer_toml_text(values: &[Option<Vec<String>>]) -> String {
    let mut t = toml::Table::new();
    for (k, v) in FIELDS.iter().zip(values) {
        if let Some(v) = v {
            t.insert(k.to_string(), v.clone().into());
        }
    }
    toml::to_string(&t).unwrap()
}

fn layer_fields(c: &LayerToml) -> Vec<Vec<String>> {
    vec![
        c.include.clone(),
        c.readonly.clone(),
        c.owners.clone(),
        c.slots.clone(),
        c.dropins.clone(),
        c.sealed.clone(),
        c.readers.clone(),
    ]
}

/// Changes that make a valid `LAYER.toml` bad. Each must give E8.
fn break_layer_toml(text: &str, how: usize, field: &str) -> Vec<u8> {
    let mut out = text.as_bytes().to_vec();
    let add = match how {
        0 => "\nunknown_field = []\n".to_string(),
        1 => format!("\n{field} = \"not a list\"\n"),
        2 => format!("\n{field} = [1]\n"),
        3 => format!("\n{field} = []\n{field} = []\n"),
        4 => format!("\n{field} = [\"open\"\n"),
        5 => format!("\n{field} = [{{ a = 1 }}]\n"),
        _ => format!("\n[{field}]\n"),
    };
    out.extend(add.as_bytes());
    out
}

fn layer_toml_any_bytes(content: Vec<u8>) -> Result<(), TestCaseError> {
    let parsed = LayerToml::parse(&content);
    let mut f = Files::new(&[("LAYER.toml", &content), ("x/LAYER.toml", &content)]);
    let repo = f.repo();
    let _ = repo.check();
    // A byte that is not UTF-8 is an E8 anywhere in the file (spec §2 rule 9).
    if std::str::from_utf8(&content).is_err() {
        prop_assert!(parsed.is_err());
    }
    // A parse error is an E8 with its text: the layer gets the default
    // config, and nobody reads it or a layer below it (spec §2 rule 9).
    // Else the layer has the parsed config.
    let cfg = &repo.layers["x"].cfg;
    match parsed {
        Err(msg) => {
            let e8 = repo
                .diags
                .iter()
                .any(|d| d.code == "E8" && d.path == "x/LAYER.toml" && d.msg == msg);
            prop_assert!(e8, "{:?}", repo.diags);
            prop_assert_eq!(layer_fields(cfg), layer_fields(&LayerToml::default()));
            prop_assert!(repo.layers["x"].bad && repo.layers["."].bad);
            prop_assert!(!repo.can_read("x", &BTreeSet::new()));
            prop_assert!(repo.readable_layers(&name_set("a,@b")).is_empty());
        }
        Ok(p) => {
            prop_assert_eq!(layer_fields(cfg), layer_fields(&p));
            prop_assert!(!repo.layers["x"].bad);
        }
    }
    Ok(())
}

// ------------------------------------------------------------ contrib.toml

fn record() -> impl Strategy<Value = Record> {
    (text(16), prop::option::of(text(8)), text(16)).prop_map(|(path, from, base)| Record {
        path,
        from,
        base,
    })
}

fn contrib() -> impl Strategy<Value = ContribToml> {
    (
        prop::collection::vec(record(), 0..4),
        prop::collection::vec(record(), 0..4),
    )
        .prop_map(|(overrides, whiteouts)| ContribToml {
            overrides,
            whiteouts,
        })
}

/// Changes that make a valid `contrib.toml` bad. Each must give E8.
fn break_contrib(text: &str, how: usize) -> Vec<u8> {
    let add: &[u8] = match how {
        0 => b"\n[[override]]\npath = \"p\"\n",
        1 => b"\n[[whiteout]]\nbase = \"b\"\n",
        2 => b"\n[[override]]\npath = \"p\"\nbase = \"b\"\nextra = 1\n",
        3 => b"\n[[override]]\npath = 1\nbase = \"b\"\n",
        4 => b"\nunknown = []\n",
        5 => b"\noverride = 1\n",
        _ => b"\n[[override]]\npath = \"p\"\nbase = \"b\"\nfrom = 1\n",
    };
    let mut out = text.as_bytes().to_vec();
    out.extend(add);
    out
}

fn contrib_any(content: Vec<u8>) -> Result<(), TestCaseError> {
    let file = "a/.layer/contrib.toml";
    let mut f = Files::new(&[
        ("LAYER.toml", b""),
        ("a/LAYER.toml", b"include = [\".\"]\n"),
        (file, &content),
    ]);
    let repo = f.repo();
    let _ = repo.check();
    let bad = toml::from_str::<ContribToml>(&String::from_utf8_lossy(&content)).is_err();
    let parse_e8 = repo
        .diags
        .iter()
        .any(|d| d.code == "E8" && d.path == file && !d.msg.contains("has no override file"));
    prop_assert_eq!(parse_e8, bad, "{:?}", repo.diags);
    let meta = f.0.keys().map(|p| (p.clone(), p.clone())).collect();
    layer::model::check_paths(&meta, &mut f).unwrap();
    Ok(())
}

/// Records on few paths and bases, so that equal records and duplicates
/// are frequent.
fn crowded_contrib() -> impl Strategy<Value = ContribToml> {
    let rec = (
        prop::sample::select(&["x", "y", "a/x"][..]),
        prop::option::of(prop::sample::select(&[".", "a"][..])),
        prop::sample::select(&["1", "2"][..]),
    )
        .prop_map(|(p, f, b)| Record {
            path: p.to_string(),
            from: f.map(str::to_string),
            base: b.to_string(),
        });
    (
        prop::collection::vec(rec.clone(), 0..4),
        prop::collection::vec(rec, 0..4),
    )
        .prop_map(|(overrides, whiteouts)| ContribToml {
            overrides,
            whiteouts,
        })
}

/// Load `content` as the `contrib.toml` of layer a, which includes the
/// root layer with files x and y and an override file of a at x.
fn contrib_repo(content: &str) -> Repo {
    Files::new(&[
        ("LAYER.toml", b""),
        ("a/LAYER.toml", b"include = [\".\"]\n"),
        ("x", b"1"),
        ("y", b"1"),
        ("a/.layer/tree/x", b"mine"),
        ("a/.layer/contrib.toml", content.as_bytes()),
    ])
    .repo()
}

// ------------------------------------------------------------ notify log

/// Layer names where one is the prefix of another: a cut name is then
/// often another real layer.
const LAYERS: &[&str] = &[".", "a", "ab", "abc", "s", "se", "sec"];

fn layer_name() -> impl Strategy<Value = String> {
    prop::sample::select(LAYERS).prop_map(str::to_string)
}

fn notify_record() -> impl Strategy<Value = notify::Record> {
    (
        text(6),
        text(6),
        text(6),
        text(4),
        layer_name(),
        text(8),
        text(6),
        text(12),
    )
        .prop_map(
            |(time, refname, commit, code, layer, path, owners, msg)| notify::Record {
                time,
                refname,
                commit,
                code,
                layer,
                path,
                owners,
                msg,
            },
        )
}

/// What a writer puts in the log.
#[derive(Debug, Clone)]
enum LogOp {
    /// Records through `notify::append`: `Some(also)` is a refusal.
    Write(Vec<(notify::Record, Option<Vec<String>>)>),
    Ack(String, usize),
    /// A writer that stopped after `cut` bytes of a record line.
    Torn(notify::Record, Option<Vec<String>>, usize),
    /// Bytes that are no record: not UTF-8, wrong field counts.
    Junk(Vec<u8>),
}

fn log_op() -> impl Strategy<Value = LogOp> {
    let also = || prop::option::of(prop::collection::vec(layer_name(), 0..3));
    prop_oneof![
        4 => prop::collection::vec((notify_record(), also()), 1..3).prop_map(LogOp::Write),
        1 => (layer_name(), 0usize..12).prop_map(|(l, u)| LogOp::Ack(l, u)),
        2 => (notify_record(), also(), 0usize..200).prop_map(|(r, a, c)| LogOp::Torn(r, a, c)),
        1 => prop_oneof![
            bytes(40).prop_map(|mut b| {
                b.retain(|c| *c != b'\t');
                b.push(b'\n');
                b
            }),
            Just(b"error\ta\tb\n".to_vec()),
            Just(b"refused\t1\t2\t3\n".to_vec()),
            Just(b"ack\tt\ta\tnot a number\n".to_vec()),
            Just(vec![b'e', b'r', 0xc3, b'\n']),
        ]
        .prop_map(LogOp::Junk),
    ]
}

fn line_of(r: &notify::Record, also: &Option<Vec<String>>) -> String {
    match also {
        None => r.line(),
        Some(a) => r.refused_line(a),
    }
}

fn raw_append(path: &Path, data: &[u8]) {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(data)
        .unwrap();
}

/// Bad bytes as whole lines, as a writer that ends each write with a
/// newline leaves them. Not after a torn line: only a writer of this
/// program appends there, and it handles the torn line.
fn junk_line(path: &Path, data: &[u8]) {
    let torn = fs::read(path).is_ok_and(|d| d.last().is_some_and(|b| *b != b'\n'));
    if !torn {
        raw_append(path, data);
    }
}

/// What `list_line` may show of a record that a writer wrote whole, for
/// a principal who reads `readable`.
fn expected_line(
    r: &notify::Record,
    also: &Option<Vec<String>>,
    readable: &BTreeSet<String>,
) -> Option<String> {
    if !readable.contains(&r.layer) {
        return None;
    }
    let line = match also {
        None => r.line(),
        Some(a) if a.iter().all(|x| readable.contains(x)) => r.line() + "\trefused",
        Some(_) => {
            notify::Record {
                path: String::new(),
                msg: "error in a hidden layer".into(),
                ..r.clone()
            }
            .line()
                + "\trefused"
        }
    };
    Some(line.split_once('\t').unwrap().1.to_string())
}

/// Rule 10 and 12: a principal sees exactly the whole records of the
/// layers that they read, the full text only when they read each layer
/// that it names, whatever torn or bad lines the log holds.
fn log_visibility(ops: Vec<LogOp>, readable: BTreeSet<String>) -> Result<(), TestCaseError> {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let mut whole = Vec::new();
    for op in &ops {
        match op {
            LogOp::Write(recs) => {
                let lines: Vec<String> = recs.iter().map(|(r, a)| line_of(r, a)).collect();
                notify::append(&log, &lines).unwrap();
                whole.extend(recs.iter().cloned());
            }
            LogOp::Ack(l, u) => notify::append(&log, &[notify::ack_line("t", l, *u)]).unwrap(),
            LogOp::Torn(r, a, cut) => {
                let line = format!("{}\n", line_of(r, a));
                let cut = cut % line.len();
                raw_append(&log, &line.as_bytes()[..cut]);
            }
            LogOp::Junk(b) => junk_line(&log, b),
        }
    }
    let text = notify::read(&log);
    prop_assert!(text.is_ok(), "read: {:?}", text.err());
    let text = text.unwrap();
    let entries = notify::parse(&text);
    let readable_fn = |l: &str| readable.contains(l);
    let shown: Vec<(usize, String)> = notify::listed(&entries, true)
        .iter()
        .filter_map(|l| notify::list_line(l, readable_fn))
        .map(|line| {
            let (id, rest) = line.split_once('\t').unwrap();
            (id.parse().unwrap(), rest.to_string())
        })
        .collect();
    let want: Vec<String> = whole
        .iter()
        .filter_map(|(r, a)| expected_line(r, a, &readable))
        .collect();
    let got: Vec<String> = shown.iter().map(|(_, l)| l.clone()).collect();
    prop_assert_eq!(&got, &want, "log:\n{:?}", text);
    prop_assert!(shown.windows(2).all(|w| w[0].0 < w[1].0));
    // An ack hides the records of its layer up to its ID, no others.
    let acks: Vec<(&str, usize)> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Ack { layer, upto } => Some((layer.as_str(), *upto)),
            _ => None,
        })
        .collect();
    let open: BTreeSet<usize> = notify::listed(&entries, false)
        .iter()
        .map(|l| l.id)
        .collect();
    for l in notify::listed(&entries, true) {
        let acked = acks
            .iter()
            .any(|(layer, upto)| *layer == l.record.layer && l.id <= *upto);
        prop_assert_eq!(open.contains(&l.id), !acked);
    }
    Ok(())
}

// ------------------------------------------------------------ pending file

#[derive(Debug, Clone)]
enum PendOp {
    Add(Vec<(usize, notify::Record)>),
    /// A pre-receive hook that stopped after `cut` bytes of an entry.
    Torn(usize, notify::Record, usize),
    Junk(Vec<u8>),
}

fn pend_op() -> impl Strategy<Value = PendOp> {
    prop_oneof![
        4 => prop::collection::vec((0usize..3, notify_record()), 1..3).prop_map(PendOp::Add),
        2 => (0usize..3, notify_record(), 0usize..200).prop_map(|(k, r, c)| PendOp::Torn(k, r, c)),
        1 => bytes(40).prop_map(|mut b| {
            b.push(b'\n');
            PendOp::Junk(b)
        }),
    ]
}

fn landed(k: usize) -> Landed {
    Landed {
        refname: format!("refs/heads/b{k}"),
        old: format!("{k:040}"),
        new: format!("{:040}", k + 1),
    }
}

const PUSH_SECS: u64 = 1_700_000_000;

/// Rule 10: each pending record that a hook wrote whole lands in the log
/// at its confirm, in order; a torn entry (its hook failed, so the push
/// did not land) never does; bad bytes change nothing.
fn pending_no_loss(ops: Vec<PendOp>) -> Result<(), TestCaseError> {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let pending = dir.path().join(notify::PENDING);
    let push = u128::from(PUSH_SECS) * 1_000_000_000;
    let mut whole = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        // A distinct commit per record: no dedup.
        let uniq = |r: &notify::Record, j: usize| notify::Record {
            commit: format!("c{i}-{j}"),
            ..r.clone()
        };
        match op {
            PendOp::Add(recs) => {
                let recs: Vec<(Landed, String)> = recs
                    .iter()
                    .enumerate()
                    .map(|(j, (k, r))| (landed(*k), uniq(r, j).line()))
                    .collect();
                notify::add_pending(&log, &pending, push, &recs).unwrap();
                whole.extend(recs.into_iter().map(|(_, l)| l));
            }
            PendOp::Torn(k, r, cut) => {
                let key = landed(*k);
                let line = format!(
                    "{push}\t{}\t{}\t{}\t{}\n",
                    key.refname,
                    key.old,
                    key.new,
                    uniq(r, 0).line()
                );
                raw_append(&pending, &line.as_bytes()[..cut % line.len()]);
            }
            PendOp::Junk(b) => junk_line(&pending, b),
        }
    }
    let _ = notify::stale_pending(&pending, PUSH_SECS + 1);
    let all: Vec<Landed> = (0..3).map(landed).collect();
    let out = notify::confirm(&log, &pending, &all, PUSH_SECS + 1, &|_, _| false, None).unwrap();
    prop_assert_eq!(&out.lines, &whole);
    let text = notify::read(&log).unwrap();
    let logged: Vec<String> = notify::parse(&text)
        .into_iter()
        .filter_map(|e| match e {
            Entry::Error(_, r) => Some(r.line()),
            _ => None,
        })
        .collect();
    prop_assert_eq!(&logged, &whole);
    // A second confirm finds nothing: all whole entries left the file.
    let again = notify::confirm(&log, &pending, &all, PUSH_SECS + 1, &|_, _| true, None).unwrap();
    prop_assert!(again.lines.is_empty(), "{:?}", again);
    Ok(())
}

/// Arbitrary pending content, with arbitrary sweep answers: no panic, and
/// each line that lands is a clean record line.
fn pending_any(content: Vec<u8>, now: u64, on: bool) -> Result<(), TestCaseError> {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let pending = dir.path().join(notify::PENDING);
    fs::write(&pending, &content).unwrap();
    let _ = notify::stale_pending(&pending, now);
    let all: Vec<Landed> = (0..3).map(landed).collect();
    let out = notify::confirm(&log, &pending, &all, now, &|_, _| on, None).unwrap();
    for l in &out.lines {
        prop_assert!(!l.contains('\u{7f}'), "torn line lands: {l:?}");
    }
    Ok(())
}

// ------------------------------------------------------------ cap state

fn cap_number() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0),
        Just(1),
        Just(PUSH_SECS),
        Just(u64::MAX),
        Just(usize::MAX as u64),
        any::<u64>()
    ]
}

/// A cap state line that parses, with extreme numbers.
fn cap_line() -> impl Strategy<Value = String> {
    (
        prop::sample::select(&["same", "layer", "other"][..]),
        prop::sample::select(&["p", "q", ""][..]),
        layer_name(),
        prop::collection::vec(cap_number(), 5),
        notify_record(),
    )
        .prop_map(|(kind, pusher, layer, n, r)| {
            let r = notify::Record {
                layer: layer.clone(),
                ..r
            };
            format!(
                "{kind}\t{pusher}\t{layer}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                n[0],
                n[1],
                n[2],
                n[3],
                n[4],
                r.refused_line(&[])
            )
        })
}

fn cap_state() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        bytes(200),
        prop::collection::vec(cap_line(), 0..6).prop_map(|v| v.concat().into_bytes()),
    ]
}

fn refused_lines() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(notify_record(), 0..5)
        .prop_map(|v| v.iter().map(|r| r.refused_line(&[])).collect())
}

/// Arbitrary cap state: no panic, no counter overflow; each logged line
/// is an input line or a summary.
fn cap_any(
    state: Vec<u8>,
    lines: Vec<String>,
    window: u64,
    max: usize,
    pusher: String,
    now: u64,
) -> Result<(), TestCaseError> {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let st = dir.path().join(notify::CAP);
    fs::write(&st, &state).unwrap();
    let cap = Cap {
        window,
        max,
        pusher,
    };
    let wait = Duration::from_secs(2);
    notify::append_refused(&log, &st, &lines, &cap, now, wait).unwrap();
    notify::flush_cap(&log, &st, &cap, now.wrapping_add(window)).unwrap();
    let _ = notify::cap_layers(&st);
    let text = notify::read(&log).unwrap();
    for l in text.lines() {
        prop_assert!(
            lines.contains(&l.to_string()) || l.contains(" not logged from "),
            "unexpected log line {l:?}"
        );
    }
    Ok(())
}

/// The state that `append_refused` writes reads back: a second push of
/// the same refusals in the window logs nothing new, whatever the text
/// of the pusher and the fields. A bad state restarts the cap: the log
/// is then as with no state.
fn cap_round_trip(lines: Vec<String>, pusher: String, junk: Vec<u8>) -> Result<(), TestCaseError> {
    let cap = Cap {
        window: 600,
        max: 0,
        pusher,
    };
    let wait = Duration::from_secs(2);
    let run = |state: Option<&[u8]>| {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join(notify::LOG);
        let st = dir.path().join(notify::CAP);
        if let Some(s) = state {
            fs::write(&st, s).unwrap();
        }
        notify::append_refused(&log, &st, &lines, &cap, PUSH_SECS, wait).unwrap();
        let first = notify::read(&log).unwrap();
        notify::append_refused(&log, &st, &lines, &cap, PUSH_SECS + 1, wait).unwrap();
        (first, notify::read(&log).unwrap())
    };
    let (first, second) = run(None);
    prop_assert_eq!(&first, &second, "a repeat was logged");
    let mut junk = junk;
    junk.retain(|b| *b != b'\t');
    let (with_junk, _) = run(Some(&junk));
    prop_assert_eq!(&with_junk, &first, "a bad state did not restart the cap");
    Ok(())
}

// ------------------------------------------------------------ layer IDs

/// Directory names that need care: glob and gitignore characters,
/// spaces, a leading dash, non-ASCII. Never `/`, NUL, `.` or `..`.
const NAMES: &[&str] = &[
    "a",
    "b",
    "we*rd",
    "q[1]",
    "q1",
    "x?",
    "back\\slash",
    "!bang",
    "#hash",
    "sp ace",
    "trail ",
    "-dash",
    "--",
    "é",
    "日本",
    "a]b",
    "**",
    "*",
    "[",
    "\\",
    ".dot",
    "-",
    "😀",
];

fn component() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(NAMES).prop_map(str::to_string),
        1 => prop::collection::vec(chr(), 1..6).prop_map(|v| {
            let s: String = v.into_iter().filter(|c| *c != '/' && *c != '\0').collect();
            match s.as_str() {
                "" | "." | ".." | ".layer" | ".git" => "n".to_string(),
                _ => s,
            }
        }),
    ]
}

fn layer_id() -> impl Strategy<Value = String> {
    prop::collection::vec(component(), 1..4).prop_map(|v| v.join("/"))
}

fn has_newline(id: &str) -> bool {
    id.contains(['\n', '\r'])
}

/// Git's reading of a cone-mode directory pattern (`dir.c`,
/// `dup_and_filter_pattern`): a backslash escapes the next character.
fn git_unescape(p: &str) -> String {
    let mut out = String::new();
    let mut it = p.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            if let Some(n) = it.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// No glob character that Git reads as one, and no `**` (Git then
/// leaves cone mode).
fn literal_only(p: &str) -> bool {
    let mut it = p.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                if it.next().is_none() {
                    return false;
                }
            }
            '*' | '?' | '[' => return false,
            _ => {}
        }
    }
    !p.contains("**")
}

fn escape_round_trip(id: String) -> Result<(), TestCaseError> {
    let e = glob_escape(&id);
    prop_assert_eq!(git_unescape(&e), id.clone());
    prop_assert!(literal_only(&e), "{e:?}");
    let rule = sparse_rule(&id);
    let inner = rule.strip_prefix('/').and_then(|r| r.strip_suffix('/'));
    prop_assert_eq!(inner.map(git_unescape), Some(id));
    Ok(())
}

/// The recursive and parent directories of a cone-mode file, as Git
/// reads them.
fn parse_cone(file: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let lines: Vec<&str> = file.lines().collect();
    if lines == ["/*"] {
        return ([".".to_string()].into(), BTreeSet::new());
    }
    let (mut rec, mut par) = (BTreeSet::new(), BTreeSet::new());
    let mut parents_neg = BTreeSet::new();
    for l in &lines[2..] {
        if let Some(d) = l.strip_prefix("!/").and_then(|r| r.strip_suffix("/*/")) {
            parents_neg.insert(git_unescape(d));
        } else if let Some(d) = l.strip_prefix('/').and_then(|r| r.strip_suffix('/')) {
            rec.insert(git_unescape(d));
        }
    }
    for d in parents_neg {
        rec.remove(&d);
        par.insert(d);
    }
    par.insert(".".to_string());
    (rec, par)
}

/// The cone of a set of layers shows the own files of each layer in the
/// set; of a layer outside the set, only the direct files of a directory
/// above a layer of the set. The file that `Cone::file` writes, read as
/// Git reads it, gives the same directories.
fn cone_selects_right(ids: Vec<String>, pick: Vec<bool>) -> Result<(), TestCaseError> {
    let ids: BTreeSet<String> = ids.into_iter().filter(|i| !has_newline(i)).collect();
    let set: BTreeSet<String> = ids
        .iter()
        .zip(pick.iter().cycle())
        .filter(|(_, p)| **p)
        .map(|(i, _)| i.clone())
        .collect();
    // Each layer has a direct file and a file in a subdirectory.
    let mut files = BTreeSet::new();
    for id in &ids {
        files.insert(format!("{}LAYER.toml", prefix(id)));
        files.insert(format!("{}f", prefix(id)));
        files.insert(format!("{}sub dir/g", prefix(id)));
    }
    let subdirs = |d: &str| -> Result<Vec<String>> {
        let p = prefix(d);
        let mut out = BTreeSet::new();
        for f in &files {
            if let Some(rest) = f.strip_prefix(&p)
                && let Some((c, _)) = rest.split_once('/')
            {
                out.insert(c.to_string());
            }
        }
        Ok(out.into_iter().collect())
    };
    let cone = cone_for(&ids, &set, subdirs).unwrap();
    let owner = |f: &str| -> Option<String> {
        layer_candidates(f)
            .into_iter()
            .skip(1)
            .find(|d| ids.contains(d))
    };
    for f in &files {
        let parent = f.rsplit_once('/').map_or(".", |(p, _)| p);
        let o = owner(f);
        if o.as_ref().is_some_and(|o| set.contains(o)) {
            prop_assert!(cone.shows(f), "own file {f:?} of {o:?} not shown");
        } else if cone.shows(f) {
            let above = parent == "." || set.iter().any(|s| under(s, parent));
            prop_assert!(above, "file {f:?} of {o:?} shown; set {set:?}");
        }
    }
    let (rec, par) = parse_cone(&cone.file());
    prop_assert_eq!(&rec, &cone.recursive);
    if !cone.recursive.contains(".") {
        let mut want = cone.parents.clone();
        want.insert(".".into());
        prop_assert_eq!(&par, &want);
    }
    Ok(())
}

/// A layer ID with a newline is refused (E8); a `.layer` directory is no
/// layer; any other directory with a `LAYER.toml` is a layer.
fn ids_refused_as_spec(ids: Vec<String>, nl: Vec<usize>) -> Result<(), TestCaseError> {
    let mut ids = ids;
    let n = ids.len().max(1);
    for (k, i) in nl.iter().enumerate() {
        if let Some(id) = ids.get_mut(*i % n) {
            let at = id
                .char_indices()
                .nth(id.chars().count() / 2)
                .map_or(id.len(), |(b, _)| b);
            id.insert(at, if k % 2 == 0 { '\n' } else { '\r' });
        }
    }
    ids.push("a/.layer/tree/b".into());
    let files: Vec<(String, Vec<u8>)> = ids
        .iter()
        .map(|i| (format!("{i}/LAYER.toml"), Vec::new()))
        .collect();
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, c)| (p.as_str(), &c[..])).collect();
    let repo = Files::new(&refs).repo();
    for id in &ids {
        let file = format!("{id}/LAYER.toml");
        let reserved = id.split('/').any(|c| c == ".layer");
        prop_assert_eq!(repo.layers.contains_key(id), !reserved);
        prop_assert_eq!(layer_file_id(&file).is_some(), !reserved);
        let e8 = repo
            .diags
            .iter()
            .any(|d| d.code == "E8" && d.layer == *id && d.msg.contains("newline"));
        prop_assert_eq!(e8, !reserved && has_newline(id), "{:?}", id);
    }
    // The layer index refuses the same IDs.
    let index_files: BTreeMap<String, String> =
        files.iter().map(|(p, _)| (p.clone(), "v".into())).collect();
    let newline = ids
        .iter()
        .any(|i| has_newline(i) && !i.contains("/.layer/"));
    prop_assert_eq!(LayerIndex::new("t".into(), index_files).is_err(), newline);
    // A set of IDs with no newline round-trips through its view ID.
    let ok: BTreeSet<String> = ids.into_iter().filter(|i| !has_newline(i)).collect();
    if ok.len() != 1 {
        let back: BTreeSet<String> = entered_of(&entered_id(&ok)).unwrap().into_iter().collect();
        prop_assert_eq!(back, ok);
    }
    Ok(())
}

// ------------------------------------------------------------ layer index

/// A tree ID or a value: no space, no newline.
fn token() -> impl Strategy<Value = String> {
    prop::collection::vec(chr(), 0..8).prop_map(|v| {
        v.into_iter()
            .filter(|c| !matches!(c, ' ' | '\n' | '\r'))
            .collect()
    })
}

fn index_round_trip(
    tree: String,
    ids: Vec<(String, String)>,
    cut: usize,
) -> Result<(), TestCaseError> {
    let files: BTreeMap<String, String> = ids
        .into_iter()
        .filter(|(i, _)| !has_newline(i))
        .map(|(i, v)| (format!("{i}/LAYER.toml"), v))
        .collect();
    let index = LayerIndex::new(tree, files.clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layer-index");
    index.write(&path).unwrap();
    let back = LayerIndex::read(&path);
    prop_assert_eq!(back.as_ref(), Some(&index));
    let want: BTreeSet<String> = files.keys().filter_map(|p| layer_file_id(p)).collect();
    prop_assert_eq!(index.ids(), want);
    // A cut file: no index (so a full walk), or one with fewer layers
    // only where the cut is at a line end.
    let data = fs::read(&path).unwrap();
    let cut = cut % (data.len() + 1);
    fs::write(&path, &data[..cut]).unwrap();
    if let Some(i) = LayerIndex::read(&path) {
        let at_line_end = cut > 0 && data[cut - 1] == b'\n';
        prop_assert!(at_line_end, "cut at {cut} read as {i:?}");
        prop_assert_eq!(&i.tree, &index.tree);
        for (p, v) in &i.files {
            prop_assert_eq!(index.files.get(p), Some(v));
        }
    }
    Ok(())
}

fn index_any(content: Vec<u8>) -> Result<(), TestCaseError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layer-index");
    fs::write(&path, &content).unwrap();
    if let Some(i) = LayerIndex::read(&path) {
        let _ = i.ids();
        for p in i.files.keys() {
            prop_assert!(layer_file_id(p).is_some(), "bad path kept: {p:?}");
        }
    }
    Ok(())
}

// ------------------------------------------------------------ name lists

/// The separators of `name_set`: a comma or ASCII whitespace.
fn is_sep(c: char) -> bool {
    c == ',' || c.is_ascii_whitespace()
}

const SEPS: &[&str] = &[",", " ", ", ", ",,", "  ", " , ", "\t", "\n", "\r\n", ",\n"];

fn name() -> impl Strategy<Value = String> {
    prop::collection::vec(chr(), 1..6).prop_map(|v| {
        let s: String = v.into_iter().filter(|c| !is_sep(*c)).collect();
        if s.is_empty() { "n".into() } else { s }
    })
}

fn names_any(list: String) -> Result<(), TestCaseError> {
    let set = name_set(&list);
    for n in &set {
        prop_assert!(!n.is_empty() && !n.contains(is_sep), "{n:?}");
        prop_assert!(list.contains(n.as_str()));
    }
    Ok(())
}

fn names_round_trip(
    names: Vec<String>,
    seps: Vec<usize>,
    lead: usize,
    trail: usize,
) -> Result<(), TestCaseError> {
    let mut list = SEPS[lead % SEPS.len()].repeat(lead % 2);
    for (i, n) in names.iter().enumerate() {
        if i > 0 {
            list.push_str(SEPS[seps.get(i).copied().unwrap_or(0) % SEPS.len()]);
        }
        list.push_str(n);
    }
    list.push_str(&SEPS[trail % SEPS.len()].repeat(trail % 2));
    let want: BTreeSet<String> = names.into_iter().collect();
    prop_assert_eq!(name_set(&list), want, "{:?}", list);
    Ok(())
}

/// A principal reads a secret layer only through an entry of each
/// `readers` list that is one of their names. An entry that is empty or
/// holds a separator matches nobody (fail closed).
fn readers_fail_closed(readers: Vec<Vec<String>>, env: String) -> Result<(), TestCaseError> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut dir = String::new();
    for (i, list) in readers.iter().enumerate() {
        dir = if i == 0 {
            "l0".into()
        } else {
            format!("{dir}/l{i}")
        };
        let mut t = toml::Table::new();
        t.insert("readers".into(), list.clone().into());
        files.push((
            format!("{dir}/LAYER.toml"),
            toml::to_string(&t).unwrap().into_bytes(),
        ));
    }
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, c)| (p.as_str(), &c[..])).collect();
    let repo = Files::new(&refs).repo();
    let names = name_set(&env);
    let tokens: BTreeSet<&str> = env.split(is_sep).filter(|s| !s.is_empty()).collect();
    let meets = readers
        .iter()
        .filter(|l| !l.is_empty())
        .all(|l| l.iter().any(|r| tokens.contains(r.as_str())));
    prop_assert_eq!(repo.can_read(&dir, &names), meets);
    for l in readers.iter().flatten() {
        if l.is_empty() || l.contains(is_sep) {
            prop_assert!(!names.contains(l));
        }
    }
    Ok(())
}

// ------------------------------------------------------------ properties

proptest! {
    #![proptest_config(config(256))]

    #[test]
    fn prop_layer_toml_any_bytes(content in bytes(300)) {
        layer_toml_any_bytes(content)?;
    }

    #[test]
    fn prop_layer_toml_toml_like(content in toml_like()) {
        layer_toml_any_bytes(content.into_bytes())?;
    }

    #[test]
    fn prop_layer_toml_round_trip(values in field_values()) {
        let text = layer_toml_text(&values);
        let parsed = LayerToml::parse(text.as_bytes());
        prop_assert!(parsed.is_ok(), "{:?}: {:?}", text, parsed.err());
        let want: Vec<Vec<String>> = values.into_iter().map(Option::unwrap_or_default).collect();
        prop_assert_eq!(layer_fields(&parsed.unwrap()), want);
    }

    #[test]
    fn prop_layer_toml_malformed_is_e8(values in field_values(), how in 0usize..7, f in 0usize..7) {
        let content = break_layer_toml(&layer_toml_text(&values), how, FIELDS[f]);
        prop_assert!(LayerToml::parse(&content).is_err(), "{:?}", String::from_utf8_lossy(&content));
        let mut files = Files::new(&[("LAYER.toml", b""), ("x/LAYER.toml", &content)]);
        let repo = files.repo();
        prop_assert!(e8_at(&repo, "x/LAYER.toml"), "{:?}", repo.diags);
        // A bad config is the default config (no include), and nobody
        // reads the layer (spec §2 rule 9).
        prop_assert!(repo.layers["x"].cfg.include.is_empty());
        prop_assert!(repo.layers["x"].bad);
        let all: BTreeSet<String> = values.iter().flatten().flatten().cloned().collect();
        prop_assert!(!repo.can_read("x", &all));
        prop_assert!(repo.is_secret("x"));
    }

    #[test]
    fn prop_contrib_any_bytes(content in bytes(300)) {
        contrib_any(content)?;
    }

    #[test]
    fn prop_contrib_toml_like(content in prop::collection::vec(
        prop::sample::select(&[
            "[[override]]", "[[whiteout]]", "[override]", "path", "from", "base", " = ", "\"p\"",
            "\"b\"", "\n", "1", "[", "]", "{", "}", ",", "'", "\"", "#", "extra", "é",
        ][..]),
        0..40,
    )) {
        contrib_any(content.concat().into_bytes())?;
    }

    #[test]
    fn prop_contrib_round_trip(c in contrib()) {
        let text = toml::to_string(&c).unwrap();
        let back: Result<ContribToml, _> = toml::from_str(&text);
        prop_assert!(back.is_ok(), "{:?}: {:?}", text, back.err());
        let back = back.unwrap();
        prop_assert_eq!(&back.overrides, &c.overrides);
        prop_assert_eq!(&back.whiteouts, &c.whiteouts);
        contrib_any(text.into_bytes())?;
    }

    #[test]
    fn prop_contrib_malformed_is_e8(c in contrib(), how in 0usize..7) {
        let content = break_contrib(&toml::to_string(&c).unwrap(), how);
        let file = "a/.layer/contrib.toml";
        let mut f = Files::new(&[
            ("LAYER.toml", b""),
            ("a/LAYER.toml", b"include = [\".\"]\n"),
            (file, &content),
        ]);
        let repo = f.repo();
        prop_assert!(e8_at(&repo, file), "{:?}", repo.diags);
    }

    /// Spec §4.1: a path with two or more different records is E8 at the
    /// path; equal records count as one, so a file written twice gives
    /// the same check and view as the file once.
    #[test]
    fn prop_contrib_duplicates(c in crowded_contrib()) {
        let mut distinct: BTreeMap<&str, BTreeSet<(bool, &Record)>> = BTreeMap::new();
        for r in &c.overrides {
            distinct.entry(&r.path).or_default().insert((true, r));
        }
        for r in &c.whiteouts {
            distinct.entry(&r.path).or_default().insert((false, r));
        }
        let want: BTreeSet<&str> =
            distinct.iter().filter(|(_, s)| s.len() > 1).map(|(p, _)| *p).collect();
        let text = toml::to_string(&c).unwrap();
        let once = contrib_repo(&text);
        let got: BTreeSet<&str> = once
            .diags
            .iter()
            .filter(|d| d.code == "E8" && d.msg.contains("records for one path"))
            .map(|d| d.path.as_str())
            .collect();
        prop_assert_eq!(&got, &want, "{}", text);
        for p in &want {
            for c in once.layers["a"].contribs.iter().filter(|c| c.target == *p) {
                prop_assert!(c.record.is_none() && !c.stale, "{:?}", c);
            }
        }
        let twice = contrib_repo(&format!("{text}{text}"));
        prop_assert_eq!(twice.check(), once.check());
        prop_assert_eq!(
            twice.view("a", &mut Vec::new()),
            once.view("a", &mut Vec::new())
        );
    }

    #[test]
    fn prop_notify_parse_any(content in bytes(400), t in text(200)) {
        for text in [String::from_utf8_lossy(&content).into_owned(), t] {
            let n = text.lines().count();
            for e in notify::parse(&text) {
                match e {
                    Entry::Error(id, _) | Entry::Refused(id, _, _) => prop_assert!(id >= 1 && id <= n),
                    Entry::Ack { .. } => {}
                }
            }
            let entries = notify::parse(&text);
            for l in notify::listed(&entries, false) {
                let _ = notify::list_line(&l, |x: &str| x.len().is_multiple_of(2));
            }
        }
    }

    #[test]
    fn prop_notify_record_round_trip(
        r in notify_record(),
        also in prop::option::of(prop::collection::vec(text(6), 0..3)),
        layer in text(6),
    ) {
        let r = notify::Record { layer, ..r };
        let clean = |s: &str| -> String {
            s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
        };
        let want = notify::Record {
            time: clean(&r.time),
            refname: clean(&r.refname),
            commit: clean(&r.commit),
            code: clean(&r.code),
            layer: clean(&r.layer),
            path: clean(&r.path),
            owners: clean(&r.owners),
            msg: clean(&r.msg),
        };
        let line = line_of(&r, &also);
        prop_assert!(is_clean(&line));
        let got = notify::parse(&format!("{line}\n"));
        let want = match &also {
            None => Entry::Error(1, want),
            Some(a) => Entry::Refused(1, want, a.iter().map(|x| clean(x)).collect()),
        };
        prop_assert_eq!(got, vec![want]);
        let ack = notify::ack_line(&r.time, &r.layer, 7);
        prop_assert_eq!(
            notify::parse(&format!("{ack}\n")),
            vec![Entry::Ack { layer: clean(&r.layer), upto: 7 }]
        );
    }

    #[test]
    fn prop_notify_names_redacted(
        ops in prop::collection::vec(log_op(), 0..8),
        readable in prop::collection::btree_set(layer_name(), 0..LAYERS.len()),
    ) {
        log_visibility(ops, readable)?;
    }

    #[test]
    fn prop_pending_no_loss(ops in prop::collection::vec(pend_op(), 0..8)) {
        pending_no_loss(ops)?;
    }

    #[test]
    fn prop_pending_any(content in bytes(300), now in cap_number(), on in any::<bool>()) {
        pending_any(content, now, on)?;
    }

    #[test]
    fn prop_cap_any(
        state in cap_state(),
        lines in refused_lines(),
        window in cap_number(),
        max in prop_oneof![Just(0usize), Just(1usize), Just(usize::MAX)],
        pusher in prop::sample::select(&["p", "q", ""][..]),
        now in cap_number(),
    ) {
        cap_any(state, lines, window, max, pusher.to_string(), now)?;
    }

    #[test]
    fn prop_cap_round_trip(lines in refused_lines(), pusher in text(8), junk in bytes(100)) {
        cap_round_trip(lines, pusher, junk)?;
    }

    #[test]
    fn prop_escape_round_trip(id in layer_id()) {
        escape_round_trip(id)?;
    }

    #[test]
    fn prop_cone_selects_right(
        ids in prop::collection::vec(layer_id(), 0..6),
        root in any::<bool>(),
        pick in prop::collection::vec(any::<bool>(), 1..8),
    ) {
        let mut ids = ids;
        if root {
            ids.push(".".into());
        }
        // A prefix of each ID is often a layer too: nesting.
        let more: Vec<String> = ids
            .iter()
            .filter_map(|i| i.rsplit_once('/').map(|(p, _)| p.to_string()))
            .collect();
        ids.extend(more.into_iter().step_by(2));
        cone_selects_right(ids, pick)?;
    }

    #[test]
    fn prop_ids_refused_as_spec(
        ids in prop::collection::vec(layer_id(), 0..6),
        nl in prop::collection::vec(0usize..6, 0..3),
    ) {
        ids_refused_as_spec(ids, nl)?;
    }

    #[test]
    fn prop_index_round_trip(
        tree in token(),
        ids in prop::collection::vec((layer_id(), token()), 0..6),
        cut in any::<usize>(),
    ) {
        index_round_trip(tree, ids, cut)?;
    }

    #[test]
    fn prop_index_any(content in prop_oneof![
        bytes(200),
        prop::collection::vec(text(20), 0..6).prop_map(|v| format!("tree t\n{}", v.join("\n")).into_bytes()),
    ]) {
        index_any(content)?;
    }

    #[test]
    fn prop_names_any(list in text(40)) {
        names_any(list)?;
    }

    #[test]
    fn prop_names_round_trip(
        names in prop::collection::vec(name(), 0..5),
        seps in prop::collection::vec(0usize..SEPS.len(), 0..5),
        lead in 0usize..12,
        trail in 0usize..12,
    ) {
        names_round_trip(names, seps, lead, trail)?;
    }

    #[test]
    fn prop_readers_fail_closed(
        readers in prop::collection::vec(prop::collection::vec(prop_oneof![
            3 => prop::sample::select(&["a", "b", "c", "", "a b", "a,b", " a", "a\t"][..]).prop_map(str::to_string),
            1 => text(4),
        ], 0..3), 1..4),
        env in prop_oneof![
            prop::sample::select(&["", "a", "a,b", "a b", " a ,, b ", "a\tb", "c,a b", ",", "a\n"][..]).prop_map(str::to_string),
            text(12),
        ],
    ) {
        readers_fail_closed(readers, env)?;
    }
}

// ------------------------------------------------------------ regressions

fn refused(layer: &str, msg: &str) -> notify::Record {
    notify::Record {
        time: "t".into(),
        refname: "refs/heads/main".into(),
        commit: "c".into(),
        code: "E1".into(),
        layer: layer.into(),
        path: "p".into(),
        owners: "o".into(),
        msg: msg.into(),
    }
}

fn shown(log: &Path, readable: &[&str]) -> Vec<String> {
    let text = notify::read(log).unwrap();
    let entries = notify::parse(&text);
    notify::listed(&entries, true)
        .iter()
        .filter_map(|l| notify::list_line(l, |x: &str| readable.contains(&x)))
        .collect()
}

/// A refusal cut inside its last `also` layer (`abc` to `ab`) named
/// another layer: a reader of `a` and `ab` saw the full text. Cut inside
/// the message, it lost all its `also` layers.
#[test]
fn a_torn_refusal_shows_to_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let line = format!(
        "{}\n",
        refused("a", "secret text").refused_line(&["abc".into()])
    );
    for cut in [line.len() - 2, line.find("secret").unwrap() + 3] {
        fs::write(&log, &line.as_bytes()[..cut]).unwrap();
        assert!(shown(&log, &["a", "ab"]).is_empty(), "cut {cut}");
        // The next append ends the torn line: it stays hidden, and the
        // new record is whole.
        notify::append(&log, &[refused("a", "next").line()]).unwrap();
        let got = shown(&log, &["a", "ab"]);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("2\t") && got[0].ends_with("\tnext"),
            "{got:?}"
        );
    }
}

/// A torn write that cut a UTF-8 character made every `notify list` fail.
#[test]
fn a_cut_character_does_not_block_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let line = format!("{}\n", refused("a", "é").line());
    let cut = line.find('é').unwrap() + 1;
    fs::write(&log, &line.as_bytes()[..cut]).unwrap();
    notify::append(&log, &[refused("a", "ok").line()]).unwrap();
    let got = shown(&log, &["a"]);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].ends_with("\tok"));
}

/// A torn pending entry (its hook failed) landed in the log, and the next
/// whole entry merged with it and was lost.
#[test]
fn a_torn_pending_entry_loses_no_other_entry() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let pending = dir.path().join(notify::PENDING);
    let push = u128::from(PUSH_SECS) * 1_000_000_000;
    let key = landed(0);
    let torn = format!(
        "{push}\t{}\t{}\t{}\t{}",
        key.refname,
        key.old,
        key.new,
        refused("a", "torn").line()
    );
    fs::write(&pending, &torn).unwrap();
    let whole = refused("a", "whole").line();
    notify::add_pending(&log, &pending, push, &[(key.clone(), whole.clone())]).unwrap();
    let out = notify::confirm(&log, &pending, &[key], PUSH_SECS + 1, &|_, _| false, None).unwrap();
    assert_eq!(out.lines, [whole]);
}

/// A torn copy of a record in the log counted as logged, so `confirm`
/// dropped the pending entry as a duplicate.
#[test]
fn a_torn_log_copy_does_not_drop_the_pending_entry() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let pending = dir.path().join(notify::PENDING);
    let line = refused("a", "a long message").line();
    fs::write(&log, &line.as_bytes()[..line.len() - 3]).unwrap();
    let push = u128::from(PUSH_SECS) * 1_000_000_000;
    notify::add_pending(&log, &pending, push, &[(landed(0), line.clone())]).unwrap();
    let out = notify::confirm(
        &log,
        &pending,
        &[landed(0)],
        PUSH_SECS + 1,
        &|_, _| false,
        None,
    )
    .unwrap();
    assert_eq!(out.lines, [line]);
    assert_eq!(shown(&log, &["a"]).len(), 1);
}

/// Counters near the maximum in a bad cap state overflowed (a panic in a
/// debug build).
#[test]
fn a_cap_state_with_huge_counters_does_not_overflow() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join(notify::LOG);
    let st = dir.path().join(notify::CAP);
    let line = refused("a", "m").refused_line(&[]);
    let big = u64::MAX;
    let state: String = ["p", "q"]
        .map(|p| format!("layer\t{p}\ta\t{PUSH_SECS}\t{big}\t{big}\t0\t0\t{line}\n"))
        .concat();
    fs::write(&st, state).unwrap();
    for max in [0, 5] {
        let cap = Cap {
            window: 600,
            max,
            pusher: "p".into(),
        };
        let wait = Duration::from_secs(2);
        notify::append_refused(
            &log,
            &st,
            std::slice::from_ref(&line),
            &cap,
            PUSH_SECS,
            wait,
        )
        .unwrap();
    }
    assert_eq!(notify::cap_layers(&st).len(), 1);
}

/// A layer index cut in a line, or with a line that is not a layer,
/// was read as an index: a layer was missing until a full walk.
#[test]
fn a_bad_layer_index_is_no_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layer-index");
    for text in [
        "tree t\nv a/LAYER.toml\nv b/LAY",
        "tree t\nv a/LAYER.toml\nv b/LAYER.toml",
        "tree t\nv \n",
        "tree t\nno-space\n",
    ] {
        fs::write(&path, text).unwrap();
        assert_eq!(LayerIndex::read(&path), None, "{text:?}");
    }
    fs::write(&path, "tree t\nv a/LAYER.toml\n").unwrap();
    assert!(LayerIndex::read(&path).is_some());
}

/// A list from a file: a newline or a tab separates names.
#[test]
fn names_split_on_whitespace() {
    let want: BTreeSet<String> = ["@a", "@b", "@c"].map(String::from).into();
    assert_eq!(name_set("@a\n@b\t@c\n"), want);
    assert_eq!(name_set(" @a, @b ,@c "), want);
    assert!(name_set(" \t\n,").is_empty());
}
