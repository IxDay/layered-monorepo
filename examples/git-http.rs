//! Minimal Git smart-HTTP server for local tests: one `git http-backend`
//! (CGI) run per request. Binds 127.0.0.1 only. No auth: every push is
//! accepted as user `local`. The server's environment reaches the hooks.
//!
//! With `--auth <file>` (audience mirrors, docs/secret-layers.md §8): each
//! line `<user> <repo path>` (for example `alice /public.git`) lets the
//! Basic-auth user use that repo. No user: 401. Another repo, or `%` or
//! `..` in the path: 403. `REMOTE_USER` is the user. No password check: a
//! test tool, not real auth.
//!
//! Usage: cargo run --example git-http -- <project root> <port> [--auth <file>]

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (root, port, auth) = match args.as_slice() {
        [_, r, p] => (r, p, None),
        [_, r, p, f, a] if f == "--auth" => (r, p, Some(std::fs::canonicalize(a)?)),
        _ => {
            eprintln!("usage: git-http <project root> <port> [--auth <file>]");
            std::process::exit(2);
        }
    };
    let root = std::fs::canonicalize(root)?;
    let listener = TcpListener::bind(format!("127.0.0.1:{port}"))?;
    eprintln!("git-http: {} on 127.0.0.1:{port}", root.display());
    for stream in listener.incoming() {
        let (root, auth) = (root.clone(), auth.clone());
        let stream = stream?;
        std::thread::spawn(move || {
            if let Err(e) = serve(stream, &root, auth.as_deref()) {
                eprintln!("git-http: {e}");
            }
        });
    }
    Ok(())
}

/// The user that may use `path`, or the HTTP status of the refusal.
fn authorize(auth: &Path, headers: &[(String, String)], path: &str) -> Result<String, String> {
    let basic = headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .and_then(|(_, v)| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
        .and_then(|(_, b64)| base64_decode(b64.trim()))
        .and_then(|b| String::from_utf8(b).ok());
    let Some(plain) = basic else {
        return Err("401 Unauthorized".into());
    };
    let user = plain.split_once(':').map_or(plain.as_str(), |(u, _)| u);
    if path.contains('%') || path.contains("..") {
        return Err("403 Forbidden".into());
    }
    let table = std::fs::read_to_string(auth).unwrap_or_default();
    let allowed = table.lines().any(|l| {
        l.split_once(' ').is_some_and(|(u, repo)| {
            u == user
                && path
                    .strip_prefix(repo.trim())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    });
    if !allowed {
        return Err("403 Forbidden".into());
    }
    Ok(user.to_string())
}

fn serve(stream: TcpStream, root: &Path, auth: Option<&Path>) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Ok(());
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v);

    let mut body = Vec::new();
    if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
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
            body.extend_from_slice(&chunk[..size]);
        }
    } else if let Some(n) = header("content-length") {
        body.resize(n.parse().map_err(io::Error::other)?, 0);
        reader.read_exact(&mut body)?;
    }

    let user = match auth.map(|a| authorize(a, &headers, path)) {
        None => "local".to_string(),
        Some(Ok(u)) => u,
        Some(Err(status)) => {
            eprintln!("git-http: {method} {path} -> {status}");
            let extra = if status.starts_with("401") {
                "WWW-Authenticate: Basic realm=\"git\"\r\n"
            } else {
                ""
            };
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
            )?;
            return stream.flush();
        }
    };

    let mut cmd = Command::new("git");
    cmd.arg("http-backend")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REMOTE_USER", &user)
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("REQUEST_METHOD", method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("CONTENT_LENGTH", body.len().to_string());
    for (k, v) in &headers {
        if k == "content-type" {
            cmd.env("CONTENT_TYPE", v);
        }
        cmd.env(
            format!("HTTP_{}", k.to_ascii_uppercase().replace('-', "_")),
            v,
        );
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&body));
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out)?;
    child.wait()?;
    // The backend may answer without reading all input (EPIPE): still reply.
    match writer.join().unwrap() {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => return Err(e),
        _ => {}
    }

    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| out.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)));
    let (head, content) = match split {
        Some((i, n)) => (
            String::from_utf8_lossy(&out[..i]).into_owned(),
            &out[i + n..],
        ),
        None => (String::new(), &out[..]),
    };
    let mut status = "200 OK".to_string();
    let mut resp = Vec::new();
    for h in head.lines() {
        match h.split_once(':') {
            Some((k, v)) if k.eq_ignore_ascii_case("status") => status = v.trim().to_string(),
            Some(_) => resp.push(h.to_string()),
            None => {}
        }
    }
    let mut stream = stream;
    write!(stream, "HTTP/1.1 {status}\r\n")?;
    for h in resp {
        write!(stream, "{h}\r\n")?;
    }
    write!(
        stream,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        content.len()
    )?;
    stream.write_all(content)?;
    stream.flush()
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
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.trim_end_matches('=').bytes() {
        acc = (acc << 6) | u32::from(val(c)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}
