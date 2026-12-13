use crate::{storage::Database, ui::App};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Song {
    title: String,
    artist: String,
    path: String,
}
#[derive(Serialize)]
pub struct Playlist {
    pub name: String,
    pub tracks: Vec<usize>,
    pub missing: Vec<String>,
    pub ambiguous: Vec<String>,
    pub duplicates: usize,
}
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn spotify_song(item: &serde_json::Value) -> Option<Song> {
    let track = item
        .get("item")
        .or_else(|| item.get("track"))
        .unwrap_or(item);
    if track
        .get("type")
        .and_then(|t| t.as_str())
        .is_some_and(|t| t != "track")
    {
        return None;
    }
    let local = &item["localTrack"];
    let title = clean(
        track["name"]
            .as_str()
            .or_else(|| track["trackName"].as_str())
            .or_else(|| local["originalTrackName"].as_str())?,
    );
    if title.is_empty() {
        return None;
    }
    let artist = track["artists"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v["name"].as_str())
                .map(clean)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| {
            clean(
                track["artistName"]
                    .as_str()
                    .or_else(|| local["originalArtistName"].as_str())
                    .unwrap_or_default(),
            )
        });
    Some(Song {
        title,
        artist,
        path: String::new(),
    })
}

fn key(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}
fn csv(text: &str) -> Result<Vec<Song>> {
    let header = text.lines().next().unwrap_or_default();
    let delimiter = if header.contains(';') && !header.contains(',') {
        ';'
    } else {
        ','
    };
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().chain(['\n']).peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' => quoted = !quoted,
            '\r' if !quoted => {}
            c if !quoted && (c == delimiter || c == '\n') => {
                row.push(field.trim().to_string());
                field.clear();
                if c == '\n' {
                    if row.iter().any(|v| !v.is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    }
                    row.clear();
                }
            }
            c => field.push(c),
        }
    }
    ensure!(!quoted && !rows.is_empty(), "Malformed or empty CSV");
    let columns: Vec<_> = rows[0].iter().map(|v| key(v)).collect();
    let find = |names: &[&str]| columns.iter().position(|s| names.contains(&s.as_str()));
    let title = find(&[
        "name",
        "title",
        "track",
        "trackname",
        "tracktitle",
        "song",
        "songname",
    ]);
    let artist = find(&[
        "artist",
        "artists",
        "artistname",
        "artistnames",
        "trackartist",
    ]);
    let path = find(&["path", "file", "filename", "filepath"]);
    ensure!(title.is_some() || path.is_some(), "CSV needs Title or Path");
    Ok(rows
        .iter()
        .skip(1)
        .map(|r| {
            let get = |i: Option<usize>| i.and_then(|i| r.get(i)).cloned().unwrap_or_default();
            Song {
                title: get(title),
                artist: get(artist),
                path: get(path),
            }
        })
        .collect())
}
fn parse(file: &Path, root: &Path) -> Result<Vec<(String, Vec<Song>)>> {
    let contents = std::fs::read_to_string(file).context("Read playlist as UTF-8")?;
    let text = contents.trim_start_matches('\u{feff}');
    let name = file
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let songs = match file
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .as_str()
    {
        "csv" => csv(text)?,
        "m3u" | "m3u8" => text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .map(|s| {
                let path = file
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(s)
                    .canonicalize()
                    .ok()
                    .and_then(|p| {
                        p.strip_prefix(root)
                            .ok()
                            .map(|r| r.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| s.to_string());
                Song {
                    path,
                    ..Song::default()
                }
            })
            .collect(),
        "json" => {
            let data: serde_json::Value = serde_json::from_str(text)?;
            let lists = data["playlists"]
                .as_array()
                .or_else(|| data.as_array())
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(&data));
            let mut result = Vec::new();
            for list in lists {
                let items = list["items"]
                    .as_array()
                    .or_else(|| list["tracks"]["items"].as_array())
                    .or_else(|| list["items"]["items"].as_array())
                    .context("Expected Spotify export with playlists and items")?;
                let tracks: Vec<_> = items.iter().filter_map(spotify_song).collect();
                ensure!(
                    items.is_empty() || !tracks.is_empty(),
                    "No supported Spotify tracks in playlist"
                );
                result.push((clean(list["name"].as_str().unwrap_or(&name)), tracks));
            }
            return Ok(result);
        }
        _ => anyhow::bail!("Use CSV, M3U, M3U8 or Spotify JSON"),
    };
    Ok(vec![(name, songs)])
}
fn resolve(name: String, songs: Vec<Song>, app: &App) -> Playlist {
    let mut list = Playlist {
        name,
        tracks: vec![],
        missing: vec![],
        ambiguous: vec![],
        duplicates: 0,
    };
    let mut seen = HashSet::new();
    for song in songs {
        let title = key(&song.title);
        let artist = key(&song.artist);
        let path = song.path.replace('\\', "/").to_lowercase();
        let base = path.rsplit('/').next().unwrap_or_default();
        let mut best = 0;
        let mut matches = Vec::new();
        for (i, t) in app.tracks.iter().enumerate() {
            let id = t.id.replace('\\', "/").to_lowercase();
            let label = key(t.tags.title.trim_end_matches("_spotdown.org"));
            let local_artist = key(&t.tags.artist);
            let level = if !path.is_empty() && (path == id || path.ends_with(&format!("/{id}"))) {
                4
            } else if !base.is_empty() && id.rsplit('/').next() == Some(base) {
                3
            } else if !title.is_empty()
                && title == label
                && (artist.is_empty() || artist == local_artist)
            {
                2
            } else if !artist.is_empty()
                && !title.is_empty()
                && label == title
                && !local_artist.is_empty()
                && (song
                    .artist
                    .split_once(", ")
                    .is_some_and(|(first, _)| key(first) == local_artist)
                    || t.tags
                        .artist
                        .split_once(", ")
                        .is_some_and(|(first, _)| key(first) == artist))
            {
                1
            } else if !artist.is_empty()
                && !title.is_empty()
                && t.tags.artist.is_empty()
                && (label == format!("{artist}{title}") || label == format!("{title}{artist}"))
            {
                1
            } else {
                continue;
            };
            if level > best {
                best = level;
                matches.clear();
            }
            if level == best {
                matches.push(i);
            }
        }
        let label = if song.title.is_empty() {
            song.path
        } else {
            format!("{} {}", song.artist, song.title)
        };
        match matches.as_slice() {
            [] => list.missing.push(label),
            [i] if seen.insert(*i) => list.tracks.push(*i),
            [_] => list.duplicates += 1,
            _ => list.ambiguous.push(label),
        }
    }
    list
}
pub fn load(root: &Path, app: &App) -> Result<Vec<Playlist>> {
    if !root.join(".void/library.sqlite3").exists() {
        return Ok(Vec::new());
    }
    let db = Database::open(root, false)?;
    db.query(
        "SELECT items FROM playlists ORDER BY name COLLATE NOCASE",
        &[],
    )?
    .iter()
    .map(|row| {
        let (name, songs) = serde_json::from_str(row)?;
        Ok(resolve(name, songs, app))
    })
    .collect()
}
pub(crate) fn save_spotify(
    root: &Path,
    id: &str,
    name: &str,
    songs: &[Song],
    app: &App,
) -> Result<()> {
    let db = Database::open(root, true)?;
    // Stable remote IDs keep two namesakes separate, including after a rename.
    let storage_key = format!("spotify:playlist:{id}");
    let display = format!("Spotify · {name}");
    let json = serde_json::to_string(&(&display, songs))?;
    db.query(
        "INSERT OR REPLACE INTO playlists(name,items) VALUES(?,?)",
        &[&storage_key, &json],
    )?;
    println!("https://open.spotify.com/playlist/{id}");
    report(root, app)
}
pub fn import(root: &Path, file: &Path, app: &App) -> Result<()> {
    let lists = parse(file, root)?;
    ensure!(!lists.is_empty(), "No playlists found");
    let db = Database::open(root, true)?;
    let mut names = HashMap::new();
    db.transaction(|| {
        for (name, songs) in &lists {
            ensure!(!name.trim().is_empty(), "Playlist name required");
            ensure!(
                !name.starts_with("spotify:playlist:"),
                "Reserved playlist name"
            );
            let count = names.entry(name).or_insert(0);
            *count += 1;
            let name = if *count == 1 {
                name.clone()
            } else {
                format!("{name} ({count})")
            };
            let json = serde_json::to_string(&(&name, songs))?;
            db.query(
                "INSERT OR REPLACE INTO playlists(name,items) VALUES(?,?)",
                &[&name, &json],
            )?;
        }
        Ok(())
    })?;
    report(root, app)
}
pub fn report(root: &Path, app: &App) -> Result<()> {
    let lists = load(root, app)?;
    println!("{} playlists", lists.len());
    for list in lists {
        println!(
            "{} | {} matched | {} missing | {} ambiguous | {} duplicates",
            list.name,
            list.tracks.len(),
            list.missing.len(),
            list.ambiguous.len(),
            list.duplicates
        );
        for item in list.missing {
            println!("  Missing: {item}");
        }
        for item in list.ambiguous {
            println!("  Ambiguous: {item}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn csv_and_duplicate_names() -> Result<()> {
        let tracks = csv("Title,Artist\r\n\"One, Two\",\"DJ \"\"Echo\"\"\"\r\n")?;
        assert_eq!(tracks[0].title, "One, Two");
        assert_eq!(tracks[0].artist, "DJ \"Echo\"");
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for folder in ["a", "b"] {
            std::fs::create_dir(root.join(folder))?;
            std::fs::write(root.join(folder).join("song.mp3"), b"test")?;
        }
        let app = App::load(root);
        let file = root.join("set.m3u8");
        std::fs::write(&file, "song.mp3\na/song.mp3\na/song.mp3\nmissing.flac")?;
        import(root, &file, &app)?;
        import(root, &file, &app)?;
        let result = load(root, &app)?;
        assert_eq!(result.len(), 1);
        let list = &result[0];
        assert_eq!(
            (
                list.tracks.len(),
                list.duplicates,
                list.missing.len(),
                list.ambiguous.len()
            ),
            (1, 1, 1, 1)
        );
        Ok(())
    }
}
