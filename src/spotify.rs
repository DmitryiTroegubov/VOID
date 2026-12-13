//! Spotify playlist metadata only. Authorization is scoped to one import.
use crate::{
    playlists::{self, clean, spotify_song, Song},
    ui::App,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const CALLBACK: &str = "http://127.0.0.1:43819/callback";
const TOKEN_ENDPOINT: &str = "https://accounts.spotify.com/api/token";
const API: &str = "https://api.spotify.com/v1";

fn playlist_id(input: &str) -> Result<&str> {
    let input = input.trim();
    let id = if let Some(path) = input.strip_prefix("https://open.spotify.com/") {
        let mut parts = path
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/')
            .split('/');
        let mut segment = parts.next();
        if segment.is_some_and(|s| s.starts_with("intl-")) {
            segment = parts.next();
        }
        ensure!(
            segment == Some("playlist"),
            "Expected a Spotify playlist link"
        );
        let id = parts.next().unwrap_or_default();
        ensure!(parts.next().is_none(), "Unexpected Spotify URL path");
        id
    } else {
        input.strip_prefix("spotify:playlist:").unwrap_or(input)
    };
    ensure!(
        id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "Expected a Spotify playlist URL, URI or 22-character ID"
    );
    Ok(id)
}

fn encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> Result<String> {
    let mut digest = [0u8; 32];
    #[cfg(windows)]
    {
        use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
        // The provider borrows the verifier and writes a SHA-256 digest synchronously.
        unsafe {
            BCryptHash(
                BCRYPT_SHA256_ALG_HANDLE,
                None,
                verifier.as_bytes(),
                &mut digest,
            )
        }
        .ok()?;
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn CC_SHA256(data: *const u8, len: u32, out: *mut u8) -> *mut u8;
        }
        // CommonCrypto's one-shot function retains neither pointer.
        let result = unsafe {
            CC_SHA256(
                verifier.as_ptr(),
                verifier.len().try_into()?,
                digest.as_mut_ptr(),
            )
        };
        ensure!(!result.is_null(), "SHA-256 failed");
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let mut sha = Command::new("openssl")
            .args(["dgst", "-sha256", "-binary"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        sha.stdin.take().unwrap().write_all(verifier.as_bytes())?;
        let out = sha.wait_with_output()?;
        ensure!(
            out.status.success() && out.stdout.len() == 32,
            "SHA-256 failed"
        );
        digest.copy_from_slice(&out.stdout);
    }
    Ok(URL_SAFE_NO_PAD.encode(digest))
}

enum Request<'a> {
    Token(&'a str),
    Read(&'a str),
}
fn http(url: &str, req: Request<'_>) -> Result<Value> {
    // Use the system TLS stack. Neither bearer nor OAuth code is a command-line argument.
    #[cfg(windows)]
    let curl = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").context("Windows directory missing")?,
    )
    .join("System32/curl.exe");
    #[cfg(not(windows))]
    let curl = "/usr/bin/curl";
    let mut c = Command::new(curl);
    c.args([
        "--disable",
        "--silent",
        "--proto",
        "=https",
        "--connect-timeout",
        "10",
        "--max-time",
        "35",
        "--max-filesize",
        "16777216",
        "--write-out",
        "\n%{http_code}",
    ]);
    let data = match req {
        Request::Token(body) => {
            ensure!(url == TOKEN_ENDPOINT, "Invalid token endpoint");
            c.args(["--data-binary", "@-"]);
            body.to_owned()
        }
        Request::Read(token) => {
            ensure!(
                url.starts_with("https://api.spotify.com/v1/")
                    && !token.is_empty()
                    && token.bytes().all(|b| b.is_ascii_graphic()),
                "Invalid Spotify request"
            );
            c.args(["--header", "@-"]);
            format!("Authorization: Bearer {token}\n")
        }
    };
    let mut proc = c
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Spotify requires system curl")?;
    let sent = proc.stdin.take().unwrap().write_all(data.as_bytes());
    let output = proc.wait_with_output()?;
    ensure!(
        output.status.success(),
        "Spotify network request failed. Check internet access and system curl ({})",
        output.status
    );
    sent?;
    let text = std::str::from_utf8(&output.stdout)?;
    let (body, status) = text.rsplit_once('\n').context("Invalid HTTP response")?;
    match status {
        "200" => Ok(serde_json::from_str(body).context("Invalid Spotify JSON")?),
        "400" => bail!("Spotify rejected the request. Check Client ID and {CALLBACK}"),
        "401" => bail!("Spotify authorization expired. Run the import again"),
        "403" => bail!(
            "Access denied by Spotify. Check playlist access and app settings, or import JSON/CSV"
        ),
        "404" => bail!("Spotify playlist unavailable or private"),
        "429" => bail!("Spotify rate limit reached. Retry later"),
        _ => bail!("Spotify HTTP {status}"),
    }
}

fn callback(line: &str, state: &str) -> Option<Result<String>> {
    let path = line.strip_prefix("GET /callback?")?.split_once(' ')?.0;
    let get = |field: &str| {
        let mut vals = path
            .split('&')
            .filter_map(|p| p.split_once('='))
            .filter(|(k, _)| *k == field);
        let value = vals.next()?.1;
        if vals.next().is_some() {
            return None;
        }
        Some(percent_decode_str(value).decode_utf8().ok()?.into_owned())
    };
    if get("state")? != state {
        return None;
    }
    if get("error").is_some() {
        return Some(Err(anyhow::anyhow!("Spotify authorization declined")));
    }
    Some(
        get("code")
            .filter(|s| !s.is_empty())
            .context("Missing Spotify code"),
    )
}

fn wait_for_code(server: TcpListener, state: &str) -> Result<String> {
    server.set_nonblocking(true)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(180) {
        let mut stream = match server.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(80));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut line = String::new();
        if BufReader::new((&stream).take(8192))
            .read_line(&mut line)
            .is_err()
        {
            continue;
        }
        let result = callback(&line, state);
        let (status, msg) = match result.as_ref() {
            Some(Ok(_)) => (
                "200 OK",
                "VOID: authorization received. Return to your terminal.",
            ),
            _ => ("400 Bad Request", "VOID: authorization failed."),
        };
        let _=write!(stream,"HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{msg}",msg.len());
        if let Some(value) = result {
            return value;
        }
    }
    bail!("Spotify sign-in timed out. Register {CALLBACK} in your app settings")
}

fn input(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_owned())
}

