use crate::artwork::Artwork;
use crate::{
    cache, galaxy,
    library::{self, Tags},
    player::Player,
};
use crate::{
    camera::{Camera, Point},
    playlists::{self, Playlist},
};
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph},
    Frame, Terminal,
};
use ratatui::{
    symbols::Marker,
    widgets::canvas::{Canvas, Line as Segment},
};
use std::{
    collections::HashMap,
    io::{self, stdout},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const DIM: Color = Color::Rgb(111, 161, 132);
const INK: Color = Color::Rgb(187, 231, 201);
const CYAN: Color = Color::Rgb(142, 255, 179);
const MINT: Color = Color::Rgb(255, 187, 107);
const PURPLE: Color = Color::Rgb(116, 203, 154);

pub(crate) struct Track {
    pub depth: f64,
    pub(crate) path: PathBuf,
    pub(crate) id: String,
    pub(crate) tags: Tags,
    pub(crate) position: [f64; 2],
    pub(crate) indexed: bool,
    pub(crate) features: Option<crate::analysis::Features>,
    pub(crate) neighbors: Vec<(usize, cache::Neighbor)>,
    search: String,
}

pub struct App {
    pub(crate) tracks: Vec<Track>,
    visible: Vec<usize>,
    selection: Option<usize>,
    library: bool,
    searching: bool,
    query: String,
    pub(crate) player: Player,
    message: String,
    diagnostics: Vec<String>,
    map: Rect,
    comparison: Option<usize>,
    lists: Vec<Playlist>,
    list: usize,
    camera: Camera,
    art: Artwork,
    expanded: bool,
    labels: bool,
    neighborhood: bool,
    branches: Vec<(Rect, usize)>,
    history: Vec<usize>,
    acoustic: bool,
    axes: bool,
    help: bool,
    drag: Option<(u16, u16)>,
    last_click: Option<(usize, Instant)>,
    list_area: Rect,
    offset: usize,
}

impl App {
    pub fn load(root: &Path) -> Self {
        let (files, mut diagnostics) = library::scan(root);
        let read = cache::read(root);
        let cache = match read {
            Ok(data) => data,
            Err(err) => {
                diagnostics.push(format!("Index: {err:#}"));
                None
            }
        };
        let map_current = cache.as_ref().is_some_and(cache::Cache::map_current);
        let lookup = cache.as_ref().map(cache::Cache::by_id).unwrap_or_default();
        let mut tracks = Vec::new();
        let mut old_edges = Vec::new();
        for file in files {
            let entry = lookup
                .get(file.id.as_str())
                .filter(|e| e.stamp == file.stamp);
            let mut probe_error = None;
            let tags =
                entry
                    .map(|e| e.tags.clone())
                    .unwrap_or_else(|| match library::open(&file.path) {
                        Ok((_, tags)) => tags,
                        Err(err) => {
                            probe_error = Some(format!("{err:#}"));
                            Tags::fallback(&file.path)
                        }
                    });
            if let Some(error) = entry.and_then(|e| e.error.clone()).or(probe_error) {
                diagnostics.push(format!("{}: {error}", file.id));
            }
            let indexed = map_current && entry.is_some_and(|e| e.features.is_some());
            let position = if indexed {
                entry.unwrap().position
            } else {
                galaxy::fallback(&file.id)
            };
            let search = format!(
                "{} {} {}",
                tags.artist,
                tags.title,
                file.path.file_name().unwrap_or_default().to_string_lossy()
            )
            .to_lowercase();
            old_edges.push(if indexed {
                entry.unwrap().neighbors.clone()
            } else {
                Vec::new()
            });
            tracks.push(Track {
                depth: entry.map_or(0.5, |e| e.depth),
                path: file.path,
                id: file.id,
                tags,
                position,
                indexed,
                features: entry.and_then(|e| e.features),
                neighbors: Vec::new(),
                search,
            });
        }
        let ids: HashMap<_, _> = tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.indexed)
            .map(|(i, t)| (t.id.clone(), i))
            .collect();
        for (track, edges) in tracks.iter_mut().zip(old_edges) {
            track.neighbors = edges
                .into_iter()
                .filter_map(|edge| ids.get(&edge.id).map(|&target| (target, edge)))
                .collect();
        }
        let mut app = Self {
            tracks,
            visible: Vec::new(),
            selection: None,
            library: false,
            searching: false,
            query: String::new(),
            player: Player::default(),
            message: String::new(),
            diagnostics,
            map: Rect::default(),
            comparison: None,
            lists: vec![],
            list: 0,
            camera: Camera::default(),
            art: Artwork::default(),
            expanded: false,
            labels: true,
            neighborhood: false,
            branches: vec![],
            history: vec![],
            acoustic: false,
            axes: false,
            help: false,
            drag: None,
            last_click: None,
            list_area: Rect::default(),
            offset: 0,
        };
        match playlists::load(root, &app) {
            Ok(lists) => app.lists = lists,
            Err(e) => app.diagnostics.push(e.to_string()),
        }
        app.update_filter();
        app
    }

    pub fn summary(&self) -> String {
        let indexed = self.tracks.iter().filter(|track| track.indexed).count();
        let mut text = format!(
            "{} tracks | {} mapped | {} without map",
            self.tracks.len(),
            indexed,
            self.tracks.len() - indexed
        );
        if indexed < self.tracks.len() {
            text.push_str(" | void index <folder>");
        }
        for diagnostic in &self.diagnostics {
            text.push('\n');
            text.push_str(diagnostic);
        }
        text
    }

    fn update_filter(&mut self) {
        let query = self.query.to_lowercase();
        self.visible = if self.list == 0 {
            (0..self.tracks.len()).collect()
        } else {
            self.lists[self.list - 1].tracks.clone()
        };
        self.visible.retain(|&i| {
            query
                .split_whitespace()
                .all(|word| self.tracks[i].search.contains(word))
        });
        if self.list == 0 {
            self.visible.sort_by(|&a, &b| {
                let a = &self.tracks[a];
                let b = &self.tracks[b];
                a.tags
                    .artist
                    .to_lowercase()
                    .cmp(&b.tags.artist.to_lowercase())
                    .then_with(|| {
                        a.tags
                            .title
                            .to_lowercase()
                            .cmp(&b.tags.title.to_lowercase())
                    })
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        if self
            .selection
            .is_none_or(|selected| !self.visible.contains(&selected))
        {
            self.selection = self.visible.first().copied();
        }
    }

    fn leave_search(&mut self) {
        self.searching = false;
        self.query.clear();
        self.update_filter();
    }

    fn play(&mut self) {
        if let Some(i) = self.selection {
            let track = &self.tracks[i];
            match self.player.play(i, &track.path, track.tags.seconds) {
                Ok(()) => {
                    self.art.request(&track.path);
                    self.message.clear();
                }
                Err(err) => self.message = format!("{}: {err:#}", track.id),
            }
        }
    }

    fn list_step(&mut self, step: isize) {
        if let Some(row) = self.visible.iter().position(|&i| Some(i) == self.selection) {
            self.selection = self
                .visible
                .get(row.saturating_add_signed(step).min(self.visible.len() - 1))
                .copied();
        }
    }

    fn position(&self, i: usize) -> Point {
        let t = &self.tracks[i];
        if self.acoustic && t.indexed {
            if let Some(f) = t.features {
                return [
                    f.bpm.map_or(0.5, |b| ((b - 60.) / 140.).clamp(0., 1.)),
                    ((f.level_db + 42.) / 42.).clamp(0., 1.),
                    ((f.centroid_hz.max(80.) / 80.).log2() / 7.).clamp(0., 1.),
                ];
            }
        }
        [t.position[0], t.position[1], t.depth]
    }
    fn links(&self, i: usize) -> impl Iterator<Item = &(usize, cache::Neighbor)> {
        self.tracks[i]
            .neighbors
            .iter()
            .filter(|(j, _)| self.list == 0 || self.visible.contains(j))
    }
    fn follow(&mut self, target: usize) {
        if let Some(i) = self.selection.filter(|&i| i != target) {
            if self.history.len() >= 128 {
                self.history.remove(0);
            }
            self.history.push(i);
        }
        self.selection = Some(target);
        if !self.neighborhood {
            self.reveal();
        }
    }
    fn focus(&mut self) {
        if let Some(i) = self.selection {
            self.camera.focus(self.position(i));
        }
    }
    fn reveal(&mut self) {
        if self
            .selection
            .is_some_and(|i| self.camera.cell(self.position(i), self.map).is_none())
        {
            self.focus();
        }
    }
    fn mouse(&mut self, event: MouseEvent) {
        use MouseEventKind::*;
        if self.comparison.is_some() || self.help || self.expanded {
            return;
        }
        let (x, y) = (event.column, event.row);
        let pos = ratatui::layout::Position::new(x, y);
        if self.neighborhood && !self.library {
            if matches!(event.kind, Down(MouseButton::Left)) {
                if let Some(&(_, j)) = self.branches.iter().find(|(rect, _)| rect.contains(pos)) {
                    self.follow(j);
                }
            }
            return;
        }
        let mut hit = None;
        match event.kind {
            ScrollUp | ScrollDown => {
                let up = event.kind == ScrollUp;
                if self.library {
                    self.list_step(if up { -1 } else { 1 });
                } else {
                    self.camera.scale(if up { 1.15 } else { 1. / 1.15 });
                }
            }
            Down(button) => {
                self.drag = Some((x, y));
                if button != MouseButton::Left {
                    return;
                }
                if self.library && self.list_area.contains(pos) {
                    hit = self
                        .visible
                        .get(self.offset + usize::from(y - self.list_area.y))
                        .copied();
                } else if !self.library && self.map.contains(pos) {
                    hit = self.stars().get(&(x - self.map.x, y - self.map.y)).copied();
                }
            }
            Drag(button) if !self.library => {
                self.last_click = None;
                if let Some((a, b)) = self.drag.replace((x, y)) {
                    let dx = x as f64 - a as f64;
                    let dy = y as f64 - b as f64;
                    if button == MouseButton::Right {
                        self.camera.pan[0] += dx;
                        self.camera.pan[1] += dy;
                    } else {
                        self.camera.rotate(dx * 0.04, dy * 0.08);
                    }
                }
            }
            Up(_) => self.drag = None,
            _ => {}
        }
        if let Some(i) = hit {
            self.selection = Some(i);
            if self
                .last_click
                .is_some_and(|(j, time)| j == i && time.elapsed() < Duration::from_millis(400))
            {
                self.play();
                self.last_click = None;
            } else {
                self.last_click = Some((i, Instant::now()));
            }
        }
    }

    fn priority(&self, i: usize) -> (bool, bool) {
        (
            self.selection == Some(i),
            self.player.track == Some(i) && self.player.status().0 != "ENDED",
        )
    }

    fn stars(&self) -> HashMap<(u16, u16), usize> {
        let mut stars = HashMap::new();
        // Keep placement stable across selection changes, so a double click hits
        // the same song. Offset overlaps by the closest vacant terminal cell.
        for &i in &self.visible {
            let Some((x, y)) = self.camera.cell(self.position(i), self.map) else {
                continue;
            };
            let mut cell = (x, y);
            if stars.contains_key(&cell) {
                let free = (-3i32..=3)
                    .flat_map(|dy| (-6i32..=6).map(move |dx| (dx, dy)))
                    .filter_map(|(dx, dy)| {
                        let a = i32::from(x) + dx;
                        let b = i32::from(y) + dy;
                        if a < 0
                            || b < 0
                            || a >= self.map.width.into()
                            || b >= self.map.height.into()
                        {
                            return None;
                        }
                        let target = (a as u16, b as u16);
                        (!stars.contains_key(&target)).then_some((dx * dx + 4 * dy * dy, target))
                    })
                    .min();
                if let Some((_, target)) = free {
                    cell = target;
                }
            }
            let slot = stars.entry(cell).or_insert(i);
            if self.priority(i) > self.priority(*slot) {
                *slot = i;
            }
        }
        stars
    }

    fn move_star(&mut self, dx: f64, dy: f64) {
        let Some(selected) = self.selection else {
            return;
        };
        let stars = self.stars();
        let Some((&(x, y), _)) = stars.iter().find(|(_, i)| **i == selected) else {
            self.focus();
            return;
        };
        if let Some((_, i)) = stars
            .into_iter()
            .filter_map(|((sx, sy), i)| {
                let vx = f64::from(sx) - f64::from(x);
                let vy = (f64::from(sy) - f64::from(y)) * 2.0;
                let forward = vx * dx + vy * dy;
                let across = (vx * dy - vy * dx).abs();
                (forward > 0.0).then_some((forward.hypot(across) + across * 1.5, i))
            })
            .min_by(|(a, i), (b, j)| a.total_cmp(b).then_with(|| i.cmp(j)))
        {
            self.selection = Some(i);
        }
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        if matches!(key.kind, KeyEventKind::Release) {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return true;
        }
        if self.help {
            self.help = false;
            return key.code == KeyCode::Char('q');
        }
        if !self.searching {
            match key.code {
                KeyCode::Char('m' | 'M') => {
                    self.art.cycle();
                    return false;
                }
                KeyCode::Char('v' | 'V') if self.player.track.is_some() => {
                    self.expanded = !self.expanded;
                    return false;
                }
                KeyCode::Char('[' | ']' | 'х' | 'ъ') | KeyCode::PageUp | KeyCode::PageDown => {
                    self.message = self
                        .player
                        .seek(
                            if matches!(key.code, KeyCode::PageUp | KeyCode::Char('[' | 'х')) {
                                -10.
                            } else {
                                10.
                            },
                        )
                        .err()
                        .map(|e| format!("Seek: {e}"))
                        .unwrap_or_default();
                    return false;
                }
                _ => {}
            }
        }
        if self.expanded {
            match key.code {
                KeyCode::Esc => self.expanded = false,
                KeyCode::Char(' ') => self.player.toggle(),
                KeyCode::Char('q' | 'Q') => return true,
                _ => {}
            }
            return false;
        }
        if let (Some(slot), Some(i)) = (self.comparison, self.selection) {
            match key.code {
                KeyCode::Esc | KeyCode::Char('c' | 'C') => self.comparison = None,
                KeyCode::Char('q' | 'Q') => return true,
                KeyCode::Char(' ') => self.player.toggle(),
                KeyCode::Char(c @ '1'..='3') => {
                    let target = c as usize - '1' as usize;
                    if target < self.links(i).count() {
                        self.comparison = Some(target);
                    }
                }
                KeyCode::Enter => {
                    let next = self.links(i).nth(slot).map(|v| v.0);
                    self.selection = next;
                    self.reveal();
                    self.comparison = None;
                    self.play();
                }
                _ => {}
            }
            return false;
        }
        if self.searching {
            match key.code {
                KeyCode::Esc => self.leave_search(),
                KeyCode::Enter => {
                    if self.selection.is_some() {
                        self.play();
                        self.leave_search();
                    }
                }
                KeyCode::Tab => {
                    if self.selection.is_some() {
                        self.leave_search();
                        self.library = false;
                        self.reveal();
                    }
                }
                KeyCode::Up => self.list_step(-1),
                KeyCode::Down => self.list_step(1),
                KeyCode::Backspace => {
                    self.query.pop();
                    self.update_filter();
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.query.push(c);
                    self.update_filter();
                }
                _ => {}
            }
            return false;
        }
        match key.code {
            KeyCode::Char('q' | 'Q') => return true,
            KeyCode::Char('c' | 'C') if !self.library => {
                if self
                    .selection
                    .is_some_and(|i| self.links(i).next().is_some())
                {
                    self.comparison = Some(0);
                }
            }
            KeyCode::Tab => {
                self.library = !self.library;
                if !self.library {
                    self.reveal();
                }
            }
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('n' | 'N') if !self.library => {
                self.neighborhood = !self.neighborhood;
                if !self.neighborhood {
                    self.reveal();
                }
            }
            KeyCode::Esc if self.neighborhood && !self.library => {
                self.neighborhood = false;
                self.reveal();
            }
            KeyCode::Backspace if !self.library => {
                if let Some(i) = self.history.pop() {
                    self.selection = Some(i);
                    if !self.neighborhood {
                        self.reveal();
                    }
                }
            }
            KeyCode::Char('t' | 'T') => self.labels = !self.labels,
            KeyCode::Char('b' | 'B') => {
                if let Some(i) = self.player.track {
                    if !self.visible.contains(&i) {
                        self.list = 0;
                        self.history.clear();
                        self.update_filter();
                    }
                    self.selection = Some(i);
                    self.library = false;
                    self.neighborhood = false;
                    self.focus();
                }
            }
            KeyCode::Char('p' | 'P') => {
                self.history.clear();
                self.list = (self.list + 1) % (self.lists.len() + 1);
                self.update_filter();
                self.camera = Camera::default();
                self.message = if self.lists.is_empty() {
                    "No playlists · void import <folder> <file>".into()
                } else {
                    String::new()
                };
            }
            KeyCode::Char(c)
                if !self.library && !self.neighborhood && "gGxXfFrRaAdDwWsS+=-".contains(c) =>
            {
                match c.to_ascii_lowercase() {
                    'g' => {
                        self.acoustic = !self.acoustic;
                        self.axes = false;
                        self.camera = Camera::default();
                    }
                    'x' => self.axes = !self.axes,
                    'f' => self.focus(),
                    'r' => self.camera = Camera::default(),
                    'a' => self.camera.rotate(-0.14, 0.),
                    'd' => self.camera.rotate(0.14, 0.),
                    'w' => self.camera.rotate(0., -0.14),
                    's' => self.camera.rotate(0., 0.14),
                    '+' | '=' => self.camera.scale(1.2),
                    '-' => self.camera.scale(1. / 1.2),

                    _ => {}
                }
            }
            KeyCode::Char('/') => {
                self.library = true;
                self.searching = true;
            }
            KeyCode::Enter => self.play(),
            KeyCode::Char(' ') => self.player.toggle(),
            KeyCode::Up | KeyCode::Char('k' | 'K') if self.library => self.list_step(-1),
            KeyCode::Down | KeyCode::Char('j' | 'J') if self.library => self.list_step(1),
            KeyCode::Left | KeyCode::Char('h' | 'H') if !self.library && !self.neighborhood => {
                self.move_star(-1.0, 0.0)
            }
            KeyCode::Right | KeyCode::Char('l' | 'L') if !self.library && !self.neighborhood => {
                self.move_star(1.0, 0.0)
            }
            KeyCode::Up | KeyCode::Char('k' | 'K') if !self.library && !self.neighborhood => {
                self.move_star(0.0, -1.0)
            }
            KeyCode::Down | KeyCode::Char('j' | 'J') if !self.library && !self.neighborhood => {
                self.move_star(0.0, 1.0)
            }
            KeyCode::Char(c @ '1'..='3') if !self.library => {
                if let Some((target, _)) = self
                    .selection
                    .and_then(|i| self.links(i).nth(c as usize - '1' as usize))
                    .cloned()
                {
                    self.follow(target);
                }
            }
            _ => {}
        }
        false
    }

    fn draw(&mut self, frame: &mut Frame) {
        self.art.poll();
        let area = frame.area();
        frame.render_widget(
            Block::default().style(Style::default().bg(Color::Rgb(4, 13, 10)).fg(INK)),
            area,
        );
        if self.help {
            let help="> VOID / CONTROLS\n\nWASD  Orbit    +/-  Zoom    F  Focus    R  Reset\nMouse  Drag to rotate · Right drag to pan · Wheel to zoom\nClick  Select · Double click to play\nG  Acoustic / PCA    X  Grid + axes    P  Cycle playlists\nN  Neighbors   Backspace  Previous neighbor\nT  Labels   B  Playing star   V  Album art    M  HD / Pixel / ASCII\nPgUp / PgDn or [ ]  Seek 10s\nHJKL / arrows  Navigate    1–3  Select neighbor\nC  Compare · 1–3 switch B · Enter plays B · Esc returns\nTab  Library    /  Search    Space  Pause    Q  Quit\n\nPULSE  Fast to slow repetition · ~ uncertain tempo\n◎  Selected    ♪  Playing    ○  Pending analysis\n\nPress any key to return";
            frame.render_widget(
                Paragraph::new(help)
                    .style(Style::default().fg(CYAN))
                    .wrap(ratatui::widgets::Wrap { trim: false }),
                area,
            );
            return;
        }
        if area.width < 36 || area.height < 15 {
            frame.render_widget(Paragraph::new("VOID · enlarge terminal (36 × 15)"), area);
            return;
        }
        let [header, body, playback, footer] = if self.expanded {
            Layout::vertical([
                Constraint::Length(0),
                Constraint::Min(1),
                Constraint::Length(3),
                Constraint::Length(1),
            ])
            .areas(area)
        } else {
            Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(7),
                Constraint::Length(3),
                Constraint::Length(2),
            ])
            .areas(area)
        };
        let list = if self.list == 0 {
            "All tracks".to_string()
        } else {
            let l = &self.lists[self.list - 1];
            format!(
                "{} / {} missing / {} ambiguous / {} duplicates",
                l.name,
                l.missing.len(),
                l.ambiguous.len(),
                l.duplicates
            )
        };
        let tabs = if self.library {
            (" Galaxy ", "[Library]")
        } else {
            ("[Galaxy]", " Library ")
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(
                        "V O I D  ",
                        Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        concat!(env!("CARGO_PKG_VERSION"), "     "),
                        Style::default().fg(DIM),
                    ),
                    Span::raw(tabs.0),
                    Span::raw(tabs.1),
                ]),
                Line::styled(
                    format!(
                        "{} tracks · {} mapped  //  {}",
                        self.visible.len(),
                        self.visible
                            .iter()
                            .filter(|&&i| self.tracks[i].indexed)
                            .count(),
                        list
                    ),
                    Style::default().fg(DIM),
                ),
            ]),
            header,
        );
        let mut body = body;
        if self.player.track.is_some()
            && self.art.visible()
            && !self.expanded
            && body.height >= 11
            && body.width >= 64
            && (self.comparison.is_none() || body.width >= 100)
        {
            let size = ((body.width as u32 * 2 / 5) as u16)
                .min(body.width.saturating_sub(46).max(20))
                .min((body.height - 2) * 2)
                .min(82);
            let [main, side] =
                Layout::horizontal([Constraint::Min(1), Constraint::Length(size)]).areas(body);
            body = main;
            let cover = Block::bordered()
                .title(format!(" {} / M  V zoom ", self.art.mode()))
                .border_style(Style::default().fg(DIM));
            let inner = cover.inner(side);
            frame.render_widget(cover, side);
            if let Some(index) = self
                .player
                .track
                .filter(|_| inner.height >= inner.width / 2 + 2)
            {
                let tags = &self.tracks[index].tags;
                let [image, caption] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(inner);
                self.art.draw(frame, image);
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::styled(
                            tags.title.replace("_spotdown.org", ""),
                            Style::default().fg(MINT),
                        ),
                        Line::styled(&tags.artist, Style::default().fg(DIM)),
                    ])
                    .centered(),
                    caption,
                );
            } else {
                self.art.draw(frame, inner);
            }
        }
        if self.expanded {
            self.art.draw(frame, body);
        } else if let (Some(slot), Some(i)) = (self.comparison, self.selection) {
            let a = &self.tracks[i];
            let b = &self.tracks[self.links(i).nth(slot).unwrap().0];
            if let (Some(first), Some(second)) = (&a.features, &b.features) {
                let mut lines = vec![
                    Line::styled(format!("A   {}", a.tags.label()), Style::default().fg(CYAN)),
                    Line::styled(
                        format!("B{}  {}", slot + 1, b.tags.label()),
                        Style::default().fg(MINT),
                    ),
                ];
                let details = galaxy::compare(first, second).lines(first, second);
                if body.height < 14 {
                    lines.push(Line::raw(details[0].clone()));
                    lines.push(Line::raw(details[1].clone()));
                    lines.push(Line::raw(details.last().unwrap().clone()));
                    lines.push(Line::raw("Enlarge to 22 rows for all groups"));
                } else {
                    lines.extend(details.into_iter().map(Line::raw));
                }
                frame.render_widget(Paragraph::new(lines), body);
            }
        } else if self.library {
            self.draw_library(frame, body);
        } else if self.neighborhood && self.selection.is_some() {
            self.draw_neighbors(frame, body);
        } else {
            self.draw_map(frame, body);
        }
        let (status, position) = self.player.status();
        let title = self
            .player
            .track
            .map(|i| self.tracks[i].tags.label())
            .unwrap_or_else(|| "Choose a track with Enter".into());
        let total = self.player.duration;
        let width = usize::from(playback.width.saturating_sub(17)).min(36);
        let amount = total
            .filter(|&x| x > 0.0)
            .map(|x| (position / x).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let done = (amount * width as f64).round() as usize;
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(
                    format!("{status}   {}", clock(position)),
                    Style::default().fg(MINT),
                ),
                Line::styled(title, Style::default().fg(INK)),
                Line::styled(
                    format!(
                        "{}{}  {}",
                        "━".repeat(done),
                        "─".repeat(width - done),
                        total.map(clock).unwrap_or_else(|| "--:--".into())
                    ),
                    Style::default().fg(MINT),
                ),
            ]),
            playback,
        );
        let default_status = if !self.tracks.is_empty() && self.tracks.iter().all(|t| !t.indexed) {
            "Run void index <folder> to build the 3D map"
        } else if !self.diagnostics.is_empty() {
            "See details with void inspect <folder>"
        } else if self.tracks.iter().any(|t| !t.indexed) {
            "Build the map with void index <folder>"
        } else if self.neighborhood && !self.library && !self.expanded && self.comparison.is_none()
        {
            "1–3 Follow   Backspace Return   C Compare   Enter Play"
        } else if !self.library && !self.expanded && self.comparison.is_none() {
            "WASD orbit   +/- zoom   HJKL move   1–3 neighbors  PgUp/Dn seek   P playlists"
        } else {
            ""
        };
        if self.expanded {
            let label = if self.message.is_empty() {
                format!(
                    " M {}   V Back   Space Pause   PgUp/Dn Seek   Q Quit",
                    self.art.mode()
                )
            } else {
                self.message.clone()
            };
            frame.render_widget(
                Paragraph::new(label).style(Style::default().fg(CYAN)),
                footer,
            );
            return;
        }
        let keys = if self.comparison.is_some() {
            "1–3 Compare  Enter Play B  Esc Back"
        } else if self.searching {
            "↑↓ Select  Enter Play  Tab Map  Esc Clear"
        } else if self.library {
            "↑↓ Select  / Search  Tab Map  Space Pause  q Quit"
        } else {
            if self.neighborhood {
                "N Map   V Cover   B Playing   Space Pause   Tab List   Q Quit"
            } else {
                "N Links  V Cover  B Playing  T Labels  X Grid  G Mode  C Compare  Tab List  ?"
            }
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(
                    if self.message.is_empty() {
                        default_status
                    } else {
                        &self.message
                    },
                    Style::default().fg(PURPLE),
                ),
                Line::styled(keys, Style::default().fg(DIM)),
            ]),
            footer,
        );
    }

    fn draw_library(&mut self, frame: &mut Frame, body: Rect) {
        let [search, list, path] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(body);
        let label = if self.searching {
            format!("/ {}▏  ·  {} matches", self.query, self.visible.len())
        } else {
            " / Search by title, artist or filename".into()
        };
        frame.render_widget(
            Paragraph::new(label).style(Style::default().fg(CYAN)),
            search,
        );
        let row = self
            .visible
            .iter()
            .position(|&i| self.selection == Some(i))
            .unwrap_or(0);
        let offset = row
            .saturating_sub(usize::from(list.height) / 2)
            .min(self.visible.len().saturating_sub(usize::from(list.height)));
        self.list_area = list;
        self.offset = offset;
        let rows = self
            .visible
            .iter()
            .skip(offset)
            .take(list.height as usize)
            .map(|&i| {
                let (selected, playing) = self.priority(i);
                let icon = match (selected, playing) {
                    (true, true) => "›♪",
                    (true, false) => "› ",
                    (false, true) => " ♪",
                    _ => "  ",
                };
                let color = if selected {
                    CYAN
                } else if playing {
                    MINT
                } else {
                    INK
                };
                ListItem::new(format!("{icon}  {}", self.tracks[i].tags.label()))
                    .style(Style::default().fg(color))
            });
        if self.visible.is_empty() {
            frame.render_widget(
                Paragraph::new(if self.tracks.is_empty() {
                    "No MP3 or FLAC files"
                } else {
                    "No matching tracks"
                }),
                list,
            );
        } else {
            frame.render_widget(List::new(rows), list);
        }
        if let Some(i) = self.selection {
            frame.render_widget(
                Paragraph::new(self.tracks[i].id.as_str()).style(Style::default().fg(DIM)),
                path,
            );
        }
    }

    fn draw_neighbors(&mut self, frame: &mut Frame, body: Rect) {
        self.branches.clear();
        let i = self.selection.unwrap();
        let block = Block::bordered()
            .title(" LINKS  /  full audio profiles ")
            .border_style(Style::default().fg(DIM));
        let area = block.inner(body);
        frame.render_widget(block, body);
        let links: Vec<_> = self.links(i).cloned().collect();
        let mut lines = vec![Line::styled(
            format!(" ◎ {}", self.tracks[i].tags.label()),
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )];
        if links.is_empty() {
            lines.push(Line::raw(if self.tracks[i].indexed {
                " No links in this playlist"
            } else {
                " Run void index <folder>"
            }));
        }
        let rows = (area.height.saturating_sub(1) / links.len().max(1) as u16).clamp(1, 5);
        for (rank, (j, edge)) in links.iter().enumerate() {
            let last = rank + 1 == links.len();
            let branch = if last { " ╰─" } else { " ├─" };
            let stem = if last { "    " } else { " │  " };
            let color = link_color(rank);
            let live = self.priority(*j).1;
            let marker = if live { "♪" } else { "●" };
            let percent = 100. * (-0.5 * edge.distance.powi(2)).exp();
            let title = &self.tracks[*j].tags.title;
            let y = area.y + lines.len() as u16;
            self.branches
                .push((Rect::new(area.x, y, area.width, rows), *j));
            if rows >= 4 {
                lines.push(Line::styled(" │", Style::default().fg(DIM)));
            }
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{branch}{marker} [{}] {percent:3.0}%  ", rank + 1),
                    Style::default().fg(color),
                ),
                Span::styled(
                    title.replace("_spotdown.org", ""),
                    Style::default()
                        .fg(if live { MINT } else { INK })
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            if rows >= 3 {
                let done = (percent / 5.).round() as usize;
                let bars = format!("{}{}", "━".repeat(done), "─".repeat(20 - done));
                lines.push(Line::from(vec![
                    Span::styled(format!("{stem} {bars}  "), Style::default().fg(color)),
                    Span::styled(&self.tracks[*j].tags.artist, Style::default().fg(DIM)),
                ]));
            }
            if rows >= 2 {
                let reason = edge
                    .reason
                    .strip_prefix("Closest ")
                    .and_then(|s| s.split_once(" / "))
                    .map(|(best, worst)| format!("Best {best}  ·  Least {worst}"))
                    .unwrap_or_else(|| edge.reason.clone());
                lines.push(Line::styled(
                    format!("{stem} {reason}"),
                    Style::default().fg(INK),
                ));
            }
            if rows == 5 {
                lines.push(Line::styled(stem, Style::default().fg(DIM)));
            }
        }
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn draw_map(&mut self, frame: &mut Frame, body: Rect) {
        let wide = body.width >= 96 && body.height >= 16;
        let compact = body.height < 19 && !wide;
        let (space, info) = if wide {
            let [a, b] =
                Layout::horizontal([Constraint::Min(40), Constraint::Length(36)]).areas(body);
            (a, b)
        } else {
            let [a, b] = Layout::vertical([
                Constraint::Min(3),
                Constraint::Length(if compact { 4 } else { 6 }),
            ])
            .areas(body);
            (a, b)
        };
        let mode = if self.acoustic { "ACOUSTIC" } else { "PCA 3D" };
        let border = Block::bordered()
            .title(format!(
                " {mode}  /  {:.1}x  /  {:+.0}° ",
                self.camera.zoom,
                self.camera.yaw.to_degrees() % 360.
            ))
            .border_style(Style::default().fg(DIM));
        self.map = border.inner(space);
        frame.render_widget(border, space);
        let Some(i) = self.selection else {
            frame.render_widget(
                Paragraph::new(if self.list == 0 {
                    "No MP3 or FLAC files"
                } else {
                    "No local matches · P next list"
                }),
                self.map,
            );
            return;
        };
        let map = self.map;
        let mut camera = self.camera;
        camera.fit(self.visible.iter().map(|&j| self.position(j)), map);
        self.camera = camera;
        let stars = self.stars();
        let cells: HashMap<_, _> = stars.iter().map(|(&cell, &id)| (id, cell)).collect();
        let t = &self.tracks[i];
        let links: Vec<_> = self.links(i).collect();
        let mut lines = vec![Line::styled(
            {
                let title = t.tags.title.replace("_spotdown.org", "");
                if let Some(f) = t.features.as_ref().filter(|_| compact) {
                    let bpm = f.bpm.map_or("—".to_owned(), |v| {
                        format!("{}{v:.0}", if f.confidence < 0.5 { "~" } else { "" })
                    });
                    format!(
                        "{title} · {bpm} BPM · {:.1} dBFS · {:.0} Hz",
                        f.level_db, f.centroid_hz
                    )
                } else if !t.tags.artist.is_empty() {
                    format!("{title}  /  {}", t.tags.artist)
                } else {
                    title
                }
            },
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )];
        if info.height >= 6 {
            if let Some(f) = t.features {
                let bpm = f
                    .bpm
                    .map(|b| format!("{}{b:.0}", if f.confidence < 0.5 { "~" } else { "" }))
                    .unwrap_or_else(|| "—".into());
                lines.push(Line::raw(format!(
                    "{bpm} BPM  {:.1} dBFS  {:.0} Hz",
                    f.level_db, f.centroid_hz
                )));
                let peak = f.pulse.iter().copied().fold(0.001, f64::max);
                let bars: String = f
                    .pulse
                    .iter()
                    .map(|v| {
                        ['·', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█']
                            [((v / peak) * 8.).round() as usize]
                    })
                    .collect();
                lines.push(Line::styled(
                    format!("PULSE {bars} {:3.0}%", f.confidence * 100.),
                    Style::default().fg(MINT),
                ));
            }
            if wide {
                lines.push(Line::raw(""));
                lines.push(Line::styled(
                    if self.acoustic {
                        "X Tempo  Y Level  Z Brightness"
                    } else {
                        "PCA · lines use full profiles"
                    },
                    Style::default().fg(DIM),
                ));
                lines.push(Line::raw(""));
                lines.push(Line::styled("// NEIGHBORS", Style::default().fg(CYAN)));
            }
        }
        for (n, (j, edge)) in links.iter().enumerate() {
            let percent = 100. * (-0.5 * edge.distance.powi(2)).exp();
            lines.push(Line::styled(
                format!(
                    "[{}] {percent:3.0}% {}",
                    n + 1,
                    self.tracks[*j].tags.title.replace("_spotdown.org", "")
                ),
                Style::default().fg(link_color(n)),
            ));
            if wide {
                lines.push(Line::styled(edge.reason.clone(), Style::default().fg(DIM)));
            }
        }
        if links.is_empty() {
            lines.push(Line::raw(if t.indexed {
                "No links in this playlist"
            } else {
                "Run void index <folder>"
            }));
        }
        if self.camera.cell(self.position(i), map).is_none() {
            lines.push(Line::styled(
                "Off screen · F to focus",
                Style::default().fg(MINT),
            ));
        }
        frame.render_widget(Paragraph::new(lines), info);
        if map.width < 2 || map.height < 2 {
            return;
        }
        let w = f64::from(map.width - 1);
        let h = f64::from(map.height - 1);
        let grid = Color::Rgb(36, 74, 57);
        let canvas = Canvas::default()
            .marker(Marker::Braille)
            .background_color(Color::Rgb(4, 13, 10))
            .x_bounds([0., w])
            .y_bounds([0., h])
            .paint(|ctx| {
                let segment = |a, b, color| {
                    let [x1, y1] = self.camera.project(a, map);
                    let [x2, y2] = self.camera.project(b, map);
                    clipped(x1, h - y1, x2, h - y2, w, h, color)
                };
                let divisions = if map.height < 16 {
                    3
                } else if map.height < 26 {
                    5
                } else {
                    8
                };
                if self.axes {
                    for step in 0..=divisions {
                        let v = step as f64 / f64::from(divisions);
                        for (a, b) in [
                            ([v, 0.12, 0.], [v, 0.12, 1.]),
                            ([0., 0.12, v], [1., 0.12, v]),
                        ] {
                            if let Some(line) = segment(a, b, grid) {
                                ctx.draw(&line);
                            }
                        }
                    }
                    ctx.layer();
                    for axis in 0..3 {
                        let mut a = [0.5; 3];
                        let mut b = a;
                        a[axis] = 0.;
                        b[axis] = 1.;
                        if let Some(line) = segment(a, b, DIM) {
                            ctx.draw(&line);
                        }
                    }
                }
                if self.axes {
                    let a = self.position(i);
                    let mut b = a;
                    b[1] = 0.12;
                    if let Some(line) = segment(a, b, MINT) {
                        ctx.draw(&line);
                    }
                }
                ctx.layer();
                for (rank, (j, _)) in links.iter().enumerate() {
                    let screen = |id: usize| {
                        cells
                            .get(&id)
                            .map(|&(x, y)| [x as f64, y as f64])
                            .unwrap_or_else(|| self.camera.project(self.position(id), map))
                    };
                    let [x, y] = screen(i);
                    let [u, v] = screen(*j);
                    if let Some(line) = clipped(x, h - y, u, h - v, w, h, link_color(rank)) {
                        ctx.draw(&line);
                    }
                }
            });
        frame.render_widget(canvas, map);
        let buffer = frame.buffer_mut();
        if self.axes {
            let names = if self.acoustic {
                ["X BPM", "Y dB", "Z Hz"]
            } else {
                ["PC1", "PC2", "PC3"]
            };
            for (axis, name) in names.iter().enumerate() {
                let mut p = [0.5; 3];
                p[axis] = 1.;
                if let Some((x, y)) = self.camera.cell(p, map) {
                    buffer.set_stringn(
                        map.x + x,
                        map.y + y,
                        *name,
                        (map.width - x) as usize,
                        Style::default().fg(DIM),
                    );
                }
            }
        }
        for (&(x, y), &star) in &stars {
            let (symbol, color) = match self.priority(star) {
                (true, true) => ("◉", MINT),
                (true, false) => ("◎", CYAN),
                (false, true) => ("♪", MINT),
                _ if self.tracks[star].indexed => (
                    "●",
                    links
                        .iter()
                        .position(|(j, _)| *j == star)
                        .map_or(INK, link_color),
                ),
                _ => ("○", DIM),
            };
            buffer.set_string(
                map.x + x,
                map.y + y,
                symbol,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            );
        }
        let mut occupied = vec![false; usize::from(map.width) * usize::from(map.height)];
        // Never erase a link, a star, or a previously placed name.
        for y in 0..map.height {
            for x in 0..map.width {
                let symbol = buffer[(map.x + x, map.y + y)].symbol();
                occupied[usize::from(y) * usize::from(map.width) + usize::from(x)] =
                    !matches!(symbol, " " | "\u{2800}" | "");
            }
        }
        let mut order = vec![i];
        order.extend(links.iter().map(|(j, _)| *j));
        if let Some(live) = self.player.track {
            if !order.contains(&live) {
                order.push(live);
            }
        }
        if stars.len() <= 12 {
            for &j in &self.visible {
                if !order.contains(&j) {
                    order.push(j);
                }
            }
        }
        for j in order {
            let Some(&cell) = cells.get(&j) else {
                continue;
            };
            let rank = links.iter().position(|(k, _)| *k == j);
            let prefix = rank.map_or_else(String::new, |n| format!("[{}]", n + 1));
            let color = if self.priority(j).1 {
                MINT
            } else if j == i {
                CYAN
            } else if let Some(n) = rank {
                link_color(n)
            } else {
                DIM
            };
            let name = self.tracks[j].tags.title.replace("_spotdown.org", "");
            let label = if self.labels {
                format!("{prefix} {name}").trim().to_owned()
            } else {
                prefix.clone()
            };
            if !label.is_empty() {
                place_label(buffer, map, &mut occupied, cell, &label, &prefix, color);
            }
        }
    }
}

fn link_color(rank: usize) -> Color {
    [
        Color::Rgb(121, 220, 243),
        Color::Rgb(198, 169, 255),
        Color::Rgb(223, 211, 136),
    ][rank.min(2)]
}

fn place_label(
    buffer: &mut ratatui::buffer::Buffer,
    map: Rect,
    occupied: &mut [bool],
    (x, y): (u16, u16),
    text: &str,
    short: &str,
    color: Color,
) {
    let width = map.width as usize;
    for limit in [width.min(26), 14, 8, short.len()] {
        if limit == 0 {
            continue;
        }
        let label = if limit == short.len() {
            short.to_owned()
        } else if text.width() <= limit {
            text.to_owned()
        } else {
            let mut used = 0;
            let mut s: String = text
                .chars()
                .take_while(|c| {
                    used += c.width().unwrap_or(0);
                    used < limit
                })
                .collect();
            s.push('…');
            s
        };
        let len = label.width() as i32;
        let (x, y) = (x as i32, y as i32);
        for (left, row) in [
            (x + 2, y),
            (x - len - 1, y),
            (x - len / 2, y - 1),
            (x - len / 2, y + 1),
            (x + 1, y - 1),
            (x - len, y + 1),
            (x + 1, y + 1),
            (x - len, y - 1),
        ] {
            if left < 0 || row < 0 || row >= map.height as i32 || left + len > width as i32 {
                continue;
            }
            let start = row as usize * width + left as usize;
            let end = start + len as usize;
            if occupied[start..end].iter().any(|&on| on) {
                continue;
            }
            let row_start = row as usize * width;
            occupied[start.saturating_sub(1).max(row_start)..(end + 1).min(row_start + width)]
                .fill(true);
            buffer.set_string(
                map.x + left as u16,
                map.y + row as u16,
                &label,
                Style::default().fg(color),
            );
            return;
        }
    }
}

// Clip in screen coordinates before drawing a magnified line in the Braille grid.
fn clipped(x: f64, y: f64, x2: f64, y2: f64, w: f64, h: f64, color: Color) -> Option<Segment> {
    let (dx, dy) = (x2 - x, y2 - y);
    let (mut start, mut end) = (0_f64, 1_f64);
    for (p, q) in [(-dx, x), (dx, w - x), (-dy, y), (dy, h - y)] {
        if p == 0. {
            if q < 0. {
                return None;
            }
            continue;
        }
        if p < 0. {
            start = start.max(q / p);
        } else {
            end = end.min(q / p);
        }
        if start > end {
            return None;
        }
    }
    Some(Segment {
        x1: (x + start * dx).clamp(0., w),
        y1: (y + start * dy).clamp(0., h),
        x2: (x + end * dx).clamp(0., w),
        y2: (y + end * dy).clamp(0., h),
        color,
    })
}

fn clock(seconds: f64) -> String {
    let value = seconds as u64;
    format!("{:02}:{:02}", value / 60, value % 60)
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            stdout(),
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}

fn indexed_color(color: Color) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    let level = |v: u8| -> u8 {
        if v < 48 {
            0
        } else if v < 115 {
            1
        } else {
            2 + (v - 115) / 40
        }
    };
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max - min < 10 && (4..248).contains(&max) {
        Color::Indexed(232 + ((max - 3) / 10).min(23))
    } else {
        Color::Indexed(16 + 36 * level(r) + 6 * level(g) + level(b))
    }
}

