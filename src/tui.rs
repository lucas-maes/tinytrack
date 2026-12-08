use crate::cli::{
    cmd_keygen, default_dir, flatten_json, fmt_age, fmt_num, load_store, resolve_run, sparkline,
    truncate, BrailleCanvas, Style,
};
use crate::reader::{Point, RunInfo, Store};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Runs,
    Detail,
    Plot,
    Diff,
    Help,
}

#[derive(Clone, Copy)]
struct SlashCmd {
    name: &'static str,
    usage: &'static str,
    desc: &'static str,
}

const SLASH_CMDS: &[SlashCmd] = &[
    SlashCmd { name: "/ls", usage: "/ls [project]", desc: "Browse runs list (optional project filter)" },
    SlashCmd { name: "/show", usage: "/show [run]", desc: "Inspect run config & metric sparklines" },
    SlashCmd { name: "/plot", usage: "/plot [metric]", desc: "Braille chart for a metric across selected runs" },
    SlashCmd { name: "/diff", usage: "/diff [r1 r2 ...]", desc: "Compare config & latest metrics side by side" },
    SlashCmd { name: "/dir", usage: "/dir <path>", desc: "Switch runs directory" },
    SlashCmd { name: "/ema", usage: "/ema <0.0-0.99>", desc: "Set EMA smoothing factor" },
    SlashCmd { name: "/preempted", usage: "/preempted", desc: "Toggle discarded preempted tails" },
    SlashCmd { name: "/select", usage: "/select <all|none|run>", desc: "Select or deselect runs for plots & diff" },
    SlashCmd { name: "/export", usage: "/export <run> <metric> [file]", desc: "Export metric series to TSV" },
    SlashCmd { name: "/ui", usage: "/ui [port]", desc: "Start local web UI in background (default 8080)" },
    SlashCmd { name: "/refresh", usage: "/refresh", desc: "Rescan runs directory from disk" },
    SlashCmd { name: "/keygen", usage: "/keygen [path]", desc: "Generate a 32-byte encryption key" },
    SlashCmd { name: "/help", usage: "/help", desc: "Show commands and keyboard shortcuts" },
    SlashCmd { name: "/quit", usage: "/quit", desc: "Exit tinytrack CLI" },
];

struct RawTerminal {
    saved: Option<String>,
}

