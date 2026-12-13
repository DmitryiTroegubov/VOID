use anyhow::{Context, Result};
use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink, Source};
use std::{fs::File, path::Path};

#[derive(Default)]
pub struct Player {
    sink: Option<Sink>,
    stream: Option<OutputStream>,
    pub track: Option<usize>,
    pub duration: Option<f64>,
}

impl Player {
    pub fn play(&mut self, index: usize, path: &Path, duration: Option<f64>) -> Result<()> {
        let mut decoder = Decoder::try_from(File::open(path)?)?.peekable();
        anyhow::ensure!(decoder.peek().is_some(), "No audio samples");
        // Reopen as a Source after validating the first sample.
        let decoder = Decoder::try_from(File::open(path)?)?;
        let duration = decoder.total_duration().map(|d| d.as_secs_f64()).or(duration);
        if self.stream.is_none() {
            self.stream = Some(OutputStreamBuilder::open_default_stream().context("Opening default audio output")?);
        }
        let sink = Sink::connect_new(self.stream.as_ref().unwrap().mixer());
        sink.pause();
        sink.append(decoder);
        self.sink = Some(sink);
        self.sink.as_ref().unwrap().play();
        self.track = Some(index);
        self.duration = duration;
        Ok(())
    }

    pub fn toggle(&self) {
        if let Some(sink) = self.sink.as_ref().filter(|sink| !sink.empty()) {
            if sink.is_paused() { sink.play(); } else { sink.pause(); }
        }
    }

    pub fn status(&self) -> (&'static str, f64) {
        match &self.sink {
            Some(sink) => {
                let pos = sink.get_pos().as_secs_f64();
                if sink.empty() { ("ENDED", self.duration.unwrap_or(pos)) }
                else if sink.is_paused() { ("PAUSED", pos) }
                else { ("PLAYING", pos) }
            }
            None => ("STOPPED", 0.0),
        }
    }
}
