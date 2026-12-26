//! Test gate in front of josh-proxy (docs/secret-layers.md §2.1, §7.3).
//! Binds 127.0.0.1 only. It forwards a Git smart-HTTP request only when
//! its repo path is byte-equal to a line of the principal's allowlist
//! (`layer acl <names> --url /<repo>.git`). All other requests get 403:
//! the full repo, other filters, `/~/` (GraphQL, UI), dumb HTTP.
//!
//! Principal: the user of HTTP Basic auth, else the `X-Layer-User`
//! header. No password check: a test tool, not real auth. Allowlist:
//! `<acl dir>/<principal>.txt`. The gate drops the client's credentials
//! and calls josh-proxy without them (the service credential of a real
//! setup). Each decision goes to stderr (the audit log).
//!
//! With `--check-wants`, a fetch may only `want` an object ID that the ref
//! advertisement of the same filter URL shows (a tip). josh-proxy serves
//! any object of its store otherwise (docs/secret-layers.md, prototype
//! results, G6). A gzip request body and `want-ref` are refused.
//!
//! Usage: cargo run --example josh-gate -- <port> <josh-proxy port> <acl dir> [--check-wants]

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

#[derive(Clone)]
struct Config {
    acl: PathBuf,
    upstream: String,
    check_wants: bool,
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (port, upstream, acl, check_wants) = match args.as_slice() {
        [_, p, u, a] => (p, u, a, false),
        [_, p, u, a, f] if f == "--check-wants" => (p, u, a, true),
        _ => {
            eprintln!("usage: josh-gate <port> <josh-proxy port> <acl dir> [--check-wants]");
            std::process::exit(2);
        }
    };
    let cfg = Config {
        acl: std::fs::canonicalize(acl)?,
        upstream: format!("127.0.0.1:{upstream}"),
        check_wants,
    };
    let listener = TcpListener::bind(format!("127.0.0.1:{port}"))?;
    eprintln!(
        "josh-gate: 127.0.0.1:{port} -> {}, acl {}, check wants: {check_wants}",
        cfg.upstream,
        cfg.acl.display()
    );
    for stream in listener.incoming() {
        let cfg = cfg.clone();
        let stream = stream?;
        std::thread::spawn(move || {
            if let Err(e) = serve(stream, &cfg) {
                eprintln!("josh-gate: {e}");
            }
        });
    }
    Ok(())
}

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Read one HTTP message. A response (`to_eof`) without a length runs to
/// the end of the stream; its start line fills `method` and `target`.
fn read_request(reader: &mut impl BufRead, to_eof: bool) -> io::Result<Option<Request>> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let mut req = Request {
        method: method.to_string(),
        target: target.to_string(),
        headers,
        body: Vec::new(),
    };
    if req
        .header("transfer-encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size)?;
            let size = usize::from_str_radix(size.trim().split(';').next().unwrap_or(""), 16)
                .map_err(io::Error::other)?;
            let mut chunk = vec![0; size + 2];
            reader.read_exact(&mut chunk)?;
            if size == 0 {
                break;
            }
            req.body.extend_from_slice(&chunk[..size]);
        }
    } else if let Some(n) = req.header("content-length") {
        req.body.resize(n.parse().map_err(io::Error::other)?, 0);
        reader.read_exact(&mut req.body)?;
    } else if to_eof {
        reader.read_to_end(&mut req.body)?;
    }
    Ok(Some(req))
}

fn serve(stream: TcpStream, cfg: &Config) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let Some(req) = read_request(&mut reader, false)? else {
        return Ok(());
    };
    let mut client = stream;
    let Some(user) = principal(&req) else {
        eprintln!("josh-gate: - {} {} -> 401", req.method, req.target);
        return reply(
            &mut client,
            "401 Unauthorized",
            "WWW-Authenticate: Basic realm=\"layer\"\r\n",
        );
    };
    let allowed = allowlist(&cfg.acl, &user);
    let mut verdict = check(&req, &allowed);
    if verdict.is_ok() && cfg.check_wants {
        verdict = check_wants(&req, &cfg.upstream)?;
    }
    match verdict {
        Err(why) => {
            eprintln!(
                "josh-gate: {user} {} {} -> 403 ({why})",
                req.method, req.target
            );
            reply(&mut client, "403 Forbidden", "")
        }
        Ok(()) => {
            eprintln!("josh-gate: {user} {} {} -> forward", req.method, req.target);
            forward(&req, &cfg.upstream, &mut client)
        }
    }
}

