//! Bare `handy` on a terminal: browse, mark, extract or compress, watch progress.
//!
//! One model with a mode enum. The engine runs on a worker thread; the UI polls the
//! shared progress counters every 100 ms and the result arrives over a channel.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Gauge, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::compress::{CompressRequest, default_output};
use crate::extract::ExtractRequest;
use crate::format::{self, Codec, Format};
use crate::{Error, Progress, hms, human};

/// Formats offered when naming a compress output (Tab cycles).
const FORMATS: [Format; 5] = [
    Format::Tar(Codec::Zst),
    Format::Tar(Codec::Gz),
    Format::Tar(Codec::Xz),
    Format::Zip,
    Format::SevenZ,
];

pub fn run(start: PathBuf) -> io::Result<()> {
    let mut app = App::new(start)?;
    ratatui::run(|terminal| app.event_loop(terminal))
}

#[derive(Debug)]
struct Item {
    name: String,
    path: PathBuf,
    is_dir: bool,
    size: u64,
    archive: bool,
}

struct Job {
    title: String,
    p: Arc<Progress>,
    /// The output, plus an extra line for the done box.
    rx: Receiver<Result<(PathBuf, Option<String>), Error>>,
    started: Instant,
}

enum Mode {
    Browse,
    Name {
        input: String,
        sources: Vec<PathBuf>,
        format: usize,
        /// Split size as typed (`700M`, `2G`); empty = one file.
        split: String,
        /// Typing goes to the split size instead of the name.
        on_split: bool,
    },
    Running(Job),
    Done {
        ok: bool,
        lines: Vec<String>,
    },
}

pub struct App {
    cwd: PathBuf,
    items: Vec<Item>,
    list: ListState,
    marked: BTreeSet<PathBuf>,
    mode: Mode,
    status: String,
    quit: bool,
}

