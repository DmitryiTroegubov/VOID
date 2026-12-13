use crate::{playlists, ui::App};
use anyhow::{ensure, Result};
use serde_json::json;
use std::{
    hash::{BuildHasher, RandomState},
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn launch(url: &str) {
    for base in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(base) {
            for exe in [
                "Microsoft/Edge/Application/msedge.exe",
                "Google/Chrome/Application/chrome.exe",
            ] {
                let path = Path::new(&dir).join(exe);
                if path.exists()
                    && Command::new(path)
                        .arg(format!("--app={url}"))
                        .spawn()
                        .is_ok()
                {
                    return;
                }
            }
        }
    }
}
fn reply(stream: &mut impl Write, kind: &str, body: &str) -> Result<()> {
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: {kind}; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len())?;
    Ok(())
}
fn handle(
    mut stream: TcpStream,
    host: &str,
    token: &str,
    data: &str,
    app: &mut App,
) -> Result<bool> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut reader = BufReader::new(&stream);
    let mut headers = String::new();
    loop {
        let n = reader.read_line(&mut headers)?;
        ensure!(n > 0 && headers.len() < 16384, "Bad request");
        if headers.ends_with("\r\n\r\n") {
            break;
        }
    }
    respond(&headers, host, token, data, app, &mut stream)
}

fn respond(
    headers: &str,
    host: &str,
    token: &str,
    data: &str,
    app: &mut App,
    stream: &mut impl Write,
) -> Result<bool> {
    let mut lines = headers.lines();
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let method = first.next().unwrap_or_default();
    let path = first.next().unwrap_or_default();
    let mut valid = false;
    let mut authorized = false;
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("host") {
                valid = value.trim() == host;
            }
            if key.eq_ignore_ascii_case("x-void") {
                authorized = value.trim() == token;
            }
        }
    }
    if !valid || !(authorized && method == "POST" || method == "GET" && path == "/") {
        stream.write_all(
            b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )?;
        return Ok(false);
    }
    if method == "GET" {
        reply(stream, "text/html", include_str!("scene.html"))?;
    } else if path == "/library" {
        reply(stream, "application/json", data)?;
    } else {
        let mut error = None;
        match path {
            "/pause" => app.player.toggle(),
            "/status" => {}
            "/leave" => {
                if app.player.status().0 == "PLAYING" {
                    app.player.toggle();
                }
            }
            "/quit" => {
                reply(stream, "application/json", "{}")?;
                return Ok(true);
            }
            _ => {
                let index: usize = path.strip_prefix("/play/").unwrap_or_default().parse()?;
                let track = app
                    .tracks
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("Invalid track"))?;
                error = app
                    .player
                    .play(index, &track.path, track.tags.seconds)
                    .err()
                    .map(|e| format!("{e:#}"));
            }
        }
        let (status, position) = app.player.status();
        let result = json!({"status":status,"position":position,"track":app.player.track,"duration":app.player.duration,"error":error});
        reply(stream, "application/json", &result.to_string())?;
    }
    Ok(false)
}

pub fn run(root: &Path, mut app: App) -> Result<()> {
    let lists = playlists::load(root, &app)?;
    let tracks: Vec<_> = app.tracks.iter().map(|t| {
 let links:Vec<_>=t.neighbors.iter().map(|(i,edge)|{
 let detail=t.features.zip(app.tracks[*i].features).map(|(a,b)|crate::galaxy::compare(&a,&b).lines(&a,&b));
 json!({"index":i,"score":100.*(-0.5*edge.distance.powi(2)).exp(),"reason":edge.reason,"detail":detail})
 }).collect();
 json!({"title":t.tags.title,"artist":t.tags.artist,"id":t.id,"xyz":[t.position[0],t.position[1],t.depth],"mapped":t.indexed,"features":t.features,"links":links})
 }).collect();
    let data = json!({"tracks":tracks,"lists":lists}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let host = listener.local_addr()?.to_string();
    let token = format!(
        "{:016x}{:016x}",
        RandomState::new().hash_one(0),
        RandomState::new().hash_one(1)
    );
    let url = format!("http://{host}/#{token}");
    println!("VOID Galaxy 3D | {url}\nQ closes the session. Ctrl+C stops the server.");
    if std::env::var_os("VOID_NO_OPEN").is_none() {
        launch(&url);
    }
    listener.set_nonblocking(true)?;
    let mut last = Instant::now();
    while last.elapsed() < Duration::from_secs(120) || app.player.status().0 == "PLAYING" {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                match handle(stream, &host, &token, &data, &mut app) {
                    Ok(true) => break,
                    Ok(false) => last = Instant::now(),
                    Err(e) => eprintln!("Galaxy: {e}"),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(12))
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = App::load(dir.path());
        for (path, key, expected) in [
            ("status", "test", "STOPPED"),
            ("library", "test", "tracks"),
            ("pause", "test", "STOPPED"),
            ("library", "wrong", "403 Forbidden"),
            ("quit", "test", "200 OK"),
        ] {
            let mut output = Vec::new();
            let headers =
                format!("POST /{path} HTTP/1.1\r\nHost: localhost\r\nX-Void: {key}\r\n\r\n");
            let quit = respond(
                &headers,
                "localhost",
                "test",
                r#"{"tracks":[]}"#,
                &mut app,
                &mut output,
            )?;
            assert_eq!(quit, path == "quit");
            assert!(String::from_utf8(output)?.contains(expected));
        }
        Ok(())
    }
}
