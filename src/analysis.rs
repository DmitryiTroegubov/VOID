use anyhow::{Context, Result};
use rustfft::{num_complex::Complex32, FftPlanner};
use std::{io::ErrorKind, path::Path};
use symphonia::core::{
    audio::SampleBuffer, codecs::{DecoderOptions, CODEC_TYPE_NULL},
    errors::Error as DecodeError,
};

pub type Features = [f64; 5];

pub fn analyze(path: &Path, seconds: Option<f64>) -> Result<(Features, f64)> {
    let mut features = Spectrum::default();
    let duration = seconds.map_or_else(|| decode(path, |_, _, _| Ok(())), Ok)?;
    let ranges = [0.2, 0.5, 0.8].map(|fraction| {
        let start = (duration * fraction - 2.0).clamp(0.0, (duration - 4.0).max(0.0));
        start..start + 4.0
    });
    let mut elapsed = 0.0;
    let actual_duration = decode(path, |samples, rate, channels| {
        let frame_time = 1.0 / rate as f64;
        for (offset, frame) in samples.chunks_exact(channels).enumerate() {
            let time = elapsed + offset as f64 * frame_time;
            if ranges.iter().any(|range| range.contains(&time)) {
                features.push(frame, rate);
            } else {
                features.samples.clear();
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
                if features.windows >= 32 { break; }
                features.push(frame, rate);
            }
            Ok(())
        })?;
    }
    if features.windows == 0 { features.flush_short(); }
    Ok((features.finish().context("No measurable audio")?, actual_duration))
}

fn decode(path: &Path, mut packet_samples: impl FnMut(&[f32], u32, usize) -> Result<()>) -> Result<f64> {
    let (mut reader, _) = crate::library::open(path)?;
    let track = reader.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .context("No audio track")?;
    let id = track.id;
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut seconds = 0.0;
    let mut buffer: Option<(SampleBuffer<f32>, u32, usize)> = None;
    loop {
        let packet = match reader.next_packet() {
            Ok(packet) => packet,
            Err(DecodeError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != id { continue; }
        let audio = decoder.decode(&packet)?;
        let spec = *audio.spec();
        let channels = spec.channels.count();
        if buffer.as_ref().is_none_or(|(buf, rate, count)| {
            *rate != spec.rate || *count != channels || buf.capacity() < audio.capacity() * channels
        }) {
            buffer = Some((SampleBuffer::new(audio.capacity() as u64, spec), spec.rate, channels));
        }
        let (buffer, _, _) = buffer.as_mut().unwrap();
        buffer.copy_interleaved_ref(audio);
        packet_samples(buffer.samples(), spec.rate, channels)?;
        seconds += (buffer.samples().len() / channels) as f64 / spec.rate as f64;
    }
    anyhow::ensure!(seconds > 0.0, "No decoded frames");
    Ok(seconds)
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
}

impl Default for Spectrum {
    fn default() -> Self {
        Self { samples: Vec::new(), scratch: Vec::new(), taper: Vec::new(), fft_work: Vec::new(),
            planner: FftPlanner::new(), rate: 0, channels: 0, windows: 0, values: [0.0; 5] }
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
            self.taper = (0..size).map(|i| 0.5 - 0.5 *
                (std::f32::consts::TAU * i as f32 / (size - 1) as f32).cos()).collect();
        }
        self.samples.extend_from_slice(frame);
        if self.samples.len() == self.scratch.len() * self.channels {
            self.measure();
            self.samples.drain(..(self.scratch.len() / 2) * self.channels);
        }
    }

    fn flush_short(&mut self) {
        if self.samples.is_empty() { return; }
        self.samples.resize(self.scratch.len() * self.channels, 0.0);
        self.measure();
    }

    fn measure(&mut self) {
        let rms2 = self.samples.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>()
            / self.samples.len() as f64;
        if !rms2.is_finite() || rms2 < 1e-9 { return; }
        let n = self.scratch.len();
        let fft = self.planner.plan_fft_forward(n);
        let mut bands = [0.0; 3];
        let mut centroid_num = 0.0;
        for channel in 0..self.channels {
            for (i, coeff) in self.scratch.iter_mut().enumerate() {
                *coeff = Complex32::new(self.samples[i * self.channels + channel] * self.taper[i], 0.0);
            }
            self.fft_work.resize(fft.get_inplace_scratch_len(), Complex32::default());
            fft.process_with_scratch(&mut self.scratch, &mut self.fft_work);
            for (bin, coeff) in self.scratch[..=n / 2].iter().enumerate() {
                let hz = bin as f64 * self.rate as f64 / n as f64;
                if !(40.0..=10000.0).contains(&hz) { continue; }
                let index = if hz < 250.0 { 0 } else if hz < 4000.0 { 1 } else { 2 };
                let power = f64::from(coeff.norm_sqr());
                bands[index] += power;
                centroid_num += hz * power;
            }
        }
        let total = bands.iter().sum::<f64>();
        if !total.is_finite() || total <= f64::EPSILON { return; }
        self.values[0] += rms2;
        self.values[1] += centroid_num / total;
        for (i, power) in bands.into_iter().enumerate() { self.values[i + 2] += power / total; }
        self.windows += 1;
    }

    fn finish(mut self) -> Option<Features> {
        if self.windows == 0 { return None; }
        self.values.iter_mut().for_each(|x| *x /= self.windows as f64);
        self.values[0] = 10.0 * self.values[0].log10();
        Some(self.values)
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
        assert!((bass[1] - 100.0).abs() < 12.0);
        assert!((treble[1] - 6000.0).abs() < 12.0);
        assert!(bass[2] > 0.95);
        assert!(treble[4] > 0.95);
        assert!((bass[0] - treble[0]).abs() < 0.1);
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
