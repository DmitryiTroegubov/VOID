use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};
use symphonia::core::{
    codecs::CODEC_TYPE_NULL,
    formats::{FormatOptions, FormatReader},
    io::MediaSourceStream,
    meta::{MetadataOptions, MetadataRevision, StandardTagKey},
    probe::Hint,
};
use walkdir::WalkDir;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    size: u64,
    modified: SystemTime,
}

pub struct FileTrack {
    pub id: String,
    pub path: PathBuf,
    pub stamp: Stamp,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Tags {
    pub title: String,
    pub artist: String,
    pub seconds: Option<f64>,
}

impl Tags {
    pub fn fallback(path: &Path) -> Self {
        Self {
            title: path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            ..Self::default()
        }
    }
    pub fn label(&self) -> String {
        if self.artist.is_empty() {
            self.title.clone()
        } else {
            format!("{} — {}", self.artist, self.title)
        }
    }
}

pub fn stamp(path: &Path) -> Result<Stamp> {
    let meta = fs::metadata(path)?;
    Ok(Stamp {
        size: meta.len(),
        modified: meta.modified()?,
    })
}

pub fn scan(root: &Path) -> (Vec<FileTrack>, Vec<String>) {
    let mut tracks = Vec::new();
    let mut warnings = Vec::new();
    let mut walker = WalkDir::new(root).sort_by_file_name().into_iter();
    while let Some(item) = walker.next() {
        let entry = match item {
            Ok(entry) => entry,
            Err(err) => {
                warnings.push(err.to_string());
                continue;
            }
        };
        if entry.depth() == 1 && entry.file_type().is_dir() && entry.file_name() == ".void" {
            walker.skip_current_dir();
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        if !entry.file_type().is_file()
            || !(ext.eq_ignore_ascii_case("mp3") || ext.eq_ignore_ascii_case("flac"))
        {
            continue;
        }
        let Some(id) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
            warnings.push(format!("Unsupported filename: {}", path.display()));
            continue;
        };
        match stamp(path) {
            Ok(stamp) => tracks.push(FileTrack {
                id: id.replace(std::path::MAIN_SEPARATOR, "/"),
                path: path.into(),
                stamp,
            }),
            Err(err) => warnings.push(format!("{id}: {err}")),
        }
    }
    tracks.sort_by(|a, b| a.id.cmp(&b.id));
    (tracks, warnings)
}

fn read_tags(revision: &MetadataRevision, tags: &mut Tags) {
    for tag in revision.tags() {
        let value = tag.value.to_string();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match tag.std_key {
            Some(StandardTagKey::TrackTitle) => tags.title = value.into(),
            Some(StandardTagKey::Artist) => tags.artist = value.into(),
            _ => {}
        }
    }
}

fn probe(path: &Path) -> Result<symphonia::core::probe::ProbeResult> {
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(&extension.to_ascii_lowercase());
    }
    let stream = MediaSourceStream::new(Box::new(fs::File::open(path)?), Default::default());
    Ok(symphonia::default::get_probe().format(
        &hint,
        stream,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?)
}

pub fn embedded_cover(path: &Path) -> Option<Vec<u8>> {
    use symphonia::core::meta::StandardVisualKey;
    fn picture(tags: &MetadataRevision) -> Option<Vec<u8>> {
        tags.visuals()
            .iter()
            .filter(|v| !v.data.is_empty() && v.data.len() <= 16 * 1024 * 1024)
            .max_by_key(|v| v.usage == Some(StandardVisualKey::FrontCover))
            .map(|v| v.data.to_vec())
    }
    let mut probed = probe(path).ok()?;
    if let Some(bytes) = probed
        .metadata
        .get()
        .and_then(|m| m.current().and_then(picture))
    {
        return Some(bytes);
    }
    probed.format.metadata().current().and_then(picture)
}

pub fn open(path: &Path) -> Result<(Box<dyn FormatReader>, Tags)> {
    let mut probed = probe(path)?;
    let mut tags = Tags::fallback(path);
    if let Some(metadata) = probed.metadata.get() {
        if let Some(revision) = metadata.current() {
            read_tags(revision, &mut tags);
        }
    }
    let mut reader = probed.format;
    if let Some(revision) = reader.metadata().current() {
        read_tags(revision, &mut tags);
    }
    let params = &reader
        .tracks()
        .iter()
        .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
        .context("No audio track")?
        .codec_params;
    tags.seconds = match (params.n_frames, params.sample_rate) {
        (Some(frames), Some(rate)) if frames > 0 && rate > 0 => Some(frames as f64 / rate as f64),
        _ => None,
    };
    Ok((reader, tags))
}