pub fn run(mut app: App, start: Instant) -> Result<()> {
    let palette = std::env::var("VOID_COLORS").map_or_else(
        |_| std::env::var("TERM_PROGRAM").is_ok_and(|v| v == "Apple_Terminal"),
        |v| v == "256",
    );
    enable_raw_mode()?;
    let screen = Screen;
    execute!(stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    terminal.hide_cursor()?;
    let mut dirty = true;
    let mut first_paint = None;
    loop {
        let last_status = app.player.status().0;
        if dirty {
            terminal.draw(|frame| {
                app.draw(frame);
                if palette {
                    for cell in &mut frame.buffer_mut().content {
                        cell.fg = indexed_color(cell.fg);
                        cell.bg = indexed_color(cell.bg);
                    }
                }
            })?;
            first_paint.get_or_insert_with(|| start.elapsed());
        }
        let interval = if app.art.pending() { 35 } else { 250 };
        dirty = match event::poll(Duration::from_millis(interval))? {
            true => match event::read()? {
                Event::Key(key) => {
                    if app.key(key) {
                        break;
                    }
                    true
                }
                Event::Mouse(mouse) => {
                    app.mouse(mouse);
                    true
                }
                Event::Resize(_, _) => true,
                _ => false,
            },
            false => {
                app.art.pending()
                    || last_status == "PLAYING"
                    || app.player.status().0 != last_status
            }
        };
    }
    drop(screen);
    use io::Write;
    writeln!(
        stdout(),
        "First frame: {:.1} ms",
        first_paint.unwrap_or_default().as_secs_f64() * 1000.0
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn compare_and_return_to_original_star() -> Result<()> {
        let root = tempfile::tempdir()?;
        for name in ["first.mp3", "second.mp3"] {
            std::fs::write(root.path().join(name), b"test")?;
        }
        let mut app = App::load(root.path());
        for track in &mut app.tracks {
            track.features = Some(crate::analysis::Features::default());
            track.indexed = true;
        }
        let id = app.tracks[1].id.clone();
        app.tracks[0].neighbors.push((
            1,
            cache::Neighbor {
                id,
                distance: 0.,
                reason: String::new(),
            },
        ));
        app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let mut term = Terminal::new(TestBackend::new(90, 26))?;
        term.draw(|frame| app.draw(frame))?;
        let text: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Similarity 100.0%"));
        assert!(text.contains("Timbre"));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.selection, Some(0));
        assert!(app.comparison.is_none());
        Ok(())
    }

    #[test]
    fn terminal_projection_and_playlist() -> Result<()> {
        let root = tempfile::tempdir()?;
        for name in ["a.mp3", "b.mp3"] {
            std::fs::write(root.path().join(name), b"test")?;
        }
        let mut app = App::load(root.path());
        for (i, t) in app.tracks.iter_mut().enumerate() {
            t.position = [0.5, 0.5];
            t.depth = 0.2 + 0.6 * i as f64;
            t.indexed = true;
            t.features = Some(crate::analysis::Features::default());
        }
        app.lists.push(Playlist {
            name: "Only B".into(),
            tracks: vec![1],
            missing: vec![],
            ambiguous: vec![],
            duplicates: 0,
        });
        let mut term = Terminal::new(TestBackend::new(110, 30))?;
        term.draw(|frame| app.draw(frame))?;
        let text: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("PCA 3D") && text.contains("PULSE") && text.contains("◎"));
        let before = app.camera.project(app.position(1), app.map);
        app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert_ne!(before, app.camera.project(app.position(1), app.map));
        let (x, y) = app.camera.cell(app.position(1), app.map).unwrap();
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x + app.map.x,
            row: y + app.map.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.selection, Some(1));
        for c in ['p', 'g', 'f', '+'] {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.visible, vec![1]);
        assert_eq!(app.camera.pivot, app.position(1));
        for (w, h) in [(110, 30), (80, 24), (36, 15), (20, 10)] {
            let mut screen = Terminal::new(TestBackend::new(w, h))?;
            screen.draw(|frame| app.draw(frame))?;
            if w >= 80 {
                let content: String = screen
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(content.contains("ACOUSTIC") && content.contains("Only B"));
            }
        }
        Ok(())
    }

    #[test]
    fn overlapping_stars_stay_selectable_and_labels_respect_lines() -> Result<()> {
        let root = tempfile::tempdir()?;
        for i in 0..7 {
            std::fs::write(root.path().join(format!("track{i}.mp3")), b"test")?;
        }
        let mut app = App::load(root.path());
        for t in &mut app.tracks {
            t.position = [0.5, 0.5];
            t.depth = 0.5;
        }
        let mut screen = Terminal::new(TestBackend::new(80, 24))?;
        screen.draw(|frame| app.draw(frame))?;
        let stars = app.stars();
        assert_eq!(stars.len(), 7);
        for (&(x, y), &index) in &stars {
            app.mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x + app.map.x,
                row: y + app.map.y,
                modifiers: KeyModifiers::NONE,
            });
            assert_eq!(app.selection, Some(index));
            assert_eq!(app.stars(), stars);
        }
        let area = Rect::new(0, 0, 18, 3);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let mut occupied = vec![false; 54];
        occupied[18 + 8] = true;
        buffer[(8, 1)].set_symbol("⠒");
        place_label(
            &mut buffer,
            area,
            &mut occupied,
            (5, 1),
            "[1] 夜空",
            "[1]",
            CYAN,
        );
        assert_eq!(buffer[(8, 1)].symbol(), "⠒");
        assert!(buffer.content.iter().any(|c| c.symbol() == "夜"));
        Ok(())
    }

    #[test]
    fn links_history_and_cover_follow_playback() -> Result<()> {
        let root = tempfile::tempdir()?;
        for name in ["A.mp3", "B.mp3"] {
            std::fs::write(root.path().join(name), b"test")?;
        }
        let mut app = App::load(root.path());
        let id = app.tracks[1].id.clone();
        app.tracks[0].neighbors.push((
            1,
            cache::Neighbor {
                id,
                distance: 0.6,
                reason: "Closest Timbre 92% / Rhythm 65%".to_owned(),
            },
        ));
        app.player.track = Some(0);
        let press = |app: &mut App, code| {
            app.key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        press(&mut app, KeyCode::Char('n'));
        let mut screen = Terminal::new(TestBackend::new(80, 24))?;
        screen.draw(|f| app.draw(f))?;
        let text = |screen: &Terminal<TestBackend>| {
            screen
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>()
        };
        assert!(text(&screen).contains("Best Timbre 92%  ·  Least Rhythm 65%"));
        press(&mut app, KeyCode::Char('1'));
        assert_eq!(app.selection, Some(1));
        assert_eq!(app.player.track, Some(0));
        press(&mut app, KeyCode::Char('v'));
        screen.draw(|f| app.draw(f))?;
        assert!(text(&screen).contains("NO COVER"));
        press(&mut app, KeyCode::Esc);
        assert!(!app.expanded && app.neighborhood);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.selection, Some(0));
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Char('b'));
        assert!(!app.neighborhood && app.selection == app.player.track);
        assert!(!app.axes && app.labels);
        press(&mut app, KeyCode::Char('t'));
        press(&mut app, KeyCode::Char('x'));
        assert!(app.axes && !app.labels);
        Ok(())
    }

    #[test]
    fn terminal_palette_handles_all_levels() {
        for v in 0..=255 {
            assert!(matches!(
                indexed_color(Color::Rgb(v, v, v)),
                Color::Indexed(16..=255)
            ));
        }
        assert_eq!(indexed_color(Color::Rgb(255, 0, 0)), Color::Indexed(196));
        assert_eq!(indexed_color(Color::Reset), Color::Reset);
    }
    #[test]
    fn cover_modes_and_expanded_layout() -> Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("song.mp3"), b"test")?;
        let mut app = App::load(root.path());
        app.player.track = Some(0);
        app.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
        for mode in ["HD", "PIXEL", "ASCII"] {
            for (w, h) in [(36, 15), (80, 24), (160, 58), (280, 144)] {
                let mut term = Terminal::new(TestBackend::new(w, h))?;
                term.draw(|f| app.draw(f))?;
                let contents: String = term
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                assert!(contents.contains(&format!("M {mode}")) && contents.contains("NO COVER"));
            }
            app.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        }
        assert_eq!(app.art.mode(), "HD");
        Ok(())
    }
}