/// A fetch wants only tips of the ref advertisement of its own URL.
fn check_wants(req: &Request, upstream: &str) -> io::Result<Result<(), &'static str>> {
    let Some(repo) = req.target.strip_suffix("/git-upload-pack") else {
        return Ok(Ok(()));
    };
    if req.header("content-encoding").is_some() {
        return Ok(Err("encoded request body: wants cannot be checked"));
    }
    let mut wants = Vec::new();
    for line in pkt_lines(&req.body).ok_or_else(|| io::Error::other("bad pkt-line"))? {
        let line = String::from_utf8_lossy(line);
        if line.starts_with("want-ref ") {
            return Ok(Err("want-ref"));
        }
        if let Some(rest) = line.strip_prefix("want ") {
            wants.push(rest.split_whitespace().next().unwrap_or("").to_string());
        }
    }
    let ads = Request {
        method: "GET".into(),
        target: format!("{repo}/info/refs?service=git-upload-pack"),
        headers: Vec::new(),
        body: Vec::new(),
    };
    let mut out = Vec::new();
    forward(&ads, upstream, &mut out)?;
    let resp = read_request(&mut out.as_slice(), true)?.ok_or_else(|| io::Error::other("empty"))?;
    let tips: BTreeSet<String> = pkt_lines(&resp.body)
        .ok_or_else(|| io::Error::other("bad advertisement"))?
        .iter()
        .filter_map(|l| {
            String::from_utf8_lossy(l)
                .split(' ')
                .next()
                .map(str::to_string)
        })
        .collect();
    if wants.iter().all(|w| tips.contains(w)) {
        Ok(Ok(()))
    } else {
        Ok(Err("want of an object that is not an advertised tip"))
    }
}

/// The data lines of a pkt-line stream (flush, delimiter and end packets
/// are skipped).
fn pkt_lines(mut b: &[u8]) -> Option<Vec<&[u8]>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let n = usize::from_str_radix(std::str::from_utf8(b.get(..4)?).ok()?, 16).ok()?;
        if n < 4 {
            b = &b[4..];
            continue;
        }
        out.push(b.get(4..n)?.trim_ascii_end());
        b = &b[n..];
    }
    Some(out)
}

/// The user of Basic auth, else the `X-Layer-User` header. Only plain
/// names: no path separator, no leading dot.
fn principal(req: &Request) -> Option<String> {
    let user = match req.header("authorization") {
        Some(auth) => {
            let (scheme, b64) = auth.split_once(' ')?;
            if !scheme.eq_ignore_ascii_case("basic") {
                return None;
            }
            let plain = String::from_utf8(base64_decode(b64.trim())?).ok()?;
            plain
                .split_once(':')
                .map_or(plain.clone(), |(u, _)| u.to_string())
        }
        None => req.header("x-layer-user")?.to_string(),
    };
    let ok = !user.is_empty()
        && !user.starts_with('.')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@-".contains(&b));
    ok.then_some(user)
}

/// The exact repo paths the user may use. No file: none.
fn allowlist(acl: &Path, user: &str) -> Vec<String> {
    let file: PathBuf = acl.join(format!("{user}.txt"));
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Accept only the smart-HTTP endpoints of an allowlisted repo path.
fn check(req: &Request, allowed: &[String]) -> Result<(), &'static str> {
    let (path, query) = req.target.split_once('?').unwrap_or((&req.target, ""));
    let path = percent_decode(path).ok_or("bad percent encoding")?;
    // One decode only: a `%` left after it would mean another decode later.
    if path.contains('%') {
        return Err("encoded percent sign");
    }
    let (repo, endpoint) = ["/info/refs", "/git-upload-pack", "/git-receive-pack"]
        .iter()
        .find_map(|e| path.strip_suffix(e).map(|r| (r, *e)))
        .ok_or("not a smart-HTTP endpoint")?;
    let ok_call = match (req.method.as_str(), endpoint) {
        ("GET", "/info/refs") => {
            query == "service=git-upload-pack" || query == "service=git-receive-pack"
        }
        ("POST", "/git-upload-pack" | "/git-receive-pack") => query.is_empty(),
        _ => false,
    };
    if !ok_call {
        return Err("method or query not allowed");
    }
    if !allowed.iter().any(|a| a == repo) {
        return Err("repo path not in the allowlist");
    }
    Ok(())
}

/// Send the request to josh-proxy without the client's credentials and
/// copy the answer back as it is.
fn forward(req: &Request, upstream: &str, client: &mut impl Write) -> io::Result<()> {
    let mut up = TcpStream::connect(upstream)?;
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {upstream}\r\n",
        req.method, req.target
    );
    const DROP: [&str; 8] = [
        "host",
        "authorization",
        "x-layer-user",
        "connection",
        "content-length",
        "transfer-encoding",
        "expect",
        "proxy-authorization",
    ];
    for (k, v) in &req.headers {
        if !DROP.iter().any(|d| k.eq_ignore_ascii_case(d)) {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    if req.method == "POST" {
        head.push_str(&format!("Content-Length: {}\r\n", req.body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    up.write_all(head.as_bytes())?;
    up.write_all(&req.body)?;
    up.flush()?;
    io::copy(&mut up, client)?;
    client.flush()
}

fn reply(stream: &mut TcpStream, status: &str, extra: &str) -> io::Result<()> {
    let body = format!("{status}\n");
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{extra}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let s = s.trim_end_matches('=');
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        acc = (acc << 6) | u32::from(val(c)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}
