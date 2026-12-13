use anyhow::{Context, Result};
use rustfft::{num_complex::Complex32, FftPlanner};
use std::{io::ErrorKind, path::Path};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{DecoderOptions, CODEC_TYPE_NULL},
    errors::Error as DecodeError,
};

use serde::{Deserialize, Serialize};

#[derive(Default, Copy, Clone, Serialize, Deserialize)]
pub struct Features {
    pub level_db: f64,
    pub dynamics_db: f64,
    pub centroid_hz: f64,
    pub bands: [f64; 7],
    pub mfcc: [f64; 13],
    pub mfcc_std: [f64; 13],
    pub chroma: [f64; 12],
    pub flatness: f64,
    pub flux: f64,
    pub pulse: [f64; 18],
    pub bpm: Option<f64>,
    pub confidence: f64,
}

#[derive(Default)]
struct Rhythm {
    envelope: Vec<f64>,
    power: f64,
    frames: usize,
}

impl Rhythm {
    fn push(&mut self, frame: &[f32], rate: u32) {
        self.power += frame.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / frame.len() as f64;
        self.frames += 1;
        if self.frames >= (rate as usize + 50) / 100 {
            self.envelope.push((self.power / self.frames as f64).sqrt());
            self.frames = 0;
            self.power = 0.0;
        }
    }

    fn estimate(&self) -> (Option<f64>, f64, [f64; 18]) {
        let empty = (None, 0.0, [0.0; 18]);
        if self.envelope.len() < 600 {
            return empty;
        }
        // Log compression keeps quieter verses in the onset envelope.
        let onset: Vec<_> = self
            .envelope
            .windows(2)
            .map(|w| ((w[1] + 0.003).ln() - (w[0] + 0.003).ln()).clamp(0., 1.5))
            .collect();
        let mut scores = [0.; 202];
        let mut chunks = 0;
        for segment in onset.chunks(1200) {
            if segment.len() < 500 {
                continue;
            }
            let mean = segment.iter().sum::<f64>() / segment.len() as f64;
            let centered: Vec<_> = segment.iter().map(|x| x - mean).collect();
            let power = centered.iter().map(|x| x * x).sum::<f64>();
            if power < 0.0001 * segment.len() as f64 {
                continue;
            }
            for lag in 1..scores.len() {
                scores[lag] += centered[lag..]
                    .iter()
                    .zip(&centered)
                    .map(|(a, b)| a * b)
                    .sum::<f64>()
                    / power;
            }
            chunks += 1;
        }
        if chunks == 0 {
            return empty;
        }
        scores.iter_mut().for_each(|s| *s /= chunks as f64);
        // Overlapping bands of beat periods retain secondary accents and subdivision.
        let mut pulse = [0.; 18];
        for lag in 30..=100 {
            let bin = (lag - 30) as f64 / 4.;
            let left = bin.floor() as usize;
            let amplitude = scores[lag].max(0.).powi(2);
            pulse[left] += amplitude * (1. - bin.fract());
            if left + 1 < pulse.len() {
                pulse[left + 1] += amplitude * bin.fract();
            }
        }
        let norm = pulse.iter().sum::<f64>().sqrt();
        if norm < 0.035 {
            return empty;
        }
        for x in &mut pulse {
            *x = x.sqrt() / norm;
        }
        let peak = |lag: usize| scores[lag] + 0.35 * (scores[lag - 1] + scores[lag + 1]);
        let mut best = (0, 0.);
        for lag in 30..=100 {
            let value = peak(lag) + 0.35 * peak(2 * lag).max(0.);
            if value > best.1 {
                best = (lag, value);
            }
        }
        let noise = (scores[30..=100].iter().map(|x| x * x).sum::<f64>() / 71.).sqrt();
        let confidence = ((best.1 - 1.5 * noise) / 0.24).clamp(0., 1.);
        if best.0 == 0 || confidence < 0.14 {
            return (None, confidence, pulse);
        }
        let i = best.0;
        let curvature = 2. * scores[i] - scores[i - 1] - scores[i + 1];
        let offset = if curvature > 1e-8 {
            ((scores[i + 1] - scores[i - 1]) / (2. * curvature)).clamp(-0.5, 0.5)
        } else {
            0.
        };
        (
            Some(6000. / (i as f64 + offset).clamp(30., 100.)),
            confidence,
            pulse,
        )
    }
}

