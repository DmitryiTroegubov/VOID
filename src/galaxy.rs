use crate::{
    analysis::Features,
    cache::{Entry, Neighbor},
};
use nalgebra::DMatrix;
pub fn fallback(id: &str) -> [f64; 2] {
    let hash = id.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    [hash as u32, (hash >> 32) as u32]
        .map(|value| 0.06 + 0.88 * f64::from(value) / f64::from(u32::MAX))
}

const NAMES: [&str; 6] = [
    "Timbre", "Rhythm", "Energy", "Spectrum", "Harmony", "Texture",
];
const WEIGHTS: [f64; 6] = [0.30, 0.25, 0.15, 0.15, 0.10, 0.05];

fn groups(f: &Features) -> [Vec<f64>; 6] {
    // Fixed scales keep pair scores independent of the library.
    [
        f.mfcc
            .iter()
            .map(|x| x / 3.)
            .chain(f.mfcc_std.iter().map(|x| x / 1.6))
            .collect(),
        if f.pulse.iter().any(|&x| x > 0.) || f.bpm.is_some() {
            // The first value is optional tempo. Remaining components are a unit pulse vector.
            std::iter::once(f.bpm.unwrap_or(0.) / 30.)
                .chain(f.pulse.iter().map(|x| x * 1.6))
                .collect()
        } else {
            Vec::new()
        },
        vec![f.level_db / 6., f.dynamics_db / 4.],
        f.bands
            .iter()
            .map(|x| x / 0.09)
            .chain([f.centroid_hz / 450.])
            .collect(),
        f.chroma.iter().map(|x| x / 0.055).collect(),
        vec![f.flatness.sqrt() / 0.11, f.flux / 0.09],
    ]
}

fn score(d2: f64) -> f64 {
    100. * (-0.5 * d2).exp()
}

pub struct Comparison {
    pub distance: f64,
    parts: [Option<f64>; 6],
}

impl Comparison {
    pub fn percent(&self) -> f64 {
        score(self.distance.powi(2))
    }
    fn reason(&self) -> String {
        let mut ranked: Vec<_> = self
            .parts
            .iter()
            .enumerate()
            .filter_map(|(i, &part)| part.map(|v| (i, v)))
            .collect();
        ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
        let (best, low) = ranked[0];
        let (worst, high) = *ranked.last().unwrap();
        if high < 0.01 {
            return "Near-identical profiles".into();
        }
        format!(
            "Closest {} {:.0}% / {} {:.0}%",
            NAMES[best],
            score(low),
            NAMES[worst],
            score(high)
        )
    }
    pub fn lines(&self, a: &Features, b: &Features) -> Vec<String> {
        let tempo = |f: &Features| {
            f.bpm
                .map_or_else(|| "unknown".into(), |v| format!("{v:.1}"))
        };
        let mut lines = vec![
            format!(
                "Similarity {:.1}% | distance {:.3}",
                self.percent(),
                self.distance
            ),
            format!(
                "BPM {} / {}   confidence {:.0}% / {:.0}%",
                tempo(a),
                tempo(b),
                100. * a.confidence,
                100. * b.confidence
            ),
            format!("Level {:.1} / {:.1} dBFS", a.level_db, b.level_db),
            format!("Brightness {:.0} / {:.0} Hz", a.centroid_hz, b.centroid_hz),
            format!(
                "Bass {:.1}% / {:.1}%",
                100. * (a.bands[0] + a.bands[1]),
                100. * (b.bands[0] + b.bands[1])
            ),
        ];
        for (name, part) in NAMES.iter().zip(self.parts) {
            lines.push(match part {
                Some(d) => format!(
                    "{name:<10} {:5.1}%  {}",
                    score(d),
                    "■".repeat((score(d) / 5.).round() as usize)
                ),
                None => format!("{name:<10} excluded (weak pulse)"),
            });
        }
        lines.push(self.reason());
        lines
    }
}

pub fn compare(a: &Features, b: &Features) -> Comparison {
    measure(&groups(a), &groups(b))
}

