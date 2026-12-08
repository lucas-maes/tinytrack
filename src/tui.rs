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
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, thread};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const BITMAP_LOGO: [&str; 5] = [
    "▀█▀ █ █▄ █ █ █ ▀█▀ █▀▄ ▄▀▄ ▄▀▀ █▄▀",
    " █  █ █ ▀█ ▀█▀  █  █▀▄ █▀█ █   █▀▄",
    " ▀  ▀ ▀  ▀  ▀   ▀  ▀ ▀ ▀ ▀  ▀▀ ▀ ▀",
    "───────────────────────────────────",
    " private · encrypted · cluster-native",
];

const COMMANDS: &[(&str, &str)] = &[
    ("/ls", "Show workspace / runs"),
    ("/show", "Inspect run: /show <run>"),
    ("/plot", "Focus/open metric plot: /plot <metric>"),
    ("/newplot", "Add custom plot pane: /newplot <y> [x]"),
    ("/xaxis", "Set X-axis: /xaxis <step|time|metric>"),
    ("/yaxis", "Set Y-axis: /yaxis <metric>"),
    ("/rename", "Rename focused plot: /rename <title>"),
    ("/diff", "Compare selected runs"),
    ("/ema", "Set EMA smoothing: /ema <0.0..0.99>"),
    ("/preempted", "Toggle preempted tails"),
    ("/theme", "List or switch theme: /theme [name]"),
    ("/config", "Show persisted options & themes dir"),
    ("/set", "Persist option: /set <key> <val>"),
    ("/ssh", "Sync remote dir: /ssh <spec>"),
    ("/dir", "Switch local dir: /dir <path>"),
    ("/wandb", "Pull W&B runs: /wandb <spec|url|dir>"),
    ("/swanlab", "Pull SwanLab runs: /swanlab <spec|url>"),
    ("/export", "Export: /export <tsv|svg|png> or <run> <metric> [fmt]"),
    ("/ui", "Start web UI: /ui [port]"),
    ("/refresh", "Refresh runs / SSH sync now"),
    ("/help", "Toggle keybindings & command help"),
    ("/quit", "Exit tinytrack"),
];

const CONFIG_KEYS: &[&str] = &["theme", "ema", "sync_secs", "show_preempted"];

#[cfg(unix)]
mod tty {
    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }
    extern "C" {
        fn ioctl(fd: i32, request: usize, ...) -> i32;
    }
    #[cfg(target_os = "macos")]
    const TIOCGWINSZ: usize = 0x40087468;
    #[cfg(all(unix, not(target_os = "macos")))]
    const TIOCGWINSZ: usize = 0x5413;

    pub fn winsize() -> Option<(usize, usize)> {
        let mut ws = Winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
        for fd in [1, 0] {
            let rc = unsafe { ioctl(fd, TIOCGWINSZ, &mut ws as *mut Winsize) };
            if rc == 0 && ws.ws_col >= 20 && ws.ws_row >= 8 {
                return Some((ws.ws_col as usize, ws.ws_row as usize));
            }
        }
        None
    }
}