pub fn analyze(path: &Path, seconds: Option<f64>) -> Result<(Features, f64)> {
    let mut features = Spectrum::default();
    let duration = seconds.map_or_else(|| decode(path, |_, _, _| Ok(())), Ok)?;
    let ranges = [0.1, 0.25, 0.4, 0.55, 0.7, 0.85].map(|fraction| {
        let start = (duration * fraction - 2.0).clamp(0.0, (duration - 4.0).max(0.0));
        start..start + 4.0
    });
    let mut rhythm = Rhythm::default();
    let mut elapsed = 0.0;
    let actual_duration = decode(path, |samples, rate, channels| {
        let frame_time = 1.0 / rate as f64;
        for (offset, frame) in samples.chunks_exact(channels).enumerate() {
            rhythm.push(frame, rate);
            let time = elapsed + offset as f64 * frame_time;
            if ranges.iter().any(|range| range.contains(&time)) {
                features.push(frame, rate);
            } else {
                features.samples.clear();
                features.previous = None;
            }
        }
        elapsed += (samples.len() / channels) as f64 * frame_time;
        Ok(())
    })?;
    if features.windows == 0 {
        // Also covers inaccurate duration tags and tracks with long silent sections.
        features = Spectrum::default();
        decode(path, |samples, rate, channels| {
            for frame in samples.chunks_exact(channels) {
                if features.windows >= 32 {
                    break;
                }
                features.push(frame, rate);
            }
            Ok(())
        })?;
    }
    if features.windows == 0 {
        features.flush_short();
    }
    let mut profile = features.finish().context("No measurable audio")?;
    (profile.bpm, profile.confidence, profile.pulse) = rhythm.estimate();
    Ok((profile, actual_duration))
}

