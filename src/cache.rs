use crate::{
    analysis::{self, Features},
    galaxy,
    library::{self, Stamp, Tags},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader},
    path::Path,
};

const SCHEMA: u32 = 2;
const ANALYSIS: u32 = 3;
const MAP: u32 = 4;

#[derive(Clone, Serialize, Deserialize)]
pub struct Neighbor {
    pub id: String,
    pub distance: f64,
    pub reason: String,
}
#[derive(Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub stamp: Stamp,
    pub tags: Tags,
    pub features: Option<Features>,
    #[serde(default)]
    pub depth: f64,
    pub position: [f64; 2],
    pub neighbors: Vec<Neighbor>,
    pub error: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Cache {
    schema_version: u32,
    analysis_version: u32,
    map_version: u32,
    entries: Vec<Entry>,
}

pub fn read(root: &Path) -> Result<Option<Cache>> {
    let snapshot = if root.join(".void/library.sqlite3").exists() {
        crate::storage::Database::open(root, false)?
            .query("SELECT snapshot FROM library WHERE id=1", &[])?
            .pop()
    } else {
        None
    };
    let json: serde_json::Value = if let Some(text) = snapshot {
        serde_json::from_str(&text)?
    } else {
        let file = match File::open(root.join(".void/index.json")) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        serde_json::from_reader(BufReader::new(file)).context("Invalid index JSON")?
    };
    anyhow::ensure!(
        json["analysis_version"] == ANALYSIS,
        "Analysis changed. Run void index <folder>"
    );
    let mut data: Cache = serde_json::from_value(json).context("Invalid index structure")?;
    // Old Windows snapshots contain backslashes even after copying to a Mac.
    for entry in &mut data.entries {
        entry.id = entry.id.replace('\\', "/");
        for edge in &mut entry.neighbors {
            edge.id = edge.id.replace('\\', "/");
        }
    }
    anyhow::ensure!(
        data.schema_version == SCHEMA && data.analysis_version == ANALYSIS,
        "Index version changed"
    );
    anyhow::ensure!(
        data.entries.iter().all(|entry| {
            entry
                .position
                .iter()
                .all(|coordinate| (0.0..=1.0).contains(coordinate))
                && entry.neighbors.len() <= 3
        }),
        "Invalid map coordinates or links"
    );
    Ok(Some(data))
}

impl Cache {
    pub fn map_current(&self) -> bool {
        self.map_version == MAP
    }
    pub fn by_id(&self) -> HashMap<&str, &Entry> {
        self.entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry))
            .collect()
    }
}

pub fn index(root: &Path) -> Result<()> {
    let start = std::time::Instant::now();
    let (tracks, warnings) = library::scan(root);
    // An incomplete scan could remove valid entries. Keep the previous index in this case.
    anyhow::ensure!(
        warnings.is_empty(),
        "Incomplete folder scan:\n{}",
        warnings.join("\n")
    );
    let old = read(root).unwrap_or_else(|err| {
        eprintln!("Rebuilding the index: {err:#}");
        None
    });
    let lookup = old.as_ref().map(Cache::by_id).unwrap_or_default();
    let total = tracks.len();
    let mut entries = Vec::with_capacity(total);
    let (mut reused, mut analyzed, mut failed) = (0, 0, 0);
    for track in tracks {
        let old_entry = lookup
            .get(track.id.as_str())
            .filter(|old| old.stamp == track.stamp);
        let mut entry = Entry {
            depth: 0.5,
            position: galaxy::fallback(&track.id),
            id: track.id,
            stamp: track.stamp,
            tags: Tags::fallback(&track.path),
            features: None,
            neighbors: Vec::new(),
            error: None,
        };
        let number = entries.len() + 1;
        if let Some(old) = old_entry.filter(|old| old.features.is_some()) {
            entry.tags = old.tags.clone();
            entry.features = old.features;
            reused += 1;
            println!("[{number}/{}] cached   {}", total, entry.id);
        } else {
            println!("[{number}/{}] analysis {}", total, entry.id);
            let result = (|| -> Result<()> {
                entry.tags = library::open(&track.path)?.1;
                let (features, duration) = analysis::analyze(&track.path, entry.tags.seconds)?;
                anyhow::ensure!(
                    library::stamp(&track.path)? == entry.stamp,
                    "File changed during analysis"
                );
                entry.tags.seconds = Some(duration);
                entry.features = Some(features);
                Ok(())
            })();
            match result {
                Ok(()) => analyzed += 1,
                Err(err) => {
                    failed += 1;
                    eprintln!("  {}: {err:#}", entry.id);
                    entry.error = Some(format!("{err:#}"));
                }
            }
        }
        entries.push(entry);
    }
    galaxy::build(&mut entries);
    let db = crate::storage::Database::open(root, true)?;
    let snapshot = serde_json::to_string(&Cache {
        schema_version: SCHEMA,
        analysis_version: ANALYSIS,
        map_version: MAP,
        entries,
    })?;
    db.query(
        "INSERT OR REPLACE INTO library(id,snapshot) VALUES(1,?)",
        &[&snapshot],
    )?;
    let target = root.join(".void/library.sqlite3");
    println!(
        "Analyzed: {analyzed} | Reused: {reused} | Failed: {failed} | {:.2}s",
        start.elapsed().as_secs_f64()
    );
    println!("{}", target.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_existing_cache() -> Result<()> {
        let root = tempfile::tempdir()?;
        index(root.path())?;
        index(root.path())?;
        assert!(read(root.path())?.unwrap().entries.is_empty());
        Ok(())
    }

    #[test]
    fn imported_windows_snapshot_uses_portable_paths() -> Result<()> {
        let root = tempfile::tempdir()?;
        let db = crate::storage::Database::open(root.path(), true)?;
        let json=serde_json::json!({"schema_version":SCHEMA,"analysis_version":ANALYSIS,"map_version":MAP,
            "entries":[{"id":"artist\\track.mp3","stamp":{"size":1,"modified":{"secs_since_epoch":1,"nanos_since_epoch":0}},
            "tags":{"title":"Song","artist":"Test","seconds":null},"features":null,"position":[0.3,0.4],
            "neighbors":[{"id":"other\\track.mp3","distance":1.0,"reason":"test"}],"error":null}]}).to_string();
        db.query("INSERT INTO library(id,snapshot) VALUES(1,?)", &[&json])?;
        let cache = read(root.path())?.unwrap();
        assert_eq!(cache.entries[0].id, "artist/track.mp3");
        assert_eq!(cache.entries[0].neighbors[0].id, "other/track.mp3");
        Ok(())
    }
}
