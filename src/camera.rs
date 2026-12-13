use ratatui::layout::Rect;
pub type Point = [f64; 3];

#[derive(Clone, Copy)]
pub struct Camera {
    pub yaw: f64,
    pub pitch: f64,
    pub zoom: f64,
    pub pan: [f64; 2],
    pub pivot: Point,
    framing: Option<([f64; 2], [f64; 2])>,
    focused: bool,
}
impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: -0.36,
            pitch: 0.32,
            zoom: 1.,
            pan: [0.; 2],
            pivot: [0.5; 3],
            framing: None,
            focused: false,
        }
    }
}
impl Camera {
    pub fn rotate(&mut self, dx: f64, dy: f64) {
        self.yaw += dx;
        self.pitch = (self.pitch + dy).clamp(-1.52, 1.52);
    }
    pub fn scale(&mut self, k: f64) {
        self.zoom = (self.zoom * k).clamp(0.25, 10.);
    }
    pub fn focus(&mut self, point: Point) {
        self.pivot = point;
        self.focused = true;
        self.framing = None;
        self.pan = [0.; 2];
    }
    fn view(&self, point: Point) -> [f64; 2] {
        let [x, y, z] = std::array::from_fn(|i| point[i] - self.pivot[i]);
        let (s, c) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let depth = x * s + z * c;
        let factor = 3. / (3. - depth * cp - y * sp);
        [(x * c - z * s) * factor, -(y * cp - depth * sp) * factor]
    }

    // Fit the entire point cloud before applying user zoom. Limit stretching on
    // near-flat projections, and keep the selected pivot fixed in focus mode.
    pub fn fit(&mut self, points: impl Iterator<Item = Point>, area: Rect) {
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for point in points {
            let p = self.view(point);
            for k in 0..2 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        if !lo[0].is_finite() {
            self.framing = None;
            return;
        }
        let mid = if self.focused {
            [0.; 2]
        } else {
            std::array::from_fn(|k| (lo[k] + hi[k]) * 0.5)
        };
        let sx = area.width.saturating_sub(9).max(1) as f64 / (hi[0] - lo[0]).max(0.32);
        let sy = area.height.saturating_sub(4).max(1) as f64 / (hi[1] - lo[1]).max(0.32);
        let base = sx.min(2. * sy);
        self.framing = Some((mid, [sx.min(2.1 * base), sy.min(base)]));
    }
    pub fn project(&self, point: Point, area: Rect) -> [f64; 2] {
        let p = self.view(point);
        let w = area.width.saturating_sub(1) as f64;
        let h = area.height.saturating_sub(1) as f64;
        let (mid, scale) = self.framing.unwrap_or(([0.; 2], [w, h]));
        [
            w * 0.5 + self.pan[0] + (p[0] - mid[0]) * scale[0] * self.zoom,
            h * 0.5 + self.pan[1] + (p[1] - mid[1]) * scale[1] * self.zoom,
        ]
    }
    pub fn cell(&self, point: Point, area: Rect) -> Option<(u16, u16)> {
        let [x, y] = self.project(point, area).map(f64::round);
        (x >= 0. && y >= 0. && x < area.width as f64 && y < area.height as f64)
            .then_some((x as u16, y as u16))
    }
}
