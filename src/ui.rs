use crate::{cache, galaxy, library::{self, Tags}, player::Player};
use anyhow::Result;
use crossterm::{event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute, terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen}};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph},
    Frame, Terminal,
};
use std::{collections::HashMap, io::{self, stdout}, path::{Path, PathBuf}, time::{Duration, Instant}};
use unicode_width::UnicodeWidthStr;

const DIM: Color = Color::Rgb(115, 134, 167);
const INK: Color = Color::Rgb(212, 227, 248);
const CYAN: Color = Color::Rgb(105, 228, 255);
const MINT: Color = Color::Rgb(142, 246, 181);
const PURPLE: Color = Color::Rgb(142, 125, 230);

struct Track {
    path: PathBuf,
    id: String,
    tags: Tags,
    position: [f64; 2],
    indexed: bool,
    neighbors: Vec<(usize, cache::Neighbor)>,
    search: String,
}

pub struct App {
    tracks: Vec<Track>,
    visible: Vec<usize>,
    selection: Option<usize>,
    library: bool,
    searching: bool,
    query: String,
    player: Player,
    message: String,
    diagnostics: Vec<String>,
    map: Rect,
}

impl App {
    pub fn load(root: &Path) -> Self {
        let (files, mut diagnostics) = library::scan(root);
        let read = cache::read(root);
        let cache = match read {
            Ok(data) => data,
            Err(err) => { diagnostics.push(format!("Index: {err:#}")); None }
        };
        let map_current = cache.as_ref().is_some_and(cache::Cache::map_current);
        let lookup = cache.as_ref().map(cache::Cache::by_id).unwrap_or_default();
        let mut tracks = Vec::new();
        let mut old_edges = Vec::new();
        for file in files {
            let entry = lookup.get(file.id.as_str()).filter(|e| e.stamp == file.stamp);
            let mut probe_error = None;
            let tags = entry.map(|e| e.tags.clone()).unwrap_or_else(|| match library::open(&file.path) {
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
            let position = if indexed { entry.unwrap().position } else { galaxy::fallback(&file.id) };
            let search = format!("{} {} {}", tags.artist, tags.title,
                file.path.file_name().unwrap_or_default().to_string_lossy()).to_lowercase();
            old_edges.push(if indexed { entry.unwrap().neighbors.clone() } else { Vec::new() });
            tracks.push(Track { path: file.path, id: file.id, tags, position, indexed,
                neighbors: Vec::new(), search });
        }
        let ids: HashMap<_, _> = tracks.iter().enumerate().filter(|(_, t)| t.indexed)
            .map(|(i, t)| (t.id.clone(), i)).collect();
        for (track, edges) in tracks.iter_mut().zip(old_edges) {
            track.neighbors = edges.into_iter()
                .filter_map(|edge| ids.get(&edge.id).map(|&target| (target, edge))).collect();
        }
        let mut app = Self { tracks, visible: Vec::new(), selection: None, library: false,
            searching: false, query: String::new(), player: Player::default(),
            message: String::new(), diagnostics, map: Rect::default() };
        app.update_filter();
        app
    }

    pub fn summary(&self) -> String {
        let indexed = self.tracks.iter().filter(|track| track.indexed).count();
        let mut text = format!("{} tracks | {} mapped | {} without map",
            self.tracks.len(), indexed, self.tracks.len() - indexed);
        if indexed < self.tracks.len() { text.push_str(" | void index <folder>"); }
        for diagnostic in &self.diagnostics {
            text.push('\n');
            text.push_str(diagnostic);
        }
        text
    }

    fn update_filter(&mut self) {
        let query = self.query.to_lowercase();
        self.visible = (0..self.tracks.len()).filter(|&i|
            query.split_whitespace().all(|word| self.tracks[i].search.contains(word))).collect();
        self.visible.sort_by(|&a, &b| {
            let a = &self.tracks[a];
            let b = &self.tracks[b];
            a.tags.artist.to_lowercase().cmp(&b.tags.artist.to_lowercase())
                .then_with(|| a.tags.title.to_lowercase().cmp(&b.tags.title.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        if self.selection.is_none_or(|selected| !self.visible.contains(&selected)) {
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
            self.message = self.player.play(i, &track.path, track.tags.seconds)
                .err().map(|err| format!("{}: {err:#}", track.id)).unwrap_or_default();
        }
    }

    fn list_step(&mut self, step: isize) {
        if let Some(row) = self.visible.iter().position(|&i| Some(i) == self.selection) {
            self.selection = self.visible.get(row.saturating_add_signed(step).min(self.visible.len() - 1)).copied();
        }
    }

    fn center(&self, index: usize) -> (u16, u16) {
        let [x, y] = self.tracks[index].position;
        ((x * f64::from(self.map.width.saturating_sub(1))).round() as u16,
         ((1.0 - y) * f64::from(self.map.height.saturating_sub(1))).round() as u16)
    }

    fn priority(&self, i: usize) -> (bool, bool) {
        (self.selection == Some(i), self.player.track == Some(i) && self.player.status().0 != "ENDED")
    }

    fn stars(&self) -> HashMap<(u16, u16), usize> {
        let mut stars = HashMap::new();
        for i in 0..self.tracks.len() {
            let slot = stars.entry(self.center(i)).or_insert(i);
            if self.priority(i) > self.priority(*slot) { *slot = i; }
        }
        stars
    }

    fn move_star(&mut self, dx: f64, dy: f64) {
        let Some(selected) = self.selection else { return; };
        let (x, y) = self.center(selected);
        if let Some((_, i)) = self.stars().into_iter().filter_map(|((sx, sy), i)| {
            let vx = f64::from(sx) - f64::from(x);
            let vy = (f64::from(sy) - f64::from(y)) * 2.0;
            let forward = vx * dx + vy * dy;
            let across = (vx * dy - vy * dx).abs();
            (forward > 0.0).then_some((forward.hypot(across) + across * 1.5, i))
        }).min_by(|(a, i), (b, j)| a.total_cmp(b).then_with(|| i.cmp(j))) {
            self.selection = Some(i);
        }
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        if matches!(key.kind, KeyEventKind::Release) { return false; }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') { return true; }
        if self.searching {
            match key.code {
                KeyCode::Esc => self.leave_search(),
                KeyCode::Enter => {
                    if self.selection.is_some() { self.play(); self.leave_search(); }
                }
                KeyCode::Tab => {
                    if self.selection.is_some() { self.leave_search(); self.library = false; }
                }
                KeyCode::Up => self.list_step(-1),
                KeyCode::Down => self.list_step(1),
                KeyCode::Backspace => { self.query.pop(); self.update_filter(); }
                KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                    self.query.push(c);
                    self.update_filter();
                }
                _ => {}
            }
            return false;
        }
        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Tab => self.library = !self.library,
            KeyCode::Char('/') => { self.library = true; self.searching = true; }
            KeyCode::Enter => self.play(),
            KeyCode::Char(' ') => self.player.toggle(),
            KeyCode::Up | KeyCode::Char('k' | 'K') if self.library => self.list_step(-1),
            KeyCode::Down | KeyCode::Char('j' | 'J') if self.library => self.list_step(1),
            KeyCode::Left | KeyCode::Char('h' | 'H') if !self.library => self.move_star(-1.0, 0.0),
            KeyCode::Right | KeyCode::Char('l' | 'L') if !self.library => self.move_star(1.0, 0.0),
            KeyCode::Up | KeyCode::Char('k' | 'K') if !self.library => self.move_star(0.0, -1.0),
            KeyCode::Down | KeyCode::Char('j' | 'J') if !self.library => self.move_star(0.0, 1.0),
            KeyCode::Char(c @ '1'..='3') if !self.library => {
                if let Some((target, _)) = self.selection.and_then(|i|
                    self.tracks[i].neighbors.get(c as usize - '1' as usize)) {
                    self.selection = Some(*target);
                }
            }
            _ => {}
        }
        false
    }

    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        if area.width < 36 || area.height < 15 {
            frame.render_widget(Paragraph::new("VOID · enlarge terminal (36 × 15)"), area);
            return;
        }
        let [header, body, playback, footer] = Layout::vertical([
            Constraint::Length(2), Constraint::Min(7), Constraint::Length(3), Constraint::Length(2),
        ]).areas(area);
        let tabs = if self.library { (" Galaxy ", "[Library]") } else { ("[Galaxy]", " Library ") };
        frame.render_widget(Paragraph::new(vec![
            Line::from(vec![Span::styled("V O I D  ", Style::default().fg(CYAN).add_modifier(Modifier::BOLD)),
                Span::styled("0.0.1     ", Style::default().fg(DIM)), Span::raw(tabs.0), Span::raw(tabs.1)]),
            Line::styled(format!("{} tracks · {} mapped", self.tracks.len(),
                self.tracks.iter().filter(|t| t.indexed).count()), Style::default().fg(DIM)),
        ]), header);
        if self.library { self.draw_library(frame, body); } else { self.draw_map(frame, body); }
        let (status, position) = self.player.status();
        let title = self.player.track.map(|i| self.tracks[i].tags.label()).unwrap_or_else(|| "Choose a track with Enter".into());
        let total = self.player.duration;
        let width = usize::from(playback.width.saturating_sub(17)).min(36);
        let amount = total.filter(|&x| x > 0.0).map(|x| (position / x).clamp(0.0, 1.0)).unwrap_or(0.0);
        let done = (amount * width as f64).round() as usize;
        frame.render_widget(Paragraph::new(vec![
            Line::styled(format!("{status}   {}", clock(position)), Style::default().fg(MINT)),
            Line::styled(title, Style::default().fg(INK)),
            Line::styled(format!("{}{}  {}", "━".repeat(done), "─".repeat(width - done),
                total.map(clock).unwrap_or_else(|| "--:--".into())), Style::default().fg(MINT)),
        ]), playback);
        let default_status = if !self.diagnostics.is_empty() { "See details with void inspect <folder>" }
            else if self.tracks.iter().any(|t| !t.indexed) { "Build the map with void index <folder>" } else { "" };
        let keys = if self.searching { "↑↓ Select  Enter Play  Tab Map  Esc Clear" }
            else if self.library { "↑↓ Select  / Search  Tab Map  Space Pause  q Quit" }
            else { "HJKL Move  1–3 Neighbors  / Search  Tab  Space  q" };
        frame.render_widget(Paragraph::new(vec![
            Line::styled(if self.message.is_empty() { default_status } else { &self.message }, Style::default().fg(PURPLE)),
            Line::styled(keys, Style::default().fg(DIM)),
        ]), footer);
    }

    fn draw_library(&self, frame: &mut Frame, body: Rect) {
        let [search, list, path] = Layout::vertical([Constraint::Length(1), Constraint::Min(1),
            Constraint::Length(1)]).areas(body);
        let label = if self.searching { format!("/ {}▏  ·  {} matches", self.query, self.visible.len()) }
            else { " / Search by title, artist or filename".into() };
        frame.render_widget(Paragraph::new(label).style(Style::default().fg(CYAN)), search);
        let row = self.visible.iter().position(|&i| self.selection == Some(i)).unwrap_or(0);
        let offset = row.saturating_sub(usize::from(list.height) / 2)
            .min(self.visible.len().saturating_sub(usize::from(list.height)));
        let rows = self.visible.iter().skip(offset).take(list.height as usize).map(|&i| {
            let (selected, playing) = self.priority(i);
            let icon = if selected && playing { "◆♪" } else if selected { "◆ " }
                else if playing { " ♪" } else { "  " };
            let color = if selected { CYAN } else if playing { MINT } else { INK };
            ListItem::new(format!("{icon}  {}", self.tracks[i].tags.label())).style(Style::default().fg(color))
        });
        if self.visible.is_empty() {
            frame.render_widget(Paragraph::new(if self.tracks.is_empty() { "No MP3 or FLAC files" } else { "No matching tracks" }), list);
        } else { frame.render_widget(List::new(rows), list); }
        if let Some(i) = self.selection {
            frame.render_widget(Paragraph::new(self.tracks[i].id.as_str()).style(Style::default().fg(DIM)), path);
        }
    }

    fn draw_map(&mut self, frame: &mut Frame, body: Rect) {
        let [space, info] = Layout::vertical([Constraint::Min(3), Constraint::Length(4)]).areas(body);
        let border = Block::default().borders(Borders::ALL).border_style(Style::default().fg(DIM));
        self.map = border.inner(space);
        frame.render_widget(border, space);
        let Some(i) = self.selection else {
            frame.render_widget(Paragraph::new("No MP3 or FLAC files"), self.map);
            return;
        };
        let track = &self.tracks[i];
        let mut dots = vec![0u8; self.map.width as usize * self.map.height as usize];
        let origin = self.center(i);
        let mut details = vec![Line::styled(track.tags.label(), Style::default().fg(CYAN))];
        for (number, (target, neighbor)) in track.neighbors.iter().enumerate() {
            line(&mut dots, self.map.width, origin, self.center(*target));
            let label = format!("{}  {}", number + 1, self.tracks[*target].tags.label());
            let text = if label.width() + neighbor.reason.width() + 3 <= info.width as usize {
                format!("{label} · {}", neighbor.reason)
            } else { label };
            details.push(Line::styled(text, Style::default().fg(INK)));
        }
        if track.neighbors.is_empty() {
            details.push(Line::styled(if track.indexed { "No mapped neighbors" }
                else { "Awaiting analysis" }, Style::default().fg(DIM)));
        }
        if self.map.width > 0 && self.map.height > 0 {
            let buffer = frame.buffer_mut();
            for (index, bits) in dots.into_iter().enumerate().filter(|(_, bits)| *bits != 0) {
                let symbol = char::from_u32(0x2800 + u32::from(bits)).unwrap();
                buffer.set_string(self.map.x + (index % self.map.width as usize) as u16,
                    self.map.y + (index / self.map.width as usize) as u16, symbol.to_string(), Style::default().fg(PURPLE));
            }
            for ((x, y), star) in self.stars() {
                let (symbol, color) = match self.priority(star) {
                    (true, true) => ("◆", MINT),
                    (true, false) => ("◎", CYAN),
                    (false, true) => ("♪", MINT),
                    _ if self.tracks[star].indexed => ("•", INK),
                    _ => ("·", DIM),
                };
                buffer.set_string(self.map.x + x, self.map.y + y, symbol, Style::default().fg(color));
            }
        }
        frame.render_widget(Paragraph::new(details), info);
    }
}

fn line(dots: &mut [u8], width: u16, a: (u16, u16), b: (u16, u16)) {
    if dots.is_empty() { return; }
    let (x, y) = (i32::from(a.0) * 2, i32::from(a.1) * 4 + 1);
    let (dx, dy) = ((i32::from(b.0) - i32::from(a.0)) * 2, (i32::from(b.1) - i32::from(a.1)) * 4);
    let steps = dx.abs().max(dy.abs()).max(1);
    const BRAILLE: [[u8; 2]; 4] = [[1, 8], [2, 16], [4, 32], [64, 128]];
    for step in 0..=steps {
        let sx = (x + (i64::from(dx) * i64::from(step) / i64::from(steps)) as i32) as usize;
        let sy = (y + (i64::from(dy) * i64::from(step) / i64::from(steps)) as i32) as usize;
        dots[(sy / 4) * width as usize + sx / 2] |= BRAILLE[sy % 4][sx % 2];
    }
}

fn clock(seconds: f64) -> String {
    let value = seconds as u64;
    format!("{:02}:{:02}", value / 60, value % 60)
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

pub fn run(mut app: App, start: Instant) -> Result<()> {
    enable_raw_mode()?;
    let screen = Screen;
    execute!(stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    terminal.hide_cursor()?;
    let mut dirty = true;
    let mut first_paint = None;
    loop {
        let last_status = app.player.status().0;
        if dirty {
            terminal.draw(|frame| app.draw(frame))?;
            first_paint.get_or_insert_with(|| start.elapsed());
        }
        dirty = match event::poll(Duration::from_millis(250))? {
            true => match event::read()? {
                Event::Key(key) => {
                    if app.key(key) { break; }
                    true
                }
                Event::Resize(_, _) => true,
                _ => false,
            },
            false => last_status == "PLAYING" || app.player.status().0 != last_status,
        };
    }
    drop(screen);
    use io::Write;
    writeln!(stdout(), "First frame: {:.1} ms", first_paint.unwrap_or_default().as_secs_f64() * 1000.0)?;
    Ok(())
}