impl App {
    pub fn new(start: PathBuf) -> io::Result<Self> {
        let cwd = std::path::absolute(start)?;
        let mut app = App {
            cwd,
            items: Vec::new(),
            list: ListState::default(),
            marked: BTreeSet::new(),
            mode: Mode::Browse,
            status: String::new(),
            quit: false,
        };
        app.load(None)?;
        Ok(app)
    }

    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        while !self.quit {
            terminal.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(100))?
                && let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
            {
                self.on_key(k);
            }
            self.tick();
        }
        Ok(())
    }

    /// Re-read the current directory, optionally selecting `select`.
    fn load(&mut self, select: Option<&Path>) -> io::Result<()> {
        let mut items: Vec<Item> = fs::read_dir(&self.cwd)?
            .filter_map(Result::ok)
            .filter_map(|e| {
                let path = e.path();
                let meta = fs::metadata(&path).ok()?; // follows links; broken ones vanish
                let name = e.file_name().to_string_lossy().into_owned();
                let archive = meta.is_file() && format::from_ext(&name).is_some();
                Some(Item {
                    name,
                    path,
                    is_dir: meta.is_dir(),
                    size: meta.len(),
                    archive,
                })
            })
            .collect();
        items.sort_by(|a, b| {
            (!a.is_dir, a.name.to_lowercase()).cmp(&(!b.is_dir, b.name.to_lowercase()))
        });
        if let Some(parent) = self.cwd.parent() {
            items.insert(
                0,
                Item {
                    name: "..".into(),
                    path: parent.to_path_buf(),
                    is_dir: true,
                    size: 0,
                    archive: false,
                },
            );
        }
        let pos = select.and_then(|s| items.iter().position(|i| i.path == s));
        self.items = items;
        self.list
            .select((!self.items.is_empty()).then_some(pos.unwrap_or(0)));
        Ok(())
    }

    fn selected(&self) -> Option<&Item> {
        self.list.selected().and_then(|i| self.items.get(i))
    }

    fn cd(&mut self, dir: PathBuf) {
        let from = self.cwd.clone();
        self.cwd = dir;
        self.marked.clear();
        match self.load(Some(&from)) {
            Ok(()) => self.status.clear(),
            Err(e) => {
                self.status = format!("can't open {}: {e}", self.cwd.display());
                self.cwd = from;
                let _ = self.load(None);
            }
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) {
        let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.mode {
            Mode::Browse => self.browse_key(k.code, ctrl_c),
            Mode::Name {
                input,
                format,
                split,
                on_split,
                ..
            } => match k.code {
                _ if !self.status.is_empty() && k.code != KeyCode::Enter => {
                    self.status.clear(); // the old error goes with the next edit
                    self.on_key(k);
                }
                KeyCode::Esc => self.mode = Mode::Browse,
                _ if ctrl_c => self.mode = Mode::Browse,
                KeyCode::Enter => self.start_compress(),
                KeyCode::Up | KeyCode::Down => *on_split = !*on_split,
                KeyCode::Tab | KeyCode::BackTab => {
                    let step = if k.code == KeyCode::Tab {
                        1
                    } else {
                        FORMATS.len() - 1
                    };
                    *format = (*format + step) % FORMATS.len();
                    let (stem, _) = format::split_ext(input);
                    *input = format!("{stem}{}", FORMATS[*format].ext());
                }
                KeyCode::Backspace => {
                    let field = if *on_split { split } else { input };
                    field.pop();
                }
                KeyCode::Char(c) if !c.is_control() => {
                    let field = if *on_split { split } else { input };
                    field.push(c);
                }
                _ => {}
            },
            Mode::Running(job) => {
                if ctrl_c || matches!(k.code, KeyCode::Esc | KeyCode::Char('q')) {
                    job.p.cancel(); // the worker cleans up, then `tick` sees the result
                }
            }
            Mode::Done { .. } => {
                if ctrl_c || k.code == KeyCode::Char('q') {
                    self.quit = true;
                } else {
                    self.mode = Mode::Browse;
                }
            }
        }
    }

    fn browse_key(&mut self, code: KeyCode, ctrl_c: bool) {
        let n = self.items.len();
        let cur = self.list.selected().unwrap_or(0);
        match code {
            _ if ctrl_c => self.quit = true,
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.list.select(Some(cur.saturating_sub(1))),
            KeyCode::Down | KeyCode::Char('j') if n > 0 => {
                self.list.select(Some((cur + 1).min(n - 1)))
            }
            KeyCode::PageUp => self.list.select(Some(cur.saturating_sub(10))),
            KeyCode::PageDown if n > 0 => self.list.select(Some((cur + 10).min(n - 1))),
            KeyCode::Home => self.list.select(Some(0)),
            KeyCode::End if n > 0 => self.list.select(Some(n - 1)),
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                if let Some(parent) = self.cwd.parent() {
                    self.cd(parent.to_path_buf());
                }
            }
            KeyCode::Char(' ') => {
                if let Some(item) = self.selected().filter(|i| i.name != "..") {
                    let path = item.path.clone();
                    if !self.marked.remove(&path) {
                        self.marked.insert(path);
                    }
                    self.list.select(Some((cur + 1).min(n.saturating_sub(1))));
                }
            }
            KeyCode::Char('c') => self.name_compress(),
            KeyCode::Char('r') => {
                let keep = self.selected().map(|i| i.path.clone());
                let _ = self.load(keep.as_deref());
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('x') => {
                let Some(item) = self.selected() else { return };
                if item.is_dir {
                    if code != KeyCode::Char('x') {
                        let path = item.path.clone();
                        self.cd(path);
                    }
                } else if item.archive || format::detect(&item.path).is_some() {
                    let path = item.path.clone();
                    self.start_extract(path);
                } else {
                    self.status = format!(
                        "{} is not an archive: press space to mark it, then c to compress",
                        item.name
                    );
                }
            }
            _ => {}
        }
    }

    fn name_compress(&mut self) {
        let sources: Vec<PathBuf> = if self.marked.is_empty() {
            match self.selected().filter(|i| i.name != "..") {
                Some(i) => vec![i.path.clone()],
                None => return,
            }
        } else {
            self.marked.iter().cloned().collect()
        };
        let single_file = sources.len() == 1 && sources[0].is_file();
        let default = format::default_format(single_file);
        let format = FORMATS.iter().position(|f| *f == default).unwrap_or(0);
        let out = default_output(&sources[0], default);
        let input = out
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.status.clear();
        self.mode = Mode::Name {
            input,
            sources,
            format,
            split: String::new(),
            on_split: false,
        };
    }

    fn start_extract(&mut self, source: PathBuf) {
        let title = format!("extracting {}", file_name(&source));
        let req = ExtractRequest {
            source,
            ..Default::default()
        };
        self.spawn(title, move |p| {
            crate::extract::extract(&req, p).map(|o| (o.output, None))
        });
    }

    fn start_compress(&mut self) {
        let Mode::Name {
            input,
            sources,
            split,
            ..
        } = &self.mode
        else {
            return;
        };
        if input.trim().is_empty() {
            return;
        }
        let split = match split.trim() {
            "" => None,
            s => match crate::split::parse_size(s) {
                Some(n) => Some(n),
                None => {
                    self.status = format!("split size {s:?}? use a size like 700M or 2G");
                    return;
                }
            },
        };
        let output = self.cwd.join(input.trim());
        let title = format!("compressing to {}", input.trim());
        let req = CompressRequest {
            sources: sources.clone(),
            output: Some(output),
            split,
            ..Default::default()
        };
        self.marked.clear();
        self.spawn(title, move |p| {
            crate::compress::compress(&req, p).map(|o| {
                let parts = match o.parts.as_slice() {
                    [] => None,
                    [_] => Some("1 part".into()),
                    [first, .., last] => Some(format!(
                        "{} parts: {} … {}",
                        o.parts.len(),
                        file_name(first),
                        file_name(last)
                    )),
                };
                (o.output, parts)
            })
        });
    }

    fn spawn<F>(&mut self, title: String, job: F)
    where
        F: FnOnce(&Arc<Progress>) -> crate::Result<(PathBuf, Option<String>)> + Send + 'static,
    {
        let p = Progress::new();
        let (tx, rx) = mpsc::channel();
        let worker = p.clone();
        thread::spawn(move || {
            let _ = tx.send(job(&worker));
        });
        self.status.clear();
        self.mode = Mode::Running(Job {
            title,
            p,
            rx,
            started: Instant::now(),
        });
    }

    /// Collect a finished job's result.
    pub fn tick(&mut self) {
        let Mode::Running(job) = &self.mode else {
            return;
        };
        let result = match job.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err(Error::new(crate::Code::IoError, "worker crashed"))
            }
        };
        let elapsed = hms(job.started.elapsed().as_secs());
        let warnings = job.p.warnings();
        let (ok, mut lines) = match result {
            Ok((out, extra)) => {
                let _ = self.load(Some(&out));
                let mut l = vec![format!("done in {elapsed}"), out.display().to_string()];
                l.extend(extra);
                (true, l)
            }
            Err(e) => {
                let _ = self.load(None);
                let mut l = vec![format!("{}: {}", e.code.as_str(), e.message)];
                l.extend(e.detail);
                (false, l)
            }
        };
        lines.extend(warnings.into_iter().map(|w| format!("warning: {w}")));
        self.mode = Mode::Done { ok, lines };
    }

    fn draw(&mut self, f: &mut Frame) {
        let [top, body, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(f.area());

        let mut title = format!(" handy  {}", self.cwd.display());
        if !self.marked.is_empty() {
            title.push_str(&format!("   [{} marked]", self.marked.len()));
        }
        f.render_widget(Line::from(title).bold(), top);

        let items: Vec<ListItem> = self
            .items
            .iter()
            .map(|i| {
                let mark = if self.marked.contains(&i.path) {
                    "●"
                } else {
                    " "
                };
                let size = if i.is_dir {
                    String::new()
                } else {
                    human(i.size)
                };
                let name = if i.is_dir {
                    format!("{}/", i.name)
                } else {
                    i.name.clone()
                };
                let line = format!("{mark} {name:<50} {size:>10}");
                let style = if i.archive {
                    Style::new().add_modifier(Modifier::BOLD)
                } else if i.is_dir {
                    Style::new().blue()
                } else {
                    Style::new()
                };
                ListItem::new(line).style(style)
            })
            .collect();
        let list = List::new(items)
            .block(Block::bordered())
            .highlight_style(Style::new().reversed());
        f.render_stateful_widget(list, body, &mut self.list);

        let help_text = match &self.mode {
            Mode::Browse if !self.status.is_empty() => self.status.clone(),
            Mode::Browse => {
                "↑↓ move  ⏎ open/extract  space mark  c compress  ⌫ up  r refresh  q quit".into()
            }
            Mode::Name { .. } => "↑↓ name/split size  Tab format  ⏎ start  Esc back".into(),
            Mode::Running(_) => "Esc cancel".into(),
            Mode::Done { .. } => "any key: back  q quit".into(),
        };
        f.render_widget(Line::from(help_text).dim(), help);

        match &self.mode {
            Mode::Name {
                input,
                sources,
                format,
                split,
                on_split,
            } => {
                let area = popup(body, 70, 7);
                let focus = |on: bool, text: String| {
                    if on {
                        Line::from(format!("{text}▏")).bold()
                    } else {
                        Line::from(text)
                    }
                };
                let what = if sources.len() == 1 {
                    file_name(&sources[0])
                } else {
                    format!("{} items", sources.len())
                };
                let split_hint = if split.is_empty() && !*on_split {
                    "one file  (↓ to split into parts, e.g. 2G)".to_string()
                } else {
                    split.clone()
                };
                let text = vec![
                    Line::from(format!("Compress {what} to:")),
                    focus(!*on_split, format!("> {input}")),
                    focus(*on_split, format!("split: {split_hint}")),
                    Line::from(format!(
                        "format: {}   (Tab to change)",
                        FORMATS[*format].name()
                    ))
                    .dim(),
                    Line::from(self.status.as_str()).red(),
                ];
                f.render_widget(Clear, area);
                f.render_widget(
                    Paragraph::new(text).block(Block::bordered().title(" compress ")),
                    area,
                );
            }
            Mode::Running(job) => {
                let area = popup(body, 70, 6);
                let (done, total) = job.p.snapshot();
                let secs = job.started.elapsed().as_secs_f64().max(0.001);
                let speed = done as f64 / secs;
                let (ratio, label) = if total > 0 && done <= total {
                    let eta = if speed > 0.0 {
                        format!("  ETA {}", hms(((total - done) as f64 / speed) as u64))
                    } else {
                        String::new()
                    };
                    (
                        done as f64 / total as f64,
                        format!(
                            "{:.0}%  {}/{}  {}/s{eta}",
                            done as f64 * 100.0 / total as f64,
                            human(done),
                            human(total),
                            human(speed as u64)
                        ),
                    )
                } else {
                    (0.0, format!("working… {}", hms(secs as u64)))
                };
                let title = if job.p.is_cancelled() {
                    " cancelling… ".to_string()
                } else {
                    format!(" {} ", job.title)
                };
                let block = Block::bordered().title(title);
                let inner = block.inner(area);
                f.render_widget(Clear, area);
                f.render_widget(block, area);
                let [g, item] =
                    Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(inner);
                f.render_widget(
                    Gauge::default().ratio(ratio.clamp(0.0, 1.0)).label(label),
                    g,
                );
                f.render_widget(Line::from(job.p.item()).dim(), item);
            }
            Mode::Done { ok, lines } => {
                let area = popup(body, 76, (lines.len() as u16 + 2).min(body.height));
                let title = if *ok { " done " } else { " failed " };
                let text: Vec<Line> = lines.iter().map(|l| Line::from(l.as_str())).collect();
                f.render_widget(Clear, area);
                f.render_widget(
                    Paragraph::new(text)
                        .wrap(Wrap { trim: false })
                        .block(Block::bordered().title(title)),
                    area,
                );
            }
            Mode::Browse => {}
        }
    }
}