fn decode(
    path: &Path,
    mut packet_samples: impl FnMut(&[f32], u32, usize) -> Result<()>,
) -> Result<f64> {
    let (mut reader, _) = crate::library::open(path)?;
    let track = reader
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .context("No audio track")?;
    let id = track.id;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut seconds = 0.0;
    let mut buffer: Option<(SampleBuffer<f32>, u32, usize)> = None;
    loop {
        let packet = match reader.next_packet() {
            Ok(packet) => packet,
            Err(DecodeError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        let audio = decoder.decode(&packet)?;
        let spec = *audio.spec();
        let channels = spec.channels.count();
        if buffer.as_ref().is_none_or(|(buf, rate, count)| {
            *rate != spec.rate || *count != channels || buf.capacity() < audio.capacity() * channels
        }) {
            buffer = Some((
                SampleBuffer::new(audio.capacity() as u64, spec),
                spec.rate,
                channels,
            ));
        }
        let (buffer, _, _) = buffer.as_mut().unwrap();
        buffer.copy_interleaved_ref(audio);
        packet_samples(buffer.samples(), spec.rate, channels)?;
        seconds += (buffer.samples().len() / channels) as f64 / spec.rate as f64;
    }
    anyhow::ensure!(seconds > 0.0, "No decoded frames");
    Ok(seconds)
}

struct Bin {
    index: usize,
    hz: f64,
    band: usize,
    pitch: usize,
    mel: f64,
}

struct Spectrum {
    samples: Vec<f32>,
    scratch: Vec<Complex32>,
    taper: Vec<f32>,
    fft_work: Vec<Complex32>,
    planner: FftPlanner<f32>,
    rate: u32,
    channels: usize,
    windows: usize,
    values: Features,
    previous: Option<[f64; 26]>,
    levels: Vec<f64>,
    bins: Vec<Bin>,
    powers: Vec<f64>,
}

impl Default for Spectrum {
    fn default() -> Self {
        Self {
            samples: Vec::new(),
            scratch: Vec::new(),
            taper: Vec::new(),
            fft_work: Vec::new(),
            planner: FftPlanner::new(),
            rate: 0,
            channels: 0,
            windows: 0,
            values: Features::default(),
            previous: None,
            levels: Vec::new(),
            bins: Vec::new(),
            powers: Vec::new(),
        }
    }
}

impl Spectrum {
    fn push(&mut self, frame: &[f32], rate: u32) {
        if rate != self.rate || frame.len() != self.channels {
            self.samples.clear();
            self.rate = rate;
            self.channels = frame.len();
            let ideal = 2048.0 * rate as f64 / 22050.0;
            let size = 2_f64.powf(ideal.log2().round()).clamp(128.0, 16384.0) as usize;
            self.scratch.resize(size, Complex32::default());
            self.powers.resize(size / 2 + 1, 0.0);
            self.bins.clear();
            for index in 1..=size / 2 {
                let hz = index as f64 * rate as f64 / size as f64;
                if !(40.0..=10000.0).contains(&hz) {
                    continue;
                }
                let band =
                    [100., 250., 500., 1000., 2000., 4000.].partition_point(|&edge| edge <= hz);
                let pitch =
                    ((69.0 + 12.0 * (hz / 440.0).log2()).round() as i32).rem_euclid(12) as usize;
                let mel = 27.0 * (1.0 + hz / 700.0).ln() / (1.0_f64 + 10000.0 / 700.0).ln();
                self.bins.push(Bin {
                    index,
                    hz,
                    band,
                    pitch,
                    mel,
                });
            }
            self.taper = (0..size)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (size - 1) as f32).cos())
                .collect();
        }
        self.samples.extend_from_slice(frame);
        if self.samples.len() == self.scratch.len() * self.channels {
            self.measure();
            self.samples
                .drain(..(self.scratch.len() / 2) * self.channels);
        }
    }

    fn flush_short(&mut self) {
        if self.samples.is_empty() {
            return;
        }
        self.samples.resize(self.scratch.len() * self.channels, 0.0);
        self.measure();
    }

    fn measure(&mut self) {
        let rms2 = self
            .samples
            .iter()
            .map(|&x| f64::from(x).powi(2))
            .sum::<f64>()
            / self.samples.len() as f64;
        if !rms2.is_finite() || rms2 < 1e-9 {
            return;
        }
        let n = self.scratch.len();
        let fft = self.planner.plan_fft_forward(n);
        self.powers.fill(0.0);
        let mut centroid_num = 0.0;
        for channel in 0..self.channels {
            for (i, coeff) in self.scratch.iter_mut().enumerate() {
                *coeff = Complex32::new(
                    self.samples[i * self.channels + channel] * self.taper[i],
                    0.0,
                );
            }
            self.fft_work
                .resize(fft.get_inplace_scratch_len(), Complex32::default());
            fft.process_with_scratch(&mut self.scratch, &mut self.fft_work);
            for bin in &self.bins {
                self.powers[bin.index] += f64::from(self.scratch[bin.index].norm_sqr());
            }
        }
        let total = self.powers.iter().sum::<f64>();
        if !total.is_finite() || total <= f64::EPSILON {
            return;
        }
        let mut mel = [0.0; 26];
        let mut log_sum = 0.0;
        for bin in &self.bins {
            let power = self.powers[bin.index] / total;
            centroid_num += bin.hz * power;
            self.values.bands[bin.band] += power;
            self.values.chroma[bin.pitch] += power;
            log_sum += power.max(1e-16).ln();
            let left = bin.mel.floor() as usize;
            let fraction = bin.mel.fract();
            if (1..=26).contains(&left) {
                mel[left - 1] += power * (1.0 - fraction);
            }
            if left < 26 {
                mel[left] += power * fraction;
            }
        }
        let bins = self.bins.len() as f64;
        self.values.flatness += (log_sum / bins).exp() * bins;
        if let Some(prev) = self.previous {
            self.values.flux += mel
                .iter()
                .zip(prev)
                .map(|(a, b)| (a - b).max(0.0))
                .sum::<f64>();
        }
        self.previous = Some(mel);
        // DCT-II of log mel energies, excluding the overall level coefficient.
        let logs = mel.map(|x| x.max(1e-10).ln());
        for k in 1..=13 {
            let coefficient = logs
                .iter()
                .enumerate()
                .map(|(i, x)| x * (std::f64::consts::PI * k as f64 * (i as f64 + 0.5) / 26.0).cos())
                .sum::<f64>()
                / 13.0_f64.sqrt();
            self.values.mfcc[k - 1] += coefficient;
            self.values.mfcc_std[k - 1] += coefficient * coefficient;
        }
        self.levels.push(10.0 * rms2.log10());
        self.values.level_db += rms2;
        self.values.centroid_hz += centroid_num;
        self.windows += 1;
    }

    fn finish(mut self) -> Option<Features> {
        if self.windows == 0 {
            return None;
        }
        let count = self.windows as f64;
        let mut f = self.values;
        f.level_db = 10.0 * (f.level_db / count).log10();
        self.levels.sort_by(f64::total_cmp);
        f.dynamics_db = self.levels[self.windows * 9 / 10] - self.levels[self.windows / 10];
        f.centroid_hz /= count;
        f.flatness /= count;
        f.flux /= count;
        for x in f.bands.iter_mut().chain(&mut f.chroma).chain(&mut f.mfcc) {
            *x /= count;
        }
        for (second, mean) in f.mfcc_std.iter_mut().zip(f.mfcc) {
            *second = (*second / count - mean * mean).max(0.0).sqrt();
        }
        Some(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, rate: u32) -> Features {
        let mut spectrum = Spectrum::default();
        for i in 0..rate {
            let sample = 0.5 * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin();
            spectrum.push(&[sample, -sample], rate);
        }
        spectrum.finish().unwrap()
    }

    #[test]
    fn frequency_bands_and_antiphase_stereo() {
        let bass = tone(100.0, 44100);
        let treble = tone(6000.0, 48000);
        assert!((bass.centroid_hz - 100.0).abs() < 12.0);
        assert!((treble.centroid_hz - 6000.0).abs() < 12.0);
        assert!(bass.bands[0] + bass.bands[1] > 0.95);
        assert!(treble.bands[6] > 0.95);
        assert!((bass.level_db - treble.level_db).abs() < 0.1);
    }

    #[test]
    fn silence_has_no_features() {
        let mut spectrum = Spectrum::default();
        for _ in 0..4096 {
            spectrum.push(&[0.0], 22050);
        }
        assert!(spectrum.finish().is_none());
    }
}

#[test]
fn rhythm_needs_repeated_onsets() {
    let mut rhythm = Rhythm::default();
    rhythm.envelope = vec![0.5; 1200];
    assert!(rhythm.estimate().0.is_none());
    for i in (10..1200).step_by(50) {
        rhythm.envelope[i] = 1.0;
    }
    assert!((rhythm.estimate().0.unwrap() - 120.).abs() < 0.5);
    rhythm.envelope.truncate(200);
    assert!(rhythm.estimate().0.is_none());
}