fn measure(a: &[Vec<f64>; 6], b: &[Vec<f64>; 6]) -> Comparison {
    let mut total = 0.;
    let mut weight = 0.;
    let parts = std::array::from_fn(|i| {
        if a[i].is_empty() || b[i].is_empty() {
            return None;
        }
        let d = if i == 1 {
            let pulse_distance = a[i][1..]
                .iter()
                .zip(&b[i][1..])
                .map(|(x, y)| (x - y).powi(2))
                .sum::<f64>();
            if a[i][0] > 0. && b[i][0] > 0. {
                0.4 * (a[i][0] - b[i][0]).powi(2) + 0.6 * pulse_distance
            } else {
                pulse_distance
            }
        } else {
            a[i].iter()
                .zip(&b[i])
                .map(|(x, y)| (x - y).powi(2))
                .sum::<f64>()
                / a[i].len() as f64
        };
        total += WEIGHTS[i] * d;
        weight += WEIGHTS[i];
        Some(d)
    });
    Comparison {
        distance: (total / weight).sqrt(),
        parts,
    }
}

pub fn build(entries: &mut [Entry]) {
    let valid: Vec<_> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| e.features.as_ref().map(|f| (i, groups(f))))
        .collect();
    if valid.is_empty() {
        return;
    }
    let tempos: Vec<_> = valid
        .iter()
        .filter_map(|(_, g)| g[1].first().copied().filter(|x| *x > 0.))
        .collect();
    let mean = tempos.iter().sum::<f64>() / tempos.len().max(1) as f64;
    let mut rows = Vec::new();
    for (_, groups) in &valid {
        for (i, (group, w)) in groups.iter().zip(WEIGHTS).enumerate() {
            if i == 1 {
                let tempo = group.first().copied().filter(|x| *x > 0.).unwrap_or(mean);
                rows.push(tempo * (w * 0.4).sqrt());
                for k in 1..=18 {
                    rows.push(group.get(k).copied().unwrap_or(0.) * (w * 0.6).sqrt());
                }
            } else {
                let scale = (w / group.len() as f64).sqrt();
                rows.extend(group.iter().map(|x| x * scale));
            }
        }
    }
    let size = rows.len() / valid.len();
    let mut matrix = DMatrix::from_row_slice(valid.len(), size, &rows);
    for mut column in matrix.column_iter_mut() {
        let average = column.sum() / valid.len() as f64;
        column.add_scalar_mut(-average);
    }
    let eigen = (matrix.transpose() * &matrix).symmetric_eigen();
    let mut axes: Vec<_> = (0..size).collect();
    axes.sort_by(|&a, &b| eigen.eigenvalues[b].total_cmp(&eigen.eigenvalues[a]));
    let coords = [axes[0], axes[1], axes[2]].map(|axis| {
        let basis = eigen.eigenvectors.column(axis);
        let sign = basis[basis.iamax()].signum();
        (&matrix * basis) * sign
    });
    let span = coords.each_ref().map(|v| (v.min(), v.max()));
    let scale = span.iter().map(|(lo, hi)| hi - lo).fold(1e-9, f64::max);
    for (i, (entry, profile)) in valid.iter().enumerate() {
        let mut links: Vec<_> = valid
            .iter()
            .filter(|(j, _)| j != entry)
            .map(|(j, other)| (*j, measure(profile, other)))
            .collect();
        links.sort_by(|a, b| a.1.distance.total_cmp(&b.1.distance));
        entries[*entry].neighbors = links
            .into_iter()
            .take(3)
            .map(|(j, c)| Neighbor {
                id: entries[j].id.clone(),
                distance: c.distance,
                reason: c.reason(),
            })
            .collect();
        entries[*entry].depth = 0.5 + 0.88 * (coords[2][i] - (span[2].0 + span[2].1) * 0.5) / scale;
        entries[*entry].position = [0, 1].map(|axis| {
            let (lo, hi) = span[axis];
            0.5 + 0.88 * (coords[axis][i] - (lo + hi) * 0.5) / scale
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pulse_matters_without_bpm() {
        let mut a = Features::default();
        a.pulse[2] = 1.;
        let mut b = Features::default();
        b.pulse[12] = 1.;
        assert_eq!(compare(&a, &a).percent(), 100.);
        assert!(compare(&a, &b).percent() < compare(&a, &a).percent());
        assert!(compare(&a, &b).parts[1].is_some());
    }
    #[test]
    fn uncertain_tempo_is_excluded() {
        let a = Features::default();
        let b = Features {
            bpm: Some(120.),
            ..a
        };
        assert_eq!(compare(&a, &b).percent(), 100.);
        assert!(compare(&a, &b).parts[1].is_none());
        let c = Features {
            bpm: Some(180.),
            ..a
        };
        assert!(compare(&b, &c).percent() < 100.);
        assert_eq!(compare(&b, &c).percent(), compare(&c, &b).percent());
    }
}
