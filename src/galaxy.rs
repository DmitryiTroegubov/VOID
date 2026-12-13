use crate::cache::{Entry, Neighbor};
use nalgebra::{SMatrix, SVector};
type Vector = SVector<f64, 5>;

pub fn fallback(id: &str) -> [f64; 2] {
    let hash = id.bytes().fold(0xcbf29ce484222325u64, |hash, byte|
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3));
    [hash as u32, (hash >> 32) as u32].map(|value| 0.06 + 0.88 * f64::from(value) / f64::from(u32::MAX))
}

pub fn build(entries: &mut [Entry]) {
    let indices: Vec<_> = entries.iter().enumerate()
        .filter_map(|(i, e)| e.features.map(|f| (i, Vector::from_row_slice(&f)))).collect();
    if indices.is_empty() { return; }
    let count = indices.len() as f64;
    let mean = indices.iter().map(|(_, f)| f).fold(Vector::zeros(), |sum, f| sum + f) / count;
    let variance = indices.iter().map(|(_, f)| (f - mean).map(|x| x * x))
        .fold(Vector::zeros(), |sum, f| sum + f) / count;
    let inv = variance.map(|x| if x > 1e-16 { 1.0 / x.sqrt() } else { 0.0 });
    let weights = Vector::from_row_slice(&[1.0, 1.0, 1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0]).map(f64::sqrt);
    let vectors: Vec<_> = indices.iter().map(|(_, f)| (f - mean).component_mul(&inv).component_mul(&weights)).collect();
    let covariance = vectors.iter().fold(SMatrix::<f64, 5, 5>::zeros(), |sum, v| sum + v * v.transpose()) / count;
    let eigen = covariance.symmetric_eigen();
    let mut axes = [0, 1, 2, 3, 4];
    axes.sort_by(|&a, &b| eigen.eigenvalues[b].total_cmp(&eigen.eigenvalues[a]));
    let coords: Vec<_> = vectors.iter().map(|v| [axes[0], axes[1]].map(|axis| {
        let basis = eigen.eigenvectors.column(axis);
        let pivot = (0..5).max_by(|&a, &b| basis[a].abs().total_cmp(&basis[b].abs())).unwrap();
        v.dot(&basis) * basis[pivot].signum()
    })).collect();
    let span = [0, 1].map(|axis| coords.iter().fold((f64::INFINITY, f64::NEG_INFINITY),
        |(lo, hi), p| (lo.min(p[axis]), hi.max(p[axis]))));
    for (i, &(entry, raw)) in indices.iter().enumerate() {
        let mut distances: Vec<_> = vectors.iter().enumerate().filter(|(j, _)| *j != i)
            .map(|(j, vector)| (j, (vectors[i] - vector).norm())).collect();
        distances.sort_by(|(j, a), (k, b)| a.total_cmp(b).then_with(|| j.cmp(k)));
        let neighbors = distances.into_iter().take(3).map(|(j, distance)| {
            let (other, target) = indices[j];
            Neighbor { id: entries[other].id.clone(), distance,
                reason: explain((target - raw).component_mul(&inv)) }
        }).collect();
        entries[entry].position = [0, 1].map(|axis| {
            let (lo, hi) = span[axis];
            if hi - lo < 1e-8 { 0.5 } else { 0.06 + 0.88 * (coords[i][axis] - lo) / (hi - lo) }
        });
        entries[entry].neighbors = neighbors;
    }
}

fn explain(delta: Vector) -> String {
    let labels = ["level", "brightness", "bass", "mids", "treble"];
    let mut order = [0, 1, 2, 3, 4];
    order.sort_by(|&a, &b| delta[a].abs().total_cmp(&delta[b].abs()));
    let close: Vec<_> = order.into_iter().filter(|&i| delta[i].abs() <= 0.35)
        .take(2).map(|i| labels[i]).collect();
    if !close.is_empty() { return format!("Similar {}", close.join(" & ")); }
    let i = order[4];
    format!("{} {}", if delta[i] > 0.0 { "More" } else { "Less" }, labels[i])
}