/// A centred box `width` wide (capped to the area) and `height` tall.
fn popup(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn select(app: &mut App, name: &str) {
        let i = app.items.iter().position(|i| i.name == name).unwrap();
        app.list.select(Some(i));
    }

    fn wait_done(app: &mut App) {
        for _ in 0..500 {
            app.tick();
            if matches!(app.mode, Mode::Done { .. }) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("job didn't finish");
    }

    fn screen(app: &mut App) -> String {
        let mut t = ratatui::Terminal::new(TestBackend::new(100, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer();
        buf.content().iter().map(|c| c.symbol()).collect()
    }

    #[test]
    fn mark_compress_then_extract() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("docs")).unwrap();
        fs::write(d.path().join("docs/a.txt"), b"A").unwrap();
        let mut app = App::new(d.path().to_path_buf()).unwrap();
        assert!(screen(&mut app).contains("docs/"));

        select(&mut app, "docs");
        app.on_key(key(KeyCode::Char('c')));
        let Mode::Name { input, .. } = &app.mode else {
            panic!("not naming")
        };
        assert_eq!(
            *input,
            format!("docs{}", format::default_format(false).ext())
        );

        // pick zip explicitly
        while !matches!(&app.mode, Mode::Name { input, .. } if input.ends_with(".zip")) {
            app.on_key(key(KeyCode::Tab));
        }
        assert!(screen(&mut app).contains("docs.zip"));
        app.on_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::Running(_)));
        wait_done(&mut app);
        let Mode::Done { ok, lines } = &app.mode else {
            unreachable!()
        };
        assert!(ok, "{lines:?}");
        assert!(d.path().join("docs.zip").is_file());

        app.on_key(key(KeyCode::Char('x'))); // dismiss
        fs::remove_dir_all(d.path().join("docs")).unwrap();
        let _ = app.load(None);
        select(&mut app, "docs.zip");
        app.on_key(key(KeyCode::Enter));
        wait_done(&mut app);
        assert_eq!(
            fs::read_to_string(d.path().join("docs/a.txt")).unwrap(),
            "A"
        );
    }

    #[test]
    fn navigation_and_non_archives() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("sub")).unwrap();
        fs::write(d.path().join("notes.txt"), b"n").unwrap();
        let mut app = App::new(d.path().to_path_buf()).unwrap();

        select(&mut app, "notes.txt");
        app.on_key(key(KeyCode::Enter));
        assert!(app.status.contains("not an archive"));
        app.on_key(key(KeyCode::Char(' ')));
        assert_eq!(app.marked.len(), 1);

        select(&mut app, "sub");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.cwd, std::path::absolute(d.path().join("sub")).unwrap());
        assert!(app.marked.is_empty(), "marks are per directory");
        app.on_key(key(KeyCode::Backspace));
        assert_eq!(
            app.selected().unwrap().name,
            "sub",
            "returns to where it came from"
        );
        app.on_key(key(KeyCode::Char('q')));
        assert!(app.quit);
    }

    #[test]
    fn cancel_drains_until_cleanup() {
        let d = tempfile::tempdir().unwrap();
        let big: Vec<u8> = (0..32u32 << 20)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        fs::write(d.path().join("big.bin"), &big).unwrap();
        let mut app = App::new(d.path().to_path_buf()).unwrap();
        select(&mut app, "big.bin");
        app.on_key(key(KeyCode::Char('c')));
        if let Mode::Name { input, .. } = &mut app.mode {
            *input = "big.tar.xz".into();
        }
        app.on_key(key(KeyCode::Enter));
        app.on_key(key(KeyCode::Esc));
        assert!(
            matches!(app.mode, Mode::Running(_)),
            "stays until the worker finishes"
        );
        wait_done(&mut app);
        let names: Vec<_> = fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["big.bin"], "no partial output left");
    }

    #[test]
    fn split_from_the_compress_dialog() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("docs")).unwrap();
        let mut x = 0x9E37_79B9_7F4A_7C15u64; // xorshift: incompressible
        let blob: Vec<u8> = (0..300_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        fs::write(d.path().join("docs/blob.bin"), &blob).unwrap();
        let mut app = App::new(d.path().to_path_buf()).unwrap();
        select(&mut app, "docs");

        let type_split = |app: &mut App, size: &str| {
            app.on_key(key(KeyCode::Char('c')));
            app.on_key(key(KeyCode::Down));
            for c in size.chars() {
                app.on_key(key(KeyCode::Char(c)));
            }
            app.on_key(key(KeyCode::Enter));
        };
        type_split(&mut app, "12x");
        assert!(matches!(app.mode, Mode::Name { .. }), "a bad size stays");
        assert!(screen(&mut app).contains("700M or 2G"));
        app.on_key(key(KeyCode::Backspace));
        assert!(app.status.is_empty(), "the next edit clears the error");
        assert!(matches!(&app.mode, Mode::Name { split, .. } if split == "12"));
        app.on_key(key(KeyCode::Esc));

        type_split(&mut app, "64K");
        wait_done(&mut app);
        let Mode::Done { ok, lines } = &app.mode else {
            unreachable!()
        };
        assert!(ok, "{lines:?}");
        let ext = format::default_format(false).ext();
        let part = |i: usize| d.path().join(format!("docs{ext}.{i:03}"));
        assert!(part(1).is_file() && part(2).is_file());
        assert!(lines.iter().any(|l| l.contains(" parts: ")), "{lines:?}");
        assert_eq!(app.selected().unwrap().path, part(1));
    }
}