fn term_size() -> (usize, usize) {
    #[cfg(unix)]
    if let Some(sz) = tty::winsize() {
        return (sz.0.max(40), sz.1.max(12));
    }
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
pub(crate) struct Layout {
    pub(crate) sidebar_w: usize,
    pub(crate) grid_cols: usize,
    pub(crate) right_w: usize,
    pub(crate) body_h: usize,
}

impl Layout {
    pub(crate) fn compute(cols: usize, rows: usize, ac_lines: usize) -> Self {
        let body_h = rows.saturating_sub(6 + ac_lines).max(4);
        if cols >= 180 {
            let sidebar_w = 32;
            Self { sidebar_w, grid_cols: 3, right_w: cols.saturating_sub(sidebar_w + 1), body_h }
        } else if cols >= 130 {
            let sidebar_w = 32;
            Self { sidebar_w, grid_cols: 2, right_w: cols.saturating_sub(sidebar_w + 1), body_h }
        } else if cols >= 84 {
            let sidebar_w = 26;
            Self { sidebar_w, grid_cols: 1, right_w: cols.saturating_sub(sidebar_w + 1), body_h }
        } else {
            Self { sidebar_w: 0, grid_cols: 1, right_w: cols, body_h }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    Sidebar,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NavDir {
    Left,
    Right,
    Up,
    Down,
}

pub(crate) fn grid_move(
    focus: Focus,
    plot_idx: usize,
    plot_count: usize,
    grid_cols: usize,
    dir: NavDir,
) -> (Focus, usize) {
    let gc = grid_cols.max(1);
    match focus {
        Focus::Sidebar => match dir {
            NavDir::Right if plot_count > 0 => (Focus::Grid, plot_idx.min(plot_count - 1)),
            _ => (Focus::Sidebar, plot_idx),
        },
        Focus::Grid => {
            if plot_count == 0 {
                return (Focus::Sidebar, 0);
            }
            let idx = plot_idx.min(plot_count - 1);
            match dir {
                NavDir::Left => {
                    if idx % gc == 0 {
                        (Focus::Sidebar, idx)
                    } else {
                        (Focus::Grid, idx - 1)
                    }
                }
                NavDir::Right => (Focus::Grid, (idx + 1).min(plot_count - 1)),
                NavDir::Up => {
                    if idx >= gc {
                        (Focus::Grid, idx - gc)
                    } else {
                        (Focus::Grid, idx)
                    }
                }
                NavDir::Down => {
                    if idx + gc < plot_count {
                        (Focus::Grid, idx + gc)
                    } else {
                        (Focus::Grid, idx)
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum XAxis {
    Step,
    Time,
    Metric(String),
}

impl XAxis {
    fn label(&self) -> &str {
        match self {
            XAxis::Step => "step",
            XAxis::Time => "time (s)",
            XAxis::Metric(m) => m.as_str(),
        }
    }

    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "step" | "steps" => XAxis::Step,
            "time" | "sec" | "secs" | "wall" => XAxis::Time,
            _ => XAxis::Metric(s.trim().to_string()),
        }
    }
}

#[derive(Debug, Clone)]
struct PlotPane {
    y_metric: String,
    x_axis: XAxis,
    title: Option<String>,
}

impl PlotPane {
    fn display_title(&self) -> String {
        if let Some(ref t) = self.title {
            t.clone()
        } else if self.x_axis == XAxis::Step {
            self.y_metric.clone()
        } else {
            format!("{} vs {}", self.y_metric, self.x_axis.label())
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SlashCmd {
    Ls,
    Show(String),
    Plot(Option<String>),
    NewPlot { y: String, x: Option<String> },
    XAxis(String),
    YAxis(String),
    Rename(String),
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
    ExportPlot(String),
    ExportRun { run: String, metric: String, fmt: String },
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
            if rest.is_empty() { Err("usage: /show <run>".into()) } else { Ok(SlashCmd::Show(rest.into())) }
        }
        "plot" => Ok(SlashCmd::Plot(if rest.is_empty() { None } else { Some(rest.into()) })),
        "newplot" => {
            let args: Vec<&str> = rest.split_whitespace().collect();
            if args.is_empty() || args.len() > 2 {
                Err("usage: /newplot <y_metric> [x_axis]".into())
            } else {
                Ok(SlashCmd::NewPlot { y: args[0].into(), x: args.get(1).map(|s| (*s).into()) })
            }
        }
        "xaxis" => {
            if rest.is_empty() { Err("usage: /xaxis <step|time|metric>".into()) } else { Ok(SlashCmd::XAxis(rest.into())) }
        }
        "yaxis" => {
            if rest.is_empty() { Err("usage: /yaxis <metric>".into()) } else { Ok(SlashCmd::YAxis(rest.into())) }
        }
        "rename" => {
            if rest.is_empty() { Err("usage: /rename <title>".into()) } else { Ok(SlashCmd::Rename(rest.into())) }
        }
        "diff" => Ok(SlashCmd::Diff),
        "ema" => {
            let v: f64 = rest.parse().map_err(|_| "usage: /ema <0.0..0.99>".to_string())?;
            if !(0.0..1.0).contains(&v) {
                return Err("ema must be in [0.0, 0.99]".into());
            }
            Ok(SlashCmd::Ema(v))
        }
        "preempted" => Ok(SlashCmd::Preempted),
        "theme" => Ok(SlashCmd::Theme(if rest.is_empty() { None } else { Some(rest.into()) })),
        "config" => Ok(SlashCmd::Config),
        "set" => {
            let mut it = rest.splitn(2, char::is_whitespace);
            let key = it.next().unwrap_or("").trim();
            let val = it.next().unwrap_or("").trim();
            if key.is_empty() || val.is_empty() {
                Err("usage: /set <theme|ema|sync_secs|show_preempted> <val>".into())
            } else {
                Ok(SlashCmd::Set { key: key.to_ascii_lowercase(), val: val.into() })
            }
        }
        "ssh" => {
            if rest.is_empty() { Err("usage: /ssh <user@host:/path>".into()) } else { Ok(SlashCmd::Ssh(rest.into())) }
        }
        "dir" => {
            if rest.is_empty() { Err("usage: /dir <path>".into()) } else { Ok(SlashCmd::Dir(rest.into())) }
        }
        "wandb" => {
            if rest.is_empty() { Err("usage: /wandb <entity/project[/run] | url | dir>".into()) } else { Ok(SlashCmd::Wandb(rest.into())) }
        }
        "swanlab" => {
            if rest.is_empty() { Err("usage: /swanlab <entity/project[/run] | url>".into()) } else { Ok(SlashCmd::Swanlab(rest.into())) }
        }
        "export" => {
            let args: Vec<&str> = rest.split_whitespace().collect();
            match args.as_slice() {
                [fmt] if matches!(fmt.to_ascii_lowercase().as_str(), "tsv" | "svg" | "png") => {
                    Ok(SlashCmd::ExportPlot(fmt.to_ascii_lowercase()))
                }
                [run, metric] => Ok(SlashCmd::ExportRun {
                    run: (*run).into(),
                    metric: (*metric).into(),
                    fmt: "tsv".into(),
                }),
                [run, metric, fmt] => {
                    let f = fmt.to_ascii_lowercase();
                    if f != "tsv" && f != "jsonl" {
                        return Err(format!("unsupported format '{f}' (use tsv or jsonl)"));
                    }
                    Ok(SlashCmd::ExportRun { run: (*run).into(), metric: (*metric).into(), fmt: f })
                }
                _ => Err("usage: /export <tsv|svg|png> or /export <run> <metric> [tsv|jsonl]".into()),
            }
        }
        "ui" => {
            let port = if rest.is_empty() {
                8080
            } else {
                rest.parse::<u16>().map_err(|_| "usage: /ui [port]".to_string())?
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
            .map(|(c, d)| Suggestion { text: (*c).into(), desc: (*d).into() })
            .collect();
    }

    let trailing_space = raw.ends_with(' ');
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let cmd = tokens[0].to_ascii_lowercase();
    let cur_arg = |pos: usize| if trailing_space { "" } else { tokens.get(pos).copied().unwrap_or("") };

    match cmd.as_str() {
        "/plot" | "/yaxis" | "/newplot" => {
            let p = cur_arg(1).to_ascii_lowercase();
            metrics
                .iter()
                .filter(|m| m.to_ascii_lowercase().contains(&p))
                .take(5)
                .map(|m| Suggestion { text: format!("{cmd} {m}"), desc: "metric".into() })
                .collect()
        }
        "/xaxis" => {
            let p = cur_arg(1).to_ascii_lowercase();
            let mut opts: Vec<String> = vec!["step".into(), "time".into()];
            opts.extend(metrics.iter().cloned());
            opts.into_iter()
                .filter(|o| o.to_ascii_lowercase().contains(&p))
                .take(5)
                .map(|o| Suggestion { text: format!("/xaxis {o}"), desc: "x-axis".into() })
                .collect()
        }
        "/show" => {
            let p = cur_arg(1).to_ascii_lowercase();
            runs.iter()
                .filter(|r| r.to_ascii_lowercase().contains(&p))
                .take(5)
                .map(|r| Suggestion { text: format!("/show {r}"), desc: "run".into() })
                .collect()
        }
        "/theme" => {
            let p = cur_arg(1).to_ascii_lowercase();
            themes
                .iter()
                .filter(|t| t.to_ascii_lowercase().contains(&p))
                .take(5)
                .map(|t| Suggestion { text: format!("/theme {t}"), desc: "theme".into() })
                .collect()
        }
        "/set" => {
            let arg_idx = if trailing_space { tokens.len() } else { tokens.len().saturating_sub(1) };
            if arg_idx == 1 {
                let p = cur_arg(1).to_ascii_lowercase();
                CONFIG_KEYS
                    .iter()
                    .filter(|k| k.starts_with(&p))
                    .map(|k| Suggestion { text: format!("/set {k} "), desc: "option".into() })
                    .collect()
            } else if arg_idx == 2 {
                let key = tokens.get(1).copied().unwrap_or("").to_ascii_lowercase();
                let p = cur_arg(2).to_ascii_lowercase();
                if key == "theme" {
                    themes
                        .iter()
                        .filter(|t| t.to_ascii_lowercase().contains(&p))
                        .take(5)
                        .map(|t| Suggestion { text: format!("/set theme {t}"), desc: "theme".into() })
                        .collect()
                } else if key == "show_preempted" {
                    ["true", "false"]
                        .iter()
                        .filter(|v| v.starts_with(&p))
                        .map(|v| Suggestion { text: format!("/set show_preempted {v}"), desc: "bool".into() })
                        .collect()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        }
        "/export" => {
            let arg_idx = if trailing_space { tokens.len() } else { tokens.len().saturating_sub(1) };
            match arg_idx {
                1 => {
                    let p = cur_arg(1).to_ascii_lowercase();
                    let mut out: Vec<Suggestion> = ["tsv", "svg", "png"]
                        .iter()
                        .filter(|f| f.starts_with(&p))
                        .map(|f| Suggestion { text: format!("/export {f}"), desc: "focused plot".into() })
                        .collect();
                    for r in runs.iter().filter(|r| r.to_ascii_lowercase().contains(&p)).take(3) {
                        out.push(Suggestion { text: format!("/export {r} "), desc: "run".into() });
                    }
                    out.truncate(5);
                    out
                }
                2 => {
                    let run = tokens.get(1).copied().unwrap_or("");
                    let p = cur_arg(2).to_ascii_lowercase();
                    metrics
                        .iter()
                        .filter(|m| m.to_ascii_lowercase().contains(&p))
                        .take(5)
                        .map(|m| Suggestion { text: format!("/export {run} {m}"), desc: "metric".into() })
                        .collect()
                }
                3 => {
                    let (run, metric) = (tokens.get(1).copied().unwrap_or(""), tokens.get(2).copied().unwrap_or(""));
                    let p = cur_arg(3).to_ascii_lowercase();
                    ["tsv", "jsonl"]
                        .iter()
                        .filter(|f| f.starts_with(&p))
                        .map(|f| Suggestion { text: format!("/export {run} {metric} {f}"), desc: "format".into() })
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
    bg_hex: String,
    fg_hex: String,
    muted_hex: String,
    border_hex: String,
    palette_hex: Vec<String>,
    fg: (u8, u8, u8),
    muted: (u8, u8, u8),
    border: (u8, u8, u8),
    accent: (u8, u8, u8),
    palette: Vec<(u8, u8, u8)>,
}

impl ThemeColors {
    fn from_theme(t: &Theme) -> Self {
        let palette: Vec<(u8, u8, u8)> = t.palette.iter().filter_map(|h| parse_hex_rgb(h)).collect();
        let palette_hex = if t.palette.is_empty() {
            vec!["#2563eb".into(), "#d95f36".into(), "#0d9488".into(), "#7c3aed".into(), "#ca8a04".into(), "#be185d".into()]
        } else {
            t.palette.clone()
        };
        Self {
            name: t.name.clone(),
            bg_hex: t.bg.clone(),
            fg_hex: t.fg.clone(),
            muted_hex: t.muted.clone(),
            border_hex: t.border.clone(),
            palette_hex,
            fg: parse_hex_rgb(&t.fg).unwrap_or((62, 73, 82)),
            muted: parse_hex_rgb(&t.muted).unwrap_or((100, 112, 122)),
            border: parse_hex_rgb(&t.border).unwrap_or((63, 70, 80)),
            accent: parse_hex_rgb(&t.accent).unwrap_or((37, 99, 235)),
            palette: if palette.is_empty() { PALETTE.to_vec() } else { palette },
        }
    }

    fn series_rgb(&self, idx: usize) -> (u8, u8, u8) {
        self.palette[idx % self.palette.len()]
    }

    fn series_hex(&self, idx: usize) -> &str {
        &self.palette_hex[idx % self.palette_hex.len()]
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
        Self { cols, rows, cells: vec![0; cols * rows], colors: vec![None; cols * rows] }
    }

    fn px_width(&self) -> usize { self.cols * 2 }
    fn px_height(&self) -> usize { self.rows * 4 }

    fn set(&mut self, x: usize, y: usize, color_idx: u8) {
        if x >= self.px_width() || y >= self.px_height() {
            return;
        }
        let bit: u8 = match (x % 2, y % 4) {
            (0, 0) => 0x01, (0, 1) => 0x02, (0, 2) => 0x04, (0, 3) => 0x40,
            (1, 0) => 0x08, (1, 1) => 0x10, (1, 2) => 0x20, (1, 3) => 0x80,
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
            if x == x1 && y == y1 { break; }
            let e2 = 2 * err;
            if e2 >= dy { err += dy; x += sx; }
            if e2 <= dx { err += dx; y += sy; }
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

fn visible_len(s: &str) -> usize {
    let mut len = 0;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for n in chars.by_ref() {
                if n == 'm' { break; }
            }
        } else {
            len += 1;
        }
    }
    len
}

fn pad_styled(s: &str, width: usize) -> String {
    let vis = visible_len(s);
    if vis >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - vis))
    }
}

fn render_box(
    title: &str,
    body: &[String],
    width: usize,
    height: usize,
    border_fn: &dyn Fn(&str) -> String,
    title_fn: &dyn Fn(&str) -> String,
) -> Vec<String> {
    let w = width.max(6);
    let h = height.max(3);
    let inner_w = w - 2;
    let inner_h = h - 2;
    let t = truncate(title, inner_w.saturating_sub(4));
    let t_len = t.chars().count();
    let right_dash = inner_w.saturating_sub(t_len + 3);
    let mut out = Vec::with_capacity(h);
    out.push(format!(
        "{} {} {}",
        border_fn("╭─"),
        title_fn(&t),
        border_fn(&format!("{}╮", "─".repeat(right_dash)))
    ));
    let vbar = border_fn("│");
    for i in 0..inner_h {
        let content = body.get(i).map(String::as_str).unwrap_or("");
        out.push(format!("{vbar}{}{vbar}", pad_styled(content, inner_w)));
    }
    out.push(border_fn(&format!("╰{}╯", "─".repeat(inner_w))));
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub(crate) fn render_plot_svg(
    title: &str,
    x_label: &str,
    series: &[(String, Vec<(f64, f64)>)],
    theme: &Theme,
) -> String {
    let (w, h, ml, mr, mt, mb) = (840.0, 460.0, 68.0, 24.0, 46.0, 64.0);
    let (pw, ph) = (w - ml - mr, h - mt - mb);
    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for (_, pts) in series {
        for &(x, y) in pts {
            if x.is_finite() && y.is_finite() {
                x_min = x_min.min(x); x_max = x_max.max(x);
                y_min = y_min.min(y); y_max = y_max.max(y);
            }
        }
    }
    if !x_min.is_finite() { x_min = 0.0; x_max = 1.0; }
    if !y_min.is_finite() { y_min = 0.0; y_max = 1.0; }
    if (x_max - x_min).abs() < 1e-12 { x_max = x_min + 1.0; }
    if (y_max - y_min).abs() < 1e-12 { let p = (y_min.abs() * 0.1).max(1.0); y_min -= p; y_max += p; }

    let tc = ThemeColors::from_theme(theme);
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n\
         <rect width=\"100%\" height=\"100%\" fill=\"{bg}\"/>\n\
         <text x=\"{ml}\" y=\"28\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"15\" fill=\"{fg}\">{t}</text>\n",
        bg = tc.bg_hex, fg = tc.fg_hex, t = xml_escape(title)
    );
    for i in 0..=4 {
        let frac = i as f64 / 4.0;
        let y = mt + ph * (1.0 - frac);
        let val = y_min + (y_max - y_min) * frac;
        svg.push_str(&format!(
            "<line x1=\"{ml}\" y1=\"{y:.1}\" x2=\"{x2}\" y2=\"{y:.1}\" stroke=\"{bd}\" stroke-width=\"1\"/>\n\
             <text x=\"{lx}\" y=\"{ty:.1}\" text-anchor=\"end\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{mu}\">{lbl}</text>\n",
            x2 = ml + pw, bd = tc.border_hex, lx = ml - 8.0, ty = y + 4.0, mu = tc.muted_hex, lbl = fmt_num(val)
        ));
    }
    svg.push_str(&format!(
        "<line x1=\"{ml}\" y1=\"{mt}\" x2=\"{ml}\" y2=\"{yb}\" stroke=\"{mu}\" stroke-width=\"1\"/>\n\
         <line x1=\"{ml}\" y1=\"{yb}\" x2=\"{xr}\" y2=\"{yb}\" stroke=\"{mu}\" stroke-width=\"1\"/>\n\
         <text x=\"{ml}\" y=\"{xl_y}\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{mu}\">{x0}</text>\n\
         <text x=\"{xr}\" y=\"{xl_y}\" text-anchor=\"end\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{mu}\">{x1} ({xlab})</text>\n",
        yb = mt + ph, xr = ml + pw, mu = tc.muted_hex, xl_y = mt + ph + 18.0,
        x0 = fmt_num(x_min), x1 = fmt_num(x_max), xlab = xml_escape(x_label)
    ));
    let mut lx = ml;
    for (idx, (name, pts)) in series.iter().enumerate() {
        let color = tc.series_hex(idx);
        let coords: Vec<String> = pts
            .iter()
            .filter(|(x, y)| x.is_finite() && y.is_finite())
            .map(|(x, y)| {
                let px = ml + ((x - x_min) / (x_max - x_min)) * pw;
                let py = mt + ph - ((y - y_min) / (y_max - y_min)) * ph;
                format!("{px:.1},{py:.1}")
            })
            .collect();
        if !coords.is_empty() {
            svg.push_str(&format!(
                "<polyline fill=\"none\" stroke=\"{color}\" stroke-width=\"2\" points=\"{}\"/>\n",
                coords.join(" ")
            ));
        }
        let leg_y = h - 16.0;
        svg.push_str(&format!(
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"4\" fill=\"{color}\"/>\n\
             <text x=\"{tx:.1}\" y=\"{ty:.1}\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{fg}\">{n}</text>\n",
            cx = lx + 4.0, cy = leg_y - 4.0, tx = lx + 12.0, ty = leg_y, fg = tc.fg_hex, n = xml_escape(name)
        ));
        lx += (name.len() as f64 * 7.0 + 28.0).min(160.0);
    }
    svg.push_str("</svg>\n");
    svg
}

struct TermGuard {
    saved_stty: String,
}

impl TermGuard {
    #[cfg(unix)]
    fn enter() -> io::Result<Self> {
        let out = Command::new("stty").arg("-g").stdin(Stdio::inherit()).output()?;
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
        let _ = write!(stdout, "\x1b[?1049h\x1b[?2004h\x1b[?25l\x1b[2J\x1b[H");
        let _ = stdout.flush();
        Ok(Self { saved_stty })
    }

    #[cfg(not(unix))]
    fn enter() -> io::Result<Self> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "interactive TUI requires a Unix terminal"))
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = Command::new("stty").arg(&self.saved_stty).stdin(Stdio::inherit()).status();
        }
        let mut stdout = io::stdout();
        let _ = write!(stdout, "\x1b[0m\x1b[?2004l\x1b[?25h\x1b[?1049l");
        let _ = stdout.flush();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Key {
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
    Paste(String),
}

#[derive(Default)]
pub(crate) struct InputParser {
    in_paste: bool,
    paste_buf: String,
}

impl InputParser {
    pub(crate) fn parse_bytes(&mut self, bytes: &[u8]) -> Vec<Key> {
        const PASTE_START: &[u8] = b"\x1b[200~";
        const PASTE_END: &[u8] = b"\x1b[201~";
        let mut keys = Vec::new();
        let mut i = 0;

        while i < bytes.len() {
            if self.in_paste {
                if let Some(rel) = bytes[i..].windows(PASTE_END.len()).position(|w| w == PASTE_END) {
                    self.paste_buf
                        .push_str(&String::from_utf8_lossy(&bytes[i..i + rel]));
                    self.in_paste = false;
                    let cleaned = sanitize_paste(&std::mem::take(&mut self.paste_buf));
                    if !cleaned.is_empty() {
                        keys.push(Key::Paste(cleaned));
                    }
                    i += rel + PASTE_END.len();
                } else {
                    self.paste_buf
                        .push_str(&String::from_utf8_lossy(&bytes[i..]));
                    break;
                }
                continue;
            }

            if bytes[i..].starts_with(PASTE_START) {
                self.in_paste = true;
                self.paste_buf.clear();
                i += PASTE_START.len();
                continue;
            }

            match bytes[i] {
                3 => {
                    keys.push(Key::CtrlC);
                    i += 1;
                }
                13 | 10 => {
                    keys.push(Key::Enter);
                    i += 1;
                }
                9 => {
                    keys.push(Key::Tab);
                    i += 1;
                }
                127 | 8 => {
                    keys.push(Key::Backspace);
                    i += 1;
                }
                27 => {
                    if i + 2 < bytes.len() && bytes[i + 1] == b'[' {
                        match bytes[i + 2] {
                            b'A' => { keys.push(Key::Up); i += 3; }
                            b'B' => { keys.push(Key::Down); i += 3; }
                            b'C' => { keys.push(Key::Right); i += 3; }
                            b'D' => { keys.push(Key::Left); i += 3; }
                            _ => {
                                // Skip unknown CSI sequence cleanly
                                i += 2;
                                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                                    i += 1;
                                }
                                if i < bytes.len() { i += 1; }
                            }
                        }
                    } else {
                        keys.push(Key::Esc);
                        i += 1;
                    }
                }
                b if b >= 32 => {
                    let s = std::str::from_utf8(&bytes[i..]);
                    match s {
                        Ok(valid) => {
                            if let Some(ch) = valid.chars().next() {
                                keys.push(Key::Char(ch));
                                i += ch.len_utf8();
                            } else {
                                i += 1;
                            }
                        }
                        Err(e) => {
                            let valid_up_to = e.valid_up_to();
                            if valid_up_to > 0 {
                                if let Ok(valid) = std::str::from_utf8(&bytes[i..i + valid_up_to]) {
                                    for ch in valid.chars() {
                                        keys.push(Key::Char(ch));
                                    }
                                }
                                i += valid_up_to;
                            } else {
                                i += e.error_len().unwrap_or(1);
                            }
                        }
                    }
                }
                _ => i += 1,
            }
        }
        keys
    }
}

fn sanitize_paste(raw: &str) -> String {
    raw.replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string()
}

fn read_keys(parser: &mut InputParser) -> Vec<Key> {
    let mut buf = [0u8; 4096];
    let n = match io::stdin().read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return Vec::new(),
    };
    parser.parse_bytes(&buf[..n])
}

#[derive(Clone)]
enum Mode {
    Workspace,
    Fullscreen(usize),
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
    raw_theme: Theme,
    theme: ThemeColors,
    runs: Vec<RunInfo>,
    selected: BTreeSet<String>,
    focused_run: Option<String>,
    run_cursor: usize,
    plots: Vec<PlotPane>,
    plot_idx: usize,
    focus: Focus,
    mode: Mode,
    ema: f64,
    show_preempted: bool,
    cmd_mode: bool,
    cmd_buf: String,
    ac_idx: usize,
    help_open: bool,
    toast: Option<(String, bool, Instant)>,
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
    needs_clear: bool,
    last_frame: String,
}

impl App {
    fn new(source: SourceManager, key: Option<MasterKey>, config: UserConfig) -> Self {
        let (cols, rows) = term_size();
        let encrypted = key.is_some();
        let raw_theme = get_theme(&config.theme);
        let theme = ThemeColors::from_theme(&raw_theme);
        let ema = config.ema.clamp(0.0, 0.99);
        let show_preempted = config.show_preempted;
        let mut app = Self {
            source,
            key,
            encrypted,
            style: Style::new(false),
            config,
            raw_theme,
            theme,
            runs: Vec::new(),
            selected: BTreeSet::new(),
            focused_run: None,
            run_cursor: 0,
            plots: Vec::new(),
            plot_idx: 0,
            focus: Focus::Sidebar,
            mode: Mode::Workspace,
            ema,
            show_preempted,
            cmd_mode: false,
            cmd_buf: String::new(),
            ac_idx: 0,
            help_open: false,
            toast: None,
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
            needs_clear: true,
            last_frame: String::new(),
        };
        app.trigger_refresh();
        app
    }

    fn set_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.toast = Some((msg.into(), is_err, Instant::now()));
    }

    fn sync_plots(&mut self) {
        let metrics = self.all_metrics();
        for m in metrics {
            if !self.plots.iter().any(|p| p.y_metric == m) {
                self.plots.push(PlotPane { y_metric: m, x_axis: XAxis::Step, title: None });
            }
        }
        if self.plot_idx >= self.plots.len() {
            self.plot_idx = self.plots.len().saturating_sub(1);
        }
    }

    fn trigger_refresh(&mut self) {
        if self.refreshing.swap(true, Ordering::SeqCst) { return; }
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
            self.set_toast("A pull is already in progress", true);
            return;
        }
        let snap = self.source.status();
        let out_dir = snap.cache_dir.unwrap_or_else(|| PathBuf::from(&snap.dir));
        let key = self.key.clone();
        let store = self.source.store();
        let (tx, rx) = mpsc::channel();
        self.pulling_label = Some(format!("Pulling from {provider}..."));
        self.pull_rx = Some(rx);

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
                store.lock().ok().map(|mut s| { let _ = s.refresh(); s.list_runs() })
            } else {
                None
            };
            let _ = tx.send(PullResult { provider, focus_single, outcome, runs });
        });
    }

    fn poll_background(&mut self) {
        if let Some((_, _, t)) = self.toast {
            if t.elapsed() >= Duration::from_secs(3) {
                self.toast = None;
            }
        }
        if let Some(rx) = &self.refresh_rx {
            if let Ok(runs) = rx.try_recv() {
                self.runs = runs;
                if self.run_cursor >= self.runs.len() {
                    self.run_cursor = self.runs.len().saturating_sub(1);
                }
                self.sync_plots();
                self.refresh_rx = None;
            }
        }
        if let Some(rx) = &self.pull_rx {
            if let Ok(res) = rx.try_recv() {
                self.pull_rx = None;
                self.pulling_label = None;
                if let Some(runs) = res.runs {
                    self.runs = runs;
                    if self.run_cursor >= self.runs.len() {
                        self.run_cursor = self.runs.len().saturating_sub(1);
                    }
                    self.sync_plots();
                }
                match res.outcome {
                    Ok(ids) => {
                        let n = ids.len();
                        if (res.focus_single || n == 1) && !ids.is_empty() {
                            if let Ok(r) = resolve_run(&self.runs, &ids[0]) {
                                self.focused_run = Some(r.run_dir.clone());
                            }
                        }
                        self.set_toast(format!("✓ Loaded {n} run(s) from {}", res.provider), false);
                    }
                    Err(e) => self.set_toast(format!("{} error: {e}", res.provider), true),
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
            for m in &r.metrics { set.insert(m.clone()); }
        }
        set.into_iter().collect()
    }

    fn run_names(&self) -> Vec<String> { self.runs.iter().map(|r| r.id.clone()).collect() }
    fn theme_names(&self) -> Vec<String> { load_all_themes().into_iter().map(|t| t.name).collect() }

    fn active_runs(&self, max: usize) -> Vec<&RunInfo> {
        if let Some(ref rd) = self.focused_run {
            if let Some(r) = self.runs.iter().find(|r| &r.run_dir == rd) {
                return vec![r];
            }
        }
        let checked: Vec<&RunInfo> = self
            .runs
            .iter()
            .filter(|r| self.selected.contains(&r.run_dir))
            .take(max)
            .collect();
        if !checked.is_empty() { checked } else { self.runs.iter().take(max).collect() }
    }

    fn current_suggestions(&self) -> Vec<Suggestion> {
        if !self.cmd_mode { return Vec::new(); }
        autocomplete(&self.cmd_buf, &self.run_names(), &self.all_metrics(), &self.theme_names())
    }

    fn collect_pane_series(&self, pane: &PlotPane, max_points: usize) -> Vec<(String, Vec<(f64, f64)>)> {
        let cap = self.theme.palette.len().max(6);
        let mut runs: Vec<&RunInfo> = self
            .active_runs(cap)
            .into_iter()
            .filter(|r| r.metrics.iter().any(|m| m == &pane.y_metric))
            .collect();
        if runs.is_empty() {
            runs = self.runs.iter().filter(|r| r.metrics.iter().any(|m| m == &pane.y_metric)).take(cap).collect();
        }
        if runs.is_empty() { return Vec::new(); }
        let run_dirs: Vec<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
        let store_arc = self.source.store();
        let Ok(store) = store_arc.lock() else { return Vec::new() };
        let y_map = store.query_series(&run_dirs, &pane.y_metric, max_points, self.ema, self.show_preempted);
        let x_map = match &pane.x_axis {
            XAxis::Metric(xm) => Some(store.query_series(&run_dirs, xm, 0, self.ema, self.show_preempted)),
            _ => None,
        };

        let mut out = Vec::new();
        for r in runs {
            let y_pts = y_map.get(&r.run_dir).map(Vec::as_slice).unwrap_or(&[]);
            let pairs: Vec<(f64, f64)> = match &pane.x_axis {
                XAxis::Step => y_pts.iter().filter(|p| p.value.is_finite()).map(|p| (p.step as f64, p.value)).collect(),
                XAxis::Time => {
                    let t0 = y_pts.first().map(|p| p.wall_ms).unwrap_or(0);
                    y_pts
                        .iter()
                        .filter(|p| p.value.is_finite())
                        .map(|p| (p.wall_ms.saturating_sub(t0) as f64 / 1000.0, p.value))
                        .collect()
                }
                XAxis::Metric(_) => {
                    let x_pts = x_map.as_ref().and_then(|m| m.get(&r.run_dir)).map(Vec::as_slice).unwrap_or(&[]);
                    let by_step: BTreeMap<u64, f64> = x_pts
                        .iter()
                        .filter(|p| p.value.is_finite())
                        .map(|p| (p.step, p.value))
                        .collect();
                    let mut joined: Vec<(f64, f64)> = y_pts
                        .iter()
                        .filter(|p| p.value.is_finite())
                        .filter_map(|p| by_step.get(&p.step).map(|&xv| (xv, p.value)))
                        .collect();
                    joined.sort_by(|a, b| a.0.total_cmp(&b.0));
                    joined
                }
            };
            if !pairs.is_empty() {
                out.push((r.id.clone(), pairs));
            }
        }
        out
    }

    fn export_focused_plot(&mut self, fmt: &str) {
        let Some(pane) = self.plots.get(self.plot_idx).cloned() else {
            self.set_toast("No plot pane focused", true);
            return;
        };
        let series = self.collect_pane_series(&pane, 0);
        if series.is_empty() {
            self.set_toast("No points to export", true);
            return;
        }
        let base = sanitize_filename(&pane.display_title());
        match fmt {
            "tsv" => {
                let path = format!("./{base}.tsv");
                let res = (|| -> io::Result<()> {
                    let mut f = File::create(&path)?;
                    writeln!(f, "run\t{}\t{}", pane.x_axis.label(), pane.y_metric)?;
                    for (run_id, pts) in &series {
                        for (x, y) in pts {
                            writeln!(f, "{run_id}\t{x}\t{y}")?;
                        }
                    }
                    Ok(())
                })();
                match res {
                    Ok(()) => self.set_toast(format!("✓ Saved {path}"), false),
                    Err(e) => self.set_toast(format!("export failed: {e}"), true),
                }
            }
            "svg" | "png" => {
                let svg_path = format!("./{base}.svg");
                let svg = render_plot_svg(&pane.display_title(), pane.x_axis.label(), &series, &self.raw_theme);
                if let Err(e) = fs::write(&svg_path, &svg) {
                    self.set_toast(format!("export failed: {e}"), true);
                    return;
                }
                if fmt == "svg" {
                    self.set_toast(format!("✓ Saved {svg_path}"), false);
                    return;
                }
                let png_path = format!("./{base}.png");
                let converted = Command::new("rsvg-convert")
                    .args(["-o", &png_path, &svg_path])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
                    || Command::new("sips")
                        .args(["-s", "format", "png", &svg_path, "--out", &png_path])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                if converted && Path::new(&png_path).metadata().map(|m| m.len() > 0).unwrap_or(false) {
                    let _ = fs::remove_file(&svg_path);
                    self.set_toast(format!("✓ Saved {png_path}"), false);
                } else {
                    self.set_toast(format!("✓ Saved {svg_path} (PNG tool unavailable)"), false);
                }
            }
            _ => self.set_toast(format!("unknown export format '{fmt}'"), true),
        }
    }

    fn apply_theme_by_name(&mut self, name: &str) -> Result<String, String> {
        let found = load_all_themes()
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("unknown theme '{name}' (run /theme to list)"))?;
        self.theme = ThemeColors::from_theme(&found);
        self.raw_theme = found.clone();
        self.config.theme = found.name.clone();
        let note = if save_config(&self.config).is_ok() { "saved" } else { "session" };
        Ok(format!("✓ Theme → {} ({note})", found.name))
    }

    fn execute_slash(&mut self, input: &str) -> bool {
        match parse_slash_command(input) {
            Ok(SlashCmd::Ls) => {
                self.mode = Mode::Workspace;
                self.focus = Focus::Sidebar;
            }
            Ok(SlashCmd::Show(q)) => match resolve_run(&self.runs, &q) {
                Ok(r) => {
                    let mut rows = vec![
                        format!(
                            "  {}  {}  a{}  {}",
                            self.bold(&format!("{}/{}", r.project, r.id)),
                            self.style.status(&r.status),
                            r.attempts.max(1),
                            self.muted(&fmt_age(r.updated_ms))
                        ),
                        String::new(),
                    ];
                    let mut cfg = BTreeMap::new();
                    flatten_json(&r.config, "", &mut cfg);
                    if !cfg.is_empty() {
                        rows.push(format!("  {}", self.muted("CONFIG")));
                        for (k, v) in cfg.iter().take(8) {
                            rows.push(format!("    {} {}", self.muted(&format!("{:<20}", truncate(k, 20))), v));
                        }
                        rows.push(String::new());
                    }
                    rows.push(format!(
                        "  {} {} {} {}  {}",
                        self.muted(&format!("{:<22}", "METRIC")),
                        self.muted(&format!("{:>9}", "MIN")),
                        self.muted(&format!("{:>9}", "LAST")),
                        self.muted(&format!("{:>9}", "MAX")),
                        self.muted("TREND"),
                    ));
                    if let Ok(store) = self.source.store().lock() {
                        for (i, m) in r.metrics.iter().enumerate() {
                            let map = store.query_series(std::slice::from_ref(&r.run_dir), m, 256, self.ema, self.show_preempted);
                            let pts = map.get(&r.run_dir).map(Vec::as_slice).unwrap_or(&[]);
                            let vals: Vec<f64> = pts.iter().map(|p| p.value).filter(|v| v.is_finite()).collect();
                            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
                            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                            let last = vals.last().copied().unwrap_or(f64::NAN);
                            rows.push(format!(
                                "  {:<22} {:>9} {:>9} {:>9}  {}",
                                truncate(m, 22), fmt_num(min), fmt_num(last), fmt_num(max),
                                self.series(i, &sparkline(&vals, 16))
                            ));
                        }
                    }
                    self.mode = Mode::Info { title: format!("Run {}/{}", r.project, r.id), lines: rows };
                }
                Err(e) => self.set_toast(e, true),
            },
            Ok(SlashCmd::Plot(metric)) => {
                if let Some(m) = metric {
                    if let Some(idx) = self.plots.iter().position(|p| p.y_metric == m) {
                        self.plot_idx = idx;
                    } else {
                        self.plots.push(PlotPane { y_metric: m, x_axis: XAxis::Step, title: None });
                        self.plot_idx = self.plots.len() - 1;
                    }
                }
                if !self.plots.is_empty() {
                    self.focus = Focus::Grid;
                    self.mode = Mode::Fullscreen(self.plot_idx);
                } else {
                    self.set_toast("No metrics available to plot", true);
                }
            }
            Ok(SlashCmd::NewPlot { y, x }) => {
                let x_axis = x.as_deref().map(XAxis::parse).unwrap_or(XAxis::Step);
                self.plots.push(PlotPane { y_metric: y.clone(), x_axis, title: None });
                self.plot_idx = self.plots.len() - 1;
                self.focus = Focus::Grid;
                self.mode = Mode::Workspace;
                self.set_toast(format!("✓ Added plot {y}"), false);
            }
            Ok(SlashCmd::XAxis(spec)) => {
                if let Some(p) = self.plots.get_mut(self.plot_idx) {
                    p.x_axis = XAxis::parse(&spec);
                    let lbl = p.x_axis.label().to_string();
                    self.set_toast(format!("✓ X-axis → {lbl}"), false);
                }
            }
            Ok(SlashCmd::YAxis(metric)) => {
                if let Some(p) = self.plots.get_mut(self.plot_idx) {
                    p.y_metric = metric.clone();
                    self.set_toast(format!("✓ Y-axis → {metric}"), false);
                }
            }
            Ok(SlashCmd::Rename(title)) => {
                if let Some(p) = self.plots.get_mut(self.plot_idx) {
                    p.title = Some(title.clone());
                    self.set_toast(format!("✓ Renamed → {title}"), false);
                }
            }
            Ok(SlashCmd::Diff) => {
                if self.runs.len() < 2 {
                    self.set_toast("Need at least 2 runs to diff", true);
                } else {
                    self.mode = Mode::Diff { scroll: 0 };
                }
            }
            Ok(SlashCmd::Ema(v)) => {
                self.ema = v;
                self.set_toast(format!("✓ EMA → {v:.2}"), false);
            }
            Ok(SlashCmd::Preempted) => {
                self.show_preempted = !self.show_preempted;
                self.set_toast(
                    format!("Preempted tails: {}", if self.show_preempted { "shown" } else { "masked" }),
                    false,
                );
            }
            Ok(SlashCmd::Theme(None)) => {
                let themes = load_all_themes();
                let mut rows = Vec::new();
                for t in &themes {
                    let active = if t.name.eq_ignore_ascii_case(&self.theme.name) { self.accent("▸") } else { " ".into() };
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
                rows.push(format!("  {} {}", self.muted("Custom themes dir:"), themes_dir().display()));
                self.mode = Mode::Info { title: format!("Themes ({})", themes.len()), lines: rows };
            }
            Ok(SlashCmd::Theme(Some(name))) => match self.apply_theme_by_name(&name) {
                Ok(msg) => self.set_toast(msg, false),
                Err(e) => self.set_toast(e, true),
            },
            Ok(SlashCmd::Config) => {
                let rows = vec![
                    format!("  {} {}", self.muted(&format!("{:<18}", "theme")), self.bold(&self.config.theme)),
                    format!("  {} {:.2}", self.muted(&format!("{:<18}", "ema")), self.config.ema),
                    format!("  {} {}s", self.muted(&format!("{:<18}", "sync_secs")), self.config.sync_secs),
                    format!("  {} {}", self.muted(&format!("{:<18}", "show_preempted")), self.config.show_preempted),
                    String::new(),
                    format!("  {} {}", self.muted(&format!("{:<18}", "themes_dir")), themes_dir().display()),
                ];
                self.mode = Mode::Info { title: "Persisted Configuration".into(), lines: rows };
            }
            Ok(SlashCmd::Set { key, val }) => match key.as_str() {
                "theme" => match self.apply_theme_by_name(&val) {
                    Ok(msg) => self.set_toast(msg, false),
                    Err(e) => self.set_toast(e, true),
                },
                "ema" => match val.parse::<f64>() {
                    Ok(v) if (0.0..1.0).contains(&v) => {
                        self.ema = v;
                        self.config.ema = v;
                        let _ = save_config(&self.config);
                        self.set_toast(format!("✓ Saved ema={v:.2}"), false);
                    }
                    _ => self.set_toast("ema must be in [0.0, 0.99]", true),
                },
                "sync_secs" => match val.parse::<u64>() {
                    Ok(s) if s >= 1 => {
                        self.config.sync_secs = s;
                        let snap = self.source.status();
                        let _ = self.source.switch(snap.ssh, snap.dir, s);
                        let _ = save_config(&self.config);
                        self.set_toast(format!("✓ Saved sync_secs={s}"), false);
                    }
                    _ => self.set_toast("sync_secs must be >= 1", true),
                },
                "show_preempted" => match val.to_ascii_lowercase().as_str() {
                    "true" | "1" | "on" | "yes" => {
                        self.show_preempted = true;
                        self.config.show_preempted = true;
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved show_preempted=true", false);
                    }
                    "false" | "0" | "off" | "no" => {
                        self.show_preempted = false;
                        self.config.show_preempted = false;
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved show_preempted=false", false);
                    }
                    _ => self.set_toast("show_preempted expects true or false", true),
                },
                other => self.set_toast(format!("unknown option '{other}'"), true),
            },
            Ok(SlashCmd::Ssh(spec)) => {
                let (fallback, secs) = (self.source.dir.clone(), self.source.sync_secs);
                match self.source.switch(spec.clone(), fallback, secs) {
                    Ok(_) => {
                        self.runs.clear(); self.selected.clear(); self.plots.clear();
                        self.focused_run = None; self.mode = Mode::Workspace;
                        self.spinner_hold = 6; self.trigger_refresh();
                        self.set_toast(format!("Syncing ssh {spec}"), false);
                    }
                    Err(e) => self.set_toast(format!("ssh error: {e}"), true),
                }
            }
            Ok(SlashCmd::Dir(path)) => {
                let secs = self.source.sync_secs;
                match self.source.switch(String::new(), path.clone(), secs) {
                    Ok(_) => {
                        self.runs.clear(); self.selected.clear(); self.plots.clear();
                        self.focused_run = None; self.mode = Mode::Workspace;
                        self.spinner_hold = 3; self.trigger_refresh();
                        self.set_toast(format!("✓ Dir → {path}"), false);
                    }
                    Err(e) => self.set_toast(format!("dir error: {e}"), true),
                }
            }
            Ok(SlashCmd::Wandb(spec)) => self.start_pull("wandb", spec),
            Ok(SlashCmd::Swanlab(spec)) => self.start_pull("swanlab", spec),
            Ok(SlashCmd::ExportPlot(fmt)) => self.export_focused_plot(&fmt),
            Ok(SlashCmd::ExportRun { run, metric, fmt }) => match resolve_run(&self.runs, &run) {
                Ok(r) => {
                    let pts: Vec<Point> = self
                        .source
                        .store()
                        .lock()
                        .ok()
                        .and_then(|s| {
                            s.query_series(std::slice::from_ref(&r.run_dir), &metric, 0, 0.0, self.show_preempted)
                                .remove(&r.run_dir)
                        })
                        .unwrap_or_default();
                    let fname = format!("./{}_{}.{fmt}", sanitize_filename(&r.id), sanitize_filename(&metric));
                    match write_export(&fname, &fmt, &pts) {
                        Ok(()) => self.set_toast(format!("✓ Saved {fname} ({} pts)", pts.len()), false),
                        Err(e) => self.set_toast(format!("export failed: {e}"), true),
                    }
                }
                Err(e) => self.set_toast(e, true),
            },
            Ok(SlashCmd::Ui(port)) => {
                if let Some(ref url) = self.ui_url {
                    self.set_toast(format!("Web UI live at {url}"), false);
                } else {
                    let snap = self.source.status();
                    let mut args = vec!["--port".into(), port.to_string(), "--dir".into(), snap.dir, "--sync-secs".into(), snap.sync_secs.to_string()];
                    if snap.mode == "ssh" && !snap.ssh.is_empty() {
                        args.push("--ssh".into()); args.push(snap.ssh);
                    }
                    thread::spawn(move || { let _ = run_server_args(&args); });
                    let url = format!("http://127.0.0.1:{port}");
                    self.ui_url = Some(url.clone());
                    self.set_toast(format!("✓ Web UI live at {url}"), false);
                }
            }
            Ok(SlashCmd::Refresh) => {
                self.spinner_hold = 4;
                self.trigger_refresh();
                self.set_toast("Refreshing...", false);
            }
            Ok(SlashCmd::Help) => self.help_open = !self.help_open,
            Ok(SlashCmd::Quit) => return true,
            Err(e) => self.set_toast(e, true),
        }
        false
    }

    fn cycle_ema(&mut self) {
        self.ema = match (self.ema * 100.0).round() as i32 {
            0..=15 => 0.30,
            16..=45 => 0.60,
            46..=75 => 0.85,
            _ => 0.0,
        };
        self.set_toast(format!("✓ EMA → {:.2}", self.ema), false);
    }

    fn cycle_xaxis(&mut self) {
        let metrics = self.all_metrics();
        if let Some(p) = self.plots.get_mut(self.plot_idx) {
            p.x_axis = match &p.x_axis {
                XAxis::Step => XAxis::Time,
                XAxis::Time => metrics
                    .iter()
                    .find(|m| *m != &p.y_metric)
                    .map(|m| XAxis::Metric(m.clone()))
                    .unwrap_or(XAxis::Step),
                XAxis::Metric(cur) => {
                    let pos = metrics.iter().position(|m| m == cur).unwrap_or(0);
                    metrics
                        .iter()
                        .skip(pos + 1)
                        .find(|m| *m != &p.y_metric)
                        .map(|m| XAxis::Metric(m.clone()))
                        .unwrap_or(XAxis::Step)
                }
            };
            let lbl = p.x_axis.label().to_string();
            self.set_toast(format!("✓ X-axis → {lbl}"), false);
        }
    }

    fn cycle_yaxis(&mut self) {
        let metrics = self.all_metrics();
        if metrics.is_empty() { return; }
        if let Some(p) = self.plots.get_mut(self.plot_idx) {
            let pos = metrics.iter().position(|m| m == &p.y_metric).unwrap_or(0);
            p.y_metric = metrics[(pos + 1) % metrics.len()].clone();
            p.title = None;
            let m = p.y_metric.clone();
            self.set_toast(format!("✓ Y-axis → {m}"), false);
        }
    }

    fn handle_key(&mut self, key: Key) -> bool {
        if key == Key::CtrlC { return true; }
        if let Key::Paste(text) = key {
            if !text.is_empty() {
                self.help_open = false;
                if !self.cmd_mode {
                    self.cmd_mode = true;
                    self.cmd_buf.clear();
                }
                self.cmd_buf.push_str(&text);
                self.ac_idx = 0;
            }
            return false;
        }
        if self.help_open {
            if matches!(key, Key::Esc | Key::Enter | Key::Char('?') | Key::Char('q')) {
                self.help_open = false;
            }
            return false;
        }
        if self.cmd_mode {
            match key {
                Key::Esc => { self.cmd_mode = false; self.cmd_buf.clear(); self.ac_idx = 0; }
                Key::Enter => {
                    let cmd = std::mem::take(&mut self.cmd_buf);
                    self.cmd_mode = false; self.ac_idx = 0;
                    return self.execute_slash(&cmd);
                }
                Key::Tab => {
                    let sugs = self.current_suggestions();
                    if let Some(s) = sugs.get(self.ac_idx).or_else(|| sugs.first()) {
                        self.cmd_buf = s.text.clone();
                        if !self.cmd_buf.contains(' ')
                            && matches!(
                                self.cmd_buf.as_str(),
                                "/show" | "/plot" | "/newplot" | "/xaxis" | "/yaxis" | "/rename"
                                    | "/ema" | "/theme" | "/set" | "/ssh" | "/dir"
                                    | "/wandb" | "/swanlab" | "/export" | "/ui"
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
                    if len > 0 { self.ac_idx = (self.ac_idx + 1).min(len - 1); }
                }
                Key::Backspace => {
                    self.cmd_buf.pop();
                    self.ac_idx = 0;
                    if self.cmd_buf.is_empty() { self.cmd_mode = false; }
                }
                Key::Char(c) => { self.cmd_buf.push(c); self.ac_idx = 0; }
                _ => {}
            }
            return false;
        }

        match key {
            Key::Char('/') => { self.cmd_mode = true; self.cmd_buf = "/".into(); self.ac_idx = 0; return false; }
            Key::Char('?') => { self.help_open = true; return false; }
            Key::Char('q') => return true,
            Key::Char('r') => { self.spinner_hold = 4; self.trigger_refresh(); return false; }
            _ => {}
        }

        let layout = Layout::compute(self.cols, self.rows, 0);
        match self.mode.clone() {
            Mode::Workspace => match self.focus {
                Focus::Sidebar => match key {
                    Key::Up | Key::Char('k') => self.run_cursor = self.run_cursor.saturating_sub(1),
                    Key::Down | Key::Char('j') => {
                        if !self.runs.is_empty() { self.run_cursor = (self.run_cursor + 1).min(self.runs.len() - 1); }
                    }
                    Key::Right | Key::Char('l') => {
                        let (nf, ni) = grid_move(Focus::Sidebar, self.plot_idx, self.plots.len(), layout.grid_cols, NavDir::Right);
                        self.focus = nf; self.plot_idx = ni;
                    }
                    Key::Char(' ') => {
                        if let Some(r) = self.runs.get(self.run_cursor) {
                            if !self.selected.remove(&r.run_dir) { self.selected.insert(r.run_dir.clone()); }
                        }
                    }
                    Key::Enter => {
                        if let Some(r) = self.runs.get(self.run_cursor) {
                            if self.focused_run.as_deref() == Some(&r.run_dir) {
                                self.focused_run = None;
                                self.set_toast("Unfocused run (showing all)", false);
                            } else {
                                self.focused_run = Some(r.run_dir.clone());
                                self.set_toast(format!("Focused {}", r.id), false);
                            }
                        }
                    }
                    Key::Esc => {
                        if self.focused_run.take().is_some() {
                            self.set_toast("Unfocused run", false);
                        }
                    }
                    Key::Char('d') if self.runs.len() >= 2 => self.mode = Mode::Diff { scroll: 0 },
                    Key::Char('e') => self.cycle_ema(),
                    _ => {}
                },
                Focus::Grid => match key {
                    Key::Left | Key::Char('h') => {
                        let (nf, ni) = grid_move(Focus::Grid, self.plot_idx, self.plots.len(), layout.grid_cols, NavDir::Left);
                        self.focus = nf; self.plot_idx = ni;
                    }
                    Key::Right | Key::Char('l') => {
                        let (nf, ni) = grid_move(Focus::Grid, self.plot_idx, self.plots.len(), layout.grid_cols, NavDir::Right);
                        self.focus = nf; self.plot_idx = ni;
                    }
                    Key::Up | Key::Char('k') => {
                        let (nf, ni) = grid_move(Focus::Grid, self.plot_idx, self.plots.len(), layout.grid_cols, NavDir::Up);
                        self.focus = nf; self.plot_idx = ni;
                    }
                    Key::Down | Key::Char('j') => {
                        let (nf, ni) = grid_move(Focus::Grid, self.plot_idx, self.plots.len(), layout.grid_cols, NavDir::Down);
                        self.focus = nf; self.plot_idx = ni;
                    }
                    Key::Enter if !self.plots.is_empty() => self.mode = Mode::Fullscreen(self.plot_idx),
                    Key::Esc => self.focus = Focus::Sidebar,
                    Key::Char('e') => self.cycle_ema(),
                    Key::Char('x') => self.cycle_xaxis(),
                    Key::Char('y') => self.cycle_yaxis(),
                    Key::Char('n') => { self.cmd_mode = true; self.cmd_buf = "/rename ".into(); self.ac_idx = 0; }
                    Key::Char('t') => self.export_focused_plot("tsv"),
                    Key::Char('g') => self.export_focused_plot("png"),
                    Key::Char('d') if self.runs.len() >= 2 => self.mode = Mode::Diff { scroll: 0 },
                    _ => {}
                },
            },
            Mode::Fullscreen(idx) => {
                self.plot_idx = idx.min(self.plots.len().saturating_sub(1));
                match key {
                    Key::Esc | Key::Backspace | Key::Enter => self.mode = Mode::Workspace,
                    Key::Left | Key::Char('h') if !self.plots.is_empty() => {
                        self.plot_idx = if self.plot_idx == 0 { self.plots.len() - 1 } else { self.plot_idx - 1 };
                        self.mode = Mode::Fullscreen(self.plot_idx);
                    }
                    Key::Right | Key::Char('l') if !self.plots.is_empty() => {
                        self.plot_idx = (self.plot_idx + 1) % self.plots.len();
                        self.mode = Mode::Fullscreen(self.plot_idx);
                    }
                    Key::Char('e') => self.cycle_ema(),
                    Key::Char('[') => self.ema = ((self.ema - 0.1).max(0.0) * 100.0).round() / 100.0,
                    Key::Char(']') => self.ema = ((self.ema + 0.1).min(0.95) * 100.0).round() / 100.0,
                    Key::Char('x') => self.cycle_xaxis(),
                    Key::Char('y') => self.cycle_yaxis(),
                    Key::Char('n') => { self.cmd_mode = true; self.cmd_buf = "/rename ".into(); self.ac_idx = 0; }
                    Key::Char('t') => self.export_focused_plot("tsv"),
                    Key::Char('g') => self.export_focused_plot("png"),
                    Key::Char('p') => self.show_preempted = !self.show_preempted,
                    _ => {}
                }
            }
            Mode::Diff { scroll } => match key {
                Key::Esc | Key::Backspace => self.mode = Mode::Workspace,
                Key::Up | Key::Char('k') => self.mode = Mode::Diff { scroll: scroll.saturating_sub(1) },
                Key::Down | Key::Char('j') => self.mode = Mode::Diff { scroll: scroll + 1 },
                _ => {}
            },
            Mode::Info { .. } => {
                if matches!(key, Key::Esc | Key::Backspace | Key::Enter) {
                    self.mode = Mode::Workspace;
                }
            }
        }
        false
    }

    fn accent(&self, s: &str) -> String { let (r, g, b) = self.theme.accent; self.style.rgb(r, g, b, s) }
    fn muted(&self, s: &str) -> String { let (r, g, b) = self.theme.muted; self.style.rgb(r, g, b, s) }
    fn border(&self, s: &str) -> String { let (r, g, b) = self.theme.border; self.style.rgb(r, g, b, s) }
    fn fg(&self, s: &str) -> String { let (r, g, b) = self.theme.fg; self.style.rgb(r, g, b, s) }
    fn series(&self, idx: usize, s: &str) -> String { let (r, g, b) = self.theme.series_rgb(idx); self.style.rgb(r, g, b, s) }
    fn bold(&self, s: &str) -> String { if self.style.color { format!("\x1b[1m{s}\x1b[0m") } else { s.into() } }

    fn render(&mut self) -> io::Result<()> {
        let (w, h) = (self.cols, self.rows);
        let snap = self.source.status();
        let is_busy = self.refreshing.load(Ordering::Relaxed)
            || snap.syncing
            || self.spinner_hold > 0
            || self.pulling_label.is_some();
        let sugs = self.current_suggestions();
        let layout = Layout::compute(w, h, sugs.len());
        let mut lines: Vec<String> = Vec::with_capacity(h);

        let emblem = self.accent("╲⣀");
        let src = if snap.mode == "ssh" {
            format!("ssh {}", truncate(&snap.ssh, 32))
        } else {
            format!("local {}", truncate(&snap.dir, 32))
        };
        let enc_tag = if self.encrypted {
            format!("  {}", self.muted("XChaCha20"))
        } else {
            String::new()
        };
        let left_hdr = format!(
            " {emblem} {}  {}{enc_tag}",
            self.bold(&self.fg("tinytrack")),
            self.muted(&src),
        );
        let right_hdr = if is_busy {
            let sp = SPINNER[self.tick % SPINNER.len()];
            let lbl = self.pulling_label.as_deref().unwrap_or(if snap.syncing { "Syncing" } else { "Refreshing" });
            self.accent(&format!("{sp} {lbl} "))
        } else if let Some(ref url) = self.ui_url {
            self.style.rgb(13, 148, 136, &format!("{url} "))
        } else {
            self.style.rgb(13, 148, 136, "● live ")
        };
        let hdr_gap = w.saturating_sub(visible_len(&left_hdr) + visible_len(&right_hdr));
        lines.push(format!("{left_hdr}{}{right_hdr}", " ".repeat(hdr_gap.max(1))));
        lines.push(self.border(&"─".repeat(w)));

        let mut body = if self.help_open {
            self.render_help()
        } else {
            match &self.mode {
                Mode::Workspace if self.runs.is_empty() => self.render_home(w, layout.body_h),
                Mode::Workspace => self.render_workspace(layout),
                Mode::Fullscreen(idx) => self.render_fullscreen(*idx, w, layout.body_h),
                Mode::Diff { scroll } => self.render_diff(*scroll, layout.body_h),
                Mode::Info { title, lines } => {
                    let mut v = vec![format!("  {}", self.bold(title)), String::new()];
                    v.extend(lines.iter().cloned());
                    v
                }
            }
        };
        body.truncate(layout.body_h);
        while body.len() < layout.body_h { body.push(String::new()); }
        lines.extend(body);

        for (i, s) in sugs.iter().enumerate() {
            let marker = if i == self.ac_idx { self.accent("▸") } else { " ".into() };
            let padded = format!("{:<26}", truncate(&s.text, 26));
            let cmd_txt = if i == self.ac_idx { self.bold(&padded) } else { padded };
            lines.push(format!("  {marker} {cmd_txt} {}", self.muted(&s.desc)));
        }

        let box_inner = w.saturating_sub(2);
        let box_border = |s: &str| if self.cmd_mode { self.accent(s) } else { self.border(s) };
        lines.push(box_border(&format!("╭{}╮", "─".repeat(box_inner))));
        let inner_prompt = if self.cmd_mode {
            let max_in = box_inner.saturating_sub(4);
            format!(" {} {}", self.accent("❯"), truncate(&self.cmd_buf, max_in))
        } else {
            format!(" {} {}", self.muted("❯"), self.muted("Type / for commands or paste a path / URL..."))
        };
        lines.push(format!(
            "{}{}{}",
            box_border("│"),
            pad_styled(&inner_prompt, box_inner),
            box_border("│")
        ));
        lines.push(box_border(&format!("╰{}╯", "─".repeat(box_inner))));

        let left_hint = if let Some(ref e) = snap.last_error {
            format!("  {}", self.style.rgb(190, 24, 93, &truncate(e, 48)))
        } else {
            format!("  {}", self.muted("↑↓←→ navigate · Enter zoom · / commands · ? help · q quit"))
        };
        let right_hint = self.toast.as_ref().map(|(msg, is_err, _)| {
            if *is_err {
                self.style.rgb(190, 24, 93, &format!("{msg} "))
            } else {
                self.style.rgb(13, 148, 136, &format!("{msg} "))
            }
        });
        if let Some(t) = right_hint {
            let gap = w.saturating_sub(visible_len(&left_hint) + visible_len(&t));
            lines.push(format!("{left_hint}{}{t}", " ".repeat(gap.max(1))));
        } else {
            lines.push(left_hint);
        }

        let mut out = String::with_capacity(w * h * 2);
        out.push_str("\x1b[?2026h\x1b[?25l");
        if self.needs_clear {
            out.push_str("\x1b[2J\x1b[H");
            self.needs_clear = false;
            self.last_frame.clear();
        } else {
            out.push_str("\x1b[H");
        }
        for (idx, line) in lines.iter().enumerate() {
            out.push_str(line);
            out.push_str("\x1b[K");
            if idx + 1 < lines.len() { out.push_str("\r\n"); }
        }
        out.push_str("\x1b[J");
        if self.cmd_mode {
            let row = h.saturating_sub(2).max(1);
            let col = (5 + self.cmd_buf.chars().count()).min(w.saturating_sub(1));
            out.push_str(&format!("\x1b[{row};{col}H\x1b[?25h"));
        }
        out.push_str("\x1b[?2026l");

        if out == self.last_frame {
            return Ok(());
        }
        self.last_frame = out;

        let mut stdout = io::stdout();
        stdout.write_all(self.last_frame.as_bytes())?;
        stdout.flush()
    }

    fn render_home(&self, w: usize, body_h: usize) -> Vec<String> {
        let mut out = Vec::new();
        let top_pad = body_h.saturating_sub(11) / 2;
        for _ in 0..top_pad { out.push(String::new()); }
        for (li, row) in BITMAP_LOGO.iter().enumerate() {
            let pad = " ".repeat(w.saturating_sub(row.chars().count()) / 2);
            let styled = if li < 3 {
                self.bold(&self.fg(row))
            } else if li == 3 {
                self.border(row)
            } else {
                self.muted(row)
            };
            out.push(format!("{pad}{styled}"));
        }
        out.push(String::new());
        let hints = [
            ("/dir ./runs", "Open local runs"),
            ("/ssh user@host:/path", "Live remote SSH sync"),
            ("/wandb entity/project", "Pull W&B runs"),
            ("/swanlab user/project", "Pull SwanLab runs"),
            ("/theme", "Switch or customize theme"),
        ];
        for (cmd, desc) in hints {
            let line = format!("{}  {}", self.accent(&format!("{cmd:<24}")), self.muted(desc));
            let pad = " ".repeat(w.saturating_sub(48) / 2);
            out.push(format!("{pad}{line}"));
        }
        out
    }

    fn render_workspace(&self, layout: Layout) -> Vec<String> {
        if layout.sidebar_w == 0 {
            return match self.focus {
                Focus::Sidebar => self.render_sidebar(self.cols, layout.body_h),
                Focus::Grid => self.render_plot_grid(layout.right_w, layout.body_h, 1),
            };
        }
        let left = self.render_sidebar(layout.sidebar_w, layout.body_h);
        let right = self.render_plot_grid(layout.right_w, layout.body_h, layout.grid_cols);
        (0..layout.body_h)
            .map(|i| {
                let l = left.get(i).map(String::as_str).unwrap_or("");
                let r = right.get(i).map(String::as_str).unwrap_or("");
                format!("{} {r}", pad_styled(l, layout.sidebar_w))
            })
            .collect()
    }

    fn render_sidebar(&self, width: usize, height: usize) -> Vec<String> {
        let inner_w = width.saturating_sub(2);
        let inner_h = height.saturating_sub(2);
        let list_h = ((inner_h * 3) / 5).max(3).min(inner_h.saturating_sub(3).max(1));
        let start = if self.run_cursor >= list_h { self.run_cursor + 1 - list_h } else { 0 };

        let mut body = Vec::with_capacity(inner_h);
        for (i, r) in self.runs.iter().enumerate().skip(start).take(list_h) {
            let active = i == self.run_cursor && self.focus == Focus::Sidebar;
            let ptr = if active { self.accent("▸") } else { " ".into() };
            let dot = self.series(i, "●");
            let chk = if self.focused_run.as_deref() == Some(&r.run_dir) {
                self.accent("★")
            } else if self.selected.contains(&r.run_dir) {
                self.accent("✓")
            } else {
                self.muted("·")
            };
            let st = match r.status.as_str() {
                "running" => self.style.rgb(13, 148, 136, "●"),
                "preempted" => self.style.rgb(202, 138, 4, "◐"),
                "crashed" => self.style.rgb(190, 24, 93, "✕"),
                _ => self.muted("✓"),
            };
            let name_w = inner_w.saturating_sub(7);
            let name = truncate(&r.id, name_w);
            let name_s = if active { self.bold(&name) } else { name };
            body.push(format!("{ptr}{dot}{chk} {} {st}", pad_styled(&name_s, name_w)));
        }
        while body.len() < list_h { body.push(String::new()); }

        if inner_h > list_h + 1 {
            let div_title = " Config & Summary ";
            let rem = inner_w.saturating_sub(div_title.len());
            body.push(self.border(&format!("─{div_title}{}", "─".repeat(rem.saturating_sub(1)))));
            if let Some(r) = self.runs.get(self.run_cursor) {
                let mut kv = BTreeMap::new();
                flatten_json(&r.config, "", &mut kv);
                flatten_json(&r.summary, "", &mut kv);
                body.push(format!(
                    " {} {}",
                    self.muted("proj:"),
                    truncate(&format!("{} a{}", r.project, r.attempts.max(1)), inner_w.saturating_sub(7))
                ));
                for (k, v) in kv.iter().take(inner_h.saturating_sub(list_h + 2)) {
                    let line = format!(" {}={}", truncate(k, 10), v);
                    body.push(self.muted(&truncate(&line, inner_w)));
                }
            }
        }

        let focused = self.focus == Focus::Sidebar;
        let title = if self.focused_run.is_some() {
            format!("Runs ({}) [focused]", self.runs.len())
        } else {
            format!("Runs ({})", self.runs.len())
        };
        let bfn = |s: &str| if focused { self.accent(s) } else { self.border(s) };
        let tfn = |s: &str| if focused { self.bold(&self.accent(s)) } else { self.muted(s) };
        render_box(&title, &body, width, height, &bfn, &tfn)
    }

    fn render_plot_grid(&self, width: usize, height: usize, grid_cols: usize) -> Vec<String> {
        if self.plots.is_empty() {
            let bfn = |s: &str| self.border(s);
            let tfn = |s: &str| self.muted(s);
            return render_box("Plots", &[format!(" {}", self.muted("Waiting for metrics..."))], width, height, &bfn, &tfn);
        }
        let gc = grid_cols.max(1);
        let card_w = (width.saturating_sub(gc - 1)) / gc;
        let visible_rows = if height >= 20 { 2 } else { 1 };
        let card_h = height / visible_rows;
        let focus_row = self.plot_idx / gc;
        let start_row = if focus_row >= visible_rows { focus_row + 1 - visible_rows } else { 0 };

        let mut out = Vec::with_capacity(height);
        for gr in start_row..(start_row + visible_rows) {
            let mut row_cards: Vec<Vec<String>> = Vec::with_capacity(gc);
            for col in 0..gc {
                let idx = gr * gc + col;
                if let Some(pane) = self.plots.get(idx) {
                    let is_focused = self.focus == Focus::Grid && idx == self.plot_idx;
                    row_cards.push(self.render_plot_card(pane, card_w, card_h, is_focused));
                } else {
                    row_cards.push(vec![" ".repeat(card_w); card_h]);
                }
            }
            for line_i in 0..card_h {
                let joined = row_cards
                    .iter()
                    .map(|c| c.get(line_i).map(String::as_str).unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(" ");
                out.push(joined);
            }
        }
        out
    }

    fn render_plot_card(&self, pane: &PlotPane, width: usize, height: usize, focused: bool) -> Vec<String> {
        let inner_w = width.saturating_sub(2);
        let inner_h = height.saturating_sub(2);
        let plot_w = inner_w.saturating_sub(10).max(8);
        let plot_h = inner_h.saturating_sub(2).max(2);
        let series = self.collect_pane_series(pane, plot_w * 2);

        let body = if series.is_empty() {
            vec![format!(" {}", self.muted("No points"))]
        } else {
            let (x_min, x_max, y_min, y_max) = series_bounds(&series);
            let mut canvas = ThemedBraille::new(plot_w, plot_h);
            draw_series_on_canvas(&mut canvas, &series, x_min, x_max, y_min, y_max);
            let mut rows = Vec::with_capacity(inner_h);
            for r in 0..plot_h {
                let lbl = if r == 0 { fmt_num(y_max) } else if r + 1 == plot_h { fmt_num(y_min) } else { String::new() };
                rows.push(format!(
                    "{}{}{}",
                    self.muted(&format!("{lbl:>8}")),
                    self.border("│"),
                    canvas.render_row(r, self.style, &self.theme)
                ));
            }
            let leg: String = series
                .iter()
                .enumerate()
                .take(3)
                .map(|(i, (id, pts))| {
                    let last = pts.last().map(|p| fmt_num(p.1)).unwrap_or_else(|| "-".into());
                    format!("{} {}={}", self.series(i, "●"), truncate(id, 8), last)
                })
                .collect::<Vec<_>>()
                .join(" ");
            rows.push(format!(" {}", leg));
            rows
        };

        let bfn = |s: &str| if focused { self.accent(s) } else { self.border(s) };
        let tfn = |s: &str| if focused { self.bold(&self.accent(s)) } else { self.fg(s) };
        render_box(&pane.display_title(), &body, width, height, &bfn, &tfn)
    }

    fn render_fullscreen(&self, idx: usize, width: usize, height: usize) -> Vec<String> {
        let Some(pane) = self.plots.get(idx) else {
            return vec![format!("  {}", self.muted("No plot selected (press Esc)"))];
        };
        let inner_w = width.saturating_sub(2);
        let inner_h = height.saturating_sub(2);
        let plot_w = inner_w.saturating_sub(13).max(16);
        let plot_h = inner_h.saturating_sub(5).max(4);
        let series = self.collect_pane_series(pane, plot_w * 2);

        let mut body = Vec::with_capacity(inner_h);
        if series.is_empty() {
            body.push(format!("  {}", self.muted("No finite points for this metric")));
        } else {
            let (x_min, x_max, y_min, y_max) = series_bounds(&series);
            let mut canvas = ThemedBraille::new(plot_w, plot_h);
            draw_series_on_canvas(&mut canvas, &series, x_min, x_max, y_min, y_max);
            let mid_r = plot_h / 2;
            let y_mid = (y_min + y_max) * 0.5;
            for r in 0..plot_h {
                let lbl = if r == 0 {
                    fmt_num(y_max)
                } else if r == mid_r {
                    fmt_num(y_mid)
                } else if r + 1 == plot_h {
                    fmt_num(y_min)
                } else {
                    String::new()
                };
                body.push(format!(
                    "{} {}{}",
                    self.muted(&format!("{lbl:>10}")),
                    self.border("│"),
                    canvas.render_row(r, self.style, &self.theme)
                ));
            }
            body.push(format!("{:>10} {}{}", "", self.border("└"), self.border(&"─".repeat(plot_w))));
            let (xl, xr) = (fmt_num(x_min), format!("{} ({})", fmt_num(x_max), pane.x_axis.label()));
            let pad = plot_w.saturating_sub(xl.len() + xr.len());
            body.push(format!("{:>12}{}{}{}", "", self.muted(&xl), " ".repeat(pad), self.muted(&xr)));

            let leg = series
                .iter()
                .enumerate()
                .map(|(i, (id, pts))| {
                    let mn = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                    let mx = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
                    let ls = pts.last().map(|p| p.1).unwrap_or(f64::NAN);
                    format!(
                        "{} {} {}",
                        self.series(i, "●"),
                        truncate(id, 14),
                        self.muted(&format!("min={} last={} max={}", fmt_num(mn), fmt_num(ls), fmt_num(mx)))
                    )
                })
                .collect::<Vec<_>>()
                .join("   ");
            body.push(format!("  {leg}"));
        }

        while body.len() + 1 < inner_h { body.push(String::new()); }
        let btn = |k: &str, lbl: &str| format!("{} {}", self.accent(&format!("[{k}]")), self.fg(lbl));
        body.push(format!(
            "  {}  {}  {}  {}  {}  {}  {}",
            btn("e", &format!("EMA {:.2}", self.ema)),
            btn("x", &format!("X:{}", pane.x_axis.label())),
            btn("y", "Y-axis"),
            btn("n", "Rename"),
            btn("t", "TSV"),
            btn("g", "PNG/SVG"),
            btn("Esc", "Back"),
        ));

        let title = format!("{}  ({}/{})", pane.display_title(), idx + 1, self.plots.len());
        let bfn = |s: &str| self.accent(s);
        let tfn = |s: &str| self.bold(&self.accent(s));
        render_box(&title, &body, width, height, &bfn, &tfn)
    }

    fn render_diff(&self, scroll: usize, body_h: usize) -> Vec<String> {
        let runs = self.active_runs(4);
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
            hdr.push_str(&format!(" {}", self.series(i, &format!("{:<col_w$}", truncate(&r.id, col_w)))));
        }
        rows_out.push(hdr);
        let mut diffs = 0;
        for k in cfg_keys {
            let vals: Vec<String> = flat_cfgs.iter().map(|m| m.get(&k).cloned().unwrap_or_else(|| "-".into())).collect();
            if vals.iter().any(|v| v != &vals[0]) {
                diffs += 1;
                let mut line = format!("  {:<22}", truncate(&k, 22));
                for v in vals { line.push_str(&format!(" {:<col_w$}", truncate(&v, col_w))); }
                rows_out.push(line);
            }
        }
        if diffs == 0 { rows_out.push(format!("  {}", self.muted("(all config keys identical)"))); }
        rows_out.push(String::new());
        rows_out.push(format!("  {}", self.muted("LATEST METRICS")));
        let run_dirs: Vec<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
        if let Ok(store) = self.source.store().lock() {
            for mk in metric_keys {
                let map = store.query_series(&run_dirs, &mk, 0, self.ema, self.show_preempted);
                let mut line = format!("  {:<22}", truncate(&mk, 22));
                for rd in &run_dirs {
                    let v = map.get(rd).and_then(|pts| pts.last()).map(|p| fmt_num(p.value)).unwrap_or_else(|| "-".into());
                    line.push_str(&format!(" {:<col_w$}", truncate(&v, col_w)));
                }
                rows_out.push(line);
            }
        }
        rows_out.into_iter().skip(scroll).take(body_h).collect()
    }

    fn render_help(&self) -> Vec<String> {
        let mut out = vec![
            format!("  {}", self.bold("tinytrack workspace — Help (Esc to close)")),
            String::new(),
            format!("  {}", self.muted("NAVIGATION & HOTKEYS")),
            "    ←/→/↑/↓ or hjkl   Move between Runs sidebar & Plot grid".into(),
            "    Space / Enter     Toggle run checkbox / Focus run or Zoom plot fullscreen".into(),
            "    e / x / y / n     Cycle EMA / X-axis / Y-axis / Rename focused plot".into(),
            "    t / g             Export focused plot to TSV / PNG(SVG)".into(),
            "    d / r / / / q     Diff runs / Refresh / Slash commands / Quit".into(),
            String::new(),
            format!("  {}", self.muted("SLASH COMMANDS")),
        ];
        for (cmd, desc) in COMMANDS {
            out.push(format!("    {} {}", self.accent(&format!("{cmd:<12}")), self.muted(desc)));
        }
        out
    }
}

fn series_bounds(series: &[(String, Vec<(f64, f64)>)]) -> (f64, f64, f64, f64) {
    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for (_, pts) in series {
        for &(x, y) in pts {
            if x.is_finite() && y.is_finite() {
                x_min = x_min.min(x); x_max = x_max.max(x);
                y_min = y_min.min(y); y_max = y_max.max(y);
            }
        }
    }
    if (x_max - x_min).abs() < 1e-12 { x_max = x_min + 1.0; }
    if (y_max - y_min).abs() < 1e-12 { let p = (y_min.abs() * 0.1).max(1.0); y_min -= p; y_max += p; }
    (x_min, x_max, y_min, y_max)
}

fn draw_series_on_canvas(
    canvas: &mut ThemedBraille,
    series: &[(String, Vec<(f64, f64)>)],
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
) {
    let (pw, ph) = ((canvas.px_width() - 1) as f64, (canvas.px_height() - 1) as f64);
    for (idx, (_, pts)) in series.iter().enumerate() {
        let mut prev: Option<(isize, isize)> = None;
        for &(xv, yv) in pts {
            let x = (((xv - x_min) / (x_max - x_min)) * pw).clamp(0.0, pw).round() as isize;
            let y = (ph - ((yv - y_min) / (y_max - y_min)) * ph).clamp(0.0, ph).round() as isize;
            if let Some((px, py)) = prev {
                canvas.draw_line(px, py, x, y, idx as u8);
            } else {
                canvas.set(x as usize, y as usize, idx as u8);
            }
            prev = Some((x, y));
        }
    }
}

fn sanitize_filename(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect()
}

fn write_export(path: &str, fmt: &str, pts: &[Point]) -> io::Result<()> {
    let mut f = File::create(path)?;
    if fmt == "tsv" {
        writeln!(f, "step\twall_ms\tvalue")?;
        for p in pts { writeln!(f, "{}\t{}\t{}", p.step, p.wall_ms, p.value)?; }
    } else {
        for p in pts { writeln!(f, "{}", serde_json::to_string(p).unwrap_or_default())?; }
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
    let mut parser = InputParser::default();

    loop {
        let (c, r) = term_size();
        if c != app.cols || r != app.rows {
            app.cols = c;
            app.rows = r;
            app.needs_clear = true;
            app.last_frame.clear();
        }
        app.poll_background();
        app.render()?;
        let mut quit = false;
        for key in read_keys(&mut parser) {
            if app.handle_key(key) {
                quit = true;
                break;
            }
        }
        if quit {
            break;
        }
        app.tick = app.tick.wrapping_add(1);
        app.spinner_hold = app.spinner_hold.saturating_sub(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_slash_commands() {
        assert_eq!(parse_slash_command("/ls").unwrap(), SlashCmd::Ls);
        assert_eq!(parse_slash_command("/plot train/loss").unwrap(), SlashCmd::Plot(Some("train/loss".into())));
        assert_eq!(
            parse_slash_command("/newplot val/acc train/loss").unwrap(),
            SlashCmd::NewPlot { y: "val/acc".into(), x: Some("train/loss".into()) }
        );
        assert_eq!(parse_slash_command("/xaxis time").unwrap(), SlashCmd::XAxis("time".into()));
        assert_eq!(parse_slash_command("/yaxis train/lr").unwrap(), SlashCmd::YAxis("train/lr".into()));
        assert_eq!(parse_slash_command("/rename Loss Curve").unwrap(), SlashCmd::Rename("Loss Curve".into()));
        assert_eq!(parse_slash_command("/export svg").unwrap(), SlashCmd::ExportPlot("svg".into()));
        assert_eq!(parse_slash_command("/export png").unwrap(), SlashCmd::ExportPlot("png".into()));
        assert_eq!(parse_slash_command("/export tsv").unwrap(), SlashCmd::ExportPlot("tsv".into()));
        assert_eq!(
            parse_slash_command("/export exp-01 train/loss jsonl").unwrap(),
            SlashCmd::ExportRun { run: "exp-01".into(), metric: "train/loss".into(), fmt: "jsonl".into() }
        );
        assert_eq!(parse_slash_command("/theme nord").unwrap(), SlashCmd::Theme(Some("nord".into())));
        assert_eq!(parse_slash_command("/config").unwrap(), SlashCmd::Config);
        assert_eq!(
            parse_slash_command("/set ema 0.5").unwrap(),
            SlashCmd::Set { key: "ema".into(), val: "0.5".into() }
        );
        assert_eq!(parse_slash_command("/wandb alice/llm/exp-1").unwrap(), SlashCmd::Wandb("alice/llm/exp-1".into()));
        assert_eq!(parse_slash_command("/swanlab https://swanlab.cn/@bob/v/runs/r1").unwrap(), SlashCmd::Swanlab("https://swanlab.cn/@bob/v/runs/r1".into()));
        assert!(parse_slash_command("/nope").is_err());
    }

    #[test]
    fn autocomplete_commands_and_args() {
        let runs = vec!["exp-01".to_string(), "exp-02".to_string()];
        let metrics = vec!["train/loss".to_string(), "val/loss".to_string()];
        let themes = vec!["paper".to_string(), "nord".to_string()];

        assert_eq!(autocomplete("/xa", &runs, &metrics, &themes)[0].text, "/xaxis");
        assert!(autocomplete("/xaxis ", &runs, &metrics, &themes).iter().any(|s| s.text == "/xaxis time"));
        assert_eq!(autocomplete("/theme no", &runs, &metrics, &themes)[0].text, "/theme nord");
        assert_eq!(autocomplete("/export sv", &runs, &metrics, &themes)[0].text, "/export svg");
        assert_eq!(autocomplete("/wa", &runs, &metrics, &themes)[0].text, "/wandb");
        assert_eq!(autocomplete("/sw", &runs, &metrics, &themes)[0].text, "/swanlab");
    }

    #[test]
    fn dynamic_layout_breakpoints() {
        let wide = Layout::compute(190, 40, 0);
        assert_eq!((wide.sidebar_w, wide.grid_cols), (32, 3));
        let med = Layout::compute(140, 36, 0);
        assert_eq!((med.sidebar_w, med.grid_cols), (32, 2));
        let compact = Layout::compute(100, 30, 0);
        assert_eq!((compact.sidebar_w, compact.grid_cols), (26, 1));
        let narrow = Layout::compute(72, 24, 0);
        assert_eq!((narrow.sidebar_w, narrow.grid_cols, narrow.right_w), (0, 1, 72));
    }

    #[test]
    fn grid_navigation_between_sidebar_and_cards() {
        // Sidebar -> Grid
        assert_eq!(grid_move(Focus::Sidebar, 0, 4, 2, NavDir::Right), (Focus::Grid, 0));
        // Grid 0 -> Right -> Grid 1 -> Down -> Grid 3 -> Left -> Grid 2 -> Left -> Sidebar
        assert_eq!(grid_move(Focus::Grid, 0, 4, 2, NavDir::Right), (Focus::Grid, 1));
        assert_eq!(grid_move(Focus::Grid, 1, 4, 2, NavDir::Down), (Focus::Grid, 3));
        assert_eq!(grid_move(Focus::Grid, 3, 4, 2, NavDir::Left), (Focus::Grid, 2));
        assert_eq!(grid_move(Focus::Grid, 2, 4, 2, NavDir::Left), (Focus::Sidebar, 2));
        assert_eq!(grid_move(Focus::Grid, 2, 4, 2, NavDir::Up), (Focus::Grid, 0));
    }

    #[test]
    fn svg_export_generates_valid_polyline() {
        let series = vec![("exp-01".to_string(), vec![(0.0, 2.5), (50.0, 1.1), (100.0, 0.4)])];
        let svg = render_plot_svg("train/loss", "step", &series, &get_theme("paper"));
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("<polyline "));
        assert!(svg.contains("train/loss"));
        assert!(svg.contains("exp-01"));
        assert!(svg.trim_end().ends_with("</svg>"));
    }

    #[test]
    fn braille_plot_axis_and_curve_aligned_with_color() {
        let mut c = ThemedBraille::new(20, 6);
        let theme = ThemeColors::from_theme(&get_theme("paper"));
        let style = Style { color: true };
        c.draw_line(0, 0, (c.px_width() - 1) as isize, (c.px_height() - 1) as isize, 0);
        for row in 0..6 {
            let label = match row { 0 => "2.500", 3 => "1.250", 5 => "0.000", _ => "" };
            let line = format!(
                "{} {}{}",
                style.rgb(100, 112, 122, &format!("{label:>10}")),
                style.rgb(63, 70, 80, "│"),
                c.render_row(row, style, &theme),
            );
            assert_eq!(visible_len(&line), 32);
        }
    }

    #[test]
    fn input_parser_bracketed_paste_and_multichar() {
        let mut p = InputParser::default();
        // Single-chunk bracketed paste with CRLF
        let keys = p.parse_bytes(b"\x1b[200~/ssh user@gpu:/runs\r\n\x1b[201~");
        assert_eq!(keys, vec![Key::Paste("/ssh user@gpu:/runs".into())]);

        // Split bracketed paste across two reads
        let k1 = p.parse_bytes(b"\x1b[200~https://wandb.ai/");
        assert!(k1.is_empty());
        let k2 = p.parse_bytes(b"alice/llm/runs/abc\x1b[201~\r");
        assert_eq!(
            k2,
            vec![Key::Paste("https://wandb.ai/alice/llm/runs/abc".into()), Key::Enter]
        );

        // Unbracketed multi-char UTF-8 chunk + arrows
        let k3 = p.parse_bytes(b"/dir\x1b[A\x1b[B");
        assert_eq!(
            k3,
            vec![
                Key::Char('/'),
                Key::Char('d'),
                Key::Char('i'),
                Key::Char('r'),
                Key::Up,
                Key::Down,
            ]
        );
    }
}