fn login() -> Result<String> {
    let id = match std::env::var("SPOTIFY_CLIENT_ID") {
        Ok(id) => id,
        Err(_) => {
            println!("Spotify Dashboard: https://developer.spotify.com/dashboard\nRedirect URI: {CALLBACK}");
            input("Spotify Client ID (public ID only): ")?
        }
    };
    ensure!(
        id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "Set SPOTIFY_CLIENT_ID to your app's 32-character Client ID"
    );
    let server = TcpListener::bind(("127.0.0.1", 43819))
        .context("Cannot open Spotify callback on 127.0.0.1:43819")?;
    let verifier = random()?;
    let state = random()?;
    let redirect = encode(CALLBACK);
    let url=format!("https://accounts.spotify.com/authorize?client_id={id}&response_type=code&redirect_uri={redirect}&scope=playlist-read-private%20playlist-read-collaborative&state={state}&code_challenge_method=S256&code_challenge={}",challenge(&verifier)?);
    println!("Approve read access in your browser. If it does not open, use:\n{url}");
    #[cfg(windows)]
    let _ = Command::new(
        std::path::PathBuf::from(
            std::env::var_os("SystemRoot").context("Windows directory missing")?,
        )
        .join("System32/rundll32.exe"),
    )
    .args(["url.dll,FileProtocolHandler", &url])
    .status();
    #[cfg(target_os = "macos")]
    let _ = Command::new("/usr/bin/open").arg(&url).status();
    let code = wait_for_code(server, &state)?;
    let form=format!("grant_type=authorization_code&code={}&redirect_uri={redirect}&client_id={id}&code_verifier={verifier}",encode(&code));
    let response = http(TOKEN_ENDPOINT, Request::Token(&form))?;
    Ok(response["access_token"]
        .as_str()
        .context("Spotify did not return an access token")?
        .to_owned())
}

// Derive each page locally. Never forward credentials to a URL from a response.
fn pages(mut get: impl FnMut(usize) -> Result<Value>, mut visit: impl FnMut(&Value)) -> Result<()> {
    let mut offset = 0;
    loop {
        let page = get(offset)?;
        let items = page["items"]
            .as_array()
            .context("Playlist items unavailable")?;
        let total = page["total"]
            .as_u64()
            .context("Spotify page has no total")? as usize;
        for item in items {
            visit(item);
        }
        offset += items.len();
        if offset >= total {
            break;
        }
        ensure!(
            !items.is_empty() && !page["next"].is_null() && offset < 100_000,
            "Incomplete Spotify playlist. Nothing was saved"
        );
    }
    Ok(())
}

fn choose(token: &str) -> Result<String> {
    let mut ids = Vec::new();
    pages(
        |offset| {
            http(
                &format!("{API}/me/playlists?limit=50&offset={offset}"),
                Request::Read(token),
            )
        },
        |item| {
            if let (Some(id), Some(name)) = (item["id"].as_str(), item["name"].as_str()) {
                ids.push(id.to_owned());
                println!("{:3}  {}", ids.len(), clean(name));
            }
        },
    )?;
    ensure!(!ids.is_empty(), "Spotify returned no playlists");
    let n = input("Playlist number: ")?
        .parse::<usize>()
        .context("Enter a number")?;
    let id = ids.get(n.wrapping_sub(1)).context("No such playlist")?;
    Ok(playlist_id(id)?.to_owned())
}

