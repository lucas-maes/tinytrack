use crate::cli::{
    flatten_json, fmt_age, fmt_num, resolve_run, sparkline, truncate, Style, PALETTE,
};
use crate::crypto::MasterKey;
use crate::import::{convert_wandb_dir, parse_remote_spec, pull_swanlab, pull_wandb};
use crate::reader::{Point, RunInfo, Store};
use crate::server::{run_args as run_server_args, SourceManager};
use crate::theme::{
    get_theme, load_all_themes, load_config, parse_hex_rgb, save_config, themes_dir, Theme,
    UserConfig,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, thread};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const COMMANDS: &[(&str, &str)] = &[
    ("/ls", "Show runs list"),
    ("/runs", "Show runs list"),
    ("/show", "Inspect run: /show <run>"),
    ("/plot", "Plot metric: /plot <metric>"),
    ("/diff", "Compare selected runs"),
    ("/ema", "Set EMA smoothing: /ema <0.0..0.99>"),
    ("/preempted", "Toggle preempted tails"),
    ("/theme", "List or switch theme: /theme [name]"),
    ("/config", "Show persisted options & themes dir"),
    ("/set", "Persist option: /set <key> <val>"),
    ("/ssh", "Sync remote dir: /ssh <spec>"),
    ("/dir", "Switch local dir: /dir <path>"),
    ("/wandb", "Pull W&B runs: /wandb <entity/project[/run]|url|dir>"),
    ("/swanlab", "Pull SwanLab runs: /swanlab <entity/project[/run]|url>"),
    ("/export", "Export series: /export <run> <metric> [tsv|jsonl]"),
    ("/ui", "Start web UI: /ui [port]"),
    ("/refresh", "Refresh runs / SSH sync now"),
    ("/help", "Toggle keybindings & command help"),
    ("/quit", "Exit tinytrack"),
    ("/exit", "Exit tinytrack"),
];

const CONFIG_KEYS: &[&str] = &["theme", "ema", "sync_secs", "show_preempted"];

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SlashCmd {
    Ls,
    Show(String),
    Plot(Option<String>),
    Diff,
    Ema(f64),
    Preempted,
    Theme(Option<String>),
    Config,
    Set { key: String, val: String },
    Ssh(String),
    Dir(String),
    Wandb(String),
    Swanlab(String),
    Export { run: String, metric: String, fmt: String },
    Ui(u16),
    Refresh,
    Help,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suggestion {
    pub(crate) text: String,
    pub(crate) desc: String,
}

pub(crate) fn parse_slash_command(input: &str) -> Result<SlashCmd, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty command".into());
    }
    let body = trimmed.strip_prefix('/').unwrap_or(trimmed);
    let mut parts = body.split_whitespace();
    let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
    let rest = body[cmd.len()..].trim();

    match cmd.as_str() {
        "ls" | "runs" => Ok(SlashCmd::Ls),
        "show" => {
            if rest.is_empty() {
                Err("usage: /show <run>".into())
            } else {
                Ok(SlashCmd::Show(rest.to_string()))
            }
        }
        "plot" => {
            if rest.is_empty() {
                Ok(SlashCmd::Plot(None))
            } else {
                Ok(SlashCmd::Plot(Some(rest.to_string())))
            }
        }
        "diff" => Ok(SlashCmd::Diff),
        "ema" => {
            let v: f64 = rest
                .parse()
                .map_err(|_| "usage: /ema <0.0..0.99>".to_string())?;
            if !(0.0..1.0).contains(&v) {
                return Err("ema must be in [0.0, 0.99]".into());
            }
            Ok(SlashCmd::Ema(v))
        }
        "preempted" => Ok(SlashCmd::Preempted),
        "theme" => {
            if rest.is_empty() {
                Ok(SlashCmd::Theme(None))
            } else {
                Ok(SlashCmd::Theme(Some(rest.to_string())))
            }
        }
        "config" => Ok(SlashCmd::Config),
        "set" => {
            let mut it = rest.splitn(2, char::is_whitespace);
            let key = it.next().unwrap_or("").trim();
            let val = it.next().unwrap_or("").trim();
            if key.is_empty() || val.is_empty() {
                Err("usage: /set <theme|ema|sync_secs|show_preempted> <val>".into())
            } else {
                Ok(SlashCmd::Set {
                    key: key.to_ascii_lowercase(),
                    val: val.to_string(),
                })
            }
        }
        "ssh" => {
            if rest.is_empty() {
                Err("usage: /ssh <user@host:/path>".into())
            } else {
                Ok(SlashCmd::Ssh(rest.to_string()))
            }
        }
        "dir" => {
            if rest.is_empty() {
                Err("usage: /dir <path>".into())
            } else {
                Ok(SlashCmd::Dir(rest.to_string()))
            }
        }
        "wandb" => {
            if rest.is_empty() {
                Err("usage: /wandb <entity/project[/run_id] | url | local_dir>".into())
            } else {
                Ok(SlashCmd::Wandb(rest.to_string()))
            }
        }
        "swanlab" => {
            if rest.is_empty() {
                Err("usage: /swanlab <entity/project[/run_id] | url>".into())
            } else {
                Ok(SlashCmd::Swanlab(rest.to_string()))
            }
        }
        "export" => {
            let args: Vec<&str> = rest.split_whitespace().collect();
            if args.len() < 2 || args.len() > 3 {
                return Err("usage: /export <run> <metric> [tsv|jsonl]".into());
            }
            let fmt = args.get(2).copied().unwrap_or("tsv").to_ascii_lowercase();
            if fmt != "tsv" && fmt != "jsonl" {
                return Err(format!("unsupported format '{fmt}' (use tsv or jsonl)"));
            }
            Ok(SlashCmd::Export {
                run: args[0].to_string(),
                metric: args[1].to_string(),
                fmt,
            })
        }
        "ui" => {
            let port = if rest.is_empty() {
                8080
            } else {
                rest.parse::<u16>()
                    .map_err(|_| "usage: /ui [port]".to_string())?
            };
            Ok(SlashCmd::Ui(port))
        }
        "refresh" => Ok(SlashCmd::Refresh),
        "help" | "?" => Ok(SlashCmd::Help),
        "quit" | "exit" | "q" => Ok(SlashCmd::Quit),
        other => Err(format!("unknown command '/{other}' (try /help)")),
    }
}

