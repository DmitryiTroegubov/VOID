use ratatui::{
    layout::Rect,
    style::{Color, Style},
    widgets::Paragraph,
    Frame,
};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
};

const SIDE: usize = 512;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Hd,
    Pixels,
    Ascii,
}
struct Cover(Vec<u8>);

#[cfg(windows)]
fn decode(bytes: &[u8]) -> Option<Cover> {
    use windows::Win32::{Graphics::Imaging::*, System::Com::*};
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    // WIC borrows the byte slice until the decoder and stream drop. Only RGB data
    // leaves this thread, and all COM objects drop before the apartment.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _apartment = Apartment;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 48_000_000 {
            return None;
        }
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &frame,
                SIDE as u32,
                SIDE as u32,
                WICBitmapInterpolationModeFant,
            )
            .ok()?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat24bppRGB, &scaler).ok()?;
        let mut pixels = vec![0; SIDE * SIDE * 3];
        source
            .CopyPixels(std::ptr::null(), (SIDE * 3) as u32, &mut pixels)
            .ok()?;
        Some(Cover(pixels))
    }
}

#[cfg(target_os = "macos")]
mod apple;
#[cfg(target_os = "macos")]
use apple::decode;
#[cfg(not(any(windows, target_os = "macos")))]
fn decode(_: &[u8]) -> Option<Cover> {
    None
}

fn load(path: &Path) -> Option<Cover> {
    if let Some(cover) = crate::library::embedded_cover(path).and_then(|bytes| decode(&bytes)) {
        return Some(cover);
    }
    for stem in [
        path.file_stem()?,
        "cover".as_ref(),
        "folder".as_ref(),
        "front".as_ref(),
    ] {
        for extension in [".jpg", ".jpeg", ".png"] {
            let mut name = stem.to_os_string();
            name.push(extension);
            let image = path.with_file_name(name);
            if image
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 16 * 1024 * 1024)
            {
                if let Some(cover) = std::fs::read(image).ok().and_then(|bytes| decode(&bytes)) {
                    return Some(cover);
                }
            }
        }
    }
    None
}

#[derive(Default)]
pub struct Artwork {
    mode: Mode,
    pending: Option<Receiver<Option<Cover>>>,
    cover: Option<Cover>,
    size: (u16, u16),
    cells: Vec<(char, Style)>,
}
impl Artwork {
    pub fn cycle(&mut self) {
        self.mode = match self.mode {
            Mode::Hd => Mode::Pixels,
            Mode::Pixels => Mode::Ascii,
            Mode::Ascii => Mode::Hd,
        };
        self.size = (0, 0);
    }
    pub fn mode(&self) -> &'static str {
        match self.mode {
            Mode::Hd => "HD",
            Mode::Pixels => "PIXEL",
            Mode::Ascii => "ASCII",
        }
    }
    pub fn request(&mut self, path: &Path) {
        let (tx, rx) = mpsc::channel();
        let path = path.to_owned();
        // Replacing the receiver discards any late result from the previous song.
        *self = Self {
            mode: self.mode,
            pending: Some(rx),
            ..Self::default()
        };
        let _ = std::thread::Builder::new()
            .name("void-cover".into())
            .spawn(move || {
                let _ = tx.send(load(&path));
            });
    }
    pub fn visible(&self) -> bool {
        self.pending() || self.cover.is_some()
    }
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn poll(&mut self) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(cover) => self.cover = cover,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.cover = None,
            }
            self.pending = None;
        }
    }
    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let height = area.height.min(area.width / 2).min((SIDE / 4) as u16);
        if height == 0 {
            return;
        }
        let width = 2 * height;
        let x = area.x + (area.width - width) / 2;
        let y = area.y + (area.height - height) / 2;
        let Some(cover) = &self.cover else {
            let label = if self.pending() {
                "READING ART"
            } else {
                "NO COVER"
            };
            frame.render_widget(
                Paragraph::new(label)
                    .centered()
                    .style(Style::default().fg(Color::DarkGray)),
                Rect::new(area.x, area.y + area.height / 2, area.width, 1),
            );
            return;
        };
        if self.size != (width, height) {
            self.size = (width, height);
            self.cells = cover.render(width as usize, height as usize, self.mode);
        }
        let buffer = frame.buffer_mut();
        for (i, &(ch, style)) in self.cells.iter().enumerate() {
            buffer[(
                x + (i % width as usize) as u16,
                y + (i / width as usize) as u16,
            )]
                .set_char(ch)
                .set_style(style);
        }
    }
}

type Pixel = (u8, u8, u8, u8);

// Each glyph has eight independently addressable dots but only two colors.
// Split along the widest channel (including luminance) to keep chromatic edges.
fn braille(tile: [Pixel; 8]) -> (char, Style) {
    const DOT: [u8; 8] = [1, 8, 2, 16, 4, 32, 64, 128];
    let channels = tile.map(|(r, g, b, l)| [r, g, b, l]);
    let mut lo = [255; 4];
    let mut hi = [0; 4];
    for p in channels {
        for c in 0..4 {
            lo[c] = lo[c].min(p[c]);
            hi[c] = hi[c].max(p[c]);
        }
    }
    let axis = (0..4).max_by_key(|&i| hi[i] - lo[i]).unwrap();
    let threshold = lo[axis] + (hi[axis] - lo[axis]) / 2;
    let mut sums = [[0u16; 3]; 2];
    let mut counts = [0u16; 2];
    let mut mask = 0;
    for (i, p) in channels.iter().enumerate() {
        let group = usize::from(p[axis] > threshold);
        if group == 1 {
            mask |= DOT[i];
        }
        counts[group] += 1;
        for (sum, &v) in sums[group].iter_mut().zip(p) {
            *sum += u16::from(v);
        }
    }
    let avg = |i: usize| {
        let [r, g, b] = sums[i].map(|v| (v / counts[i].max(1)) as u8);
        Color::Rgb(r, g, b)
    };
    if mask == 0 {
        return (' ', Style::default().bg(avg(0)));
    }
    // Dots cover less than half a cell. Blend the average into the background.
    let [r, g, b] = std::array::from_fn(|c| {
        ((sums[0][c] / counts[0] + (sums[0][c] + sums[1][c]) / 8) / 2) as u8
    });
    (
        char::from_u32(0x2800 + u32::from(mask)).unwrap(),
        Style::default().fg(avg(1)).bg(Color::Rgb(r, g, b)),
    )
}