fn fetch(
    id: &str,
    mut get: impl FnMut(&str) -> Result<Value>,
) -> Result<(String, Vec<Song>, usize)> {
    let info = get(&format!("/playlists/{id}?fields=name,snapshot_id"))?;
    let name = clean(info["name"].as_str().context("Missing playlist name")?);
    let mut songs = Vec::new();
    let mut skipped = 0;
    pages(
        |offset| get(&format!("/playlists/{id}/items?limit=50&offset={offset}")),
        |item| {
            if let Some(song) = spotify_song(item) {
                songs.push(song);
            } else {
                skipped += 1;
            }
        },
    )?;
    ensure!(
        !songs.is_empty(),
        "No readable music tracks. Previous import kept"
    );
    if let Some(snapshot) = info["snapshot_id"].as_str() {
        let check = get(&format!("/playlists/{id}?fields=snapshot_id"))?;
        ensure!(
            check["snapshot_id"].as_str() == Some(snapshot),
            "Playlist changed while importing. Retry"
        );
    }
    Ok((name, songs, skipped))
}

pub fn import(root: &Path, source: Option<&str>, app: &App) -> Result<()> {
    let id = source.map(playlist_id).transpose()?;
    let token = login()?;
    let id = match id {
        Some(id) => id.to_owned(),
        None => choose(&token)?,
    };
    let (name, songs, skipped) = fetch(&id, |path| {
        http(&format!("{API}{path}"), Request::Read(&token))
    })?;
    println!(
        "Spotify · {name} | {} tracks | {skipped} unavailable or non-music",
        songs.len()
    );
    playlists::save_spotify(root, &id, &name, &songs, app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const ID: &str = "3cEYpjA9oz9GiPac4AsH4n";

    #[test]
    fn urls_and_redirects() {
        for source in [
            format!("https://open.spotify.com/playlist/{ID}?si=1"),
            format!("https://open.spotify.com/intl-ru/playlist/{ID}/"),
            format!("spotify:playlist:{ID}"),
            ID.into(),
        ] {
            assert_eq!(playlist_id(&source).unwrap(), ID);
        }
        for source in [
            "https://example.com/playlist/test",
            "https://open.spotify.com/album/3cEYpjA9oz9GiPac4AsH4n",
            "spotify:playlist:a",
            "a&limit=10",
        ] {
            assert!(playlist_id(source).is_err());
        }
        assert!(callback("GET /callback?code=xyz&state=bad HTTP/1.1", "ok").is_none());
        assert!(
            callback("GET /callback?error=access_denied&state=ok HTTP/1.1", "ok")
                .unwrap()
                .is_err()
        );
        assert!(callback("GET /callback?state=ok&state=bad&code=test HTTP/1.1", "ok").is_none());
        assert_eq!(
            callback("GET /callback?state=ok&code=a%2Bb HTTP/1.1", "ok")
                .unwrap()
                .unwrap(),
            "a+b"
        );
    }
    #[test]
    fn pkce_known_vector() -> Result<()> {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")?,
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(random()?.len(), 43);
        Ok(())
    }
    #[test]
    fn multi_page_playlist_matches_in_order_and_updates_by_id() -> Result<()> {
        let root = tempfile::tempdir()?;
        for title in ["A", "B"] {
            std::fs::write(root.path().join(format!("{title}.mp3")), b"test")?;
        }
        let mut app = App::load(root.path());
        app.tracks[0].tags.artist = "Lyn, Other".into();
        app.tracks[0].tags.title = "A_spotdown.org".into();
        let (name, songs, skipped) = fetch(ID, |url| {
            if url.contains("fields=") {
                return Ok(json!({"name":"mix","snapshot_id":"1"}));
            }
            if url.ends_with("offset=0") {
                Ok(
                    json!({"total":5,"next":"another page","items":[{"item":{"name":"B","type":"track"}},{"item":null},{"item":{"type":"episode","name":"skip"}}]}),
                )
            } else {
                assert!(url.ends_with("offset=3"));
                Ok(
                    json!({"total":5,"next":null,"items":[{"track":{"name":"A","artists":[{"name":"Lyn"}]}},{"item":{"name":"missing"}}]}),
                )
            }
        })?;
        assert_eq!(skipped, 2);
        playlists::save_spotify(root.path(), ID, &name, &songs, &app)?;
        playlists::save_spotify(root.path(), ID, "new title", &songs, &app)?;
        let lists = playlists::load(root.path(), &app)?;
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].tracks, [1, 0]);
        assert_eq!(lists[0].missing.len(), 1);
        assert!(lists[0].name.contains("new title"));
        Ok(())
    }
    #[test]
    fn failed_or_changing_playlist_is_rejected() {
        assert!(pages(|_| Ok(json!({"total":2,"items":[{}],"next":null})), |_| {}).is_err());
        let result = fetch(ID, |url| {
            Ok(if url.ends_with("fields=snapshot_id") {
                json!({"snapshot_id":"new"})
            } else if url.ends_with("offset=0") {
                json!({"total":1,"items":[{"item":{"name":"one"}}]})
            } else {
                json!({"snapshot_id":"old","name":"Mix"})
            })
        });
        assert!(result.is_err());
    }
}
