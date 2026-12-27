//! TCP proxy that counts bytes, for the jj-server spike (docs/jj-vfs-eval.md
//! §6): put it between jj-layer and jj-server to see how many bytes a
//! command downloads. Binds 127.0.0.1 only.
//!
//! The totals since start go to <stats file> as `<up> <down> <connections>`
//! (bytes client -> server, bytes server -> client), every 100 ms.
//!
//! With <dump file>, the bytes client -> server are also appended there: the
//! gRPC requests are plain protobuf over h2c, so the path hints of
//! `ReadTree` and `ReadFile` can be read from it.
//!
//! Usage: cargo run --manifest-path crates/jj-layer-server/Cargo.toml
//! --example count-proxy -- <listen port> <upstream port> <stats file>
//! [<dump file>]

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct Stats {
    up: AtomicU64,
    down: AtomicU64,
    conns: AtomicU64,
    file: PathBuf,
    dump: Option<Mutex<File>>,
}

impl Stats {
    fn save(&self) {
        let line = format!(
            "{} {} {}\n",
            self.up.load(Ordering::SeqCst),
            self.down.load(Ordering::SeqCst),
            self.conns.load(Ordering::SeqCst)
        );
        let tmp = self.file.with_extension("tmp");
        if std::fs::write(&tmp, line).is_ok() {
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (listen, upstream, file, dump) = match args.as_slice() {
        [_, l, u, f] => (l, u, f, None),
        [_, l, u, f, d] => (l, u, f, Some(d)),
        _ => {
            eprintln!(
                "usage: count-proxy <listen port> <upstream port> <stats file> [<dump file>]"
            );
            std::process::exit(2);
        }
    };
    let dump = dump.map(File::create).transpose()?.map(Mutex::new);
    let listener = TcpListener::bind(format!("127.0.0.1:{listen}"))?;
    let upstream = format!("127.0.0.1:{upstream}");
    let stats = Arc::new(Stats {
        up: AtomicU64::new(0),
        down: AtomicU64::new(0),
        conns: AtomicU64::new(0),
        file: PathBuf::from(file),
        dump,
    });
    let saver = stats.clone();
    std::thread::spawn(move || {
        loop {
            saver.save();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    for client in listener.incoming() {
        let client = client?;
        let server = TcpStream::connect(&upstream)?;
        stats.conns.fetch_add(1, Ordering::SeqCst);
        for (from, to, up) in [
            (client.try_clone()?, server.try_clone()?, true),
            (server, client, false),
        ] {
            let stats = stats.clone();
            std::thread::spawn(move || pump(from, to, up, &stats));
        }
    }
    Ok(())
}

fn pump(mut from: TcpStream, mut to: TcpStream, up: bool, stats: &Stats) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if to.write_all(&buf[..n]).is_err() {
            break;
        }
        if up && let Some(dump) = &stats.dump {
            let _ = dump.lock().unwrap().write_all(&buf[..n]);
        }
        let counter = if up { &stats.up } else { &stats.down };
        counter.fetch_add(n as u64, Ordering::SeqCst);
    }
    let _ = to.shutdown(Shutdown::Write);
}