impl RawTerminal {
    fn enter() -> io::Result<Self> {
        let saved = stty_capture(&["-g"]);
        let ok = Command::new("stty")
            .args(["raw", "-echo", "min", "1", "time", "0"])
            .stdin(Stdio::inherit())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "interactive mode requires a TTY (use subcommands like `tt ls` when piped)",
            ));
        }
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H");
        let _ = out.flush();
        Ok(Self { saved })
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[?25h\x1b[?1049l\x1b[0m");
        let _ = out.flush();
        if let Some(ref mode) = self.saved {
            let _ = Command::new("stty")
                .arg(mode)
                .stdin(Stdio::inherit())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        } else {
            let _ = Command::new("stty")
                .arg("sane")
                .stdin(Stdio::inherit())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn stty_capture(args: &[&str]) -> Option<String> {
    let out = Command::new("stty")
        .args(args)
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn term_size() -> (usize, usize) {
    if let Some(s) = stty_capture(&["size"]) {
        let mut it = s.split_whitespace();
        if let (Some(r), Some(c)) = (it.next(), it.next()) {
            if let (Ok(rows), Ok(cols)) = (r.parse::<usize>(), c.parse::<usize>()) {
                return (cols.max(40), rows.max(14));
            }
        }
    }
    (100, 30)
}

#[derive(Debug, PartialEq, Eq)]
enum Key {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Esc,
    Up,
    Down,
    Left,
    Right,
    CtrlC,
    CtrlD,
    CtrlU,
}

fn read_key(stdin: &mut io::StdinLock<'_>) -> io::Result<Option<Key>> {
    let mut b = [0u8; 1];
    if stdin.read(&mut b)? == 0 {
        return Ok(None);
    }
    match b[0] {
        3 => Ok(Some(Key::CtrlC)),
        4 => Ok(Some(Key::CtrlD)),
        9 => Ok(Some(Key::Tab)),
        10 | 13 => Ok(Some(Key::Enter)),
        21 => Ok(Some(Key::CtrlU)),
        127 | 8 => Ok(Some(Key::Backspace)),
        27 => {
            let mut seq = [0u8; 1];
            // Peek escape sequence if available via raw read; handle CSI arrows cleanly.
            // Use non-blocking stty only if needed? Wait: CSI arrives atomically from terminal.
            if stdin.read(&mut seq)? == 0 {
                return Ok(Some(Key::Esc));
            }
            if seq[0] == b'[' || seq[0] == b'O' {
                let mut code = [0u8; 1];
                if stdin.read(&mut code)? == 0 {
                    return Ok(Some(Key::Esc));
                }
                match code[0] {
                    b'A' => Ok(Some(Key::Up)),
                    b'B' => Ok(Some(Key::Down)),
                    b'C' => Ok(Some(Key::Right)),
                    b'D' => Ok(Some(Key::Left)),
                    _ => Ok(Some(Key::Esc)),
                }
            } else {
                Ok(Some(Key::Esc))
            }
        }
        c if c >= 32 => {
            // Decode UTF-8 sequence if multibyte
            let width = if c < 0x80 {
                1
            } else if c & 0xE0 == 0xC0 {
                2
            } else if c & 0xF0 == 0xE0 {
                3
            } else {
                4
            };
            let mut buf = [0u8; 4];
            buf[0] = c;
            if width > 1 {
                let _ = stdin.read_exact(&mut buf[1..width]);
            }
            let ch = std::str::from_utf8(&buf[..width])
                .ok()
                .and_then(|s| s.chars().next())
                .unwrap_or(' ');
            Ok(Some(Key::Char(ch)))
        }
        _ => Ok(Some(Key::Esc)),
    }
}

struct App {
    dir: PathBuf,
    store: Store,
    runs: Vec<RunInfo>,
    selected: HashSet<String>,
    project_filter: Option<String>,
    view: View,
    run_cursor: usize,
    metric_cursor: usize,
    active_run: Option<String>,
    active_metric: Option<String>,
    diff_runs: Vec<String>,
    ema: f64,
    show_preempted: bool,
    style: Style,
    prompt_active: bool,
    input: String,
    menu_idx: usize,
    status_msg: String,
    ui_url: Option<String>,
    should_quit: bool,
}

impl App {
    fn new(dir: PathBuf, no_color: bool) -> Result<Self, String> {
        let store = load_store(&dir)?;
        let runs = store.list_runs();
        let selected: HashSet<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
        let active_metric = runs.first().and_then(|r| r.metrics.first().cloned());
        let active_run = runs.first().map(|r| r.run_dir.clone());
        let status_msg = format!(
            "Loaded {} run(s) from {}  •  Type / for commands",
            runs.len(),
            dir.display()
        );
        Ok(Self {
            dir,
            store,
            runs,
            selected,
            project_filter: None,
            view: View::Runs,
            run_cursor: 0,
            metric_cursor: 0,
            active_run,
            active_metric,
            diff_runs: Vec::new(),
            ema: 0.0,
            show_preempted: false,
            style: Style::new(no_color),
            prompt_active: false,
            input: String::new(),
            menu_idx: 0,
            status_msg,
            ui_url: None,
            should_quit: false,
        })
    }

    fn visible_runs(&self) -> Vec<&RunInfo> {
        self.runs
            .iter()
            .filter(|r| {
                self.project_filter
                    .as_deref()
                    .map(|p| r.project == p)
                    .unwrap_or(true)
            })
            .collect()
    }

    fn all_metrics(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for r in &self.runs {
            for m in &r.metrics {
                set.insert(m.clone());
            }
        }
        set.into_iter().collect()
    }

    fn refresh(&mut self) {
        match load_store(&self.dir) {
            Ok(store) => {
                let prev_known: HashSet<String> = self.runs.iter().map(|r| r.run_dir.clone()).collect();
                self.runs = store.list_runs();
                self.store = store;
                for r in &self.runs {
                    if !prev_known.contains(&r.run_dir) {
                        self.selected.insert(r.run_dir.clone());
                    }
                }
                let vis_len = self.visible_runs().len();
                if vis_len == 0 {
                    self.run_cursor = 0;
                } else if self.run_cursor >= vis_len {
                    self.run_cursor = vis_len - 1;
                }
                if self.active_metric.is_none() {
                    self.active_metric = self.all_metrics().into_iter().next();
                }
                self.status_msg = format!("Refreshed {} run(s) from {}", self.runs.len(), self.dir.display());
            }
            Err(e) => self.status_msg = format!("Refresh error: {e}"),
        }
    }

    fn completions(&self) -> Vec<(String, String)> {
        let trimmed = self.input.trim_start();
        if !trimmed.starts_with('/') {
            return Vec::new();
        }
        // Complete metric names after "/plot "
        if let Some(rest) = trimmed.strip_prefix("/plot ") {
            let q = rest.trim().to_ascii_lowercase();
            return self
                .all_metrics()
                .into_iter()
                .filter(|m| q.is_empty() || m.to_ascii_lowercase().contains(&q))
                .take(8)
                .map(|m| (format!("/plot {m}"), "metric".to_string()))
                .collect();
        }
        // Complete run IDs after "/show "
        if let Some(rest) = trimmed.strip_prefix("/show ") {
            let q = rest.trim().to_ascii_lowercase();
            return self
                .runs
                .iter()
                .filter(|r| q.is_empty() || r.id.to_ascii_lowercase().contains(&q))
                .take(8)
                .map(|r| (format!("/show {}", r.id), format!("{} · {}", r.project, r.status)))
                .collect();
        }
        let q = trimmed.to_ascii_lowercase();
        SLASH_CMDS
            .iter()
            .filter(|c| c.name.starts_with(&q) || c.usage.to_ascii_lowercase().contains(&q))
            .map(|c| (c.usage.to_string(), c.desc.to_string()))
            .collect()
    }

    fn execute_command(&mut self, raw: &str) {
        let line = raw.trim();
        if line.is_empty() {
            return;
        }
        let normalized = if line.starts_with('/') {
            line.to_string()
        } else {
            format!("/{line}")
        };
        let parts: Vec<&str> = normalized.split_whitespace().collect();
        let cmd = parts[0];
        let args = &parts[1..];

        match cmd {
            "/ls" | "/runs" => {
                self.project_filter = args.first().map(|s| s.to_string());
                self.run_cursor = 0;
                self.view = View::Runs;
                self.status_msg = match &self.project_filter {
                    Some(p) => format!("Filtered runs to project '{p}'"),
                    None => format!("Showing all {} run(s)", self.runs.len()),
                };
            }
            "/show" => {
                if let Some(q) = args.first() {
                    match resolve_run(&self.runs, q) {
                        Ok(r) => {
                            self.active_run = Some(r.run_dir.clone());
                            self.metric_cursor = 0;
                            self.view = View::Detail;
                            self.status_msg = format!("Inspecting {}/{}", r.project, r.id);
                        }
                        Err(e) => self.status_msg = e,
                    }
                } else if let Some((rd, proj, id)) = self
                    .visible_runs()
                    .get(self.run_cursor)
                    .map(|r| (r.run_dir.clone(), r.project.clone(), r.id.clone()))
                {
                    self.active_run = Some(rd);
                    self.metric_cursor = 0;
                    self.view = View::Detail;
                    self.status_msg = format!("Inspecting {proj}/{id}");
                } else {
                    self.status_msg = "No run selected".into();
                }
            }
            "/plot" => {
                let target = if let Some(m) = args.first() {
                    let exact = self.all_metrics().into_iter().find(|x| x == m);
                    exact.or_else(|| {
                        let q = m.to_ascii_lowercase();
                        self.all_metrics()
                            .into_iter()
                            .find(|x| x.to_ascii_lowercase().contains(&q))
                    })
                } else {
                    self.active_metric
                        .clone()
                        .or_else(|| self.all_metrics().into_iter().next())
                };
                if let Some(m) = target {
                    self.active_metric = Some(m.clone());
                    self.view = View::Plot;
                    self.status_msg = format!("Plotting '{m}' (←/→ switch metric, +/- EMA, p preempted)");
                } else {
                    self.status_msg = "No metrics found to plot".into();
                }
            }
            "/diff" => {
                if args.len() >= 2 {
                    let mut dirs = Vec::new();
                    for q in args {
                        match resolve_run(&self.runs, q) {
                            Ok(r) => dirs.push(r.run_dir.clone()),
                            Err(e) => {
                                self.status_msg = e;
                                return;
                            }
                        }
                    }
                    self.diff_runs = dirs;
                } else {
                    self.diff_runs = self
                        .runs
                        .iter()
                        .filter(|r| self.selected.contains(&r.run_dir))
                        .map(|r| r.run_dir.clone())
                        .collect();
                }
                if self.diff_runs.len() < 2 {
                    self.status_msg = "Select at least 2 runs (Space) or pass `/diff run1 run2`".into();
                } else {
                    self.view = View::Diff;
                    self.status_msg = format!("Comparing {} runs", self.diff_runs.len());
                }
            }
            "/dir" => {
                let Some(p) = args.first() else {
                    self.status_msg = format!("Current dir: {}", self.dir.display());
                    return;
                };
                let expanded = if let Some(rest) = p.strip_prefix("~/") {
                    std::env::var("HOME")
                        .map(|h| PathBuf::from(h).join(rest))
                        .unwrap_or_else(|_| PathBuf::from(p))
                } else {
                    PathBuf::from(p)
                };
                match load_store(&expanded) {
                    Ok(store) => {
                        self.dir = expanded;
                        self.runs = store.list_runs();
                        self.store = store;
                        self.selected = self.runs.iter().map(|r| r.run_dir.clone()).collect();
                        self.project_filter = None;
                        self.run_cursor = 0;
                        self.active_run = self.runs.first().map(|r| r.run_dir.clone());
                        self.active_metric = self.all_metrics().into_iter().next();
                        self.view = View::Runs;
                        self.status_msg = format!(
                            "Switched to {} ({} run(s))",
                            self.dir.display(),
                            self.runs.len()
                        );
                    }
                    Err(e) => self.status_msg = e,
                }
            }
            "/ema" => {
                let Some(val) = args.first() else {
                    self.status_msg = format!("Current EMA smoothing: {:.2}", self.ema);
                    return;
                };
                match val.parse::<f64>() {
                    Ok(v) if (0.0..1.0).contains(&v) => {
                        self.ema = v;
                        self.status_msg = format!("EMA smoothing set to {:.2}", self.ema);
                    }
                    _ => self.status_msg = "EMA must be between 0.0 and 0.99".into(),
                }
            }
            "/preempted" => {
                self.show_preempted = !self.show_preempted;
                self.status_msg = format!(
                    "Show preempted tails: {}",
                    if self.show_preempted { "ON" } else { "OFF" }
                );
            }
            "/select" => {
                match args.first().copied() {
                    Some("all") => {
                        self.selected = self.runs.iter().map(|r| r.run_dir.clone()).collect();
                        self.status_msg = format!("Selected all {} runs", self.selected.len());
                    }
                    Some("none") | Some("clear") => {
                        self.selected.clear();
                        self.status_msg = "Cleared run selection".into();
                    }
                    Some(q) => match resolve_run(&self.runs, q) {
                        Ok(r) => {
                            let rd = r.run_dir.clone();
                            if !self.selected.remove(&rd) {
                                self.selected.insert(rd);
                            }
                            self.status_msg = format!("Toggled {}", r.id);
                        }
                        Err(e) => self.status_msg = e,
                    },
                    None => self.status_msg = "Usage: /select <all|none|run>".into(),
                }
            }
            "/export" => {
                if args.len() < 2 {
                    self.status_msg = "Usage: /export <run> <metric> [out.tsv]".into();
                    return;
                }
                match resolve_run(&self.runs, args[0]) {
                    Ok(run) => {
                        let metric = args[1];
                        let map = self.store.query_series(
                            std::slice::from_ref(&run.run_dir),
                            metric,
                            0,
                            self.ema,
                            self.show_preempted,
                        );
                        let pts = map.get(&run.run_dir).map(Vec::as_slice).unwrap_or(&[]);
                        let out_file = args.get(2).map(|s| s.to_string()).unwrap_or_else(|| {
                            format!(
                                "{}_{}.tsv",
                                run.id.replace('/', "_"),
                                metric.replace('/', "_")
                            )
                        });
                        let mut buf = String::from("step\twall_ms\tvalue\n");
                        for p in pts {
                            buf.push_str(&format!("{}\t{}\t{}\n", p.step, p.wall_ms, p.value));
                        }
                        match fs::write(&out_file, buf) {
                            Ok(()) => {
                                self.status_msg =
                                    format!("Exported {} points to {}", pts.len(), out_file)
                            }
                            Err(e) => self.status_msg = format!("Export failed: {e}"),
                        }
                    }
                    Err(e) => self.status_msg = e,
                }
            }
            "/ui" | "/serve" => {
                if let Some(ref url) = self.ui_url {
                    self.status_msg = format!("Web UI already running at {url}");
                    return;
                }
                let port = args.first().copied().unwrap_or("8080").to_string();
                let dir_str = self.dir.display().to_string();
                let url = format!("http://127.0.0.1:{port}");
                thread::spawn(move || {
                    let srv_args = vec![
                        "--dir".to_string(),
                        dir_str,
                        "--port".to_string(),
                        port,
                    ];
                    let _ = crate::server::run_args(&srv_args);
                });
                self.ui_url = Some(url.clone());
                self.status_msg = format!("Started local web UI in background at {url}");
            }
            "/refresh" | "/r" => self.refresh(),
            "/keygen" => {
                let mut kg_args = Vec::new();
                if let Some(p) = args.first() {
                    kg_args.push("--out".to_string());
                    kg_args.push((*p).to_string());
                }
                match cmd_keygen(&kg_args) {
                    Ok(()) => self.status_msg = "Generated new encryption key".into(),
                    Err(e) => self.status_msg = e,
                }
            }
            "/help" | "/?" => {
                self.view = View::Help;
                self.status_msg = "Showing commands & shortcuts (Esc to return)".into();
            }
            "/quit" | "/q" | "/exit" => {
                self.should_quit = true;
            }
            other => {
                self.status_msg = format!("Unknown command '{other}' — type /help");
            }
        }
    }

    fn handle_key(&mut self, key: Key) {
        if key == Key::CtrlC || key == Key::CtrlD {
            self.should_quit = true;
            return;
        }

        if self.prompt_active {
            let comps = self.completions();
            match key {
                Key::Esc => {
                    self.prompt_active = false;
                    self.input.clear();
                    self.menu_idx = 0;
                }
                Key::CtrlU => {
                    self.input.clear();
                    self.menu_idx = 0;
                }
                Key::Backspace => {
                    self.input.pop();
                    self.menu_idx = 0;
                    if self.input.is_empty() {
                        self.prompt_active = false;
                    }
                }
                Key::Up => {
                    if !comps.is_empty() {
                        self.menu_idx = if self.menu_idx == 0 {
                            comps.len() - 1
                        } else {
                            self.menu_idx - 1
                        };
                    }
                }
                Key::Down => {
                    if !comps.is_empty() {
                        self.menu_idx = (self.menu_idx + 1) % comps.len();
                    }
                }
                Key::Tab => {
                    if let Some((cand, _)) = comps.get(self.menu_idx) {
                        // Fill command prefix up to first arg placeholder if it's a slash command usage
                        let fill = if cand.contains('[') || cand.contains('<') {
                            let cmd = cand.split_whitespace().next().unwrap_or(cand);
                            format!("{cmd} ")
                        } else {
                            cand.clone()
                        };
                        self.input = fill;
                        self.menu_idx = 0;
                    }
                }
                Key::Enter => {
                    let cmd_to_run = if self.input.trim() == "/" {
                        comps
                            .get(self.menu_idx)
                            .map(|(c, _)| c.split_whitespace().next().unwrap_or(c).to_string())
                            .unwrap_or_default()
                    } else if !self.input.contains(' ')
                        && self.input.starts_with('/')
                        && !SLASH_CMDS.iter().any(|c| c.name == self.input.trim())
                    {
                        comps
                            .get(self.menu_idx)
                            .map(|(c, _)| c.split_whitespace().next().unwrap_or(c).to_string())
                            .unwrap_or_else(|| self.input.clone())
                    } else {
                        self.input.clone()
                    };
                    self.prompt_active = false;
                    self.input.clear();
                    self.menu_idx = 0;
                    self.execute_command(&cmd_to_run);
                }
                Key::Char(c) => {
                    self.input.push(c);
                    self.menu_idx = 0;
                }
                _ => {}
            }
            return;
        }

        // Navigation mode
        match key {
            Key::Char('/') => {
                self.prompt_active = true;
                self.input = "/".to_string();
                self.menu_idx = 0;
            }
            Key::Char('q') => self.should_quit = true,
            Key::Char('?') => self.view = View::Help,
            Key::Char('r') => self.refresh(),
            Key::Char('1') => self.view = View::Runs,
            Key::Char('2') => {
                if self.active_run.is_none() {
                    self.active_run = self.visible_runs().get(self.run_cursor).map(|r| r.run_dir.clone());
                }
                self.view = View::Detail;
            }
            Key::Char('3') => {
                if self.active_metric.is_none() {
                    self.active_metric = self.all_metrics().into_iter().next();
                }
                self.view = View::Plot;
            }
            Key::Char('4') | Key::Char('d') => {
                self.execute_command("/diff");
            }
            Key::Esc => {
                if self.view != View::Runs {
                    self.view = View::Runs;
                }
            }
            _ => match self.view {
                View::Runs => match key {
                    Key::Up | Key::Char('k') => {
                        let len = self.visible_runs().len();
                        if len > 0 {
                            self.run_cursor = if self.run_cursor == 0 { len - 1 } else { self.run_cursor - 1 };
                        }
                    }
                    Key::Down | Key::Char('j') => {
                        let len = self.visible_runs().len();
                        if len > 0 {
                            self.run_cursor = (self.run_cursor + 1) % len;
                        }
                    }
                    Key::Char(' ') => {
                        if let Some(r) = self.visible_runs().get(self.run_cursor) {
                            let rd = r.run_dir.clone();
                            if !self.selected.remove(&rd) {
                                self.selected.insert(rd);
                            }
                        }
                    }
                    Key::Char('a') => {
                        if self.selected.len() == self.runs.len() {
                            self.selected.clear();
                        } else {
                            self.selected = self.runs.iter().map(|r| r.run_dir.clone()).collect();
                        }
                    }
                    Key::Enter => {
                        if let Some(r) = self.visible_runs().get(self.run_cursor) {
                            self.active_run = Some(r.run_dir.clone());
                            self.metric_cursor = 0;
                            self.view = View::Detail;
                        }
                    }
                    Key::Char('p') => {
                        if self.active_metric.is_none() {
                            self.active_metric = self.all_metrics().into_iter().next();
                        }
                        self.view = View::Plot;
                    }
                    _ => {}
                },
                View::Detail => {
                    let metric_len = self
                        .active_run
                        .as_deref()
                        .and_then(|rd| self.runs.iter().find(|r| r.run_dir == rd))
                        .map(|r| r.metrics.len())
                        .unwrap_or(0);
                    match key {
                        Key::Up | Key::Char('k') if metric_len > 0 => {
                            self.metric_cursor = if self.metric_cursor == 0 {
                                metric_len - 1
                            } else {
                                self.metric_cursor - 1
                            };
                        }
                        Key::Down | Key::Char('j') if metric_len > 0 => {
                            self.metric_cursor = (self.metric_cursor + 1) % metric_len;
                        }
                        Key::Enter | Key::Char('p') => {
                            if let Some(m) = self
                                .active_run
                                .as_deref()
                                .and_then(|rd| self.runs.iter().find(|r| r.run_dir == rd))
                                .and_then(|r| r.metrics.get(self.metric_cursor))
                                .cloned()
                            {
                                self.active_metric = Some(m);
                                self.view = View::Plot;
                            }
                        }
                        Key::Backspace => self.view = View::Runs,
                        _ => {}
                    }
                }
                View::Plot => {
                    let metrics = self.all_metrics();
                    match key {
                        Key::Left | Key::Char('[') | Key::Char('h') if !metrics.is_empty() => {
                            let idx = self
                                .active_metric
                                .as_deref()
                                .and_then(|m| metrics.iter().position(|x| x == m))
                                .unwrap_or(0);
                            let next = if idx == 0 { metrics.len() - 1 } else { idx - 1 };
                            self.active_metric = Some(metrics[next].clone());
                        }
                        Key::Right | Key::Char(']') | Key::Char('l') if !metrics.is_empty() => {
                            let idx = self
                                .active_metric
                                .as_deref()
                                .and_then(|m| metrics.iter().position(|x| x == m))
                                .unwrap_or(0);
                            self.active_metric = Some(metrics[(idx + 1) % metrics.len()].clone());
                        }
                        Key::Char('+') | Key::Char('=') => {
                            self.ema = (self.ema + 0.1).min(0.95);
                            self.status_msg = format!("EMA smoothing: {:.2}", self.ema);
                        }
                        Key::Char('-') => {
                            self.ema = (self.ema - 0.1).max(0.0);
                            self.status_msg = format!("EMA smoothing: {:.2}", self.ema);
                        }
                        Key::Char('p') => {
                            self.show_preempted = !self.show_preempted;
                            self.status_msg = format!(
                                "Show preempted tails: {}",
                                if self.show_preempted { "ON" } else { "OFF" }
                            );
                        }
                        Key::Backspace => self.view = View::Runs,
                        _ => {}
                    }
                }
                View::Diff | View::Help => {
                    if key == Key::Backspace {
                        self.view = View::Runs;
                    }
                }
            },
        }
    }

    fn render(&self, cols: usize, rows: usize) -> String {
        let mut lines: Vec<String> = Vec::with_capacity(rows);
        let s = self.style;
        let rule = s.dim(&"─".repeat(cols));

        // 1. Top Header Bar (2 lines)
        let tabs = [
            (View::Runs, "1:Runs"),
            (View::Detail, "2:Show"),
            (View::Plot, "3:Plot"),
            (View::Diff, "4:Diff"),
            (View::Help, "?:Help"),
        ];
        let mut tab_str = String::new();
        for (v, lbl) in tabs {
            if v == self.view {
                tab_str.push_str(&s.rgb(37, 99, 235, &format!("[{lbl}]")));
            } else {
                tab_str.push_str(&s.dim(lbl));
            }
            tab_str.push(' ');
        }
        let ui_tag = self
            .ui_url
            .as_deref()
            .map(|u| format!("  {} ", s.rgb(13, 148, 136, u)))
            .unwrap_or_default();
        let header = format!(
            " {}  {}  {}  {}{}",
            s.rgb(62, 73, 82, "▪ tinytrack"),
            tab_str.trim_end(),
            s.dim(&format!("dir:{}", truncate(&self.dir.display().to_string(), 28))),
            s.dim(&format!(
                "ema:{:.2}  sel:{}/{}",
                self.ema,
                self.selected.len(),
                self.runs.len()
            )),
            ui_tag
        );
        lines.push(header);
        lines.push(rule.clone());

        // Reserve bottom lines: 1 status line + 3 prompt box lines + autocomplete dropdown if active
        let comps = if self.prompt_active {
            self.completions()
        } else {
            Vec::new()
        };
        let menu_lines = if comps.is_empty() { 0 } else { comps.len().min(7) + 1 };
        let bottom_reserved = 4 + menu_lines;
        let body_height = rows.saturating_sub(2 + bottom_reserved).max(4);

        // 2. Main Body View
        let mut body = match self.view {
            View::Runs => self.render_runs(cols, body_height),
            View::Detail => self.render_detail(cols, body_height),
            View::Plot => self.render_plot(cols, body_height),
            View::Diff => self.render_diff(cols, body_height),
            View::Help => self.render_help(cols),
        };
        body.truncate(body_height);
        while body.len() < body_height {
            body.push(String::new());
        }
        lines.extend(body);

        // 3. Slash-command autocomplete dropdown (right above prompt box, Claude Code / Codex style)
        if !comps.is_empty() {
            lines.push(rule.clone());
            for (idx, (cmd, desc)) in comps.iter().take(7).enumerate() {
                let marker = if idx == self.menu_idx { "▸" } else { " " };
                let left = format!("{:<24}", truncate(cmd, 24));
                let right = truncate(desc, cols.saturating_sub(30));
                if idx == self.menu_idx {
                    lines.push(format!(
                        " {} {} {}",
                        s.rgb(37, 99, 235, marker),
                        s.rgb(37, 99, 235, &left),
                        right
                    ));
                } else {
                    lines.push(format!(" {} {} {}", marker, left, s.dim(&right)));
                }
            }
        }

        // 4. Status line + Bottom Prompt Box
        lines.push(format!(" {}", s.dim(&truncate(&self.status_msg, cols.saturating_sub(2)))));
        let box_inner = cols.saturating_sub(4);
        let top_border = format!("╭{}╮", "─".repeat(cols.saturating_sub(2)));
        let bot_border = format!("╰{}╯", "─".repeat(cols.saturating_sub(2)));
        let prompt_content = if self.prompt_active {
            let shown = format!("> {}█", self.input);
            format!("│ {:<w$} │", truncate(&shown, box_inner), w = box_inner)
        } else {
            let hint = "> Press / for commands (ls, show, plot, diff, dir, ui, quit)  •  ↑↓ navigate  Space select  Enter open";
            format!("│ {} │", s.dim(&format!("{:<w$}", truncate(hint, box_inner), w = box_inner)))
        };
        lines.push(s.dim(&top_border));
        lines.push(prompt_content);
        lines.push(s.dim(&bot_border));

        // Assemble with clear-to-EOL on every line for flicker-free redraw
        let mut out = String::with_capacity(cols * rows * 2);
        out.push_str("\x1b[H");
        for (i, line) in lines.iter().take(rows).enumerate() {
            out.push_str(line);
            out.push_str("\x1b[K");
            if i + 1 < rows {
                out.push_str("\r\n");
            }
        }
        out
    }

    fn render_runs(&self, cols: usize, height: usize) -> Vec<String> {
        let s = self.style;
        let vis = self.visible_runs();
        let mut out = Vec::new();
        if vis.is_empty() {
            out.push(String::new());
            out.push(format!("  {}", s.dim(&format!("No runs found in {}", self.dir.display()))));
            out.push(format!("  {}", s.dim("Use `/dir <path>` to point to a runs directory.")));
            return out;
        }
        out.push(format!(
            "  {}",
            s.dim(&format!(
                "  {:<3} {:<12} {:<20} {:<10} {:>3} {:>4}  {:<24} {}",
                "SEL", "PROJECT", "RUN ID", "STATUS", "ATT", "MET", "SUMMARY", "UPDATED"
            ))
        ));
        let max_rows = height.saturating_sub(2);
        let start = if self.run_cursor >= max_rows {
            self.run_cursor + 1 - max_rows
        } else {
            0
        };
        for (idx, r) in vis.iter().enumerate().skip(start).take(max_rows) {
            let is_cur = idx == self.run_cursor;
            let cursor = if is_cur { s.rgb(37, 99, 235, "▸") } else { " ".to_string() };
            let sel_box = if self.selected.contains(&r.run_dir) {
                s.series(idx, "[×]")
            } else {
                s.dim("[ ]")
            };
            let mut sum_map = BTreeMap::new();
            flatten_json(&r.summary, "", &mut sum_map);
            let sum_str = sum_map
                .iter()
                .take(2)
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            let id_str = if is_cur {
                s.rgb(37, 99, 235, &format!("{:<20}", truncate(&r.id, 20)))
            } else {
                format!("{:<20}", truncate(&r.id, 20))
            };
            let line = format!(
                " {} {} {:<12} {} {:<10} {:>3} {:>4}  {:<24} {}",
                cursor,
                sel_box,
                truncate(&r.project, 12),
                id_str,
                s.status(&format!("{:<10}", r.status)),
                r.attempts,
                r.metrics.len(),
                truncate(&sum_str, cols.saturating_sub(74).clamp(12, 24)),
                s.dim(&fmt_age(r.updated_ms)),
            );
            out.push(line);
        }
        out
    }

    fn render_detail(&self, cols: usize, height: usize) -> Vec<String> {
        let s = self.style;
        let Some(run) = self
            .active_run
            .as_deref()
            .and_then(|rd| self.runs.iter().find(|r| r.run_dir == rd))
            .or_else(|| self.runs.first())
        else {
            return vec![format!("  {}", s.dim("No run available."))];
        };

        let mut out = Vec::new();
        out.push(format!(
            "  {}  {}  {}  {}",
            s.rgb(37, 99, 235, &format!("{}/{}", run.project, run.id)),
            s.status(&run.status),
            s.dim(&format!("attempts:{}", run.attempts)),
            s.dim(&format!("updated {}", fmt_age(run.updated_ms)))
        ));

        let mut cfg = BTreeMap::new();
        flatten_json(&run.config, "", &mut cfg);
        if !cfg.is_empty() {
            let kv = cfg
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("  ");
            out.push(format!("  {} {}", s.dim("config:"), truncate(&kv, cols.saturating_sub(12))));
        }
        out.push(String::new());
        out.push(format!(
            "  {}",
            s.dim(&format!(
                "  {:<24} {:>10} {:>10} {:>10}  {}",
                "METRIC (Enter to plot)", "MIN", "LAST", "MAX", "TREND"
            ))
        ));

        let max_rows = height.saturating_sub(out.len());
        for (idx, m) in run.metrics.iter().enumerate().take(max_rows) {
            let map = self
                .store
                .query_series(std::slice::from_ref(&run.run_dir), m, 0, self.ema, self.show_preempted);
            let pts = map.get(&run.run_dir).map(Vec::as_slice).unwrap_or(&[]);
            let vals: Vec<f64> = pts.iter().map(|p| p.value).filter(|v| v.is_finite()).collect();
            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let last = vals.last().copied().unwrap_or(f64::NAN);
            let spark = sparkline(&vals, 18);
            let is_cur = idx == self.metric_cursor;
            let cursor = if is_cur { s.rgb(37, 99, 235, "▸") } else { " ".to_string() };
            let name = if is_cur {
                s.rgb(37, 99, 235, &format!("{:<24}", truncate(m, 24)))
            } else {
                format!("{:<24}", truncate(m, 24))
            };
            out.push(format!(
                " {} {} {:>10} {:>10} {:>10}  {}",
                cursor,
                name,
                if vals.is_empty() { "-".into() } else { fmt_num(min) },
                if vals.is_empty() { "-".into() } else { fmt_num(last) },
                if vals.is_empty() { "-".into() } else { fmt_num(max) },
                s.series(idx, &spark)
            ));
        }
        out
    }

    fn render_plot(&self, cols: usize, height: usize) -> Vec<String> {
        let s = self.style;
        let Some(metric) = self.active_metric.as_deref() else {
            return vec![format!("  {}", s.dim("No metric selected. Try `/plot train/loss`."))];
        };
        let target_runs: Vec<&RunInfo> = self
            .runs
            .iter()
            .filter(|r| self.selected.contains(&r.run_dir))
            .collect();
        let target_runs = if target_runs.is_empty() {
            self.runs.iter().take(4).collect()
        } else {
            target_runs
        };
        let run_dirs: Vec<String> = target_runs.iter().map(|r| r.run_dir.clone()).collect();
        let chart_w = cols.saturating_sub(16).clamp(24, 120);
        let chart_h = height.saturating_sub(5).clamp(6, 28);

        let series_map = self
            .store
            .query_series(&run_dirs, metric, chart_w * 2, self.ema, self.show_preempted);

        let mut plotted: Vec<(&RunInfo, Vec<Point>)> = Vec::new();
        for r in target_runs {
            let pts: Vec<Point> = series_map
                .get(&r.run_dir)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.value.is_finite())
                .collect();
            if !pts.is_empty() {
                plotted.push((r, pts));
            }
        }

        let mut out = Vec::new();
        let metrics = self.all_metrics();
        let idx = metrics.iter().position(|m| m == metric).unwrap_or(0);
        out.push(format!(
            "  {}  {}",
            s.rgb(37, 99, 235, metric),
            s.dim(&format!(
                "({}/{})  [←/→ metric  +/- ema:{:.2}  p preempted:{}]",
                idx + 1,
                metrics.len().max(1),
                self.ema,
                if self.show_preempted { "on" } else { "off" }
            ))
        ));

        if plotted.is_empty() {
            out.push(format!("  {}", s.dim("No points logged for this metric across selected runs.")));
            return out;
        }

        let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
        for (_, pts) in &plotted {
            for p in pts {
                min_x = min_x.min(p.step as f64);
                max_x = max_x.max(p.step as f64);
                min_y = min_y.min(p.value);
                max_y = max_y.max(p.value);
            }
        }
        if (max_x - min_x).abs() < f64::EPSILON {
            max_x = min_x + 1.0;
        }
        if (max_y - min_y).abs() < f64::EPSILON {
            let pad = (min_y.abs() * 0.05).max(1.0);
            min_y -= pad;
            max_y += pad;
        }

        let mut canvas = BrailleCanvas::new(chart_w, chart_h);
        let pw = (canvas.px_width() - 1) as f64;
        let ph = (canvas.px_height() - 1) as f64;

        for (ci, (_, pts)) in plotted.iter().enumerate() {
            let mut prev: Option<(isize, isize)> = None;
            for p in pts {
                let x = (((p.step as f64 - min_x) / (max_x - min_x)) * pw).round() as isize;
                let y = ((1.0 - (p.value - min_y) / (max_y - min_y)) * ph).round() as isize;
                if let Some((px, py)) = prev {
                    canvas.draw_line(px, py, x, y, ci as u8);
                } else if x >= 0 && y >= 0 {
                    canvas.set(x as usize, y as usize, ci as u8);
                }
                prev = Some((x, y));
            }
        }

        let mid_y = (min_y + max_y) * 0.5;
        let mid_row = chart_h / 2;
        for row in 0..chart_h {
            let lbl = if row == 0 {
                fmt_num(max_y)
            } else if row == chart_h - 1 {
                fmt_num(min_y)
            } else if row == mid_row {
                fmt_num(mid_y)
            } else {
                String::new()
            };
            out.push(format!(
                "  {:>9} {} {}",
                s.dim(&lbl),
                s.dim("│"),
                canvas.render_row(row, s)
            ));
        }
        out.push(format!("  {:>9} └{}", "", s.dim(&"─".repeat(chart_w))));
        let x0 = format!("{}", min_x as u64);
        let x1 = format!("step {}", max_x as u64);
        let gap = chart_w.saturating_sub(x0.len() + x1.len());
        out.push(format!("  {:>11}{}{}{}", "", s.dim(&x0), " ".repeat(gap), s.dim(&x1)));

        // Legend
        let mut legend = String::from("  ");
        for (ci, (r, pts)) in plotted.iter().enumerate() {
            let last = pts.last().map(|p| fmt_num(p.value)).unwrap_or_else(|| "-".into());
            legend.push_str(&format!("{} {}={}   ", s.series(ci, "━"), r.id, last));
        }
        out.push(legend);
        out
    }

    fn render_diff(&self, cols: usize, height: usize) -> Vec<String> {
        let s = self.style;
        let runs: Vec<&RunInfo> = self
            .diff_runs
            .iter()
            .filter_map(|rd| self.runs.iter().find(|r| &r.run_dir == rd))
            .collect();
        if runs.len() < 2 {
            return vec![format!(
                "  {}",
                s.dim("Select 2+ runs with Space or run `/diff run1 run2`.")
            )];
        }
        let col_w = ((cols.saturating_sub(26)) / runs.len()).clamp(10, 18);
        let mut out = Vec::new();

        let mut hdr = format!("  {:<22}", s.dim("KEY"));
        for (idx, r) in runs.iter().enumerate() {
            hdr.push_str(&format!(" {:<col_w$}", s.series(idx, &truncate(&r.id, col_w))));
        }
        out.push(hdr);

        let mut flat_cfgs = Vec::new();
        let mut cfg_keys = BTreeSet::new();
        let mut metric_keys = BTreeSet::new();
        for r in &runs {
            let mut m = BTreeMap::new();
            flatten_json(&r.config, "", &mut m);
            for k in m.keys() {
                cfg_keys.insert(k.clone());
            }
            flat_cfgs.push(m);
            for mk in &r.metrics {
                metric_keys.insert(mk.clone());
            }
        }

        for k in cfg_keys {
            let vals: Vec<String> = flat_cfgs
                .iter()
                .map(|m| m.get(&k).cloned().unwrap_or_else(|| "-".into()))
                .collect();
            if vals.iter().any(|v| v != &vals[0]) {
                let mut row = format!("  {:<22}", truncate(&k, 22));
                for v in vals {
                    row.push_str(&format!(" {:<col_w$}", truncate(&v, col_w)));
                }
                out.push(row);
            }
        }

        out.push(String::new());
        out.push(format!("  {}", s.dim("LATEST METRICS")));
        let run_dirs: Vec<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
        for mk in metric_keys {
            if out.len() >= height {
                break;
            }
            let map = self.store.query_series(&run_dirs, &mk, 0, self.ema, self.show_preempted);
            let mut row = format!("  {:<22}", truncate(&mk, 22));
            for rd in &run_dirs {
                let v = map
                    .get(rd)
                    .and_then(|pts| pts.last())
                    .map(|p| fmt_num(p.value))
                    .unwrap_or_else(|| "-".into());
                row.push_str(&format!(" {:<col_w$}", truncate(&v, col_w)));
            }
            out.push(row);
        }
        out
    }

    fn render_help(&self, cols: usize) -> Vec<String> {
        let s = self.style;
        let mut out = vec![
            format!("  {}", s.rgb(37, 99, 235, "Slash Commands (press / anywhere)")),
            String::new(),
        ];
        for c in SLASH_CMDS {
            out.push(format!(
                "  {:<26} {}",
                c.usage,
                s.dim(&truncate(c.desc, cols.saturating_sub(30)))
            ));
        }
        out.push(String::new());
        out.push(format!("  {}", s.rgb(37, 99, 235, "Navigation Shortcuts")));
        out.push(format!(
            "  {}",
            s.dim("↑/↓ or j/k: move   Space: toggle select   Enter: open/plot   ←/→ or [/]: switch metric")
        ));
        out.push(format!(
            "  {}",
            s.dim("1-4: switch view   +/-: EMA smoothing   p: preempted tails   r: refresh   Esc: back   q: quit")
        ));
        out
    }
}

pub fn run_tui(
    dir: PathBuf,
    _ssh: Option<String>,
    _sync_secs: u64,
    _key: Option<crate::crypto::MasterKey>,
) -> Result<(), String> {
    let args = vec!["--dir".to_string(), dir.display().to_string()];
    run_args(&args)
}

pub fn run_args(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut no_color = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--no-color" => no_color = true,
            other => return Err(format!("unknown flag: {other}")),
        }
        i += 1;
    }

    let mut app = App::new(dir, no_color)?;
    let _raw = RawTerminal::enter().map_err(|e| e.to_string())?;
    let stdin = io::stdin();
    let mut stdin_lock = stdin.lock();
    let mut stdout = io::stdout();

    loop {
        let (cols, rows) = term_size();
        let frame = app.render(cols, rows);
        let _ = stdout.write_all(frame.as_bytes());
        let _ = stdout.flush();

        if app.should_quit {
            break;
        }
        match read_key(&mut stdin_lock) {
            Ok(Some(k)) => app.handle_key(k),
            Ok(None) | Err(_) => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_command_filtering() {
        let dir = PathBuf::from("/tmp/tinytrack-nonexistent-test-dir");
        let mut app = App::new(dir, true).unwrap();
        app.prompt_active = true;
        app.input = "/pl".to_string();
        let comps = app.completions();
        assert_eq!(comps.len(), 1);
        assert!(comps[0].0.starts_with("/plot"));
    }

    #[test]
    fn ema_and_preempted_commands() {
        let dir = PathBuf::from("/tmp/tinytrack-nonexistent-test-dir");
        let mut app = App::new(dir, true).unwrap();
        app.execute_command("/ema 0.75");
        assert!((app.ema - 0.75).abs() < 1e-9);
        assert!(!app.show_preempted);
        app.execute_command("/preempted");
        assert!(app.show_preempted);
    }
}