pub(crate) fn autocomplete(
    input: &str,
    runs: &[String],
    metrics: &[String],
    themes: &[String],
) -> Vec<Suggestion> {
    let raw = input.trim_start();
    if !raw.starts_with('/') {
        return Vec::new();
    }
    if !raw.contains(' ') {
        let lower = raw.to_ascii_lowercase();
        return COMMANDS
            .iter()
            .filter(|(c, _)| c.starts_with(&lower))
            .take(5)
            .map(|(c, d)| Suggestion {
                text: (*c).to_string(),
                desc: (*d).to_string(),
            })
            .collect();
    }

    let trailing_space = raw.ends_with(' ');
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let cmd = tokens[0].to_ascii_lowercase();

    match cmd.as_str() {
        "/plot" => {
            let prefix = if trailing_space { "" } else { tokens.get(1).copied().unwrap_or("") };
            metrics
                .iter()
                .filter(|m| m.to_ascii_lowercase().contains(&prefix.to_ascii_lowercase()))
                .take(5)
                .map(|m| Suggestion {
                    text: format!("/plot {m}"),
                    desc: "metric".into(),
                })
                .collect()
        }
        "/show" => {
            let prefix = if trailing_space { "" } else { tokens.get(1).copied().unwrap_or("") };
            runs.iter()
                .filter(|r| r.to_ascii_lowercase().contains(&prefix.to_ascii_lowercase()))
                .take(5)
                .map(|r| Suggestion {
                    text: format!("/show {r}"),
                    desc: "run".into(),
                })
                .collect()
        }
        "/theme" => {
            let prefix = if trailing_space { "" } else { tokens.get(1).copied().unwrap_or("") };
            themes
                .iter()
                .filter(|t| t.to_ascii_lowercase().contains(&prefix.to_ascii_lowercase()))
                .take(5)
                .map(|t| Suggestion {
                    text: format!("/theme {t}"),
                    desc: "theme".into(),
                })
                .collect()
        }
        "/set" => {
            let arg_idx = if trailing_space { tokens.len() } else { tokens.len().saturating_sub(1) };
            match arg_idx {
                1 => {
                    let prefix = if trailing_space { "" } else { tokens.get(1).copied().unwrap_or("") };
                    CONFIG_KEYS
                        .iter()
                        .filter(|k| k.starts_with(&prefix.to_ascii_lowercase()))
                        .map(|k| Suggestion {
                            text: format!("/set {k} "),
                            desc: "option".into(),
                        })
                        .collect()
                }
                2 => {
                    let key = tokens.get(1).copied().unwrap_or("").to_ascii_lowercase();
                    let prefix = if trailing_space { "" } else { tokens.get(2).copied().unwrap_or("") };
                    if key == "theme" {
                        themes
                            .iter()
                            .filter(|t| t.to_ascii_lowercase().contains(&prefix.to_ascii_lowercase()))
                            .take(5)
                            .map(|t| Suggestion {
                                text: format!("/set theme {t}"),
                                desc: "theme".into(),
                            })
                            .collect()
                    } else if key == "show_preempted" {
                        ["true", "false"]
                            .iter()
                            .filter(|v| v.starts_with(&prefix.to_ascii_lowercase()))
                            .map(|v| Suggestion {
                                text: format!("/set show_preempted {v}"),
                                desc: "bool".into(),
                            })
                            .collect()
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            }
        }
        "/export" => {
            let arg_idx = if trailing_space { tokens.len() } else { tokens.len().saturating_sub(1) };
            match arg_idx {
                1 => {
                    let prefix = if trailing_space { "" } else { tokens.get(1).copied().unwrap_or("") };
                    runs.iter()
                        .filter(|r| r.to_ascii_lowercase().contains(&prefix.to_ascii_lowercase()))
                        .take(5)
                        .map(|r| Suggestion {
                            text: format!("/export {r} "),
                            desc: "run".into(),
                        })
                        .collect()
                }
                2 => {
                    let run = tokens.get(1).copied().unwrap_or("");
                    let prefix = if trailing_space { "" } else { tokens.get(2).copied().unwrap_or("") };
                    metrics
                        .iter()
                        .filter(|m| m.to_ascii_lowercase().contains(&prefix.to_ascii_lowercase()))
                        .take(5)
                        .map(|m| Suggestion {
                            text: format!("/export {run} {m}"),
                            desc: "metric".into(),
                        })
                        .collect()
                }
                3 => {
                    let run = tokens.get(1).copied().unwrap_or("");
                    let metric = tokens.get(2).copied().unwrap_or("");
                    let prefix = if trailing_space { "" } else { tokens.get(3).copied().unwrap_or("") };
                    ["tsv", "jsonl"]
                        .iter()
                        .filter(|f| f.starts_with(&prefix.to_ascii_lowercase()))
                        .map(|f| Suggestion {
                            text: format!("/export {run} {metric} {f}"),
                            desc: "format".into(),
                        })
                        .collect()
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

struct ThemeColors {
    name: String,
    fg: (u8, u8, u8),
    muted: (u8, u8, u8),
    border: (u8, u8, u8),
    accent: (u8, u8, u8),
    palette: Vec<(u8, u8, u8)>,
}

impl ThemeColors {
    fn from_theme(t: &Theme) -> Self {
        let palette: Vec<(u8, u8, u8)> = t
            .palette
            .iter()
            .filter_map(|hex| parse_hex_rgb(hex))
            .collect();
        Self {
            name: t.name.clone(),
            fg: parse_hex_rgb(&t.fg).unwrap_or((62, 73, 82)),
            muted: parse_hex_rgb(&t.muted).unwrap_or((100, 112, 122)),
            border: parse_hex_rgb(&t.border).unwrap_or((63, 70, 80)),
            accent: parse_hex_rgb(&t.accent).unwrap_or((37, 99, 235)),
            palette: if palette.is_empty() {
                PALETTE.to_vec()
            } else {
                palette
            },
        }
    }

    fn series_rgb(&self, idx: usize) -> (u8, u8, u8) {
        self.palette[idx % self.palette.len()]
    }
}

struct ThemedBraille {
    cols: usize,
    rows: usize,
    cells: Vec<u8>,
    colors: Vec<Option<u8>>,
}

impl ThemedBraille {
    fn new(cols: usize, rows: usize) -> Self {
        let (cols, rows) = (cols.max(4), rows.max(2));
        Self {
            cols,
            rows,
            cells: vec![0; cols * rows],
            colors: vec![None; cols * rows],
        }
    }

    fn px_width(&self) -> usize {
        self.cols * 2
    }

    fn px_height(&self) -> usize {
        self.rows * 4
    }

    fn set(&mut self, x: usize, y: usize, color_idx: u8) {
        if x >= self.px_width() || y >= self.px_height() {
            return;
        }
        let bit: u8 = match (x % 2, y % 4) {
            (0, 0) => 0x01,
            (0, 1) => 0x02,
            (0, 2) => 0x04,
            (0, 3) => 0x40,
            (1, 0) => 0x08,
            (1, 1) => 0x10,
            (1, 2) => 0x20,
            (1, 3) => 0x80,
            _ => 0,
        };
        let idx = (y / 4) * self.cols + (x / 2);
        self.cells[idx] |= bit;
        self.colors[idx] = Some(color_idx);
    }

    fn draw_line(&mut self, x0: isize, y0: isize, x1: isize, y1: isize, color_idx: u8) {
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
        let (mut x, mut y, mut err) = (x0, y0, dx + dy);
        loop {
            if x >= 0 && y >= 0 {
                self.set(x as usize, y as usize, color_idx);
            }
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    fn render_row(&self, row: usize, style: Style, theme: &ThemeColors) -> String {
        let mut out = String::with_capacity(self.cols * 4);
        for col in 0..self.cols {
            let idx = row * self.cols + col;
            let bits = self.cells[idx];
            if bits == 0 {
                out.push(' ');
                continue;
            }
            let ch = char::from_u32(0x2800 + bits as u32).unwrap_or(' ');
            if let Some(ci) = self.colors[idx] {
                let (r, g, b) = theme.series_rgb(ci as usize);
                let mut buf = [0u8; 4];
                out.push_str(&style.rgb(r, g, b, ch.encode_utf8(&mut buf)));
            } else {
                out.push(ch);
            }
        }
        out
    }
}

struct TermGuard {
    saved_stty: String,
}

impl TermGuard {
    #[cfg(unix)]
    fn enter() -> io::Result<Self> {
        let out = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()?;
        if !out.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "tinytrack TUI requires an interactive terminal (use subcommands like `tt ls` for scripts)",
            ));
        }
        let saved_stty = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let status = Command::new("stty")
            .args(["raw", "-echo", "min", "0", "time", "1"])
            .stdin(Stdio::inherit())
            .status()?;
        if !status.success() {
            return Err(io::Error::new(io::ErrorKind::Other, "failed to configure raw terminal"));
        }
        let mut stdout = io::stdout();
        let _ = write!(stdout, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H");
        let _ = stdout.flush();
        Ok(Self { saved_stty })
    }

    #[cfg(not(unix))]
    fn enter() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "interactive TUI requires a Unix terminal",
        ))
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = Command::new("stty")
                .arg(&self.saved_stty)
                .stdin(Stdio::inherit())
                .status();
        }
        let mut stdout = io::stdout();
        let _ = write!(stdout, "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = stdout.flush();
    }
}

fn term_size() -> (usize, usize) {
    #[cfg(unix)]
    if let Ok(out) = Command::new("stty").arg("size").stdin(Stdio::inherit()).output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut it = s.split_whitespace();
            if let (Some(r), Some(c)) = (it.next(), it.next()) {
                if let (Ok(rows), Ok(cols)) = (r.parse::<usize>(), c.parse::<usize>()) {
                    if cols >= 40 && rows >= 12 {
                        return (cols, rows);
                    }
                }
            }
        }
    }
    let cols = env::var("COLUMNS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let rows = env::var("LINES").ok().and_then(|v| v.parse().ok()).unwrap_or(32);
    (cols.max(40), rows.max(12))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Esc,
    Tab,
    Backspace,
    CtrlC,
    Char(char),
}

fn read_key() -> Option<Key> {
    let mut buf = [0u8; 8];
    let n = io::stdin().read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    match buf[0] {
        3 => Some(Key::CtrlC),
        13 | 10 => Some(Key::Enter),
        9 => Some(Key::Tab),
        127 | 8 => Some(Key::Backspace),
        27 => {
            if n >= 3 && buf[1] == b'[' {
                match buf[2] {
                    b'A' => Some(Key::Up),
                    b'B' => Some(Key::Down),
                    b'C' => Some(Key::Right),
                    b'D' => Some(Key::Left),
                    _ => Some(Key::Esc),
                }
            } else {
                Some(Key::Esc)
            }
        }
        b if b >= 32 => std::str::from_utf8(&buf[..n])
            .ok()
            .and_then(|s| s.chars().next())
            .map(Key::Char),
        _ => None,
    }
}

#[derive(Clone)]
enum View {
    Runs,
    Detail { run_dir: String, metric_idx: usize },
    Plot { metric: String },
    Diff { scroll: usize },
    Info { title: String, lines: Vec<String> },
}

struct PullResult {
    provider: &'static str,
    focus_single: bool,
    outcome: Result<Vec<String>, String>,
    runs: Option<Vec<RunInfo>>,
}

struct App {
    source: SourceManager,
    key: Option<MasterKey>,
    encrypted: bool,
    style: Style,
    config: UserConfig,
    theme: ThemeColors,
    runs: Vec<RunInfo>,
    selected: BTreeSet<String>,
    cursor: usize,
    view: View,
    ema: f64,
    show_preempted: bool,
    cmd_mode: bool,
    cmd_buf: String,
    ac_idx: usize,
    help_open: bool,
    status_msg: String,
    ui_url: Option<String>,
    tick: usize,
    spinner_hold: usize,
    refreshing: Arc<AtomicBool>,
    refresh_rx: Option<Receiver<Vec<RunInfo>>>,
    pulling_label: Option<String>,
    pull_rx: Option<Receiver<PullResult>>,
    last_refresh: Instant,
    cols: usize,
    rows: usize,
}

impl App {
    fn new(source: SourceManager, key: Option<MasterKey>, config: UserConfig) -> Self {
        let (cols, rows) = term_size();
        let encrypted = key.is_some();
        let theme = ThemeColors::from_theme(&get_theme(&config.theme));
        let ema = config.ema.clamp(0.0, 0.99);
        let show_preempted = config.show_preempted;
        let mut app = Self {
            source,
            key,
            encrypted,
            style: Style::new(false),
            config,
            theme,
            runs: Vec::new(),
            selected: BTreeSet::new(),
            cursor: 0,
            view: View::Runs,
            ema,
            show_preempted,
            cmd_mode: false,
            cmd_buf: String::new(),
            ac_idx: 0,
            help_open: false,
            status_msg: String::new(),
            ui_url: None,
            tick: 0,
            spinner_hold: 3,
            refreshing: Arc::new(AtomicBool::new(false)),
            refresh_rx: None,
            pulling_label: None,
            pull_rx: None,
            last_refresh: Instant::now(),
            cols,
            rows,
        };
        app.trigger_refresh();
        app
    }

    fn trigger_refresh(&mut self) {
        if self.refreshing.swap(true, Ordering::SeqCst) {
            return;
        }
        let store: Arc<Mutex<Store>> = self.source.store();
        let flag = Arc::clone(&self.refreshing);
        let (tx, rx) = mpsc::channel();
        self.refresh_rx = Some(rx);
        self.last_refresh = Instant::now();
        thread::spawn(move || {
            let runs = if let Ok(mut s) = store.lock() {
                let _ = s.refresh();
                s.list_runs()
            } else {
                Vec::new()
            };
            let _ = tx.send(runs);
            flag.store(false, Ordering::SeqCst);
        });
    }

    fn start_pull(&mut self, provider: &'static str, spec: String) {
        if self.pull_rx.is_some() {
            self.status_msg = "A pull is already in progress".into();
            return;
        }
        let snap = self.source.status();
        let out_dir = snap.cache_dir.unwrap_or_else(|| PathBuf::from(&snap.dir));
        let key = self.key.clone();
        let store = self.source.store();
        let (tx, rx) = mpsc::channel();
        self.pulling_label = Some(format!("Pulling from {provider}..."));
        self.pull_rx = Some(rx);
        self.status_msg = format!("Pulling from {provider}...");

        thread::spawn(move || {
            let mut focus_single = false;
            let outcome: Result<Vec<String>, String> =
                if provider == "wandb" && Path::new(&spec).exists() {
                    convert_wandb_dir(Path::new(&spec), &out_dir, key).map_err(|e| e.to_string())
                } else {
                    match parse_remote_spec(&spec) {
                        Ok(remote) => {
                            focus_single = remote.run_id.is_some();
                            let res = if provider == "wandb" {
                                pull_wandb(&remote, &out_dir, key)
                            } else {
                                pull_swanlab(&remote, &out_dir, key)
                            };
                            res.map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e),
                    }
                };
            let runs = if outcome.is_ok() {
                store.lock().ok().map(|mut s| {
                    let _ = s.refresh();
                    s.list_runs()
                })
            } else {
                None
            };
            let _ = tx.send(PullResult {
                provider,
                focus_single,
                outcome,
                runs,
            });
        });
    }

    fn poll_refresh(&mut self) {
        if let Some(rx) = &self.refresh_rx {
            if let Ok(runs) = rx.try_recv() {
                self.runs = runs;
                if self.cursor >= self.runs.len() {
                    self.cursor = self.runs.len().saturating_sub(1);
                }
                self.refresh_rx = None;
            }
        }
        if let Some(rx) = &self.pull_rx {
            if let Ok(res) = rx.try_recv() {
                self.pull_rx = None;
                self.pulling_label = None;
                if let Some(runs) = res.runs {
                    self.runs = runs;
                    if self.cursor >= self.runs.len() {
                        self.cursor = self.runs.len().saturating_sub(1);
                    }
                }
                match res.outcome {
                    Ok(ids) => {
                        let n = ids.len();
                        if (res.focus_single || n == 1) && !ids.is_empty() {
                            if let Ok(r) = resolve_run(&self.runs, &ids[0]) {
                                let rd = r.run_dir.clone();
                                self.view = View::Detail { run_dir: rd, metric_idx: 0 };
                            }
                        }
                        self.status_msg = format!("Loaded {n} run(s) from {}", res.provider);
                    }
                    Err(e) => self.status_msg = format!("{} error: {e}", res.provider),
                }
            }
        }
        let interval = Duration::from_secs(self.source.sync_secs.max(2));
        if self.last_refresh.elapsed() >= interval && !self.refreshing.load(Ordering::Relaxed) {
            self.trigger_refresh();
        }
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

    fn run_names(&self) -> Vec<String> {
        self.runs.iter().map(|r| r.id.clone()).collect()
    }

    fn theme_names(&self) -> Vec<String> {
        load_all_themes().into_iter().map(|t| t.name).collect()
    }

    fn comparison_runs(&self, max: usize) -> Vec<&RunInfo> {
        let checked: Vec<&RunInfo> = self
            .runs
            .iter()
            .filter(|r| self.selected.contains(&r.run_dir))
            .take(max)
            .collect();
        if !checked.is_empty() {
            checked
        } else {
            self.runs.iter().take(max).collect()
        }
    }

    fn current_suggestions(&self) -> Vec<Suggestion> {
        if !self.cmd_mode {
            return Vec::new();
        }
        autocomplete(
            &self.cmd_buf,
            &self.run_names(),
            &self.all_metrics(),
            &self.theme_names(),
        )
    }

    fn apply_theme_by_name(&mut self, name: &str) -> Result<String, String> {
        let themes = load_all_themes();
        let found = themes
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("unknown theme '{name}' (run /theme to list)"))?;
        self.theme = ThemeColors::from_theme(&found);
        self.config.theme = found.name.clone();
        let save_note = match save_config(&self.config) {
            Ok(()) => "saved",
            Err(_) => "session only",
        };
        Ok(format!("Theme → {} ({save_note})", found.name))
    }

    fn execute_slash(&mut self, input: &str) -> bool {
        match parse_slash_command(input) {
            Ok(SlashCmd::Ls) => {
                self.view = View::Runs;
                self.status_msg = "Runs view".into();
            }
            Ok(SlashCmd::Show(q)) => match resolve_run(&self.runs, &q) {
                Ok(r) => {
                    let dir = r.run_dir.clone();
                    self.status_msg = format!("Inspecting {}/{}", r.project, r.id);
                    self.view = View::Detail { run_dir: dir, metric_idx: 0 };
                }
                Err(e) => self.status_msg = e,
            },
            Ok(SlashCmd::Plot(metric)) => {
                let target = metric.or_else(|| self.all_metrics().into_iter().next());
                match target {
                    Some(m) => {
                        self.view = View::Plot { metric: m.clone() };
                        self.status_msg = format!("Plotting {m}");
                    }
                    None => self.status_msg = "No metrics available to plot".into(),
                }
            }
            Ok(SlashCmd::Diff) => {
                if self.runs.len() < 2 {
                    self.status_msg = "Need at least 2 runs to diff".into();
                } else {
                    self.view = View::Diff { scroll: 0 };
                    self.status_msg = "Diff view".into();
                }
            }
            Ok(SlashCmd::Ema(v)) => {
                self.ema = v;
                self.status_msg = format!("EMA set to {v:.2}");
            }
            Ok(SlashCmd::Preempted) => {
                self.show_preempted = !self.show_preempted;
                self.status_msg = format!(
                    "Preempted tails: {}",
                    if self.show_preempted { "shown" } else { "masked" }
                );
            }
            Ok(SlashCmd::Theme(None)) => {
                let themes = load_all_themes();
                let mut rows = Vec::new();
                for t in &themes {
                    let active = if t.name.eq_ignore_ascii_case(&self.theme.name) {
                        self.accent("▸")
                    } else {
                        " ".into()
                    };
                    let dots: String = t
                        .palette
                        .iter()
                        .take(5)
                        .filter_map(|h| parse_hex_rgb(h))
                        .map(|(r, g, b)| self.style.rgb(r, g, b, "●"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    rows.push(format!(
                        "  {active} {} {}   {}",
                        self.bold(&format!("{:<18}", t.name)),
                        dots,
                        self.muted(&format!("accent={} bg={}", t.accent, t.bg))
                    ));
                }
                rows.push(String::new());
                rows.push(format!(
                    "  {} {}",
                    self.muted("Custom themes folder:"),
                    themes_dir().display()
                ));
                rows.push(format!(
                    "  {}",
                    self.muted("Switch with /theme <name>  (Esc to return)")
                ));
                self.view = View::Info {
                    title: format!("Themes ({} available)", themes.len()),
                    lines: rows,
                };
            }
            Ok(SlashCmd::Theme(Some(name))) => match self.apply_theme_by_name(&name) {
                Ok(msg) => self.status_msg = msg,
                Err(e) => self.status_msg = e,
            },
            Ok(SlashCmd::Config) => {
                let rows = vec![
                    format!("  {} {}", self.muted(&format!("{:<18}", "theme")), self.bold(&self.config.theme)),
                    format!("  {} {:.2}", self.muted(&format!("{:<18}", "ema")), self.config.ema),
                    format!("  {} {}s", self.muted(&format!("{:<18}", "sync_secs")), self.config.sync_secs),
                    format!("  {} {}", self.muted(&format!("{:<18}", "show_preempted")), self.config.show_preempted),
                    String::new(),
                    format!("  {} {}", self.muted(&format!("{:<18}", "themes_dir")), themes_dir().display()),
                    String::new(),
                    format!(
                        "  {}",
                        self.muted("Persist changes with /set <key> <val> or /theme <name>  (Esc to return)")
                    ),
                ];
                self.view = View::Info {
                    title: "Persisted Configuration".into(),
                    lines: rows,
                };
            }
            Ok(SlashCmd::Set { key, val }) => match key.as_str() {
                "theme" => match self.apply_theme_by_name(&val) {
                    Ok(msg) => self.status_msg = msg,
                    Err(e) => self.status_msg = e,
                },
                "ema" => match val.parse::<f64>() {
                    Ok(v) if (0.0..1.0).contains(&v) => {
                        self.ema = v;
                        self.config.ema = v;
                        let _ = save_config(&self.config);
                        self.status_msg = format!("Saved ema={v:.2}");
                    }
                    _ => self.status_msg = "ema must be in [0.0, 0.99]".into(),
                },
                "sync_secs" => match val.parse::<u64>() {
                    Ok(s) if s >= 1 => {
                        self.config.sync_secs = s;
                        let snap = self.source.status();
                        let _ = self.source.switch(snap.ssh, snap.dir, s);
                        let _ = save_config(&self.config);
                        self.status_msg = format!("Saved sync_secs={s}");
                    }
                    _ => self.status_msg = "sync_secs must be >= 1".into(),
                },
                "show_preempted" => match val.to_ascii_lowercase().as_str() {
                    "true" | "1" | "on" | "yes" => {
                        self.show_preempted = true;
                        self.config.show_preempted = true;
                        let _ = save_config(&self.config);
                        self.status_msg = "Saved show_preempted=true".into();
                    }
                    "false" | "0" | "off" | "no" => {
                        self.show_preempted = false;
                        self.config.show_preempted = false;
                        let _ = save_config(&self.config);
                        self.status_msg = "Saved show_preempted=false".into();
                    }
                    _ => self.status_msg = "show_preempted expects true or false".into(),
                },
                other => {
                    self.status_msg = format!(
                        "unknown option '{other}' (use theme, ema, sync_secs, show_preempted)"
                    );
                }
            },
            Ok(SlashCmd::Ssh(spec)) => {
                let fallback = self.source.dir.clone();
                let secs = self.source.sync_secs;
                match self.source.switch(spec.clone(), fallback, secs) {
                    Ok(_) => {
                        self.runs.clear();
                        self.selected.clear();
                        self.view = View::Runs;
                        self.spinner_hold = 6;
                        self.trigger_refresh();
                        self.status_msg = format!("Syncing ssh {spec}");
                    }
                    Err(e) => self.status_msg = format!("ssh error: {e}"),
                }
            }
            Ok(SlashCmd::Dir(path)) => {
                let secs = self.source.sync_secs;
                match self.source.switch(String::new(), path.clone(), secs) {
                    Ok(_) => {
                        self.runs.clear();
                        self.selected.clear();
                        self.view = View::Runs;
                        self.spinner_hold = 3;
                        self.trigger_refresh();
                        self.status_msg = format!("Switched to {path}");
                    }
                    Err(e) => self.status_msg = format!("dir error: {e}"),
                }
            }
            Ok(SlashCmd::Wandb(spec)) => self.start_pull("wandb", spec),
            Ok(SlashCmd::Swanlab(spec)) => self.start_pull("swanlab", spec),
            Ok(SlashCmd::Export { run, metric, fmt }) => match resolve_run(&self.runs, &run) {
                Ok(r) => {
                    let store = self.source.store();
                    let pts: Vec<Point> = store
                        .lock()
                        .ok()
                        .and_then(|s| {
                            s.query_series(
                                std::slice::from_ref(&r.run_dir),
                                &metric,
                                0,
                                0.0,
                                self.show_preempted,
                            )
                            .remove(&r.run_dir)
                        })
                        .unwrap_or_default();
                    let fname = format!(
                        "./{}_{}.{fmt}",
                        sanitize_filename(&r.id),
                        sanitize_filename(&metric)
                    );
                    match write_export(&fname, &fmt, &pts) {
                        Ok(()) => self.status_msg = format!("Exported {} pts → {fname}", pts.len()),
                        Err(e) => self.status_msg = format!("export failed: {e}"),
                    }
                }
                Err(e) => self.status_msg = e,
            },
            Ok(SlashCmd::Ui(port)) => {
                if let Some(ref url) = self.ui_url {
                    self.status_msg = format!("Web UI already running at {url}");
                } else {
                    let snap = self.source.status();
                    let mut args = vec![
                        "--port".to_string(),
                        port.to_string(),
                        "--dir".to_string(),
                        snap.dir,
                        "--sync-secs".to_string(),
                        snap.sync_secs.to_string(),
                    ];
                    if snap.mode == "ssh" && !snap.ssh.is_empty() {
                        args.push("--ssh".to_string());
                        args.push(snap.ssh);
                    }
                    thread::spawn(move || {
                        let _ = run_server_args(&args);
                    });
                    let url = format!("http://127.0.0.1:{port}");
                    self.ui_url = Some(url.clone());
                    self.status_msg = format!("Web UI live at {url}");
                }
            }
            Ok(SlashCmd::Refresh) => {
                self.spinner_hold = 4;
                self.trigger_refresh();
                self.status_msg = "Refreshing...".into();
            }
            Ok(SlashCmd::Help) => self.help_open = !self.help_open,
            Ok(SlashCmd::Quit) => return true,
            Err(e) => self.status_msg = e,
        }
        false
    }

    fn handle_key(&mut self, key: Key) -> bool {
        if key == Key::CtrlC {
            return true;
        }
        if self.help_open {
            if matches!(key, Key::Esc | Key::Enter | Key::Char('?') | Key::Char('q')) {
                self.help_open = false;
            }
            return false;
        }
        if self.cmd_mode {
            match key {
                Key::Esc => {
                    self.cmd_mode = false;
                    self.cmd_buf.clear();
                    self.ac_idx = 0;
                }
                Key::Enter => {
                    let cmd = std::mem::take(&mut self.cmd_buf);
                    self.cmd_mode = false;
                    self.ac_idx = 0;
                    return self.execute_slash(&cmd);
                }
                Key::Tab => {
                    let sugs = self.current_suggestions();
                    if let Some(s) = sugs.get(self.ac_idx).or_else(|| sugs.first()) {
                        self.cmd_buf = s.text.clone();
                        if !self.cmd_buf.contains(' ')
                            && matches!(
                                self.cmd_buf.as_str(),
                                "/show"
                                    | "/plot"
                                    | "/ema"
                                    | "/theme"
                                    | "/set"
                                    | "/ssh"
                                    | "/dir"
                                    | "/wandb"
                                    | "/swanlab"
                                    | "/export"
                                    | "/ui"
                            )
                        {
                            self.cmd_buf.push(' ');
                        }
                        self.ac_idx = 0;
                    }
                }
                Key::Up => self.ac_idx = self.ac_idx.saturating_sub(1),
                Key::Down => {
                    let len = self.current_suggestions().len();
                    if len > 0 {
                        self.ac_idx = (self.ac_idx + 1).min(len - 1);
                    }
                }
                Key::Backspace => {
                    self.cmd_buf.pop();
                    self.ac_idx = 0;
                    if self.cmd_buf.is_empty() {
                        self.cmd_mode = false;
                    }
                }
                Key::Char(c) => {
                    self.cmd_buf.push(c);
                    self.ac_idx = 0;
                }
                _ => {}
            }
            return false;
        }

        match key {
            Key::Char('/') => {
                self.cmd_mode = true;
                self.cmd_buf = "/".to_string();
                self.ac_idx = 0;
                return false;
            }
            Key::Char('?') => {
                self.help_open = true;
                return false;
            }
            Key::Char('q') => return true,
            Key::Char('r') => {
                self.spinner_hold = 4;
                self.trigger_refresh();
                self.status_msg = "Refreshing...".into();
                return false;
            }
            _ => {}
        }

        match self.view.clone() {
            View::Runs => match key {
                Key::Up | Key::Char('k') => self.cursor = self.cursor.saturating_sub(1),
                Key::Down | Key::Char('j') => {
                    if !self.runs.is_empty() {
                        self.cursor = (self.cursor + 1).min(self.runs.len() - 1);
                    }
                }
                Key::Char(' ') => {
                    if let Some(r) = self.runs.get(self.cursor) {
                        if !self.selected.remove(&r.run_dir) {
                            self.selected.insert(r.run_dir.clone());
                        }
                    }
                }
                Key::Enter => {
                    if let Some(r) = self.runs.get(self.cursor) {
                        self.view = View::Detail {
                            run_dir: r.run_dir.clone(),
                            metric_idx: 0,
                        };
                    }
                }
                Key::Char('p') => {
                    let metric = self
                        .runs
                        .get(self.cursor)
                        .and_then(|r| r.metrics.first().cloned())
                        .or_else(|| self.all_metrics().into_iter().next());
                    if let Some(m) = metric {
                        self.view = View::Plot { metric: m };
                    } else {
                        self.status_msg = "No metrics to plot".into();
                    }
                }
                Key::Char('d') => {
                    if self.runs.len() >= 2 {
                        self.view = View::Diff { scroll: 0 };
                    } else {
                        self.status_msg = "Need at least 2 runs to diff".into();
                    }
                }
                _ => {}
            },
            View::Detail { run_dir, metric_idx } => {
                let metrics: Vec<String> = self
                    .runs
                    .iter()
                    .find(|r| r.run_dir == run_dir)
                    .map(|r| r.metrics.clone())
                    .unwrap_or_default();
                match key {
                    Key::Esc | Key::Backspace | Key::Char('b') => self.view = View::Runs,
                    Key::Up | Key::Char('k') => {
                        self.view = View::Detail {
                            run_dir,
                            metric_idx: metric_idx.saturating_sub(1),
                        };
                    }
                    Key::Down | Key::Char('j') => {
                        let next = if metrics.is_empty() {
                            0
                        } else {
                            (metric_idx + 1).min(metrics.len() - 1)
                        };
                        self.view = View::Detail { run_dir, metric_idx: next };
                    }
                    Key::Enter => {
                        if let Some(m) = metrics.get(metric_idx) {
                            self.view = View::Plot { metric: m.clone() };
                        }
                    }
                    _ => {}
                }
            }
            View::Plot { metric } => {
                let all = self.all_metrics();
                match key {
                    Key::Esc | Key::Backspace => self.view = View::Runs,
                    Key::Left | Key::Char('h') => {
                        if let Some(pos) = all.iter().position(|m| m == &metric) {
                            let prev = if pos == 0 { all.len() - 1 } else { pos - 1 };
                            self.view = View::Plot { metric: all[prev].clone() };
                        }
                    }
                    Key::Right | Key::Char('l') => {
                        if let Some(pos) = all.iter().position(|m| m == &metric) {
                            let next = (pos + 1) % all.len();
                            self.view = View::Plot { metric: all[next].clone() };
                        }
                    }
                    Key::Char('[') => self.ema = ((self.ema - 0.1).max(0.0) * 100.0).round() / 100.0,
                    Key::Char(']') => self.ema = ((self.ema + 0.1).min(0.95) * 100.0).round() / 100.0,
                    Key::Char('t') => self.show_preempted = !self.show_preempted,
                    _ => {}
                }
            }
            View::Diff { scroll } => match key {
                Key::Esc | Key::Backspace => self.view = View::Runs,
                Key::Up | Key::Char('k') => self.view = View::Diff { scroll: scroll.saturating_sub(1) },
                Key::Down | Key::Char('j') => self.view = View::Diff { scroll: scroll + 1 },
                _ => {}
            },
            View::Info { .. } => {
                if matches!(key, Key::Esc | Key::Backspace | Key::Enter) {
                    self.view = View::Runs;
                }
            }
        }
        false
    }

    fn accent(&self, text: &str) -> String {
        let (r, g, b) = self.theme.accent;
        self.style.rgb(r, g, b, text)
    }

    fn muted(&self, text: &str) -> String {
        let (r, g, b) = self.theme.muted;
        self.style.rgb(r, g, b, text)
    }

    fn border(&self, text: &str) -> String {
        let (r, g, b) = self.theme.border;
        self.style.rgb(r, g, b, text)
    }

    fn fg(&self, text: &str) -> String {
        let (r, g, b) = self.theme.fg;
        self.style.rgb(r, g, b, text)
    }

    fn series(&self, idx: usize, text: &str) -> String {
        let (r, g, b) = self.theme.series_rgb(idx);
        self.style.rgb(r, g, b, text)
    }

    fn bold(&self, text: &str) -> String {
        if self.style.color {
            format!("\x1b[1m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn render(&self) -> io::Result<()> {
        let (w, h) = (self.cols, self.rows);
        let snap = self.source.status();
        let is_busy = self.refreshing.load(Ordering::Relaxed)
            || snap.syncing
            || self.spinner_hold > 0
            || self.pulling_label.is_some();
        let sugs = self.current_suggestions();
        let ac_lines = sugs.len();
        let body_h = h.saturating_sub(4 + ac_lines);

        let mut lines: Vec<String> = Vec::with_capacity(h);

        let emblem = self.accent("╲⣀");
        let badge = if self.encrypted {
            self.style.rgb(13, 148, 136, "● XChaCha20-Poly1305")
        } else {
            self.style.rgb(202, 138, 4, "○ plaintext")
        };
        let src = if snap.mode == "ssh" {
            format!("ssh {}", truncate(&snap.ssh, 26))
        } else {
            format!("local {}", truncate(&snap.dir, 26))
        };
        let spin_part = if is_busy {
            let sp = SPINNER[self.tick % SPINNER.len()];
            let lbl = self
                .pulling_label
                .as_deref()
                .unwrap_or(if snap.syncing { "Syncing SSH" } else { "Refreshing" });
            format!("  {}", self.accent(&format!("{sp} {lbl}")))
        } else if let Some(ref url) = self.ui_url {
            format!("  {}", self.style.rgb(13, 148, 136, url))
        } else {
            String::new()
        };
        lines.push(format!(
            " {emblem} {} {}  {}  {}  {}{spin_part}",
            self.bold(&self.fg("tinytrack")),
            self.muted("v0.1"),
            badge,
            self.muted(&src),
            self.muted(&format!("[{}]", self.theme.name)),
        ));
        lines.push(self.border(&"─".repeat(w)));

        let mut body = if self.help_open {
            self.render_help()
        } else {
            match &self.view {
                View::Runs => self.render_runs(w, body_h),
                View::Detail { run_dir, metric_idx } => self.render_detail(run_dir, *metric_idx, w, body_h),
                View::Plot { metric } => self.render_plot(metric, w, body_h),
                View::Diff { scroll } => self.render_diff(*scroll, w, body_h),
                View::Info { title, lines } => {
                    let mut v = vec![format!("  {}", self.bold(title)), String::new()];
                    v.extend(lines.iter().cloned());
                    v
                }
            }
        };
        body.truncate(body_h);
        while body.len() < body_h {
            body.push(String::new());
        }
        lines.extend(body);

        for (i, s) in sugs.iter().enumerate() {
            let marker = if i == self.ac_idx { self.accent("▸") } else { " ".into() };
            let padded = format!("{:<26}", truncate(&s.text, 26));
            let cmd_txt = if i == self.ac_idx { self.bold(&padded) } else { padded };
            lines.push(format!("  {marker} {cmd_txt} {}", self.muted(&s.desc)));
        }

        lines.push(self.border(&"─".repeat(w)));
        let prompt_line = if self.cmd_mode {
            format!("{} {}", self.accent("❯"), self.cmd_buf)
        } else {
            let err_or_msg = snap
                .last_error
                .as_ref()
                .map(|e| self.style.rgb(190, 24, 93, &truncate(e, 36)))
                .or_else(|| {
                    if !self.status_msg.is_empty() {
                        Some(self.muted(&truncate(&self.status_msg, 44)))
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| {
                    self.muted("Type / for commands · ↑↓ nav · Space select · Enter inspect · p plot · d diff · ? help · q quit")
                });
            format!("{} {}", self.muted("❯"), err_or_msg)
        };
        lines.push(prompt_line);

        let mut out = String::with_capacity(w * h * 2);
        out.push_str("\x1b[H");
        for (idx, line) in lines.iter().enumerate() {
            out.push_str(line);
            out.push_str("\x1b[K");
            if idx + 1 < lines.len() {
                out.push_str("\r\n");
            }
        }
        out.push_str("\x1b[J");
        if self.cmd_mode {
            let col = (3 + self.cmd_buf.chars().count()).min(w);
            out.push_str(&format!("\x1b[{h};{col}H\x1b[?25h"));
        } else {
            out.push_str("\x1b[?25l");
        }

        let mut stdout = io::stdout();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()
    }

    fn render_runs(&self, w: usize, body_h: usize) -> Vec<String> {
        if self.runs.is_empty() {
            return vec![
                String::new(),
                format!("  {}", self.bold("No runs found yet")),
                format!("  {}", self.muted("Start logging in Python or switch to an existing runs directory:")),
                String::new(),
                format!("    {}", self.series(2, "import tinytrack as tt")),
                format!("    {}", self.series(2, "run = tt.init(project=\"llm\", id=\"exp-01\")")),
                format!("    {}", self.series(2, "run.log({\"train/loss\": 1.42}, step=1)")),
                String::new(),
                format!(
                    "  {}  {}   {}   {}   {}",
                    self.muted("Try:"),
                    self.accent("/dir <path>"),
                    self.accent("/ssh user@host:/path"),
                    self.accent("/theme"),
                    self.accent("/help"),
                ),
            ];
        }

        let mut out = Vec::new();
        out.push(format!(
            "  {}  {} {} {}  {} {}",
            self.muted("SEL"),
            self.muted(&format!("{:<26}", "PROJECT / RUN")),
            self.muted(&format!("{:<11}", "STATUS")),
            self.muted(&format!("{:>3}", "ATT")),
            self.muted(&format!("{:<22}", "LATEST")),
            self.muted(&format!("{:>8}", "UPDATED")),
        ));
        let max_rows = body_h.saturating_sub(2).max(1);
        let start = if self.cursor >= max_rows { self.cursor + 1 - max_rows } else { 0 };
        for (i, r) in self.runs.iter().enumerate().skip(start).take(max_rows) {
            let active = i == self.cursor;
            let ptr = if active { self.accent("▸") } else { " ".into() };
            let dot = self.series(i, "●");
            let chk = if self.selected.contains(&r.run_dir) {
                self.accent("[x]")
            } else {
                self.muted("[ ]")
            };
            let name_padded = format!("{:<26}", truncate(&format!("{}/{}", r.project, r.id), 26));
            let name_styled = if active { self.bold(&name_padded) } else { name_padded };
            let (icon, st_label) = match r.status.as_str() {
                "running" => ("●", "running"),
                "preempted" => ("◐", "preempted"),
                "crashed" => ("✕", "crashed"),
                _ => ("✓", "finished"),
            };
            let st_txt = self.style.status(&format!("{icon} {st_label:<9}"));
            let mut sum = BTreeMap::new();
            flatten_json(&r.summary, "", &mut sum);
            let latest = if !sum.is_empty() {
                sum.iter().take(2).map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
            } else {
                format!("{} metrics", r.metrics.len())
            };
            let att = format!("a{}", r.attempts.max(1));
            out.push(format!(
                "{ptr}{dot}{chk} {} {} {}  {:<22} {}",
                name_styled,
                st_txt,
                self.muted(&format!("{att:>3}")),
                truncate(&latest, w.saturating_sub(62).min(22)),
                self.muted(&format!("{:>8}", fmt_age(r.updated_ms))),
            ));
        }
        out
    }

    fn render_detail(&self, run_dir: &str, metric_idx: usize, _w: usize, body_h: usize) -> Vec<String> {
        let Some(run) = self.runs.iter().find(|r| r.run_dir == run_dir) else {
            return vec![format!("  {}", self.muted("Run no longer available (press Esc)"))];
        };
        let mut out = Vec::new();
        let tags = if run.tags.is_empty() {
            String::new()
        } else {
            format!("  tags=[{}]", run.tags.join(", "))
        };
        out.push(format!(
            "  {}  {}  a{}  {}{}",
            self.bold(&format!("{}/{}", run.project, run.id)),
            self.style.status(&run.status),
            run.attempts.max(1),
            self.muted(&fmt_age(run.updated_ms)),
            self.muted(&tags),
        ));

        let mut cfg = BTreeMap::new();
        flatten_json(&run.config, "", &mut cfg);
        if !cfg.is_empty() {
            let kv = cfg.iter().take(5).map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("  ");
            out.push(format!("  {} {}", self.muted("config:"), truncate(&kv, 86)));
        }
        let mut sum = BTreeMap::new();
        flatten_json(&run.summary, "", &mut sum);
        if !sum.is_empty() {
            let kv = sum.iter().take(5).map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("  ");
            out.push(format!("  {} {}", self.muted("summary:"), truncate(&kv, 85)));
        }
        out.push(String::new());
        out.push(format!(
            "    {} {} {} {}  {}",
            self.muted(&format!("{:<24}", "METRIC (Enter to plot)")),
            self.muted(&format!("{:>10}", "MIN")),
            self.muted(&format!("{:>10}", "LAST")),
            self.muted(&format!("{:>10}", "MAX")),
            self.muted("TREND"),
        ));

        let store_arc = self.source.store();
        let Ok(store) = store_arc.lock() else {
            return out;
        };
        let avail = body_h.saturating_sub(out.len()).max(1);
        let start = if metric_idx >= avail { metric_idx + 1 - avail } else { 0 };
        for (i, m) in run.metrics.iter().enumerate().skip(start).take(avail) {
            let map = store.query_series(
                std::slice::from_ref(&run.run_dir),
                m,
                256,
                self.ema,
                self.show_preempted,
            );
            let pts = map.get(&run.run_dir).map(Vec::as_slice).unwrap_or(&[]);
            let vals: Vec<f64> = pts.iter().map(|p| p.value).filter(|v| v.is_finite()).collect();
            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let last = vals.last().copied().unwrap_or(f64::NAN);
            let spark = sparkline(&vals, 16);
            let ptr = if i == metric_idx { self.accent("▸") } else { " ".into() };
            let name_padded = format!("{:<24}", truncate(m, 24));
            let name_styled = if i == metric_idx { self.bold(&name_padded) } else { name_padded };
            out.push(format!(
                "  {ptr} {} {:>10} {:>10} {:>10}  {}",
                name_styled,
                fmt_num(min),
                fmt_num(last),
                fmt_num(max),
                self.series(i, &spark),
            ));
        }
        out
    }

    fn render_plot(&self, metric: &str, w: usize, body_h: usize) -> Vec<String> {
        let cap = self.theme.palette.len().max(6);
        let mut selected: Vec<&RunInfo> = self
            .comparison_runs(cap)
            .into_iter()
            .filter(|r| r.metrics.iter().any(|m| m == metric))
            .collect();
        if selected.is_empty() {
            selected = self
                .runs
                .iter()
                .filter(|r| r.metrics.iter().any(|m| m == metric))
                .take(cap)
                .collect();
        }
        if selected.is_empty() {
            return vec![format!("  No runs contain metric '{metric}' (press Esc)")];
        }

        let plot_w = w.saturating_sub(14).max(16);
        let plot_h = body_h.saturating_sub(4).max(4);
        let run_dirs: Vec<String> = selected.iter().map(|r| r.run_dir.clone()).collect();
        let store_arc = self.source.store();
        let series_map = match store_arc.lock() {
            Ok(s) => s.query_series(&run_dirs, metric, plot_w * 2, self.ema, self.show_preempted),
            Err(_) => return vec!["  store busy".into()],
        };

        let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
        for r in &selected {
            if let Some(pts) = series_map.get(&r.run_dir) {
                for p in pts {
                    if p.value.is_finite() {
                        x_min = x_min.min(p.step as f64);
                        x_max = x_max.max(p.step as f64);
                        y_min = y_min.min(p.value);
                        y_max = y_max.max(p.value);
                    }
                }
            }
        }
        if !x_min.is_finite() || !y_min.is_finite() {
            return vec![format!("  No finite points for '{metric}'")];
        }
        if (x_max - x_min).abs() < 1e-12 {
            x_max = x_min + 1.0;
        }
        if (y_max - y_min).abs() < 1e-12 {
            let pad = (y_min.abs() * 0.1).max(1.0);
            y_min -= pad;
            y_max += pad;
        }

        let mut canvas = ThemedBraille::new(plot_w, plot_h);
        let (pw, ph) = ((canvas.px_width() - 1) as f64, (canvas.px_height() - 1) as f64);
        let mut legend = Vec::new();

        for (idx, r) in selected.iter().enumerate() {
            let pts: Vec<&Point> = series_map
                .get(&r.run_dir)
                .map(|v| v.iter().filter(|p| p.value.is_finite()).collect())
                .unwrap_or_default();
            let mut prev: Option<(isize, isize)> = None;
            for p in &pts {
                let x = (((p.step as f64 - x_min) / (x_max - x_min)) * pw)
                    .clamp(0.0, pw)
                    .round() as isize;
                let y = (ph - ((p.value - y_min) / (y_max - y_min)) * ph)
                    .clamp(0.0, ph)
                    .round() as isize;
                if let Some((px, py)) = prev {
                    canvas.draw_line(px, py, x, y, idx as u8);
                } else {
                    canvas.set(x as usize, y as usize, idx as u8);
                }
                prev = Some((x, y));
            }
            let last = pts.last().map(|p| fmt_num(p.value)).unwrap_or_else(|| "-".into());
            legend.push(format!(
                "{} {} {}",
                self.series(idx, "●"),
                truncate(&r.id, 18),
                self.muted(&format!("({last})"))
            ));
        }

        let mut out = Vec::with_capacity(plot_h + 4);
        out.push(format!(
            "  {}  {}",
            self.bold(metric),
            self.muted(&format!(
                "ema={:.2}  runs={}{}  [←/→ metric · [/] ema · t preempted · Esc back]",
                self.ema,
                selected.len(),
                if self.show_preempted { "  +preempted" } else { "" }
            ))
        ));
        let mid_row = plot_h / 2;
        let y_mid = (y_min + y_max) * 0.5;
        for row in 0..plot_h {
            let label = if row == 0 {
                fmt_num(y_max)
            } else if row == mid_row {
                fmt_num(y_mid)
            } else if row + 1 == plot_h {
                fmt_num(y_min)
            } else {
                String::new()
            };
            out.push(format!(
                "{} {}{}",
                self.muted(&format!("{label:>10}")),
                self.border("│"),
                canvas.render_row(row, self.style, &self.theme),
            ));
        }
        out.push(format!(
            "{:>10} {}{}",
            "",
            self.border("└"),
            self.border(&"─".repeat(plot_w))
        ));
        let (xl, xr) = (format!("{}", x_min as u64), format!("{}", x_max as u64));
        let pad = plot_w.saturating_sub(xl.len() + xr.len());
        out.push(format!(
            "{:>12}{}{}{}",
            "",
            self.muted(&xl),
            " ".repeat(pad),
            self.muted(&xr)
        ));
        out.push(format!("  {}", legend.join("   ")));
        out
    }

    fn render_diff(&self, scroll: usize, _w: usize, body_h: usize) -> Vec<String> {
        let runs = self.comparison_runs(4);
        if runs.len() < 2 {
            return vec![format!("  {}", self.muted("Select at least 2 runs to compare (Esc to go back)"))];
        }
        let mut flat_cfgs = Vec::new();
        let mut cfg_keys = BTreeSet::new();
        let mut metric_keys = BTreeSet::new();
        for r in &runs {
            let mut m = BTreeMap::new();
            flatten_json(&r.config, "", &mut m);
            cfg_keys.extend(m.keys().cloned());
            flat_cfgs.push(m);
            metric_keys.extend(r.metrics.iter().cloned());
        }

        let col_w = 16;
        let mut rows_out = Vec::new();
        let mut hdr = format!("  {}", self.muted(&format!("{:<22}", "CONFIG DIFF")));
        for (i, r) in runs.iter().enumerate() {
            hdr.push_str(&format!(
                " {}",
                self.series(i, &format!("{:<col_w$}", truncate(&r.id, col_w)))
            ));
        }
        rows_out.push(hdr);

        let mut diff_count = 0;
        for k in cfg_keys {
            let vals: Vec<String> = flat_cfgs
                .iter()
                .map(|m| m.get(&k).cloned().unwrap_or_else(|| "-".into()))
                .collect();
            if vals.iter().any(|v| v != &vals[0]) {
                diff_count += 1;
                let mut line = format!("  {:<22}", truncate(&k, 22));
                for v in vals {
                    line.push_str(&format!(" {:<col_w$}", truncate(&v, col_w)));
                }
                rows_out.push(line);
            }
        }
        if diff_count == 0 {
            rows_out.push(format!("  {}", self.muted("(all config keys identical)")));
        }

        rows_out.push(String::new());
        rows_out.push(format!("  {}", self.muted("LATEST METRICS")));
        let run_dirs: Vec<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
        if let Ok(store) = self.source.store().lock() {
            for mk in metric_keys {
                let map = store.query_series(&run_dirs, &mk, 0, self.ema, self.show_preempted);
                let mut line = format!("  {:<22}", truncate(&mk, 22));
                for rd in &run_dirs {
                    let v = map
                        .get(rd)
                        .and_then(|pts| pts.last())
                        .map(|p| fmt_num(p.value))
                        .unwrap_or_else(|| "-".into());
                    line.push_str(&format!(" {:<col_w$}", truncate(&v, col_w)));
                }
                rows_out.push(line);
            }
        }
        rows_out.into_iter().skip(scroll).take(body_h).collect()
    }

    fn render_help(&self) -> Vec<String> {
        let mut out = vec![
            format!("  {}", self.bold("tinytrack interactive harness — Help (Esc to close)")),
            String::new(),
            format!("  {}", self.muted("NAVIGATION")),
            "    ↑/↓ or j/k    Move cursor / scroll          Space   Toggle run selection".into(),
            "    Enter         Inspect run / plot metric     Esc     Back to Runs".into(),
            "    p / d         Plot / Diff selected runs     r       Refresh / sync now".into(),
            "    ←/→ (Plot)    Cycle metrics                 [/]     Adjust EMA   t  Preempted".into(),
            "    /             Slash-command bar (Tab completes)        q / Ctrl-C  Quit".into(),
            String::new(),
            format!("  {}", self.muted("SLASH COMMANDS")),
        ];
        for (cmd, desc) in COMMANDS {
            if *cmd == "/runs" || *cmd == "/exit" {
                continue;
            }
            out.push(format!(
                "    {} {}",
                self.accent(&format!("{cmd:<14}")),
                self.muted(desc)
            ));
        }
        out
    }
}

fn sanitize_filename(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect()
}

fn write_export(path: &str, fmt: &str, pts: &[Point]) -> io::Result<()> {
    let mut f = File::create(path)?;
    match fmt {
        "tsv" => {
            writeln!(f, "step\twall_ms\tvalue")?;
            for p in pts {
                writeln!(f, "{}\t{}\t{}", p.step, p.wall_ms, p.value)?;
            }
        }
        _ => {
            for p in pts {
                writeln!(f, "{}", serde_json::to_string(p).unwrap_or_default())?;
            }
        }
    }
    Ok(())
}

pub fn run_tui(
    initial_dir: PathBuf,
    initial_ssh: Option<String>,
    sync_secs: u64,
    key: Option<MasterKey>,
) -> io::Result<()> {
    let cfg = load_config();
    let effective_sync = if sync_secs > 0 { sync_secs } else { cfg.sync_secs.max(1) };
    let source = match initial_ssh {
        Some(spec) if !spec.trim().is_empty() => {
            SourceManager::new_ssh(spec, initial_dir.display().to_string(), key.clone(), effective_sync)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
        }
        _ => SourceManager::new_local(initial_dir, key.clone(), effective_sync),
    };

    let _guard = TermGuard::enter()?;
    let mut app = App::new(source, key, cfg);

    loop {
        app.poll_refresh();
        app.render()?;
        if let Some(key) = read_key() {
            if app.handle_key(key) {
                break;
            }
        }
        app.tick = app.tick.wrapping_add(1);
        app.spinner_hold = app.spinner_hold.saturating_sub(1);
        if app.tick % 10 == 0 {
            let (c, r) = term_size();
            app.cols = c;
            app.rows = r;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_slash_commands() {
        assert_eq!(parse_slash_command("/ls").unwrap(), SlashCmd::Ls);
        assert_eq!(parse_slash_command("/runs").unwrap(), SlashCmd::Ls);
        assert_eq!(
            parse_slash_command("/show exp-01").unwrap(),
            SlashCmd::Show("exp-01".into())
        );
        assert_eq!(
            parse_slash_command("/plot train/loss").unwrap(),
            SlashCmd::Plot(Some("train/loss".into()))
        );
        assert_eq!(parse_slash_command("/plot").unwrap(), SlashCmd::Plot(None));
        assert_eq!(parse_slash_command("/diff").unwrap(), SlashCmd::Diff);
        assert_eq!(parse_slash_command("/ema 0.6").unwrap(), SlashCmd::Ema(0.6));
        assert!(parse_slash_command("/ema 1.2").is_err());
        assert_eq!(parse_slash_command("/preempted").unwrap(), SlashCmd::Preempted);
        assert_eq!(parse_slash_command("/theme").unwrap(), SlashCmd::Theme(None));
        assert_eq!(
            parse_slash_command("/theme nord").unwrap(),
            SlashCmd::Theme(Some("nord".into()))
        );
        assert_eq!(parse_slash_command("/config").unwrap(), SlashCmd::Config);
        assert_eq!(
            parse_slash_command("/set ema 0.5").unwrap(),
            SlashCmd::Set { key: "ema".into(), val: "0.5".into() }
        );
        assert!(parse_slash_command("/set ema").is_err());
        assert_eq!(
            parse_slash_command("/ssh user@gpu:/runs").unwrap(),
            SlashCmd::Ssh("user@gpu:/runs".into())
        );
        assert_eq!(
            parse_slash_command("/dir ./other").unwrap(),
            SlashCmd::Dir("./other".into())
        );
        assert_eq!(
            parse_slash_command("/wandb alice/llm/exp-1").unwrap(),
            SlashCmd::Wandb("alice/llm/exp-1".into())
        );
        assert_eq!(
            parse_slash_command("/swanlab https://swanlab.cn/@bob/vision/runs/r42").unwrap(),
            SlashCmd::Swanlab("https://swanlab.cn/@bob/vision/runs/r42".into())
        );
        assert!(parse_slash_command("/wandb").is_err());
        assert!(parse_slash_command("/swanlab").is_err());
        assert_eq!(
            parse_slash_command("/export exp-01 train/loss jsonl").unwrap(),
            SlashCmd::Export {
                run: "exp-01".into(),
                metric: "train/loss".into(),
                fmt: "jsonl".into(),
            }
        );
        assert_eq!(parse_slash_command("/ui").unwrap(), SlashCmd::Ui(8080));
        assert_eq!(parse_slash_command("/ui 9090").unwrap(), SlashCmd::Ui(9090));
        assert_eq!(parse_slash_command("/refresh").unwrap(), SlashCmd::Refresh);
        assert_eq!(parse_slash_command("/help").unwrap(), SlashCmd::Help);
        assert_eq!(parse_slash_command("/quit").unwrap(), SlashCmd::Quit);
        assert!(parse_slash_command("/nope").is_err());
    }

    #[test]
    fn autocomplete_commands_and_args() {
        let runs = vec!["exp-01".to_string(), "exp-02".to_string()];
        let metrics = vec!["train/loss".to_string(), "val/loss".to_string(), "train/acc".to_string()];
        let themes = vec!["paper".to_string(), "midnight".to_string(), "nord".to_string()];

        let cmds = autocomplete("/p", &runs, &metrics, &themes);
        let cmd_names: Vec<&str> = cmds.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(cmd_names, vec!["/plot", "/preempted"]);

        let m_sugs = autocomplete("/plot loss", &runs, &metrics, &themes);
        let m_names: Vec<&str> = m_sugs.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(m_names, vec!["/plot train/loss", "/plot val/loss"]);

        let r_sugs = autocomplete("/show exp", &runs, &metrics, &themes);
        let r_names: Vec<&str> = r_sugs.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(r_names, vec!["/show exp-01", "/show exp-02"]);

        let t_sugs = autocomplete("/theme no", &runs, &metrics, &themes);
        assert_eq!(t_sugs.len(), 1);
        assert_eq!(t_sugs[0].text, "/theme nord");

        let s_sugs = autocomplete("/set th", &runs, &metrics, &themes);
        assert_eq!(s_sugs.len(), 1);
        assert_eq!(s_sugs[0].text, "/set theme ");

        let st_sugs = autocomplete("/set theme mid", &runs, &metrics, &themes);
        assert_eq!(st_sugs.len(), 1);
        assert_eq!(st_sugs[0].text, "/set theme midnight");

        let e_sugs = autocomplete("/export exp-01 train/loss j", &runs, &metrics, &themes);
        assert_eq!(e_sugs.len(), 1);
        assert_eq!(e_sugs[0].text, "/export exp-01 train/loss jsonl");

        let w_sugs = autocomplete("/wa", &runs, &metrics, &themes);
        assert_eq!(w_sugs.len(), 1);
        assert_eq!(w_sugs[0].text, "/wandb");

        let sw_sugs = autocomplete("/sw", &runs, &metrics, &themes);
        assert_eq!(sw_sugs.len(), 1);
        assert_eq!(sw_sugs[0].text, "/swanlab");
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for n in chars.by_ref() {
                    if n == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn braille_plot_axis_and_curve_aligned_with_color() {
        let mut c = ThemedBraille::new(20, 6);
        let theme = ThemeColors::from_theme(&get_theme("paper"));
        let style = Style { color: true };
        c.draw_line(0, 0, (c.px_width() - 1) as isize, (c.px_height() - 1) as isize, 0);

        let mut axis_cols = Vec::new();
        for row in 0..6 {
            let label = match row {
                0 => "2.500",
                3 => "1.250",
                5 => "0.000",
                _ => "",
            };
            let line = format!(
                "{} {}{}",
                style.rgb(100, 112, 122, &format!("{label:>10}")),
                style.rgb(63, 70, 80, "│"),
                c.render_row(row, style, &theme),
            );
            let plain = strip_ansi(&line);
            let bar_col = plain.chars().position(|ch| ch == '│').unwrap();
            axis_cols.push(bar_col);
            let after_bar: String = plain.chars().skip(bar_col + 1).collect();
            assert!(after_bar.chars().any(|ch| ('\u{2801}'..='\u{28ff}').contains(&ch)));
        }
        assert!(axis_cols.iter().all(|&col| col == 11));
    }
}