impl Cover {
    fn render(&self, width: usize, height: usize, mode: Mode) -> Vec<(char, Style)> {
        if mode == Mode::Ascii {
            return self.raster(width, height);
        }
        let step = if mode == Mode::Hd { 2 } else { 1 };
        let pixels = self.sample(width * step, height * step * 2);
        let mut cells = Vec::with_capacity(width * height);
        let color = |(r, g, b, _): Pixel| Color::Rgb(r, g, b);
        for y in 0..height {
            for x in 0..width {
                let offset = (y * 2 * step * width + x) * step;
                if mode == Mode::Pixels {
                    cells.push((
                        '▀',
                        Style::default()
                            .fg(color(pixels[offset]))
                            .bg(color(pixels[offset + width])),
                    ));
                } else {
                    let tile: [Pixel; 8] =
                        std::array::from_fn(|i| pixels[offset + (i / 2) * width * 2 + i % 2]);
                    cells.push(braille(tile));
                }
            }
        }
        cells
    }
    fn sample(&self, width: usize, height: usize) -> Vec<Pixel> {
        debug_assert!(width <= SIDE && height <= SIDE);
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let mut rgb = [0u32; 3];
                let mut count = 0;
                for row in y * SIDE / height..(y + 1) * SIDE / height {
                    for col in x * SIDE / width..(x + 1) * SIDE / width {
                        let offset = (row * SIDE + col) * 3;
                        for (channel, v) in rgb.iter_mut().enumerate() {
                            *v += self.0[offset + channel] as u32;
                        }
                        count += 1;
                    }
                }
                let [r, g, b] = rgb.map(|v| (v / count) as u8);
                let light = (0.213 * r as f32 + 0.715 * g as f32 + 0.072 * b as f32) as u8;
                pixels.push((r, g, b, light));
            }
        }
        pixels
    }
    fn raster(&self, width: usize, height: usize) -> Vec<(char, Style)> {
        let pixels = self.sample(width, height);
        let mut levels: Vec<_> = pixels.iter().map(|p| p.3).collect();
        levels.sort_unstable();
        let low = levels[levels.len() / 50] as f32;
        let range = (levels[levels.len() * 49 / 50] as f32 - low).max(24.);
        let ramp = b" .:;=+*oxOX#%@";
        pixels
            .into_iter()
            .map(|(r, g, b, light)| {
                let intensity = ((light as f32 - low) / range).clamp(0., 1.).sqrt();
                let ch = ramp[(intensity * (ramp.len() - 1) as f32).round() as usize] as char;
                let bright = |v: u8| v.saturating_add(42);
                let style = Style::default()
                    .fg(Color::Rgb(bright(r), bright(g), bright(b)))
                    .bg(Color::Rgb(r / 3, g / 3, b / 3));
                (ch, style)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hd_dots_and_half_blocks() {
        let mut tile = [(0, 0, 0, 0); 8];
        tile[0] = (255, 255, 255, 255);
        tile[7] = tile[0];
        assert_eq!(braille(tile).0, '⢁');
        let mut data = vec![0; SIDE * SIDE * 3];
        data[..SIDE * SIDE * 3 / 2].fill(255);
        let (ch, style) = Cover(data).render(1, 1, Mode::Pixels)[0];
        assert_eq!(ch, '▀');
        assert_eq!(style.fg, Some(Color::Rgb(255, 255, 255)));
        assert_eq!(style.bg, Some(Color::Rgb(0, 0, 0)));
    }
    #[test]
    fn ascii_has_contrast_and_correct_size() {
        let mut data = vec![0; SIDE * SIDE * 3];
        data[SIDE * SIDE * 3 / 2..].fill(255);
        let cells = Cover(data).raster(32, 16);
        assert_eq!(cells.len(), 512);
        assert_eq!(cells[0].0, ' ');
        assert_eq!(cells[511].0, '@');
    }
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn corrupt_cover_is_ignored() {
        assert!(decode(b"broken image").is_none());
    }

    #[test]
    fn late_result_cannot_replace_current_art() {
        let mut art = Artwork::default();
        let (tx, rx) = mpsc::channel();
        art.pending = Some(rx);
        art.request(Path::new("missing.mp3"));
        assert!(tx.send(Some(Cover(vec![]))).is_err());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn fallback_after_corrupt_sidecar() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("song.flac");
        std::fs::write(&path, b"invalid")?;
        std::fs::write(root.path().join("song.jpg"), b"invalid")?;
        // 1x1 RGB, stored as a PNG fixture.
        std::fs::write(
            root.path().join("cover.png"),
            [
                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0,
                1, 8, 2, 0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99,
                240, 21, 79, 6, 0, 1, 124, 0, 200, 55, 120, 107, 110, 0, 0, 0, 0, 73, 69, 78, 68,
                174, 66, 96, 130,
            ],
        )?;
        let picture = load(&path).expect("fallback should decode");
        assert_eq!(&picture.0[..3], &[77, 23, 99]);
        Ok(())
    }
}
