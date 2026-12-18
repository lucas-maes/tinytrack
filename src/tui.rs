use crate::cli::{
    check_newer_release, flatten_json, fmt_age, fmt_num, parse_rate_secs, resolve_run,
    run_update_with_progress, sparkline, truncate, TuiLaunchOpts, PALETTE,
};
use crate::crypto::MasterKey;
use crate::import::{
    convert_tensorboard_dir, convert_wandb_dir, parse_remote_spec, pull_swanlab,
    pull_wandb_with_opts, wandb_has_media, RemoteRef,
};
use crate::reader::{MediaItem, Point, RunInfo, Store};
use crate::server::{
    ssh_list_run_dirs, ssh_master_alive, ssh_remote_has_media, ssh_spec_has_no_dir,
    start_ssh_master_pty, try_ssh_master_noninteractive, RunDir, SourceManager, SshPtyAuth,
};
use crate::theme::{
    builtin_palettes, create_keybindings_template, create_theme_template, get_theme,
    keybindings_path, load_all_themes, load_config, load_keybindings, parse_hex_rgb,
    record_cmd_history, record_recent_entry, record_recent_source, resolve_palette, save_config, themes_dir,
    KeyBindings, LineStyle, RecentSource, Theme, UserConfig,
};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout as RLayout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, BorderType, Borders, Chart, Clear, Dataset, GraphType, List, ListItem, Padding,
    Paragraph, Wrap,
};
use ratatui::{Frame, Terminal};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, thread};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const BITMAP_LOGO: [&str; 5] = [
    "  █     ▀                 █                     █   ",
    "▀▀█▀▀  ▀█   █▀▀▀▄ █   █ ▀▀█▀▀ █▄▀▀▄  ▀▀▀▄ ▄▀▀▀▀ █ ▄▀",
    "  █ ▄   █   █   █ █   █   █ ▄ █     ▄▀▀▀█ █     █▀▄ ",
    "   ▀   ▀▀▀  ▀   ▀  ▀▀▀█    ▀  ▀      ▀▀▀▀  ▀▀▀▀ ▀  ▀",
    "                   ▀▀▀                              ",
];

const COMMANDS: &[(&str, &str)] = &[
    ("/ls", "Show workspace / runs"),
    ("/table", "Expandable runs, config & metrics table"),
    ("/filter", "Filter runs: /filter <name:..|tag:..|key=val|all|reset>"),
    ("/show", "Inspect run: /show <run>"),
    ("/plot", "Zoom metric plot: /plot <metric>"),
    ("/newplot", "Add custom plot pane: /newplot <y> [x]"),
    ("/xaxis", "Set X-axis: /xaxis <step|time|metric>"),
    ("/yaxis", "Set Y-axis: /yaxis <metric>"),
    ("/xrange", "Slice X-axis: /xrange <min> <max> | auto"),
    ("/yrange", "Slice Y-axis: /yrange <min> <max> | auto"),
    ("/rename", "Rename focused plot: /rename <title>"),
    ("/dup", "Duplicate focused plot pane (alias /clone)"),
    ("/delete", "Delete a plot pane (red-border mode)"),
    ("/fold", "Fold plot section: /fold [section|all]"),
    ("/unfold", "Unfold plot section: /unfold [section|all]"),
    ("/diff", "Compare selected runs"),
    ("/media", "Browse logged images & videos (Kitty + OS viewer)"),
    ("/ema", "Set EMA smoothing: /ema <0.0..0.99>"),
    ("/preempted", "Toggle preempted tails"),
    ("/render", "Plot renderer: /render <auto|kitty|braille|halfblock>"),
    ("/theme", "List or switch theme: /theme [name]"),
    ("/palette", "Plot line palette: /palette [name|theme]"),
    ("/vim", "Toggle Vim keys (hjkl/G/Ctrl-d/u/:): /vim [on|off]"),
    ("/config", "Show persisted options & themes dir"),
    ("/keys", "Customize keybindings: /keys [init|reload]"),
    ("/set", "Persist option: /set <key> <val>"),
    ("/cache", "Show or set cache directory: /cache [path|reset]"),
    ("/linewidth", "Set plot line width scale: /linewidth <0.4..3.0|reset> (alias /lw)"),
    ("/ssh", "Sync remote dir: /ssh <spec>"),
    ("/dir", "Switch local dir: /dir <path>"),
    ("/wandb", "Pull W&B runs: /wandb <spec|url|dir>"),
    ("/swanlab", "Pull SwanLab runs: /swanlab <spec|url>"),
    ("/tensorboard", "Import TensorBoard .tfevents: /tensorboard <path>"),
    ("/tensor-board", "Alias for /tensorboard <path>"),
    ("/export", "Export: /export <tsv|png|svg|jsonl> [path]"),
    ("/copy", "Copy focused plot PNG to clipboard"),
    ("/refresh", "Refresh runs / SSH sync now"),
    ("/rate", "Set auto-sync rate: /rate <10|30s|2m|off>"),
    ("/error", "Show full sync / connection error details"),
    ("/mouse", "Toggle mouse capture for text selection (m)"),
    ("/update", "Update tinytrack to latest version"),
    ("/help", "Toggle keybindings & command help"),
    ("/quit", "Exit tinytrack"),
];

const CONFIG_KEYS: &[&str] = &["theme", "palette", "ema", "sync_secs", "show_preempted", "vim_keys", "sync_media", "render"];

const DARK_TERM_PALETTE: [(u8, u8, u8); 6] = [
    (96, 165, 250),  // #60a5fa bright cobalt
    (251, 146, 60),  // #fb923c warm coral
    (45, 212, 191),  // #2dd4bf crisp teal
    (192, 132, 252), // #c084fc soft violet
    (250, 204, 21),  // #facc15 amber
    (244, 114, 182), // #f472b6 rose
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LayoutSpec {
    pub(crate) sidebar_w: u16,
    pub(crate) grid_cols: usize,
}

impl LayoutSpec {
    pub(crate) fn compute(cols: u16) -> Self {
        if cols >= 170 {
            Self { sidebar_w: 28, grid_cols: 3 }
        } else if cols >= 100 {
            Self { sidebar_w: 26, grid_cols: 2 }
        } else if cols >= 80 {
            Self { sidebar_w: 24, grid_cols: 1 }
        } else {
            Self { sidebar_w: 0, grid_cols: 1 }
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

pub(crate) fn clamp_scroll(cursor: usize, scroll: usize, total: usize, visible: usize) -> usize {
    if visible == 0 || total <= visible {
        return 0;
    }
    let max_scroll = total.saturating_sub(visible);
    let mut s = scroll.min(max_scroll);
    if cursor < s {
        s = cursor;
    } else if cursor >= s + visible {
        s = cursor + 1 - visible;
    }
    s.min(max_scroll)
}

pub(crate) fn plot_section_name(pane: &PlotPane) -> String {
    if pane.is_media {
        return "media".into();
    }
    if pane.x_axis != XAxis::Step
        || pane.title.as_deref().map_or(false, |t| t.ends_with(" (copy)"))
    {
        return "custom".into();
    }
    if let Some((prefix, _)) = pane.y_metric.split_once('/') {
        if !prefix.is_empty() {
            return prefix.to_string();
        }
    }
    "metrics".into()
}

pub(crate) fn group_plot_sections(plots: &[PlotPane]) -> Vec<(String, Vec<usize>)> {
    group_plot_sections_filtered(plots, None)
}

pub(crate) fn group_plot_sections_filtered(
    plots: &[PlotPane],
    visible: Option<&BTreeSet<usize>>,
) -> Vec<(String, Vec<usize>)> {
    let mut map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, p) in plots.iter().enumerate() {
        if let Some(vis) = visible {
            if !vis.contains(&idx) {
                continue;
            }
        }
        map.entry(plot_section_name(p)).or_default().push(idx);
    }
    let rank = |s: &str| -> u8 {
        match s {
            "custom" => 0,
            "train" => 1,
            "val" => 2,
            "eval" => 3,
            "media" => 5,
            "sys" => 6,
            _ => 4,
        }
    };
    let mut out: Vec<(String, Vec<usize>)> = map.into_iter().collect();
    out.sort_by(|a, b| rank(&a.0).cmp(&rank(&b.0)).then_with(|| a.0.cmp(&b.0)));
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GridRow {
    Header { section: String, count: usize, folded: bool },
    Plots(Vec<usize>),
}

#[cfg(test)]
fn build_grid_rows(
    plots: &[PlotPane],
    collapsed: &BTreeSet<String>,
    grid_cols: usize,
) -> Vec<GridRow> {
    build_grid_rows_filtered(plots, None, collapsed, grid_cols)
}

fn build_grid_rows_filtered(
    plots: &[PlotPane],
    visible: Option<&BTreeSet<usize>>,
    collapsed: &BTreeSet<String>,
    grid_cols: usize,
) -> Vec<GridRow> {
    let gc = grid_cols.max(1);
    let mut rows = Vec::new();
    for (section, indices) in group_plot_sections_filtered(plots, visible) {
        let folded = collapsed.contains(&section);
        rows.push(GridRow::Header { section, count: indices.len(), folded });
        if !folded {
            for chunk in indices.chunks(gc) {
                rows.push(GridRow::Plots(chunk.to_vec()));
            }
        }
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn move_grid_nav_filtered(
    plots: &[PlotPane],
    visible: Option<&BTreeSet<usize>>,
    collapsed: &BTreeSet<String>,
    plot_idx: usize,
    focused_section: Option<&str>,
    grid_cols: usize,
    dir: NavDir,
) -> (Focus, usize, Option<String>, bool) {
    let rows = build_grid_rows_filtered(plots, visible, collapsed, grid_cols);
    if rows.is_empty() {
        return match dir {
            NavDir::Left => (Focus::Sidebar, plot_idx, focused_section.map(String::from), false),
            NavDir::Right => (Focus::Grid, plot_idx, focused_section.map(String::from), true),
            _ => (Focus::Grid, plot_idx, focused_section.map(String::from), false),
        };
    }
    let (r, c) = if let Some(sec) = focused_section {
        rows.iter()
            .position(|row| matches!(row, GridRow::Header { section, .. } if section == sec))
            .map(|i| (i, 0))
            .unwrap_or((0, 0))
    } else {
        rows.iter()
            .enumerate()
            .find_map(|(ri, row)| match row {
                GridRow::Plots(ids) => ids.iter().position(|&id| id == plot_idx).map(|ci| (ri, ci)),
                GridRow::Header { .. } => None,
            })
            .unwrap_or((0, 0))
    };
    let on_header = matches!(rows[r], GridRow::Header { .. });
    match dir {
        NavDir::Left => {
            if on_header || c == 0 {
                (Focus::Sidebar, plot_idx, focused_section.map(String::from), false)
            } else if let GridRow::Plots(ref ids) = rows[r] {
                (Focus::Grid, ids[c - 1], None, false)
            } else {
                (Focus::Sidebar, plot_idx, None, false)
            }
        }
        NavDir::Right => {
            if let GridRow::Plots(ref ids) = rows[r] {
                if c + 1 < ids.len() {
                    return (Focus::Grid, ids[c + 1], None, false);
                }
            }
            (Focus::Grid, plot_idx, focused_section.map(String::from), true)
        }
        NavDir::Up => {
            if r == 0 {
                return (Focus::Grid, plot_idx, focused_section.map(String::from), false);
            }
            match &rows[r - 1] {
                GridRow::Header { section, .. } => (Focus::Grid, plot_idx, Some(section.clone()), false),
                GridRow::Plots(ids) => (Focus::Grid, ids[c.min(ids.len() - 1)], None, false),
            }
        }
        NavDir::Down => {
            if r + 1 >= rows.len() {
                return (Focus::Grid, plot_idx, focused_section.map(String::from), false);
            }
            match &rows[r + 1] {
                GridRow::Header { section, .. } => (Focus::Grid, plot_idx, Some(section.clone()), false),
                GridRow::Plots(ids) => (Focus::Grid, ids[c.min(ids.len() - 1)], None, false),
            }
        }
    }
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
                NavDir::Up => (Focus::Grid, idx.saturating_sub(gc)),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenderMode {
    Auto,
    Kitty,
    Braille,
    HalfBlock,
}

impl RenderMode {
    fn label(self) -> &'static str {
        match self {
            RenderMode::Auto => "auto",
            RenderMode::Kitty => "kitty",
            RenderMode::Braille => "braille",
            RenderMode::HalfBlock => "halfblock",
        }
    }

    fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "kitty" | "pixel" | "pixels" => Some(RenderMode::Kitty),
            "braille" => Some(RenderMode::Braille),
            "halfblock" | "block" | "plain" | "line" => Some(RenderMode::HalfBlock),
            "auto" => Some(RenderMode::Auto),
            _ => None,
        }
    }

    fn chart_marker(self) -> Marker {
        match self {
            RenderMode::HalfBlock => Marker::HalfBlock,
            _ => Marker::Braille,
        }
    }
}

/// Set when the images go through tmux: commands in a passthrough, images shown by placeholder cells.
static TMUX_KITTY: AtomicBool = AtomicBool::new(false);

fn query_tmux_client_info() -> Option<(String, String)> {
    let asked = Command::new("tmux")
        .args(["display-message", "-p", "#{client_termname} #{allow-passthrough}"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let answer = String::from_utf8_lossy(&asked.stdout).to_ascii_lowercase();
    let mut words = answer.split_whitespace();
    let term = words.next().unwrap_or("").to_string();
    let passthrough = words.next().unwrap_or("").to_string();
    Some((term, passthrough))
}

fn tmux_passthrough_enabled() -> bool {
    query_tmux_client_info()
        .map(|(_, passthrough)| matches!(passthrough.as_str(), "on" | "all"))
        .unwrap_or(false)
}

/// tmux hides the terminal it runs in: ask it for that terminal, and whether it lets its commands through.
fn detect_tmux_kitty() -> bool {
    let Some((term, passthrough)) = query_tmux_client_info() else {
        return false;
    };
    (term.contains("kitty") || term.contains("ghostty") || term.contains("herdr"))
        && matches!(passthrough.as_str(), "on" | "all")
}

pub(crate) fn is_basic_terminal_env(term_program: &str, term: &str) -> bool {
    term_program == "Apple_Terminal" || term == "dumb"
}

pub(crate) fn detect_kitty_graphics_from_env(
    term_program: &str,
    term: &str,
    kitty_window_id: &str,
    ghostty_resources_dir: &str,
) -> bool {
    if is_basic_terminal_env(term_program, term) {
        return false;
    }
    if !kitty_window_id.is_empty() || !ghostty_resources_dir.is_empty() {
        return true;
    }
    let tp = term_program.to_ascii_lowercase();
    if tp.contains("ghostty") || tp.contains("wezterm") || tp.contains("kitty") || tp.contains("herdr") {
        return true;
    }
    let t = term.to_ascii_lowercase();
    t.contains("kitty") || t.contains("ghostty") || t.contains("herdr")
}

fn detect_kitty_graphics() -> bool {
    if is_basic_terminal() {
        return false;
    }
    if env::var("TMUX").map(|v| !v.is_empty()).unwrap_or(false) {
        let through = detect_tmux_kitty();
        TMUX_KITTY.store(through, Ordering::Relaxed);
        return through;
    }
    let tp = env::var("TERM_PROGRAM").unwrap_or_default();
    let term = env::var("TERM").unwrap_or_default();
    let kwid = env::var("KITTY_WINDOW_ID").unwrap_or_default();
    let ghostty_dir = env::var("GHOSTTY_RESOURCES_DIR").unwrap_or_default();
    detect_kitty_graphics_from_env(&tp, &term, &kwid, &ghostty_dir)
}

/// Parse the raw reply from a Kitty Graphics protocol query (`i=31`) + DA1 sentinel (`\x1b[c`).
pub(crate) fn parse_kitty_probe_response(buf: &[u8]) -> bool {
    buf.windows(b"_Gi=31;OK".len()).any(|w| w == b"_Gi=31;OK")
}

fn da1_response_complete(buf: &[u8]) -> bool {
    // DA1 reply has the form `\x1b[?...c` (e.g. `\x1b[?62;22c`).
    let mut i = 0;
    while i + 2 < buf.len() {
        if buf[i] == 0x1b && buf[i + 1] == b'[' && buf[i + 2] == b'?' {
            let mut j = i + 3;
            while j < buf.len() && (buf[j].is_ascii_digit() || buf[j] == b';') {
                j += 1;
            }
            if j < buf.len() && buf[j] == b'c' {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Active Kitty Graphics protocol probe for terminals where env vars are inconclusive
/// (e.g. `herdr`, or `tt` running over SSH with `TERM=xterm-256color`).
/// Must be called after raw mode is enabled and before crossterm polls stdin.
#[cfg(unix)]
fn probe_kitty_graphics_tty(via_tmux: bool) -> bool {
    if is_basic_terminal() || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return false;
    }
    #[repr(C)]
    struct PollFd {
        fd: std::ffi::c_int,
        events: std::ffi::c_short,
        revents: std::ffi::c_short,
    }
    #[cfg(target_os = "macos")]
    type Nfds = std::ffi::c_uint;
    #[cfg(not(target_os = "macos"))]
    type Nfds = std::ffi::c_ulong;
    const POLLIN: std::ffi::c_short = 0x0001;
    extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: std::ffi::c_int) -> std::ffi::c_int;
        fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, count: usize) -> isize;
    }

    let query: &[u8] = if via_tmux {
        b"\x1bPtmux;\x1b\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\x1b\\\x1b\\\x1b[c"
    } else {
        b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c"
    };
    let mut stdout = io::stdout();
    if stdout.write_all(query).is_err() || stdout.flush().is_err() {
        return false;
    }

    let deadline = Instant::now() + Duration::from_millis(120);
    let mut buf = Vec::with_capacity(128);
    let mut tmp = [0u8; 256];
    let mut last_read: Option<Instant> = None;

    while Instant::now() < deadline && buf.len() < 4096 {
        let rem_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, 20) as std::ffi::c_int;
        let mut pfd = PollFd { fd: 0, events: POLLIN, revents: 0 };
        let rc = unsafe { poll(&mut pfd as *mut PollFd, 1 as Nfds, rem_ms) };
        if rc > 0 && (pfd.revents & POLLIN) != 0 {
            let n = unsafe { read(0, tmp.as_mut_ptr() as *mut std::ffi::c_void, tmp.len()) };
            if n > 0 {
                buf.extend_from_slice(&tmp[..n as usize]);
                last_read = Some(Instant::now());
                if da1_response_complete(&buf) {
                    break;
                }
            } else {
                break;
            }
        } else if rc == 0 {
            if let Some(lr) = last_read {
                if lr.elapsed() >= Duration::from_millis(25) {
                    break;
                }
            }
        } else {
            break;
        }
    }
    parse_kitty_probe_response(&buf)
}

#[cfg(not(unix))]
fn probe_kitty_graphics_tty(_via_tmux: bool) -> bool {
    false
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
            XAxis::Time => "rel_time (s)",
            XAxis::Metric(m) => m.as_str(),
        }
    }

    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "step" | "steps" => XAxis::Step,
            "time" | "rel_time" | "sec" | "secs" | "wall" => XAxis::Time,
            _ => XAxis::Metric(s.trim().to_string()),
        }
    }
}

pub(crate) fn fmt_tick(v: f64) -> String {
    if !v.is_finite() {
        return "-".into();
    }
    let a = v.abs();
    if a < 1e-12 {
        return "0".into();
    }
    let trim_dot_zero = |s: String| -> String {
        if let Some((int_p, frac_p)) = s.split_once('.') {
            let trimmed = frac_p.trim_end_matches('0');
            if trimmed.is_empty() { int_p.to_string() } else { format!("{int_p}.{trimmed}") }
        } else {
            s
        }
    };
    if a >= 1_000_000_000.0 {
        return format!("{}B", trim_dot_zero(format!("{:.1}", v / 1_000_000_000.0)));
    }
    if a >= 1_000_000.0 {
        return format!("{}M", trim_dot_zero(format!("{:.1}", v / 1_000_000.0)));
    }
    if a >= 1_000.0 {
        return format!("{}k", trim_dot_zero(format!("{:.1}", v / 1_000.0)));
    }
    if a < 1e-3 {
        return format!("{v:.1e}");
    }
    if (v - v.round()).abs() < 1e-9 {
        return format!("{}", v.round() as i64);
    }
    if a >= 10.0 {
        trim_dot_zero(format!("{v:.2}"))
    } else if a >= 1.0 {
        trim_dot_zero(format!("{v:.3}"))
    } else {
        trim_dot_zero(format!("{v:.4}"))
    }
}

pub(crate) fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

pub(crate) fn resolve_export_path(custom: Option<&str>, default_stem: &str, ext: &str) -> PathBuf {
    if let Some(raw) = custom.map(str::trim).filter(|s| !s.is_empty()) {
        let p = expand_tilde_path(raw);
        if raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR) || p.is_dir() {
            return p.join(format!("{default_stem}.{ext}"));
        }
        return p;
    }
    PathBuf::from(format!("./{default_stem}.{ext}"))
}

#[derive(Debug, Clone)]
pub(crate) struct PlotPane {
    y_metric: String,
    x_axis: XAxis,
    title: Option<String>,
    x_range: Option<(f64, f64)>,
    y_range: Option<(f64, f64)>,
    zoom_stack: Vec<(Option<(f64, f64)>, Option<(f64, f64)>)>,
    is_media: bool,
}

impl PlotPane {
    fn new(y_metric: String, x_axis: XAxis) -> Self {
        Self {
            y_metric,
            x_axis,
            title: None,
            x_range: None,
            y_range: None,
            zoom_stack: Vec::new(),
            is_media: false,
        }
    }

    fn new_media(metric: String) -> Self {
        Self {
            y_metric: metric,
            x_axis: XAxis::Step,
            title: None,
            x_range: None,
            y_range: None,
            zoom_stack: Vec::new(),
            is_media: true,
        }
    }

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
    Table,
    Select(String),
    Show(String),
    Plot(Option<String>),
    NewPlot { y: String, x: Option<String> },
    XAxis(String),
    YAxis(String),
    XRange(Option<(f64, f64)>),
    YRange(Option<(f64, f64)>),
    Rename(String),
    Dup,
    Delete,
    Fold(Option<String>),
    Unfold(Option<String>),
    Diff,
    Media,
    Ema(f64),
    Preempted,
    Render(RenderMode),
    Theme(Option<String>),
    ThemeNew { name: String, as_json: bool },
    Palette(Option<String>),
    Vim(Option<bool>),
    Config,
    Keys(Option<String>),
    Set { key: String, val: String },
    Cache(Option<String>),
    LineWidth(Option<String>),
    Ssh(String),
    Dir(String),
    Wandb(String),
    Swanlab(String),
    Tensorboard(String),
    ExportPlot { fmt: String, path: Option<String> },
    ExportRun { run: String, metric: String, fmt: String },
    Copy,
    Refresh,
    Rate(u64),
    Error,
    Mouse(Option<bool>),
    Update,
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
        "table" => Ok(SlashCmd::Table),
        "filter" | "select" => {
            if rest.is_empty() {
                Ok(SlashCmd::Select("reset".into()))
            } else {
                Ok(SlashCmd::Select(rest.into()))
            }
        }
        "unfilter" => Ok(SlashCmd::Select("reset".into())),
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
        "xrange" | "xlim" => parse_range_arg(rest, "xrange").map(SlashCmd::XRange),
        "yrange" | "ylim" => parse_range_arg(rest, "yrange").map(SlashCmd::YRange),
        "rename" => {
            if rest.is_empty() { Err("usage: /rename <title>".into()) } else { Ok(SlashCmd::Rename(rest.into())) }
        }
        "dup" | "clone" => Ok(SlashCmd::Dup),
        "delete" | "rm" => Ok(SlashCmd::Delete),
        "fold" => Ok(SlashCmd::Fold(if rest.is_empty() { None } else { Some(rest.into()) })),
        "unfold" => Ok(SlashCmd::Unfold(if rest.is_empty() { None } else { Some(rest.into()) })),
        "diff" => Ok(SlashCmd::Diff),
        "media" | "images" | "videos" => Ok(SlashCmd::Media),
        "ema" => {
            let v: f64 = rest.parse().map_err(|_| "usage: /ema <0.0..0.99>".to_string())?;
            if !(0.0..1.0).contains(&v) {
                return Err("ema must be in [0.0, 0.99]".into());
            }
            Ok(SlashCmd::Ema(v))
        }
        "preempted" => Ok(SlashCmd::Preempted),
        "render" => match rest.to_ascii_lowercase().as_str() {
            "auto" => Ok(SlashCmd::Render(RenderMode::Auto)),
            "kitty" | "pixel" | "pixels" => Ok(SlashCmd::Render(RenderMode::Kitty)),
            "braille" => Ok(SlashCmd::Render(RenderMode::Braille)),
            "halfblock" | "block" | "plain" | "line" => Ok(SlashCmd::Render(RenderMode::HalfBlock)),
            _ => Err("usage: /render <auto|kitty|braille|halfblock>".into()),
        },
        "theme" => {
            if rest.is_empty() {
                Ok(SlashCmd::Theme(None))
            } else {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts[0].eq_ignore_ascii_case("new") {
                    if parts.len() < 2 {
                        Err("usage: /theme new <name> [toml|json]".into())
                    } else {
                        let name = parts[1].to_string();
                        let as_json = parts
                            .get(2)
                            .map(|f| matches!(f.to_ascii_lowercase().as_str(), "json" | "--json"))
                            .unwrap_or(false);
                        Ok(SlashCmd::ThemeNew { name, as_json })
                    }
                } else {
                    Ok(SlashCmd::Theme(Some(rest.into())))
                }
            }
        }
        "palette" => Ok(SlashCmd::Palette(if rest.is_empty() { None } else { Some(rest.into()) })),
        "vim" => match rest.to_ascii_lowercase().as_str() {
            "" | "toggle" => Ok(SlashCmd::Vim(None)),
            "on" | "true" | "1" => Ok(SlashCmd::Vim(Some(true))),
            "off" | "false" | "0" => Ok(SlashCmd::Vim(Some(false))),
            _ => Err("usage: /vim [on|off]".into()),
        },
        "config" => Ok(SlashCmd::Config),
        "keys" | "keybindings" => Ok(SlashCmd::Keys(if rest.is_empty() { None } else { Some(rest.into()) })),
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
        "cache" | "cache_dir" | "cache-dir" => {
            if rest.is_empty() {
                Ok(SlashCmd::Cache(None))
            } else {
                Ok(SlashCmd::Cache(Some(rest.into())))
            }
        }
        "linewidth" | "line_width" | "line-width" | "lw" => {
            if rest.is_empty() {
                Ok(SlashCmd::LineWidth(None))
            } else {
                Ok(SlashCmd::LineWidth(Some(rest.into())))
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
        "tensorboard" | "tensor-board" | "tb" => {
            if rest.is_empty() {
                Err("usage: /tensorboard <logdir|events.out.tfevents...>".into())
            } else {
                Ok(SlashCmd::Tensorboard(rest.into()))
            }
        }
        "export" => {
            let mut it = rest.splitn(2, char::is_whitespace);
            let first = it.next().unwrap_or("").trim();
            let tail = it.next().unwrap_or("").trim();
            let first_lc = first.to_ascii_lowercase();
            if matches!(first_lc.as_str(), "tsv" | "svg" | "png" | "jsonl") {
                let path = if tail.is_empty() { None } else { Some(tail.to_string()) };
                return Ok(SlashCmd::ExportPlot { fmt: first_lc, path });
            }
            let args: Vec<&str> = rest.split_whitespace().collect();
            match args.as_slice() {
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
                _ => Err("usage: /export <tsv|png|svg|jsonl> [path] or /export <run> <metric> [tsv|jsonl]".into()),
            }
        }
        "copy" => Ok(SlashCmd::Copy),
        "refresh" => Ok(SlashCmd::Refresh),
        "rate" | "sync" => parse_rate_secs(rest).map(SlashCmd::Rate),
        "error" | "errors" => Ok(SlashCmd::Error),
        "mouse" => match rest.to_ascii_lowercase().as_str() {
            "" | "toggle" => Ok(SlashCmd::Mouse(None)),
            "on" | "true" | "1" => Ok(SlashCmd::Mouse(Some(true))),
            "off" | "false" | "0" => Ok(SlashCmd::Mouse(Some(false))),
            _ => Err("usage: /mouse [on|off]".into()),
        },
        "update" => Ok(SlashCmd::Update),
        "help" | "?" => Ok(SlashCmd::Help),
        "quit" | "exit" | "q" => Ok(SlashCmd::Quit),
        other => Err(format!("unknown command '/{other}' (try /help)")),
    }
}

fn cmd_takes_args(cmd: &str) -> bool {
    matches!(
        cmd,
        "/filter"
            | "/select"
            | "/show"
            | "/plot"
            | "/newplot"
            | "/xaxis"
            | "/yaxis"
            | "/xrange"
            | "/yrange"
            | "/rename"
            | "/ema"
            | "/render"
            | "/theme"
            | "/palette"
            | "/set"
            | "/cache"
            | "/linewidth"
            | "/lw"
            | "/ssh"
            | "/dir"
            | "/wandb"
            | "/swanlab"
            | "/tensorboard"
            | "/tensor-board"
            | "/export"
            | "/rate"
    )
}

pub(crate) fn ghost_completion_suffix(typed: &str, suggestion: &str) -> Option<String> {
    if typed.is_empty() {
        return None;
    }
    let target = if !suggestion.contains(' ') && cmd_takes_args(suggestion) {
        format!("{suggestion} ")
    } else {
        suggestion.to_string()
    };
    if target.len() <= typed.len() {
        return None;
    }
    let typed_lc = typed.to_ascii_lowercase();
    if target.to_ascii_lowercase().starts_with(&typed_lc) && target.is_char_boundary(typed.len()) {
        Some(target[typed.len()..].to_string())
    } else {
        None
    }
}

fn split_match_prefix(suggestion: &str, typed: &str, max_w: usize) -> (String, String) {
    let display = truncate(suggestion, max_w);
    if !typed.is_empty() && display.to_ascii_lowercase().starts_with(&typed.to_ascii_lowercase()) {
        let n = typed.len().min(display.len());
        if display.is_char_boundary(n) {
            return (display[..n].to_string(), display[n..].to_string());
        }
    }
    (String::new(), display)
}

fn glob_match_chars(pat: &[char], txt: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

pub(crate) fn match_pattern(pattern: &str, text: &str) -> bool {
    let txt_lc = text.to_ascii_lowercase();
    let txt_chars: Vec<char> = txt_lc.chars().collect();
    for raw_branch in pattern.split('|') {
        let mut b = raw_branch.trim().to_ascii_lowercase();
        if b.is_empty() {
            continue;
        }
        let anchor_start = b.starts_with('^');
        if anchor_start {
            b.remove(0);
        }
        let anchor_end = b.ends_with('$');
        if anchor_end {
            b.pop();
        }
        b = b.replace(".*", "*").replace(".+", "?*");
        let has_wild = b.contains('*') || b.contains('?');
        let matched = if !anchor_start && !anchor_end && !has_wild {
            txt_lc.contains(&b)
        } else if !anchor_start && !anchor_end {
            let p: Vec<char> = b.chars().collect();
            glob_match_chars(&p, &txt_chars)
        } else {
            let mut full = String::new();
            if !anchor_start { full.push('*'); }
            full.push_str(&b);
            if !anchor_end { full.push('*'); }
            let p: Vec<char> = full.chars().collect();
            glob_match_chars(&p, &txt_chars)
        };
        if matched {
            return true;
        }
    }
    false
}

fn parse_config_cmp(expr: &str) -> Option<(&str, &str, &str)> {
    for op in ["!=", ">=", "<=", "=", ">", "<"] {
        if let Some(pos) = expr.find(op) {
            let key = expr[..pos].trim();
            let rhs = expr[pos + op.len()..].trim();
            if !key.is_empty() && !rhs.is_empty() && !key.contains(':') {
                let key = key.strip_prefix("config.").unwrap_or(key);
                return Some((key, op, rhs));
            }
        }
    }
    None
}

pub(crate) fn run_matches_expr(run: &RunInfo, expr: &str) -> bool {
    let e = expr.trim();
    if e.is_empty() {
        return false;
    }
    if let Some(tag) = e.strip_prefix("tag:") {
        return run.tags.iter().any(|t| match_pattern(tag, t));
    }
    if let Some(name) = e.strip_prefix("name:").or_else(|| e.strip_prefix("id:")) {
        return match_pattern(name, &run.id) || match_pattern(name, &format!("{}/{}", run.project, run.id));
    }
    if let Some(proj) = e.strip_prefix("project:").or_else(|| e.strip_prefix("proj:")) {
        return match_pattern(proj, &run.project);
    }
    if let Some(st) = e.strip_prefix("status:") {
        return match_pattern(st, &run.status);
    }
    if let Some((key, op, rhs)) = parse_config_cmp(e) {
        let mut kv = BTreeMap::new();
        flatten_json(&run.config, "", &mut kv);
        let val = kv
            .get(key)
            .or_else(|| kv.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v));
        let Some(val) = val else { return false; };
        if let (Ok(lv), Ok(rv)) = (val.trim().parse::<f64>(), rhs.trim().parse::<f64>()) {
            let eps = 1e-12 * lv.abs().max(rv.abs()).max(1.0);
            return match op {
                "=" => (lv - rv).abs() <= eps,
                "!=" => (lv - rv).abs() > eps,
                ">=" => lv >= rv - eps,
                "<=" => lv <= rv + eps,
                ">" => lv > rv + eps,
                "<" => lv < rv - eps,
                _ => false,
            };
        }
        return match op {
            "=" => val.eq_ignore_ascii_case(rhs) || match_pattern(rhs, val),
            "!=" => !(val.eq_ignore_ascii_case(rhs) || match_pattern(rhs, val)),
            _ => false,
        };
    }
    match_pattern(e, &run.id) || match_pattern(e, &format!("{}/{}", run.project, run.id))
}

pub(crate) fn apply_select_expr(
    runs: &[RunInfo],
    selected: &mut BTreeSet<String>,
    expr: &str,
) -> Result<usize, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("usage: /filter <all|none|tag:..|project:..|status:..|key=val|pat|+expr|-expr>".into());
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "all" | "*" => {
            selected.clear();
            for r in runs {
                selected.insert(r.run_dir.clone());
            }
            Ok(selected.len())
        }
        "none" | "clear" | "reset" => {
            selected.clear();
            Ok(0)
        }
        _ => {
            if let Some(sub) = trimmed.strip_prefix('+') {
                for r in runs.iter().filter(|r| run_matches_expr(r, sub)) {
                    selected.insert(r.run_dir.clone());
                }
            } else if let Some(sub) = trimmed.strip_prefix('-') {
                for r in runs.iter().filter(|r| run_matches_expr(r, sub)) {
                    selected.remove(&r.run_dir);
                }
            } else {
                selected.clear();
                for r in runs.iter().filter(|r| run_matches_expr(r, trimmed)) {
                    selected.insert(r.run_dir.clone());
                }
            }
            Ok(selected.len())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CmdContext {
    Home { has_runs: bool },
    WorkspaceSidebar,
    WorkspacePlot,
    Fullscreen,
}

fn cmd_entry(name: &str) -> Option<(&'static str, &'static str)> {
    COMMANDS.iter().copied().find(|(c, _)| *c == name)
}

fn parse_range_arg(rest: &str, cmd: &str) -> Result<Option<(f64, f64)>, String> {
    let t = rest.trim();
    if t.is_empty() || matches!(t.to_ascii_lowercase().as_str(), "auto" | "reset" | "none") {
        return Ok(None);
    }
    let parts: Vec<&str> = t.split_whitespace().collect();
    if parts.len() != 2 {
        return Err(format!("usage: /{cmd} <min> <max> or /{cmd} auto"));
    }
    let lo: f64 = parts[0].parse().map_err(|_| format!("usage: /{cmd} <min> <max> or /{cmd} auto"))?;
    let hi: f64 = parts[1].parse().map_err(|_| format!("usage: /{cmd} <min> <max> or /{cmd} auto"))?;
    if !lo.is_finite() || !hi.is_finite() || lo >= hi {
        return Err(format!("/{cmd}: min must be finite and less than max"));
    }
    Ok(Some((lo, hi)))
}

pub(crate) fn config_table_columns(runs: &[RunInfo], diff_only: bool) -> (Vec<String>, Vec<String>) {
    let mut cfg_keys = BTreeSet::new();
    let mut sum_keys = BTreeSet::new();
    let mut per_run_cfg: Vec<BTreeMap<String, String>> = Vec::with_capacity(runs.len());
    for r in runs {
        let mut cm = BTreeMap::new();
        flatten_json(&r.config, "", &mut cm);
        for k in cm.keys() {
            cfg_keys.insert(k.clone());
        }
        per_run_cfg.push(cm);
        let mut sm = BTreeMap::new();
        flatten_json(&r.summary, "", &mut sm);
        for k in sm.keys() {
            sum_keys.insert(k.clone());
        }
    }
    let differs = |k: &String| {
        let vals: BTreeSet<Option<&String>> = per_run_cfg.iter().map(|m| m.get(k)).collect();
        vals.len() > 1
    };
    let cfg_cols: Vec<String> = if diff_only && runs.len() > 1 {
        cfg_keys.into_iter().filter(differs).collect()
    } else {
        // The keys that differ between the runs come first: among many columns they are the ones to look at.
        let (mut cols, same): (Vec<String>, Vec<String>) = cfg_keys.into_iter().partition(differs);
        cols.extend(same);
        cols
    };
    (cfg_cols, sum_keys.into_iter().collect())
}

pub(crate) fn allowed_commands(ctx: CmdContext) -> Vec<(&'static str, &'static str)> {
    let names: Vec<&'static str> = match ctx {
        CmdContext::Home { has_runs } => {
            let mut v = Vec::new();
            if has_runs {
                v.push("/ls");
            }
            v.extend([
                "/dir", "/ssh", "/wandb", "/swanlab", "/tensorboard", "/tensor-board", "/theme", "/palette",
                "/vim", "/config", "/keys", "/set", "/cache", "/linewidth", "/rate", "/error", "/mouse", "/update", "/help",
                "/quit",
            ]);
            v
        }
        CmdContext::WorkspaceSidebar => vec![
            "/filter", "/table", "/show", "/plot", "/diff", "/media", "/newplot", "/fold", "/unfold",
            "/delete", "/ema", "/preempted", "/render", "/refresh", "/rate", "/error", "/ls",
            "/dir", "/ssh", "/wandb", "/swanlab", "/tensorboard", "/tensor-board", "/theme", "/palette", "/vim",
            "/config", "/keys", "/set", "/cache", "/linewidth", "/mouse", "/update", "/help", "/quit",
        ],
        CmdContext::WorkspacePlot => COMMANDS.iter().map(|(c, _)| *c).collect(),
        CmdContext::Fullscreen => vec![
            "/ema", "/xaxis", "/yaxis", "/xrange", "/yrange", "/rename", "/export", "/copy",
            "/dup", "/delete", "/fold", "/unfold", "/preempted", "/render", "/filter", "/table",
            "/refresh", "/rate", "/error", "/theme", "/palette", "/vim", "/mouse", "/help",
            "/quit", "/ls", "/plot", "/newplot", "/diff", "/media", "/show", "/config", "/keys", "/set", "/cache", "/linewidth", "/dir",
            "/ssh", "/wandb", "/swanlab", "/tensorboard", "/tensor-board", "/update",
        ],
    };
    names.into_iter().filter_map(cmd_entry).collect()
}

#[cfg(test)]
pub(crate) fn autocomplete(
    input: &str,
    runs: &[String],
    metrics: &[String],
    themes: &[String],
) -> Vec<Suggestion> {
    autocomplete_with_meta(input, runs, metrics, themes, &[], &[], &[], CmdContext::WorkspacePlot, false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn autocomplete_with_meta(
    input: &str,
    runs: &[String],
    metrics: &[String],
    themes: &[String],
    tags: &[String],
    projects: &[String],
    config_keys: &[String],
    ctx: CmdContext,
    has_filter: bool,
) -> Vec<Suggestion> {
    let raw = input.trim_start();
    if !raw.starts_with('/') {
        return Vec::new();
    }
    let allowed = allowed_commands(ctx);
    if !raw.contains(' ') {
        let lower = raw.to_ascii_lowercase();
        return allowed
            .into_iter()
            .filter(|(c, _)| c.starts_with(&lower))
            .map(|(c, d)| Suggestion { text: c.into(), desc: d.into() })
            .collect();
    }

    let trailing_space = raw.ends_with(' ');
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let cmd = tokens[0].to_ascii_lowercase();
    let check_cmd = match cmd.as_str() {
        "/select" => "/filter",
        "/xlim" => "/xrange",
        "/ylim" => "/yrange",
        "/sync" => "/rate",
        other => other,
    };
    if !allowed.iter().any(|(c, _)| *c == check_cmd) {
        return Vec::new();
    }
    let cur_arg = |pos: usize| if trailing_space { "" } else { tokens.get(pos).copied().unwrap_or("") };

    match cmd.as_str() {
        "/fold" | "/unfold" => {
            let p = cur_arg(1).to_ascii_lowercase();
            let mut secs = BTreeSet::new();
            for m in metrics {
                if let Some((pref, _)) = m.split_once('/') {
                    if !pref.is_empty() {
                        secs.insert(pref.to_string());
                    }
                } else {
                    secs.insert("metrics".to_string());
                }
            }
            let mut opts: Vec<String> = vec!["all".into()];
            opts.extend(secs);
            opts.into_iter()
                .filter(|s| s.to_ascii_lowercase().contains(&p))
                .take(6)
                .map(|s| Suggestion { text: format!("{cmd} {s}"), desc: "section".into() })
                .collect()
        }
        "/plot" | "/yaxis" | "/newplot" => {
            let p = cur_arg(1).to_ascii_lowercase();
            metrics
                .iter()
                .filter(|m| m.to_ascii_lowercase().contains(&p))
                .take(6)
                .map(|m| Suggestion { text: format!("{cmd} {m}"), desc: "metric".into() })
                .collect()
        }
        "/xaxis" => {
            let p = cur_arg(1).to_ascii_lowercase();
            let mut opts: Vec<String> = vec!["step".into(), "time".into()];
            opts.extend(metrics.iter().cloned());
            opts.into_iter()
                .filter(|o| o.to_ascii_lowercase().contains(&p))
                .take(6)
                .map(|o| Suggestion { text: format!("/xaxis {o}"), desc: "x-axis".into() })
                .collect()
        }
        "/filter" | "/select" => {
            let raw_arg = cur_arg(1);
            let (sign, body) = if let Some(b) = raw_arg.strip_prefix('+') {
                ("+", b)
            } else if let Some(b) = raw_arg.strip_prefix('-') {
                ("-", b)
            } else {
                ("", raw_arg)
            };
            let p = body.to_ascii_lowercase();
            let mut opts: Vec<(String, String)> = Vec::new();
            if sign.is_empty() {
                if has_filter {
                    opts.push(("reset".into(), "clear active filter".into()));
                }
                opts.push(("all".into(), "select all runs".into()));
                opts.push(("none".into(), "clear selection".into()));
                if !has_filter {
                    opts.push(("reset".into(), "clear active filter".into()));
                }
            }
            for t in tags {
                opts.push((format!("{sign}tag:{t}"), "tag".into()));
            }
            for pr in projects {
                opts.push((format!("{sign}project:{pr}"), "project".into()));
            }
            for st in ["running", "finished", "preempted", "crashed"] {
                opts.push((format!("{sign}status:{st}"), "status".into()));
            }
            for k in config_keys {
                opts.push((format!("{sign}{k}="), "config key".into()));
            }
            if p.is_empty() || "name:".starts_with(&p) {
                opts.push((format!("{sign}name:"), "filter by run name".into()));
            }
            for r in runs {
                if p.starts_with("name:") {
                    opts.push((format!("{sign}name:{r}"), "run name".into()));
                } else if p.starts_with("id:") {
                    opts.push((format!("{sign}id:{r}"), "run id".into()));
                } else {
                    opts.push((format!("{sign}{r}"), "run".into()));
                }
            }
            opts.into_iter()
                .filter(|(val, _)| {
                    let v_lc = val.to_ascii_lowercase();
                    let body_lc = v_lc.trim_start_matches(['+', '-']);
                    v_lc.starts_with(&raw_arg.to_ascii_lowercase()) || body_lc.contains(&p)
                })
                .take(6)
                .map(|(val, desc)| Suggestion { text: format!("{cmd} {val}"), desc })
                .collect()
        }
        "/show" => {
            let p = cur_arg(1).to_ascii_lowercase();
            runs.iter()
                .filter(|r| r.to_ascii_lowercase().contains(&p))
                .take(6)
                .map(|r| Suggestion { text: format!("/show {r}"), desc: "run".into() })
                .collect()
        }
        "/theme" => {
            let p = cur_arg(1).to_ascii_lowercase();
            themes
                .iter()
                .filter(|t| t.to_ascii_lowercase().contains(&p))
                .map(|t| Suggestion { text: format!("/theme {t}"), desc: "theme".into() })
                .collect()
        }
        "/palette" => {
            let p = cur_arg(1).to_ascii_lowercase();
            let mut opts: Vec<(String, String)> = builtin_palettes()
                .into_iter()
                .map(|bp| (bp.name.to_string(), bp.desc.to_string()))
                .collect();
            for t in themes {
                if !opts.iter().any(|(n, _)| n.eq_ignore_ascii_case(t)) {
                    opts.push((t.clone(), "theme palette".into()));
                }
            }
            opts.into_iter()
                .filter(|(n, _)| n.to_ascii_lowercase().contains(&p))
                .map(|(n, d)| Suggestion { text: format!("/palette {n}"), desc: d })
                .collect()
        }
        "/vim" => {
            let p = cur_arg(1).to_ascii_lowercase();
            [("on", "enable hjkl/G/Ctrl-d/u/:"), ("off", "arrows only (default)")]
                .iter()
                .filter(|(v, _)| v.starts_with(&p))
                .map(|(v, d)| Suggestion { text: format!("/vim {v}"), desc: (*d).into() })
                .collect()
        }
        "/render" => {
            let p = cur_arg(1).to_ascii_lowercase();
            ["auto", "kitty", "braille", "halfblock"]
                .iter()
                .filter(|m| m.starts_with(&p))
                .map(|m| Suggestion { text: format!("/render {m}"), desc: "renderer".into() })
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
                        .take(6)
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
        "/xrange" | "/xlim" | "/yrange" | "/ylim" => {
            let p = cur_arg(1).to_ascii_lowercase();
            if "auto".starts_with(&p) {
                vec![Suggestion { text: format!("{cmd} auto"), desc: "reset to auto bounds".into() }]
            } else {
                Vec::new()
            }
        }
        "/rate" | "/sync" => {
            let p = cur_arg(1).to_ascii_lowercase();
            [("5s", "every 5 seconds"), ("15s", "every 15 seconds"), ("30s", "every 30 seconds"), ("1m", "every minute"), ("off", "manual-only (/refresh)")]
                .iter()
                .filter(|(v, _)| v.starts_with(&p))
                .map(|(v, d)| Suggestion { text: format!("{cmd} {v}"), desc: (*d).into() })
                .collect()
        }
        "/mouse" => {
            let p = cur_arg(1).to_ascii_lowercase();
            [("off", "drag to select & copy text"), ("on", "click & scroll enabled")]
                .iter()
                .filter(|(v, _)| v.starts_with(&p))
                .map(|(v, d)| Suggestion { text: format!("/mouse {v}"), desc: (*d).into() })
                .collect()
        }
        "/ema" => {
            let p = cur_arg(1).to_ascii_lowercase();
            [("0.0", "raw (no smoothing)"), ("0.3", "light smoothing"), ("0.6", "medium smoothing"), ("0.85", "heavy smoothing")]
                .iter()
                .filter(|(v, _)| v.starts_with(&p))
                .map(|(v, d)| Suggestion { text: format!("/ema {v}"), desc: (*d).into() })
                .collect()
        }
        "/export" => {
            let arg_idx = if trailing_space { tokens.len() } else { tokens.len().saturating_sub(1) };
            match arg_idx {
                1 => {
                    let p = cur_arg(1).to_ascii_lowercase();
                    let mut out: Vec<Suggestion> = ["tsv", "png", "svg", "jsonl"]
                        .iter()
                        .filter(|f| f.starts_with(&p))
                        .map(|f| Suggestion { text: format!("/export {f}"), desc: "focused plot [path]".into() })
                        .collect();
                    for r in runs.iter().filter(|r| r.to_ascii_lowercase().contains(&p)).take(2) {
                        out.push(Suggestion { text: format!("/export {r} "), desc: "run".into() });
                    }
                    out.truncate(6);
                    out
                }
                2 => {
                    let first = tokens.get(1).copied().unwrap_or("");
                    let first_lc = first.to_ascii_lowercase();
                    if matches!(first_lc.as_str(), "tsv" | "png" | "svg" | "jsonl") {
                        let p = cur_arg(2);
                        if p.is_empty() {
                            vec![
                                Suggestion { text: format!("/export {first_lc} ./exports/plot.{first_lc}"), desc: "custom path".into() },
                                Suggestion { text: format!("/export {first_lc} ~/Desktop/plot.{first_lc}"), desc: "Desktop path".into() },
                            ]
                        } else {
                            Vec::new()
                        }
                    } else {
                        let p = cur_arg(2).to_ascii_lowercase();
                        metrics
                            .iter()
                            .filter(|m| m.to_ascii_lowercase().contains(&p))
                            .take(6)
                            .map(|m| Suggestion { text: format!("/export {first} {m}"), desc: "metric".into() })
                            .collect()
                    }
                }
                3 => {
                    let (run, metric) = (tokens.get(1).copied().unwrap_or(""), tokens.get(2).copied().unwrap_or(""));
                    if matches!(run.to_ascii_lowercase().as_str(), "tsv" | "png" | "svg" | "jsonl") {
                        return Vec::new();
                    }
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
    surface_rgb: (u8, u8, u8),
    surface_focus_rgb: (u8, u8, u8),
    grid_rgb: (u8, u8, u8),
    axis_rgb: (u8, u8, u8),
    palette_rgb: Vec<(u8, u8, u8)>,
    canvas_bg: Color,
    surface_bg: Color,
    surface_focus_bg: Color,
    row_hi_bg: Color,
    border: Color,
    border_focus: Color,
    fg: Color,
    muted: Color,
    accent: Color,
    filter_accent: Color,
    green: Color,
    red: Color,
    palette: Vec<Color>,
    no_color: bool,
}

fn lift_rgb((r, g, b): (u8, u8, u8), dr: u8, dg: u8, db: u8) -> Color {
    Color::Rgb(r.saturating_add(dr), g.saturating_add(dg), b.saturating_add(db))
}

fn sink_rgb((r, g, b): (u8, u8, u8), dr: u8, dg: u8, db: u8) -> Color {
    Color::Rgb(r.saturating_sub(dr), g.saturating_sub(dg), b.saturating_sub(db))
}

impl ThemeColors {
    #[cfg(test)]
    fn from_theme(t: &Theme, no_color: bool) -> Self {
        Self::from_theme_and_palette(t, None, no_color)
    }

    fn from_theme_and_palette(t: &Theme, palette_override: Option<&str>, no_color: bool) -> Self {
        if no_color {
            return Self {
                name: t.name.clone(),
                surface_rgb: (25, 25, 28),
                surface_focus_rgb: (31, 31, 36),
                grid_rgb: (42, 42, 46),
                axis_rgb: (78, 78, 84),
                palette_rgb: DARK_TERM_PALETTE.to_vec(),
                canvas_bg: Color::Reset,
                surface_bg: Color::Reset,
                surface_focus_bg: Color::Reset,
                row_hi_bg: Color::Reset,
                border: Color::Reset,
                border_focus: Color::Reset,
                fg: Color::Reset,
                muted: Color::Reset,
                accent: Color::Reset,
                filter_accent: Color::Reset,
                green: Color::Reset,
                red: Color::Reset,
                palette: vec![Color::Reset],
                no_color: true,
            };
        }
        let bg_rgb = parse_hex_rgb(&t.bg).unwrap_or((15, 18, 24));
        let lum = (0.299 * bg_rgb.0 as f64 + 0.587 * bg_rgb.1 as f64 + 0.114 * bg_rgb.2 as f64) / 255.0;
        let is_light = lum > 0.5;
        let rgb = |hex: &str, fb: (u8, u8, u8)| {
            let (r, g, b) = parse_hex_rgb(hex).unwrap_or(fb);
            Color::Rgb(r, g, b)
        };
        let resolved_hex = resolve_palette(t, palette_override);
        let parsed_rgb: Vec<(u8, u8, u8)> = resolved_hex.iter().filter_map(|h| parse_hex_rgb(h)).collect();
        let palette_rgb = if !parsed_rgb.is_empty() {
            parsed_rgb
        } else if is_light {
            PALETTE.to_vec()
        } else {
            DARK_TERM_PALETTE.to_vec()
        };
        let palette: Vec<Color> = palette_rgb.iter().map(|&(r, g, b)| Color::Rgb(r, g, b)).collect();
        let is_midnight = t.name.eq_ignore_ascii_case("midnight");
        let base = if is_midnight { (18, 18, 18) } else { bg_rgb };
        let surface_rgb = t
            .surface
            .as_deref()
            .and_then(parse_hex_rgb)
            .unwrap_or_else(|| {
                if is_midnight {
                    (25, 25, 28)
                } else if is_light {
                    (base.0.saturating_sub(7), base.1.saturating_sub(8), base.2.saturating_sub(10))
                } else {
                    (base.0.saturating_add(7), base.1.saturating_add(8), base.2.saturating_add(11))
                }
            });
        let surface_focus_rgb = t
            .surface_focus
            .as_deref()
            .and_then(parse_hex_rgb)
            .unwrap_or_else(|| {
                if is_midnight {
                    (31, 31, 36)
                } else if is_light {
                    (base.0.saturating_sub(14), base.1.saturating_sub(16), base.2.saturating_sub(19))
                } else {
                    (base.0.saturating_add(14), base.1.saturating_add(16), base.2.saturating_add(21))
                }
            });
        let grid_rgb = if is_light {
            (surface_rgb.0.saturating_sub(20), surface_rgb.1.saturating_sub(20), surface_rgb.2.saturating_sub(20))
        } else {
            (surface_rgb.0.saturating_add(18), surface_rgb.1.saturating_add(19), surface_rgb.2.saturating_add(22))
        };
        let axis_rgb = if is_light {
            (surface_rgb.0.saturating_sub(66), surface_rgb.1.saturating_sub(66), surface_rgb.2.saturating_sub(66))
        } else {
            (surface_rgb.0.saturating_add(50), surface_rgb.1.saturating_add(52), surface_rgb.2.saturating_add(58))
        };
        Self {
            name: t.name.clone(),
            surface_rgb,
            surface_focus_rgb,
            grid_rgb,
            axis_rgb,
            palette_rgb,
            canvas_bg: Color::Rgb(base.0, base.1, base.2),
            surface_bg: Color::Rgb(surface_rgb.0, surface_rgb.1, surface_rgb.2),
            surface_focus_bg: Color::Rgb(surface_focus_rgb.0, surface_focus_rgb.1, surface_focus_rgb.2),
            row_hi_bg: t
                .row_highlight
                .as_deref()
                .and_then(parse_hex_rgb)
                .map(|(r, g, b)| Color::Rgb(r, g, b))
                .unwrap_or_else(|| {
                    if is_midnight {
                        Color::Rgb(40, 40, 46)
                    } else if is_light {
                        sink_rgb(base, 22, 25, 30)
                    } else {
                        lift_rgb(base, 22, 26, 34)
                    }
                }),
            border: if is_midnight {
                Color::Rgb(47, 47, 47)
            } else {
                rgb(&t.border, if is_light { (208, 212, 218) } else { (47, 47, 47) })
            },
            border_focus: if is_midnight {
                Color::Rgb(85, 85, 85)
            } else {
                rgb(&t.accent, (96, 165, 250))
            },
            fg: if is_midnight {
                Color::Rgb(240, 240, 240)
            } else {
                rgb(&t.fg, if is_light { (62, 73, 82) } else { (240, 240, 240) })
            },
            muted: if is_midnight {
                Color::Rgb(118, 118, 118)
            } else {
                rgb(&t.muted, if is_light { (100, 112, 122) } else { (118, 118, 118) })
            },
            accent: rgb(&t.accent, if is_light { (37, 99, 235) } else { (96, 165, 250) }),
            filter_accent: t
                .filter_accent
                .as_deref()
                .and_then(parse_hex_rgb)
                .map(|(r, g, b)| Color::Rgb(r, g, b))
                .unwrap_or(Color::Rgb(229, 165, 75)),
            green: if is_light { Color::Rgb(13, 148, 136) } else { Color::Rgb(45, 212, 191) },
            red: if is_light { Color::Rgb(190, 24, 93) } else { Color::Rgb(244, 114, 182) },
            palette,
            no_color: false,
        }
    }

    fn series(&self, idx: usize) -> Color {
        self.palette[idx % self.palette.len()]
    }

    fn series_rgb(&self, idx: usize) -> (u8, u8, u8) {
        self.palette_rgb[idx % self.palette_rgb.len()]
    }

    fn status_badge(&self, status: &str) -> (&'static str, Color) {
        let col = |rgb: (u8, u8, u8)| {
            if self.no_color { Color::Reset } else { Color::Rgb(rgb.0, rgb.1, rgb.2) }
        };
        match status {
            "running" => ("◉", col((52, 211, 153))),
            "finished" => ("✓", col((74, 222, 128))),
            "preempted" => ("↻", col((245, 158, 11))),
            "crashed" => ("✕", col((239, 68, 68))),
            _ => ("○", self.muted),
        }
    }
}

pub(crate) struct RgbaCanvas {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) pixels: Vec<u8>,
}

impl RgbaCanvas {
    pub(crate) fn new(width: usize, height: usize, bg: (u8, u8, u8)) -> Self {
        let (w, h) = (width.max(4), height.max(4));
        let mut pixels = Vec::with_capacity(w * h * 4);
        for _ in 0..(w * h) {
            pixels.extend_from_slice(&[bg.0, bg.1, bg.2, 255]);
        }
        Self { width: w, height: h, pixels }
    }

    fn blend_px(&mut self, x: isize, y: isize, rgb: (u8, u8, u8), alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as isize || y >= self.height as isize || alpha <= 0.0 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let idx = (y as usize * self.width + x as usize) * 4;
        let inv = 1.0 - a;
        self.pixels[idx] = (rgb.0 as f32 * a + self.pixels[idx] as f32 * inv).round() as u8;
        self.pixels[idx + 1] = (rgb.1 as f32 * a + self.pixels[idx + 1] as f32 * inv).round() as u8;
        self.pixels[idx + 2] = (rgb.2 as f32 * a + self.pixels[idx + 2] as f32 * inv).round() as u8;
        self.pixels[idx + 3] = 255;
    }

    fn hline(&mut self, y: usize, rgb: (u8, u8, u8)) {
        for x in 0..self.width {
            self.blend_px(x as isize, y as isize, rgb, 1.0);
        }
    }

    fn vline(&mut self, x: usize, rgb: (u8, u8, u8)) {
        for y in 0..self.height {
            self.blend_px(x as isize, y as isize, rgb, 1.0);
        }
    }

    /// Crisp anti-aliased line segment using symmetric 1px distance-to-segment coverage.
    #[cfg(test)]
    pub(crate) fn draw_aa_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: (u8, u8, u8), radius: f32) {
        let max_d = radius + 0.5;
        let max_d_sq = max_d * max_d;
        let pad = (max_d + 0.5).ceil() as isize;
        let min_x = (x0.min(x1).floor() as isize - pad).max(0);
        let max_x = (x0.max(x1).ceil() as isize + pad).min(self.width as isize - 1);
        let min_y = (y0.min(y1).floor() as isize - pad).max(0);
        let max_y = (y0.max(y1).ceil() as isize + pad).min(self.height as isize - 1);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len_sq = dx * dx + dy * dy;

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let (fx, fy) = (px as f32, py as f32);
                let t = if len_sq > 1e-6 {
                    (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dpx = fx - (x0 + t * dx);
                let dpy = fy - (y0 + t * dy);
                let dist_sq = dpx * dpx + dpy * dpy;
                if dist_sq < max_d_sq {
                    let cov = (max_d - dist_sq.sqrt()).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_px(px, py, rgb, cov);
                    }
                }
            }
        }
    }

    fn composite_coverage(&mut self, cov_buf: &[u8], rgb: (u8, u8, u8)) {
        self.composite_coverage_at(0, 0, self.width, self.height, cov_buf, rgb);
    }

    fn composite_coverage_at(
        &mut self,
        ox: usize,
        oy: usize,
        cw: usize,
        ch: usize,
        cov_buf: &[u8],
        rgb: (u8, u8, u8),
    ) {
        let (sr, sg, sb) = (rgb.0 as u32, rgb.1 as u32, rgb.2 as u32);
        for ly in 0..ch {
            let gy = oy + ly;
            if gy >= self.height {
                break;
            }
            let src_row = ly * cw;
            let dst_row = gy * self.width;
            for lx in 0..cw {
                let c = cov_buf[src_row + lx];
                if c == 0 {
                    continue;
                }
                let gx = ox + lx;
                if gx >= self.width {
                    break;
                }
                let idx = (dst_row + gx) * 4;
                if c == 255 {
                    self.pixels[idx] = rgb.0;
                    self.pixels[idx + 1] = rgb.1;
                    self.pixels[idx + 2] = rgb.2;
                    self.pixels[idx + 3] = 255;
                } else {
                    let a = c as u32;
                    let inv = 255 - a;
                    self.pixels[idx] = ((sr * a + self.pixels[idx] as u32 * inv + 127) / 255) as u8;
                    self.pixels[idx + 1] = ((sg * a + self.pixels[idx + 1] as u32 * inv + 127) / 255) as u8;
                    self.pixels[idx + 2] = ((sb * a + self.pixels[idx + 2] as u32 * inv + 127) / 255) as u8;
                    self.pixels[idx + 3] = 255;
                }
            }
        }
    }

    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, rgb: (u8, u8, u8)) {
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        for py in y..y1 {
            let row = py * self.width;
            for px in x..x1 {
                let idx = (row + px) * 4;
                self.pixels[idx] = rgb.0;
                self.pixels[idx + 1] = rgb.1;
                self.pixels[idx + 2] = rgb.2;
                self.pixels[idx + 3] = 255;
            }
        }
    }

    fn stroke_rect(&mut self, x: usize, y: usize, w: usize, h: usize, thickness: usize, rgb: (u8, u8, u8)) {
        if w == 0 || h == 0 || thickness == 0 {
            return;
        }
        let t = thickness.min(w).min(h);
        self.fill_rect(x, y, w, t, rgb);
        self.fill_rect(x, y + h - t, w, t, rgb);
        self.fill_rect(x, y, t, h, rgb);
        self.fill_rect(x + w - t, y, t, h, rgb);
    }

    fn hline_dashed(&mut self, x: usize, y: usize, w: usize, dash: usize, gap: usize, rgb: (u8, u8, u8)) {
        if y >= self.height || dash == 0 {
            return;
        }
        let period = dash + gap;
        let x1 = (x + w).min(self.width);
        let row = y * self.width;
        for px in x..x1 {
            if (px - x) % period < dash {
                let idx = (row + px) * 4;
                self.pixels[idx] = rgb.0;
                self.pixels[idx + 1] = rgb.1;
                self.pixels[idx + 2] = rgb.2;
                self.pixels[idx + 3] = 255;
            }
        }
    }

    fn draw_text_5x7(&mut self, x: usize, y: usize, text: &str, scale: usize, rgb: (u8, u8, u8)) {
        let s = scale.max(1);
        let adv = 6 * s;
        let mut cx = x;
        for ch in text.chars() {
            let glyph = bitmap_glyph_5x7(ch);
            for (row_i, &bits) in glyph.iter().enumerate() {
                for col_i in 0..5usize {
                    if (bits >> (4 - col_i)) & 1 != 0 {
                        self.fill_rect(cx + col_i * s, y + row_i * s, s, s, rgb);
                    }
                }
            }
            cx += adv;
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_aa_dashed_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        rgb: (u8, u8, u8),
        radius: f32,
        style: LineStyle,
        arc_offset: &mut f32,
    ) {
        let seg_len = (x1 - x0).hypot(y1 - y0);
        if style == LineStyle::Solid || seg_len < 1e-3 {
            self.draw_aa_line(x0, y0, x1, y1, rgb, radius);
            *arc_offset += seg_len;
            return;
        }
        let step = 1.5f32;
        let mut t = 0.0f32;
        let mut run_start: Option<f32> = None;
        while t < seg_len {
            let s = *arc_offset + t;
            if dash_pattern_on(style, s) {
                if run_start.is_none() {
                    run_start = Some(t);
                }
            } else if let Some(st) = run_start.take() {
                let a = st / seg_len;
                let b = t / seg_len;
                self.draw_aa_line(
                    x0 + (x1 - x0) * a,
                    y0 + (y1 - y0) * a,
                    x0 + (x1 - x0) * b,
                    y0 + (y1 - y0) * b,
                    rgb,
                    radius,
                );
            }
            t += step;
        }
        if let Some(st) = run_start {
            let a = st / seg_len;
            self.draw_aa_line(x0 + (x1 - x0) * a, y0 + (y1 - y0) * a, x1, y1, rgb, radius);
        }
        *arc_offset += seg_len;
    }
}

fn dash_pattern_on(style: LineStyle, s: f32) -> bool {
    match style {
        LineStyle::Solid => true,
        LineStyle::Dashed => (s % 14.0) < 8.5,
        LineStyle::Dotted => (s % 7.0) < 2.8,
        LineStyle::DashDot => {
            let m = s % 19.0;
            m < 8.5 || (12.0..15.0).contains(&m)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_aa_line_cov(
    cov_buf: &mut [u8],
    width: usize,
    height: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
) {
    // Tight AA edge (0.38px on 1x displays, 0.45px on 2x Retina) + gamma-aware coverage shaping
    // so diagonal curves stay razor-sharp and solid without soft blurry halos.
    let aa_w = if radius <= 0.60 { 0.38f32 } else { 0.45f32 };
    let max_d = radius + aa_w * 0.5;
    let max_d_sq = max_d * max_d;
    let pad = (max_d + 0.5).ceil() as isize;
    let min_x = (x0.min(x1).floor() as isize - pad).max(0);
    let max_x = (x0.max(x1).ceil() as isize + pad).min(width as isize - 1);
    let min_y = (y0.min(y1).floor() as isize - pad).max(0);
    let max_y = (y0.max(y1).ceil() as isize + pad).min(height as isize - 1);
    let (dx, dy) = (x1 - x0, y1 - y0);
    let len_sq = dx * dx + dy * dy;

    for py in min_y..=max_y {
        let row_off = py as usize * width;
        let fy = py as f32;
        for px in min_x..=max_x {
            let fx = px as f32;
            let t = if len_sq > 1e-6 {
                (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let dpx = fx - (x0 + t * dx);
            let dpy = fy - (y0 + t * dy);
            let dist_sq = dpx * dpx + dpy * dpy;
            if dist_sq < max_d_sq {
                let raw_cov = ((max_d - dist_sq.sqrt()) / aa_w).clamp(0.0, 1.0);
                let cov = if raw_cov >= 1.0 { 1.0 } else { raw_cov.powf(0.85) };
                let c_u8 = (cov * 255.0 + 0.5) as u8;
                let idx = row_off + px as usize;
                if c_u8 > cov_buf[idx] {
                    cov_buf[idx] = c_u8;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_aa_dashed_line_cov(
    cov_buf: &mut [u8],
    width: usize,
    height: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
    style: LineStyle,
    arc_offset: &mut f32,
) {
    let seg_len = (x1 - x0).hypot(y1 - y0);
    if style == LineStyle::Solid || seg_len < 1e-3 {
        draw_aa_line_cov(cov_buf, width, height, x0, y0, x1, y1, radius);
        *arc_offset += seg_len;
        return;
    }
    let step = 1.5f32;
    let mut t = 0.0f32;
    let mut run_start: Option<f32> = None;
    while t < seg_len {
        let s = *arc_offset + t;
        if dash_pattern_on(style, s) {
            if run_start.is_none() {
                run_start = Some(t);
            }
        } else if let Some(st) = run_start.take() {
            let a = st / seg_len;
            let b = t / seg_len;
            draw_aa_line_cov(
                cov_buf,
                width,
                height,
                x0 + (x1 - x0) * a,
                y0 + (y1 - y0) * a,
                x0 + (x1 - x0) * b,
                y0 + (y1 - y0) * b,
                radius,
            );
        }
        t += step;
    }
    if let Some(st) = run_start {
        let a = st / seg_len;
        draw_aa_line_cov(cov_buf, width, height, x0 + (x1 - x0) * a, y0 + (y1 - y0) * a, x1, y1, radius);
    }
    *arc_offset += seg_len;
}

pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// The marks that give a placeholder cell its row and its column, in the order of the Kitty graphics protocol
/// (`rowcolumn-diacritics.txt`): an image of at most 297 x 297 cells.
const KITTY_DIACRITICS: [char; 297] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}', '\u{0346}', '\u{034A}',
    '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}', '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}',
    '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}', '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}',
    '\u{0483}', '\u{0484}', '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}', '\u{05A8}', '\u{05A9}',
    '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}', '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}',
    '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}', '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}',
    '\u{06D7}', '\u{06D8}', '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}', '\u{0735}', '\u{0736}',
    '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}', '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}',
    '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}', '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}',
    '\u{0818}', '\u{0819}', '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}', '\u{082D}', '\u{0951}',
    '\u{0953}', '\u{0954}', '\u{0F82}', '\u{0F83}', '\u{0F86}', '\u{0F87}', '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}',
    '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}', '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}',
    '\u{1B6B}', '\u{1B6D}', '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}', '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}',
    '\u{1CD2}', '\u{1CDA}', '\u{1CDB}', '\u{1CE0}', '\u{1DC0}', '\u{1DC1}', '\u{1DC3}', '\u{1DC4}', '\u{1DC5}', '\u{1DC6}',
    '\u{1DC7}', '\u{1DC8}', '\u{1DC9}', '\u{1DCB}', '\u{1DCC}', '\u{1DD1}', '\u{1DD2}', '\u{1DD3}', '\u{1DD4}', '\u{1DD5}',
    '\u{1DD6}', '\u{1DD7}', '\u{1DD8}', '\u{1DD9}', '\u{1DDA}', '\u{1DDB}', '\u{1DDC}', '\u{1DDD}', '\u{1DDE}', '\u{1DDF}',
    '\u{1DE0}', '\u{1DE1}', '\u{1DE2}', '\u{1DE3}', '\u{1DE4}', '\u{1DE5}', '\u{1DE6}', '\u{1DFE}', '\u{20D0}', '\u{20D1}',
    '\u{20D4}', '\u{20D5}', '\u{20D6}', '\u{20D7}', '\u{20DB}', '\u{20DC}', '\u{20E1}', '\u{20E7}', '\u{20E9}', '\u{20F0}',
    '\u{2CEF}', '\u{2CF0}', '\u{2CF1}', '\u{2DE0}', '\u{2DE1}', '\u{2DE2}', '\u{2DE3}', '\u{2DE4}', '\u{2DE5}', '\u{2DE6}',
    '\u{2DE7}', '\u{2DE8}', '\u{2DE9}', '\u{2DEA}', '\u{2DEB}', '\u{2DEC}', '\u{2DED}', '\u{2DEE}', '\u{2DEF}', '\u{2DF0}',
    '\u{2DF1}', '\u{2DF2}', '\u{2DF3}', '\u{2DF4}', '\u{2DF5}', '\u{2DF6}', '\u{2DF7}', '\u{2DF8}', '\u{2DF9}', '\u{2DFA}',
    '\u{2DFB}', '\u{2DFC}', '\u{2DFD}', '\u{2DFE}', '\u{2DFF}', '\u{A66F}', '\u{A67C}', '\u{A67D}', '\u{A6F0}', '\u{A6F1}',
    '\u{A8E0}', '\u{A8E1}', '\u{A8E2}', '\u{A8E3}', '\u{A8E4}', '\u{A8E5}', '\u{A8E6}', '\u{A8E7}', '\u{A8E8}', '\u{A8E9}',
    '\u{A8EA}', '\u{A8EB}', '\u{A8EC}', '\u{A8ED}', '\u{A8EE}', '\u{A8EF}', '\u{A8F0}', '\u{A8F1}', '\u{AAB0}', '\u{AAB2}',
    '\u{AAB3}', '\u{AAB7}', '\u{AAB8}', '\u{AABE}', '\u{AABF}', '\u{AAC1}', '\u{FE20}', '\u{FE21}', '\u{FE22}', '\u{FE23}',
    '\u{FE24}', '\u{FE25}', '\u{FE26}', '\u{10A0F}', '\u{10A38}', '\u{1D185}', '\u{1D186}', '\u{1D187}', '\u{1D188}', '\u{1D189}',
    '\u{1D1AA}', '\u{1D1AB}', '\u{1D1AC}', '\u{1D1AD}', '\u{1D242}', '\u{1D243}', '\u{1D244}',
];

/// For tmux: each Kitty command of `seq` in a passthrough, and each image as a virtual placement (`U=1`),
/// shown where the placeholder cells are instead of at the cursor.
pub(crate) fn tmux_wrap_kitty(seq: &str) -> String {
    let mut out = String::with_capacity(seq.len() + 64);
    let mut rest = seq;
    while let Some(start) = rest.find("\x1b_G") {
        let Some(len) = rest[start..].find("\x1b\\") else { break };
        let body = &rest[start + 3..start + len];
        out.push_str(&rest[..start]);
        out.push_str("\x1bPtmux;\x1b\x1b_G");
        match body.strip_prefix("a=T,") {
            Some(image) => {
                out.push_str("a=T,U=1,");
                out.push_str(image);
            }
            None => out.push_str(body),
        }
        out.push_str("\x1b\x1b\\\x1b\\");
        rest = &rest[start + len + 2..];
    }
    out.push_str(rest);
    out
}

/// Kitty commands as the terminal must get them: as they are, or wrapped for tmux.
fn kitty_out(seq: &str) -> Cow<'_, str> {
    if TMUX_KITTY.load(Ordering::Relaxed) {
        Cow::Owned(tmux_wrap_kitty(seq))
    } else {
        Cow::Borrowed(seq)
    }
}

/// The high byte of the image ids of this process under tmux, 1..=255, from its pane (`%N`). The panes of a
/// tmux share the images of the terminal it runs in, so two processes that both number their images from 1
/// would draw over each other. Panes whose numbers differ by a multiple of 255 still do.
pub(crate) fn tmux_pane_namespace(pane: &str, pid: u32) -> u8 {
    let n = pane.trim_start_matches('%').parse::<u32>().unwrap_or(pid);
    (n % 255) as u8 + 1
}

/// The namespace of the images of this process: that of its pane under tmux, none (0) elsewhere.
fn kitty_namespace() -> u8 {
    if TMUX_KITTY.load(Ordering::Relaxed) {
        tmux_pane_namespace(&env::var("TMUX_PANE").unwrap_or_default(), std::process::id())
    } else {
        0
    }
}

/// The id of the image in `slot` (1-based): the namespace in its high byte, the slot in the low ones.
pub(crate) fn kitty_image_id(ns: u8, slot: usize) -> usize {
    (ns as usize) << 24 | slot
}

/// Fill each rect with the placeholder cells of its image: the n-th rect shows image n of the namespace `ns`,
/// named by the colour of its cells and by their third mark. tmux draws them as any text, so the image follows
/// its pane. The colour is one of the 255 indexed ones, which tmux passes on unchanged: images past the 255th
/// are not shown.
pub(crate) fn stamp_kitty_placeholders(buf: &mut Buffer, rects: &[Rect], ns: u8) {
    let high = KITTY_DIACRITICS[ns as usize];
    for (slot, rect) in rects.iter().enumerate().take(255) {
        for (dy, row) in KITTY_DIACRITICS.iter().enumerate().take(rect.height as usize) {
            for (dx, col) in KITTY_DIACRITICS.iter().enumerate().take(rect.width as usize) {
                if let Some(cell) = buf.cell_mut((rect.x + dx as u16, rect.y + dy as u16)) {
                    cell.set_symbol(&format!("\u{10EEEE}{row}{col}{high}"));
                    cell.set_fg(Color::Indexed(slot as u8 + 1));
                }
            }
        }
    }
}

pub(crate) fn kitty_transmit_rgba_id(
    id: usize,
    rgba: &[u8],
    px_w: usize,
    px_h: usize,
    cols: usize,
    rows: usize,
) -> String {
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(rgba, 1);
    let b64 = base64_encode(&compressed);
    let bytes = b64.as_bytes();
    let mut out = String::with_capacity(b64.len() + 128);
    let mut offset = 0;
    let mut first = true;
    while offset < bytes.len() {
        let end = (offset + 4096).min(bytes.len());
        let more = usize::from(end < bytes.len());
        let chunk = std::str::from_utf8(&bytes[offset..end]).unwrap_or("");
        if first {
            out.push_str(&format!(
                "\x1b_Ga=T,f=32,o=z,i={id},s={px_w},v={px_h},c={cols},r={rows},q=2,C=1,m={more};{chunk}\x1b\\"
            ));
            first = false;
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
        }
        offset = end;
    }
    out
}

#[cfg(test)]
pub(crate) fn kitty_transmit_rgba(
    rgba: &[u8],
    px_w: usize,
    px_h: usize,
    cols: usize,
    rows: usize,
) -> String {
    kitty_transmit_rgba_id(1, rgba, px_w, px_h, cols, rows)
}

pub(crate) fn kitty_transmit_png_id(id: usize, png: &[u8], cols: usize, rows: usize) -> String {
    let b64 = base64_encode(png);
    let bytes = b64.as_bytes();
    let mut out = String::with_capacity(b64.len() + 128);
    let mut offset = 0;
    let mut first = true;
    while offset < bytes.len() {
        let end = (offset + 4096).min(bytes.len());
        let more = usize::from(end < bytes.len());
        let chunk = std::str::from_utf8(&bytes[offset..end]).unwrap_or("");
        if first {
            out.push_str(&format!(
                "\x1b_Ga=T,i={id},f=100,c={cols},r={rows},q=2,C=1,m={more};{chunk}\x1b\\"
            ));
            first = false;
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
        }
        offset = end;
    }
    out
}

#[cfg(test)]
pub(crate) fn kitty_transmit_png(png: &[u8], cols: usize, rows: usize) -> String {
    kitty_transmit_png_id(1, png, cols, rows)
}

fn compute_single_plot_hash(
    kp: &KittyPlot,
    theme: &ThemeColors,
    cell_px: (usize, usize),
    img_id: usize,
) -> u64 {
    let mut h = DefaultHasher::new();
    img_id.hash(&mut h);
    cell_px.hash(&mut h);
    (kp.rect.x, kp.rect.y, kp.rect.width, kp.rect.height).hash(&mut h);
    kp.bg_rgb.hash(&mut h);
    theme.grid_rgb.hash(&mut h);
    theme.axis_rgb.hash(&mut h);
    theme.palette_rgb.hash(&mut h);
    match theme.accent {
        Color::Rgb(r, g, b) => (1u8, r, g, b).hash(&mut h),
        _ => 0u8.hash(&mut h),
    }
    (
        kp.bounds.0.to_bits(),
        kp.bounds.1.to_bits(),
        kp.bounds.2.to_bits(),
        kp.bounds.3.to_bits(),
    )
        .hash(&mut h);
    if let Some((a, b, c, d)) = kp.selection_norm {
        (1u8, a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()).hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    kp.color_indices.hash(&mut h);
    ((kp.line_width_scale * 100.0).round() as u32).hash(&mut h);
    kp.series.len().hash(&mut h);
    for (name, pts) in &kp.series {
        name.hash(&mut h);
        pts.len().hash(&mut h);
        for &(x, y) in pts {
            (x.to_bits(), y.to_bits()).hash(&mut h);
        }
    }
    h.finish()
}

fn compute_kitty_frame_hash(
    plots: &[KittyPlot],
    media: Option<&(Rect, Vec<u8>)>,
    thumbs: &[(Rect, Vec<u8>)],
    theme: &ThemeColors,
    term_size: (u16, u16),
    ac_popup: Option<Rect>,
    suppress_fullscreen: bool,
) -> u64 {
    let mut h = DefaultHasher::new();
    term_size.hash(&mut h);
    theme.grid_rgb.hash(&mut h);
    theme.axis_rgb.hash(&mut h);
    theme.palette_rgb.hash(&mut h);
    match theme.accent {
        Color::Rgb(r, g, b) => (1u8, r, g, b).hash(&mut h),
        _ => 0u8.hash(&mut h),
    }
    if let Some(ac) = ac_popup {
        (ac.x, ac.y, ac.width, ac.height).hash(&mut h);
    }
    for kp in plots {
        if suppress_fullscreen || kp.rect.width < 6 || kp.rect.height < 3 {
            continue;
        }
        if ac_popup.map_or(false, |ac| rects_overlap(ac, kp.rect)) {
            continue;
        }
        1u8.hash(&mut h);
        (kp.rect.x, kp.rect.y, kp.rect.width, kp.rect.height).hash(&mut h);
        kp.bg_rgb.hash(&mut h);
        ((kp.line_width_scale * 100.0).round() as u32).hash(&mut h);
        (
            kp.bounds.0.to_bits(),
            kp.bounds.1.to_bits(),
            kp.bounds.2.to_bits(),
            kp.bounds.3.to_bits(),
        )
            .hash(&mut h);
        if let Some((a, b, c, d)) = kp.selection_norm {
            (1u8, a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()).hash(&mut h);
        } else {
            0u8.hash(&mut h);
        }
        kp.color_indices.hash(&mut h);
    ((kp.line_width_scale * 100.0).round() as u32).hash(&mut h);
    kp.series.len().hash(&mut h);
        for (name, pts) in &kp.series {
            name.hash(&mut h);
            pts.len().hash(&mut h);
            for &(x, y) in pts {
                (x.to_bits(), y.to_bits()).hash(&mut h);
            }
        }
    }
    if let Some((rect, png)) = media {
        if rect.width >= 6
            && rect.height >= 3
            && !ac_popup.map_or(false, |ac| rects_overlap(ac, *rect))
        {
            2u8.hash(&mut h);
            (rect.x, rect.y, rect.width, rect.height).hash(&mut h);
            png.len().hash(&mut h);
            png.hash(&mut h);
        }
    }
    for (rect, png) in thumbs {
        if rect.width < 6 || rect.height < 3 {
            continue;
        }
        if ac_popup.map_or(false, |ac| rects_overlap(ac, *rect)) {
            continue;
        }
        3u8.hash(&mut h);
        (rect.x, rect.y, rect.width, rect.height).hash(&mut h);
        png.len().hash(&mut h);
        png.hash(&mut h);
    }
    h.finish()
}

struct KittyPlot {
    rect: Rect,
    series: Vec<(String, Vec<(f64, f64)>)>,
    color_indices: Vec<usize>,
    line_width_scale: f32,
    bounds: (f64, f64, f64, f64),
    bg_rgb: (u8, u8, u8),
    selection_norm: Option<(f64, f64, f64, f64)>,
}

fn png_crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn png_push_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(chunk_type, data).to_be_bytes());
}

/// Pure-std uncompressed (stored-DEFLATE) RGBA -> PNG encoder (zero external crates).
pub(crate) fn encode_rgba_png(rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
    let row_bytes = width * 4;
    let mut raw = Vec::with_capacity((row_bytes + 1) * height);
    for y in 0..height {
        raw.push(0); // filter type 0 (None)
        let start = y * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(height as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    png_push_chunk(&mut png, b"IHDR", &ihdr);
    png_push_chunk(&mut png, b"IDAT", &zlib);
    png_push_chunk(&mut png, b"IEND", &[]);
    png
}

fn color_to_rgb(c: Color, fallback: (u8, u8, u8)) -> (u8, u8, u8) {
    match c {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => fallback,
    }
}

fn measure_text_5x7(text: &str, scale: usize) -> usize {
    let n = text.chars().count();
    if n == 0 {
        0
    } else {
        (n * 6 - 1) * scale.max(1)
    }
}

/// Crisp 5x7 monospace bitmap glyphs for printable ASCII (used by terminal-twin PNG export/copy).
fn bitmap_glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '\'' => [0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        '-' | '−' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        ';' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x08],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        '\\' => [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '`' => [0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        'a' => [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
        'b' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
        'c' => [0x00, 0x00, 0x0E, 0x11, 0x10, 0x11, 0x0E],
        'd' => [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F],
        'e' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
        'f' => [0x06, 0x08, 0x1E, 0x08, 0x08, 0x08, 0x08],
        'g' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x0E],
        'h' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x11],
        'i' => [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E],
        'j' => [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C],
        'k' => [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
        'l' => [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'm' => [0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11],
        'n' => [0x00, 0x00, 0x1E, 0x11, 0x11, 0x11, 0x11],
        'o' => [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E],
        'p' => [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x10, 0x10],
        'q' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x01],
        'r' => [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
        's' => [0x00, 0x00, 0x0F, 0x10, 0x0E, 0x01, 0x1E],
        't' => [0x08, 0x08, 0x1E, 0x08, 0x08, 0x09, 0x06],
        'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
        'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A],
        'x' => [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11],
        'y' => [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x0E],
        'z' => [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F],
        '{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        '…' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x15, 0x00],
        _ => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
    }
}

/// Render a razor-sharp 2x Retina (1600x1000) terminal-twin plot PNG with exact active theme
/// chrome, card surface, border, header badges (EMA/zoom), Y/X ticks, per-series non-compounding
/// AA curves + dash styles, and bottom color-coded legend.
#[allow(clippy::too_many_arguments)]
fn render_terminal_plot_png(
    title: &str,
    x_label: &str,
    series: &[(String, Vec<(f64, f64)>)],
    color_indices: &[usize],
    bounds: (f64, f64, f64, f64),
    ema: f64,
    zoomed: bool,
    line_width_scale: f32,
    theme: &ThemeColors,
) -> Vec<u8> {
    const W: usize = 1600;
    const H: usize = 1000;
    let canvas_rgb = color_to_rgb(theme.canvas_bg, (18, 18, 18));
    let surface_rgb = theme.surface_rgb;
    let badge_bg = theme.surface_focus_rgb;
    let border_rgb = color_to_rgb(theme.border, (54, 58, 66));
    let fg_rgb = color_to_rgb(theme.fg, (232, 234, 240));
    let muted_rgb = color_to_rgb(theme.muted, (132, 138, 150));
    let accent_rgb = color_to_rgb(theme.accent, (96, 165, 250));

    let mut cv = RgbaCanvas::new(W, H, canvas_rgb);

    // Inner matte card matching terminal aesthetic
    let (card_x, card_y, card_w, card_h) = (32usize, 32usize, W - 64, H - 64);
    cv.fill_rect(card_x, card_y, card_w, card_h, surface_rgb);
    cv.stroke_rect(card_x, card_y, card_w, card_h, 2, border_rgb);

    // Header: left "y: <title>", right active badges (ema, zoom)
    let hdr_y = card_y + 28;
    let hdr_x = card_x + 36;
    cv.draw_text_5x7(hdr_x, hdr_y, "y: ", 3, muted_rgb);
    let prefix_w = measure_text_5x7("y: ", 3) + 3;
    let title_disp = truncate(title, 44);
    cv.draw_text_5x7(hdr_x + prefix_w, hdr_y, &title_disp, 3, fg_rgb);

    let mut badges: Vec<(String, (u8, u8, u8))> = Vec::new();
    if ema > 0.0 {
        badges.push((format!("ema {:.2}", ema), accent_rgb));
    }
    if zoomed {
        badges.push(("zoom".into(), accent_rgb));
    }
    let mut bx_right = card_x + card_w - 36;
    for (lbl, col) in badges.iter().rev() {
        let tw = measure_text_5x7(lbl, 2);
        let bw = tw + 24;
        let bh = 28;
        let bx = bx_right.saturating_sub(bw);
        let by = hdr_y.saturating_sub(2);
        cv.fill_rect(bx, by, bw, bh, badge_bg);
        cv.stroke_rect(bx, by, bw, bh, 1, border_rgb);
        cv.draw_text_5x7(bx + 12, by + 7, lbl, 2, *col);
        bx_right = bx.saturating_sub(14);
    }

    // Subtle hairline below header
    cv.fill_rect(card_x + 32, card_y + 78, card_w - 64, 1, theme.grid_rgb);

    // Plot area inside card
    let (plot_x, plot_y, plot_w, plot_h) = (188usize, 138usize, 1320usize, 636usize);

    // Dashed horizontal gridlines (25%, 50%, 75%)
    for frac in [0.25f32, 0.50, 0.75] {
        let gy = plot_y + ((plot_h - 1) as f32 * frac).round() as usize;
        cv.hline_dashed(plot_x, gy, plot_w, 8, 6, theme.grid_rgb);
    }

    // Crisp 2px left Y-axis and bottom X-axis
    cv.fill_rect(plot_x, plot_y, 2, plot_h, theme.axis_rgb);
    cv.fill_rect(plot_x, plot_y + plot_h - 2, plot_w, 2, theme.axis_rgb);

    // Render curves into plot-local max-coverage buffer (guarantees zero bleed outside axes!)
    let (x_min, x_max, y_min, y_max) = bounds;
    let x_span = x_max - x_min;
    let y_span = y_max - y_min;
    if x_span.is_finite() && y_span.is_finite() && x_span.abs() >= 1e-12 && y_span.abs() >= 1e-12 {
        let (pad_x, pad_y) = (10.0f32, 12.0f32);
        let pw = (plot_w as f32 - pad_x * 2.0).max(1.0);
        let ph = (plot_h as f32 - pad_y * 2.0).max(1.0);
        let (w_f, h_f) = (plot_w as f32, plot_h as f32);
        let lw_scale = if line_width_scale.is_finite() && line_width_scale > 0.0 {
            line_width_scale.clamp(0.4, 3.0)
        } else {
            1.0
        };
        let radius = 1.75f32 * lw_scale;
        let mut cov_buf = vec![0u8; plot_w * plot_h];
        for (idx, (_, pts)) in series.iter().enumerate() {
            cov_buf.fill(0);
            let cidx = color_indices.get(idx).copied().unwrap_or(idx);
            let color = theme.series_rgb(cidx);
            let style = LineStyle::for_index(cidx, theme.palette_rgb.len());
            let mut arc_offset = 0.0f32;
            let mut prev: Option<(f32, f32)> = None;
            let last_idx = pts.len().saturating_sub(1);
            for (pt_i, &(xv, yv)) in pts.iter().enumerate() {
                if !xv.is_finite() || !yv.is_finite() {
                    continue;
                }
                let x = pad_x + (((xv - x_min) / x_span) as f32) * pw;
                let y = pad_y + (1.0 - (((yv - y_min) / y_span) as f32)) * ph;
                if let Some((px, py)) = prev {
                    if pt_i != last_idx && (x - px).abs() < 0.35 && (y - py).abs() < 0.35 {
                        continue;
                    }
                    let off_same_side = (px < -6.0 && x < -6.0)
                        || (px > w_f + 6.0 && x > w_f + 6.0)
                        || (py < -6.0 && y < -6.0)
                        || (py > h_f + 6.0 && y > h_f + 6.0);
                    if !off_same_side {
                        draw_aa_dashed_line_cov(
                            &mut cov_buf,
                            plot_w,
                            plot_h,
                            px,
                            py,
                            x,
                            y,
                            radius,
                            style,
                            &mut arc_offset,
                        );
                    } else {
                        arc_offset += (x - px).hypot(y - py);
                    }
                } else if x >= 0.0 && x <= w_f && y >= 0.0 && y <= h_f {
                    draw_aa_line_cov(&mut cov_buf, plot_w, plot_h, x, y, x, y, radius + 0.8);
                }
                prev = Some((x, y));
            }
            if let Some((lx, ly)) = prev {
                if lx >= 0.0 && lx <= w_f && ly >= 0.0 && ly <= h_f {
                    draw_aa_line_cov(&mut cov_buf, plot_w, plot_h, lx, ly, lx, ly, radius + 1.4);
                }
            }
            cv.composite_coverage_at(plot_x, plot_y, plot_w, plot_h, &cov_buf, color);
        }
    }

    // Y-axis tick labels (5 ticks, right-aligned to plot_x - 16)
    for step_i in 0..=4usize {
        let frac = step_i as f64 / 4.0;
        let val = y_max - frac * (y_max - y_min);
        let lbl = fmt_tick(val);
        let tw = measure_text_5x7(&lbl, 2);
        let ty = plot_y + ((plot_h - 1) as f64 * frac).round() as usize;
        let tx = plot_x.saturating_sub(16 + tw).max(card_x + 12);
        cv.draw_text_5x7(tx, ty.saturating_sub(7), &lbl, 2, muted_rgb);
    }

    // X-axis tick labels (5 ticks)
    let x_tick_y = plot_y + plot_h + 16;
    for step_i in 0..=4usize {
        let frac = step_i as f64 / 4.0;
        let val = x_min + frac * (x_max - x_min);
        let lbl = fmt_tick(val);
        let tw = measure_text_5x7(&lbl, 2);
        let cx = plot_x + ((plot_w - 1) as f64 * frac).round() as usize;
        let tx = if step_i == 0 {
            plot_x
        } else if step_i == 4 {
            (plot_x + plot_w).saturating_sub(tw)
        } else {
            cx.saturating_sub(tw / 2)
        };
        cv.draw_text_5x7(tx, x_tick_y, &lbl, 2, muted_rgb);
    }

    // Centered X-axis label
    if !x_label.is_empty() {
        let xw = measure_text_5x7(x_label, 2);
        let xx = plot_x + plot_w.saturating_sub(xw) / 2;
        cv.draw_text_5x7(xx, x_tick_y + 26, x_label, 2, muted_rgb);
    }

    // Bottom legend inside card (wrapping cleanly up to 2 rows)
    let leg_left = card_x + 48;
    let leg_right = card_x + card_w - 48;
    let mut lx = leg_left;
    let mut ly = card_y + card_h - 86;
    let mut row_num = 0usize;
    for (idx, (id, pts)) in series.iter().enumerate() {
        let cidx = color_indices.get(idx).copied().unwrap_or(idx);
        let scol = theme.series_rgb(cidx);
        let name = truncate(id, 18);
        let val_str = pts.last().map(|p| fmt_num(p.1)).unwrap_or_else(|| "-".into());
        let name_w = measure_text_5x7(&name, 2);
        let val_w = measure_text_5x7(&val_str, 2);
        let item_w = 18 + 10 + name_w + 14 + val_w;
        if lx > leg_left && lx + item_w > leg_right {
            row_num += 1;
            if row_num >= 2 {
                break;
            }
            lx = leg_left;
            ly += 34;
        }
        // Colored swatch square
        cv.fill_rect(lx, ly, 14, 14, scol);
        cv.draw_text_5x7(lx + 24, ly, &name, 2, fg_rgb);
        cv.draw_text_5x7(
            lx + 24 + name_w + 14,
            ly,
            &val_str,
            2,
            if idx == 0 { accent_rgb } else { muted_rgb },
        );
        lx += item_w + 36;
    }

    encode_rgba_png(&cv.pixels, W, H)
}

#[cfg(test)]
fn render_rgba_plot_wh(
    px_w: usize,
    px_h: usize,
    series: &[(String, Vec<(f64, f64)>)],
    bounds: (f64, f64, f64, f64),
    bg_rgb: (u8, u8, u8),
    theme: &ThemeColors,
    radius: f32,
) -> Vec<u8> {
    render_rgba_plot_wh_colored(px_w, px_h, series, None, bounds, bg_rgb, theme, radius)
}

#[allow(clippy::too_many_arguments)]
fn render_rgba_plot_wh_colored(
    px_w: usize,
    px_h: usize,
    series: &[(String, Vec<(f64, f64)>)],
    color_indices: Option<&[usize]>,
    bounds: (f64, f64, f64, f64),
    bg_rgb: (u8, u8, u8),
    theme: &ThemeColors,
    radius: f32,
) -> Vec<u8> {
    let mut cv = RgbaCanvas::new(px_w, px_h, bg_rgb);
    for frac in [0.25f32, 0.50, 0.75] {
        let gy = ((px_h - 1) as f32 * frac).round() as usize;
        cv.hline(gy, theme.grid_rgb);
    }
    cv.vline(0, theme.axis_rgb);
    cv.hline(px_h - 1, theme.axis_rgb);

    let (x_min, x_max, y_min, y_max) = bounds;
    let x_span = x_max - x_min;
    let y_span = y_max - y_min;
    if !x_span.is_finite() || !y_span.is_finite() || x_span.abs() < 1e-12 || y_span.abs() < 1e-12 {
        return cv.pixels;
    }
    let (pad_x, pad_y) = (6.0f32, 8.0f32);
    let pw = (px_w as f32 - pad_x * 2.0).max(1.0);
    let ph = (px_h as f32 - pad_y * 2.0).max(1.0);
    let (w_f, h_f) = (px_w as f32, px_h as f32);
    // Reusable per-series max-coverage buffer eliminates AA fringe compounding on dense curves.
    let mut cov_buf = vec![0u8; px_w * px_h];
    for (idx, (_, pts)) in series.iter().enumerate() {
        cov_buf.fill(0);
        let cidx = color_indices.and_then(|c| c.get(idx).copied()).unwrap_or(idx);
        let color = theme.series_rgb(cidx);
        let style = LineStyle::for_index(cidx, theme.palette_rgb.len());
        let mut arc_offset = 0.0f32;
        let mut prev: Option<(f32, f32)> = None;
        let last_idx = pts.len().saturating_sub(1);
        for (pt_i, &(xv, yv)) in pts.iter().enumerate() {
            if !xv.is_finite() || !yv.is_finite() { continue; }
            let x = pad_x + (((xv - x_min) / x_span) as f32) * pw;
            let y = pad_y + (1.0 - (((yv - y_min) / y_span) as f32)) * ph;
            if let Some((px, py)) = prev {
                if pt_i != last_idx && (x - px).abs() < 0.35 && (y - py).abs() < 0.35 {
                    continue;
                }
                let off_same_side = (px < -4.0 && x < -4.0)
                    || (px > w_f + 4.0 && x > w_f + 4.0)
                    || (py < -4.0 && y < -4.0)
                    || (py > h_f + 4.0 && y > h_f + 4.0);
                if !off_same_side {
                    draw_aa_dashed_line_cov(
                        &mut cov_buf,
                        px_w,
                        px_h,
                        px,
                        py,
                        x,
                        y,
                        radius,
                        style,
                        &mut arc_offset,
                    );
                } else {
                    arc_offset += (x - px).hypot(y - py);
                }
            } else if x >= 0.0 && x <= w_f && y >= 0.0 && y <= h_f {
                draw_aa_line_cov(&mut cov_buf, px_w, px_h, x, y, x, y, radius + 0.5);
            }
            prev = Some((x, y));
        }
        if let Some((lx, ly)) = prev {
            if lx >= 0.0 && lx <= w_f && ly >= 0.0 && ly <= h_f {
                draw_aa_line_cov(&mut cov_buf, px_w, px_h, lx, ly, lx, ly, radius + 0.8);
            }
        }
        cv.composite_coverage(&cov_buf, color);
    }
    cv.pixels
}

fn copy_png_file_to_clipboard(path: &Path) -> Result<(), String> {
    let p_str = path.to_string_lossy();
    #[cfg(target_os = "macos")]
    {
        let escaped = p_str.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("set the clipboard to (read (POSIX file \"{escaped}\") as «class PNGf»)");
        let out = Command::new("osascript")
            .args(["-e", &script])
            .output()
            .map_err(|e| format!("osascript failed: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(file) = File::open(path) {
            if Command::new("wl-copy")
                .args(["--type", "image/png"])
                .stdin(Stdio::from(file))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                return Ok(());
            }
        }
        if Command::new("xclip")
            .args(["-selection", "clipboard", "-t", "image/png", "-i", &p_str])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(());
        }
        Err("install wl-copy or xclip to copy images to clipboard".into())
    }
}

/// Trust exact TIOCGWINSZ 1:1 cell pixel dimensions without blind 2x doubling
/// (doubling on 1x external monitors forces 2x bilinear downscaling and blurs curves).
pub(crate) fn effective_retina_cell_px(cw: usize, ch: usize) -> (usize, usize) {
    (cw.clamp(6, 48), ch.clamp(10, 96))
}

pub(crate) const REFRESH_GRACE_MS: u64 = 800;

/// Suppress routine background refresh indicators that finish under `REFRESH_GRACE_MS` (800ms).
pub(crate) fn should_show_sync_indicator(
    in_flight_ms: Option<u64>,
    manual_active: bool,
    remote_pull_active: bool,
    video_loading: bool,
) -> bool {
    manual_active
        || remote_pull_active
        || video_loading
        || in_flight_ms.map_or(false, |ms| ms >= REFRESH_GRACE_MS)
}

/// Compare two semver tags (with optional leading `v` and prerelease suffix).
/// Returns `true` strictly when `latest > current`.
pub(crate) fn is_newer_version(latest: &str, current: &str) -> bool {
    fn parse(raw: &str) -> Option<(u64, u64, u64, bool)> {
        let s = raw.trim().trim_start_matches(['v', 'V']);
        let (core, is_pre) = match s.split_once('-') {
            Some((c, _)) => (c, true),
            None => (s, false),
        };
        let mut parts = core.split('.');
        let maj: u64 = parts.next()?.parse().ok()?;
        let min: u64 = parts.next().unwrap_or("0").parse().ok()?;
        let pat: u64 = parts.next().unwrap_or("0").parse().ok()?;
        Some((maj, min, pat, is_pre))
    }
    let (Some((lmaj, lmin, lpat, lpre)), Some((cmaj, cmin, cpat, cpre))) =
        (parse(latest), parse(current))
    else {
        return false;
    };
    if (lmaj, lmin, lpat) != (cmaj, cmin, cpat) {
        return (lmaj, lmin, lpat) > (cmaj, cmin, cpat);
    }
    // Same numeric triple: stable release is newer than prerelease (e.g. 0.1.3 > 0.1.3-rc1).
    !lpre && cpre
}

pub(crate) fn is_terminal_too_small(cols: u16, rows: u16) -> bool {
    cols < 24 || rows < 8
}

pub(crate) fn sanitize_zoom_range(lo: f64, hi: f64) -> Option<(f64, f64)> {
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let (a, b) = (lo.min(hi), lo.max(hi));
    if (b - a).abs() < 1e-9 {
        return None;
    }
    Some((a, b))
}

#[cfg(unix)]
pub(crate) fn query_cell_pixel_size() -> (usize, usize) {
    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }
    extern "C" {
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;
    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;

    let mut ws = Winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    let ok = unsafe { ioctl(1, TIOCGWINSZ, &mut ws) == 0 };
    if ok && ws.ws_col > 0 && ws.ws_row > 0 && ws.ws_xpixel > 0 && ws.ws_ypixel > 0 {
        let cw = ((ws.ws_xpixel as usize + ws.ws_col as usize / 2) / ws.ws_col as usize).clamp(6, 48);
        let ch = ((ws.ws_ypixel as usize + ws.ws_row as usize / 2) / ws.ws_row as usize).clamp(10, 96);
        return effective_retina_cell_px(cw, ch);
    }
    (16, 32)
}

#[cfg(not(unix))]
pub(crate) fn query_cell_pixel_size() -> (usize, usize) {
    (16, 32)
}

fn render_rgba_plot(
    kp: &KittyPlot,
    theme: &ThemeColors,
    cell_px: (usize, usize),
) -> (usize, usize, Vec<u8>) {
    let (w, h) = ((kp.rect.width as usize).max(1), (kp.rect.height as usize).max(1));
    let (cw, ch) = effective_retina_cell_px(cell_px.0.max(6), cell_px.1.max(10));
    let mut px_w = (w * cw).max(64);
    let mut px_h = (h * ch).max(48);
    if px_w > 2400 || px_h > 1600 {
        let scale = (2400.0 / px_w as f64).min(1600.0 / px_h as f64);
        px_w = ((px_w as f64 * scale).round() as usize).max(64);
        px_h = ((px_h as f64 * scale).round() as usize).max(48);
    }
    // DPI-aware razor-sharp stroke scaled by user's line_width preference (default 1.0, 0.4..=3.0):
    // - 1x displays (cw <= 12): crisp base half_w ~ 0.68 with tight AA edge
    // - 2x Retina (cw >= 14): crisp base half_w ~ 0.92..1.15 with tight 0.45px AA edge
    let base_radius = if cw <= 12 {
        0.68
    } else if px_h < 280 {
        0.92
    } else {
        ((cw as f32 / 20.0) * 1.05).clamp(0.92, 1.15)
    };
    let lw_scale = if kp.line_width_scale.is_finite() && kp.line_width_scale > 0.0 {
        kp.line_width_scale.clamp(0.4, 3.0)
    } else {
        1.0
    };
    let radius = base_radius * lw_scale;
    let c_opt = if kp.color_indices.is_empty() { None } else { Some(kp.color_indices.as_slice()) };
    let mut pixels = render_rgba_plot_wh_colored(px_w, px_h, &kp.series, c_opt, kp.bounds, kp.bg_rgb, theme, radius);
    if let Some((fx0, fy0, fx1, fy1)) = kp.selection_norm {
        let (ar, ag, ab) = match theme.accent {
            Color::Rgb(r, g, b) => (r, g, b),
            _ => (96, 165, 250),
        };
        let x0 = ((fx0.clamp(0.0, 1.0) * (px_w.saturating_sub(1)) as f64).round() as usize).min(px_w.saturating_sub(1));
        let x1 = ((fx1.clamp(0.0, 1.0) * (px_w.saturating_sub(1)) as f64).round() as usize).min(px_w.saturating_sub(1));
        let y0 = ((fy0.clamp(0.0, 1.0) * (px_h.saturating_sub(1)) as f64).round() as usize).min(px_h.saturating_sub(1));
        let y1 = ((fy1.clamp(0.0, 1.0) * (px_h.saturating_sub(1)) as f64).round() as usize).min(px_h.saturating_sub(1));
        let (lx, rx) = (x0.min(x1), x0.max(x1));
        let (ty, by) = (y0.min(y1), y0.max(y1));
        for py in ty..=by {
            for px in lx..=rx {
                let border = py <= ty + 1 || py + 1 >= by || px <= lx + 1 || px + 1 >= rx;
                let idx = (py * px_w + px) * 4;
                if idx + 3 < pixels.len() {
                    if border {
                        pixels[idx] = ar;
                        pixels[idx + 1] = ag;
                        pixels[idx + 2] = ab;
                        pixels[idx + 3] = 255;
                    } else {
                        pixels[idx] = ((pixels[idx] as u16 * 78 + ar as u16 * 22) / 100) as u8;
                        pixels[idx + 1] = ((pixels[idx + 1] as u16 * 78 + ag as u16 * 22) / 100) as u8;
                        pixels[idx + 2] = ((pixels[idx + 2] as u16 * 78 + ab as u16 * 22) / 100) as u8;
                    }
                }
            }
        }
    }
    (px_w, px_h, pixels)
}

/// The remote directories shown in the picker: those whose path contains `query`, newest first.
fn ssh_dirs_view<'a>(dirs: &'a [RunDir], query: &str) -> Vec<&'a RunDir> {
    let query = query.to_lowercase();
    let mut view: Vec<&RunDir> = dirs.iter().filter(|d| d.dir.to_lowercase().contains(&query)).collect();
    view.sort_by(|a, b| b.modified_s.cmp(&a.modified_s));
    view
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x.saturating_add(b.width)
        && b.x < a.x.saturating_add(a.width)
        && a.y < b.y.saturating_add(b.height)
        && b.y < a.y.saturating_add(a.height)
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
    let (x_min, x_max, y_min, y_max) = series_bounds(series);
    let pal = if theme.palette.is_empty() {
        vec!["#2563eb".into(), "#d95f36".into(), "#0d9488".into()]
    } else {
        theme.palette.clone()
    };
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n\
         <rect width=\"100%\" height=\"100%\" fill=\"{bg}\"/>\n\
         <text x=\"{ml}\" y=\"28\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"15\" fill=\"{fg}\">{t}</text>\n",
        bg = theme.bg, fg = theme.fg, t = xml_escape(title)
    );
    for i in 0..=4 {
        let frac = i as f64 / 4.0;
        let y = mt + ph * (1.0 - frac);
        let val = y_min + (y_max - y_min) * frac;
        svg.push_str(&format!(
            "<line x1=\"{ml}\" y1=\"{y:.1}\" x2=\"{x2}\" y2=\"{y:.1}\" stroke=\"{bd}\" stroke-width=\"1\"/>\n\
             <text x=\"{lx}\" y=\"{ty:.1}\" text-anchor=\"end\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{mu}\">{lbl}</text>\n",
            x2 = ml + pw, bd = theme.border, lx = ml - 8.0, ty = y + 4.0, mu = theme.muted, lbl = fmt_num(val)
        ));
    }
    svg.push_str(&format!(
        "<line x1=\"{ml}\" y1=\"{mt}\" x2=\"{ml}\" y2=\"{yb}\" stroke=\"{mu}\" stroke-width=\"1\"/>\n\
         <line x1=\"{ml}\" y1=\"{yb}\" x2=\"{xr}\" y2=\"{yb}\" stroke=\"{mu}\" stroke-width=\"1\"/>\n\
         <text x=\"{ml}\" y=\"{xl_y}\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{mu}\">{x0}</text>\n\
         <text x=\"{xr}\" y=\"{xl_y}\" text-anchor=\"end\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{mu}\">{x1} ({xlab})</text>\n",
        yb = mt + ph, xr = ml + pw, mu = theme.muted, xl_y = mt + ph + 18.0,
        x0 = fmt_num(x_min), x1 = fmt_num(x_max), xlab = xml_escape(x_label)
    ));
    let mut lx = ml;
    for (idx, (name, pts)) in series.iter().enumerate() {
        let color = &pal[idx % pal.len()];
        let coords: Vec<String> = pts
            .iter()
            .filter(|(x, y)| x.is_finite() && y.is_finite())
            .map(|(x, y)| {
                let px = ml + ((x - x_min) / (x_max - x_min)) * pw;
                let py = mt + ph - ((y - y_min) / (y_max - y_min)) * ph;
                format!("{px:.1},{py:.1}")
            })
            .collect();
        let dash_attr = LineStyle::for_index(idx, pal.len())
            .svg_dasharray()
            .map(|d| format!(" stroke-dasharray=\"{d}\""))
            .unwrap_or_default();
        if !coords.is_empty() {
            svg.push_str(&format!(
                "<polyline fill=\"none\" stroke=\"{color}\" stroke-width=\"2\"{dash_attr} points=\"{}\"/>\n",
                coords.join(" ")
            ));
        }
        let leg_y = h - 16.0;
        svg.push_str(&format!(
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"4\" fill=\"{color}\"/>\n\
             <text x=\"{tx:.1}\" y=\"{ty:.1}\" font-family=\"DejaVu Sans,sans-serif\" font-size=\"11\" fill=\"{fg}\">{n}</text>\n",
            cx = lx + 4.0, cy = leg_y - 4.0, tx = lx + 12.0, ty = leg_y, fg = theme.fg, n = xml_escape(name)
        ));
        lx += (name.len() as f64 * 7.0 + 28.0).min(160.0);
    }
    svg.push_str("</svg>\n");
    svg
}

static EVER_EMITTED_KITTY: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_basic_terminal() -> bool {
    let tp = env::var("TERM_PROGRAM").unwrap_or_default();
    let term = env::var("TERM").unwrap_or_default();
    is_basic_terminal_env(&tp, &term)
}

struct TermGuard;

impl TermGuard {
    fn enter() -> io::Result<Self> {
        EVER_EMITTED_KITTY.store(false, Ordering::Relaxed);
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableBracketedPaste, EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if EVER_EMITTED_KITTY.swap(false, Ordering::Relaxed) {
            let _ = write!(stdout, "{}", kitty_out("\x1b_Ga=d,d=A,q=2\x1b\\"));
            let _ = stdout.flush();
        }
        let _ = execute!(
            stdout,
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen
        );
        let _ = disable_raw_mode();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionBtn {
    Ema,
    XAxis,
    YAxis,
    Rename,
    Tsv,
    PngSvg,
    Copy,
    ZoomOut,
    Back,
    SelectAll,
    SelectNone,
    ClearFilter,
    ShowError,
    TableDiff,
    TablePlots,
    TableInspect,
    TableToggle,
    RunUpdate,
    MediaPrevStep,
    MediaNextStep,
    MediaPlayPause,
    MediaOpen,
    MediaSave,
    MediaPromptToggle,
    MediaPromptSkip,
    MediaPromptLoad,
    MediaPromptCancel,
}

#[derive(Clone, Copy)]
pub(crate) struct PlotCanvasHit {
    pub(crate) plot_idx: usize,
    pub(crate) rect: Rect,
    pub(crate) x_bounds: (f64, f64),
    pub(crate) y_bounds: (f64, f64),
}

#[derive(Clone, Copy)]
struct DragZoom {
    hit: PlotCanvasHit,
    start_x: u16,
    start_y: u16,
    cur_x: u16,
    cur_y: u16,
    from_grid: bool,
}

#[derive(Default, Clone)]
pub(crate) struct Hitboxes {
    pub(crate) recent_list: Option<Rect>,
    pub(crate) theme_list: Option<Rect>,
    pub(crate) media_list: Option<Rect>,
    pub(crate) runs_list: Option<Rect>,
    pub(crate) runs_offset: usize,
    pub(crate) table_rows: Option<Rect>,
    pub(crate) table_offset: usize,
    pub(crate) search_bar: Option<Rect>,
    pub(crate) search_clear: Option<Rect>,
    pub(crate) plot_grid: Option<Rect>,
    pub(crate) plot_cards: Vec<(usize, Rect)>,
    pub(crate) plot_canvases: Vec<PlotCanvasHit>,
    pub(crate) section_headers: Vec<(String, Rect)>,
    pub(crate) input_box: Option<Rect>,
    pub(crate) ac_popup: Option<Rect>,
    pub(crate) buttons: Vec<(ActionBtn, Rect)>,
}

pub(crate) fn layout_action_pills(
    area: Rect,
    items: &[(ActionBtn, String, bool)],
) -> Vec<(ActionBtn, String, bool, Rect)> {
    let mut out = Vec::with_capacity(items.len());
    if area.width == 0 || area.height == 0 {
        return out;
    }
    let right_limit = area.x.saturating_add(area.width);
    let bottom_limit = area.y.saturating_add(area.height);
    let mut x = area.x;
    let mut y = area.y;
    for (act, lbl, active) in items {
        let w = (lbl.chars().count() as u16).min(area.width);
        if x > area.x && x.saturating_add(w) > right_limit {
            x = area.x;
            y = y.saturating_add(1);
        }
        if y >= bottom_limit {
            break;
        }
        let clipped_w = w.min(right_limit.saturating_sub(x));
        if clipped_w > 0 {
            out.push((*act, lbl.clone(), *active, Rect { x, y, width: clipped_w, height: 1 }));
        }
        x = x.saturating_add(w + 1);
    }
    out
}

pub(crate) fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

#[derive(Clone, PartialEq)]
enum Mode {
    Home,
    Workspace,
    Fullscreen(usize),
    ConfigTable { row: usize, col_scroll: usize, diff_only: bool },
    RunDetail { run_dir: String, scroll: usize, from_table: bool },
    Diff { scroll: usize },
    Media,
    ThemePicker { themes: Vec<Theme>, idx: usize, prev: String },
    Info { title: String, lines: Vec<String> },
    SshDirs { spec: String, dirs: Vec<RunDir>, idx: usize, query: String },
    ErrorModal { scroll: usize },
    MediaPrompt,
    SshAuth,
}

struct SshAuthModal {
    spec: String,
    dir: String,
    pty: SshPtyAuth,
    input: String,
    sent_notice: Option<String>,
    failed: Option<String>,
    scroll: usize,
    prev_mode: Mode,
}

pub(crate) fn is_secret_prompt(prompt: &str, lines: &[String]) -> bool {
    let check = |s: &str| {
        let lc = s.to_ascii_lowercase();
        lc.contains("password") || lc.contains("passphrase") || lc.contains("pin:")
    };
    if !prompt.trim().is_empty() {
        check(prompt)
    } else {
        lines.last().map(|l| check(l)).unwrap_or(false)
    }
}

struct MediaGroup {
    run_dir: String,
    run_id: String,
    metric: String,
    items: Vec<MediaItem>,
}

struct MediaState {
    tag_idx: usize,
    step_idx: usize,
    list_scroll: usize,
    playing: bool,
    frame_idx: usize,
    last_frame: Instant,
    loaded_key: Option<(String, String, u64)>,
    preview_png: Option<Vec<u8>>,
    video_frames: Vec<Vec<u8>>,
    video_loading: bool,
    video_rx: Option<Receiver<((String, String, u64), Result<Vec<Vec<u8>>, String>)>>,
    preview_note: Option<String>,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            tag_idx: 0,
            step_idx: 0,
            list_scroll: 0,
            playing: false,
            frame_idx: 0,
            last_frame: Instant::now(),
            loaded_key: None,
            preview_png: None,
            video_frames: Vec::new(),
            video_loading: false,
            video_rx: None,
            preview_note: None,
        }
    }
}

#[derive(Clone)]
enum PendingMediaSource {
    Wandb { spec: String },
    Ssh { spec: String, dir: String },
}

struct MediaPromptState {
    source: PendingMediaSource,
    never_ask: bool,
    focus: u8,
    prev_mode: Mode,
}

struct PullResult {
    provider: &'static str,
    spec: String,
    out_dir: PathBuf,
    focus_single: bool,
    include_media: bool,
    live: Option<LiveSource>,
    outcome: Result<Vec<String>, String>,
}

/// What a live pull reads again at each refresh: a project or run of a remote API, or a TensorBoard logdir
/// on this machine.
#[derive(Clone)]
enum LiveSource {
    Remote(RemoteRef),
    TensorBoard(PathBuf),
}

impl LiveSource {
    /// The shortest wait between two refreshes: a remote API is not asked more often than every 10s.
    fn min_secs(&self) -> u64 {
        match self {
            LiveSource::Remote(_) => 10,
            LiveSource::TensorBoard(_) => 1,
        }
    }

    fn label(&self) -> String {
        match self {
            LiveSource::Remote(r) => match r.run_id {
                Some(ref rid) => format!("{}/{}/{}", r.entity, r.project, rid),
                None => format!("{}/{}", r.entity, r.project),
            },
            LiveSource::TensorBoard(logdir) => logdir.display().to_string(),
        }
    }

    fn pull(&self, provider: &str, out_dir: &Path, key: Option<MasterKey>, include_media: bool) -> io::Result<Vec<String>> {
        match self {
            LiveSource::Remote(remote) if provider == "wandb" => pull_wandb_with_opts(remote, out_dir, key, include_media),
            LiveSource::Remote(remote) => pull_swanlab(remote, out_dir, key),
            LiveSource::TensorBoard(logdir) => convert_tensorboard_dir(logdir, out_dir, key),
        }
    }
}

struct ActiveRemotePull {
    provider: &'static str,
    source: LiveSource,
    stop: Arc<AtomicBool>,
    sync_secs: Arc<AtomicU64>,
    force_now: Arc<AtomicBool>,
    syncing: Arc<AtomicBool>,
    media_downloading: Arc<AtomicBool>,
    updated: Arc<AtomicBool>,
}

struct App {
    source: SourceManager,
    key: Option<MasterKey>,
    encrypted: bool,
    config: UserConfig,
    keys: KeyBindings,
    raw_theme: Theme,
    theme: ThemeColors,
    runs: Vec<RunInfo>,
    data_rev: u64,
    series_cache: RefCell<BTreeMap<(u64, String, String, u64, bool, u64, usize), Vec<(String, Vec<(f64, f64)>)>>>,
    selected: BTreeSet<String>,
    known_runs: BTreeSet<String>,
    user_cleared_all: bool,
    active_filter: Option<String>,
    search_query: String,
    search_mode: bool,
    focused_run: Option<String>,
    run_cursor: usize,
    run_scroll: usize,
    runs_visible: usize,
    theme_scroll: usize,
    recent_cursor: usize,
    explicit_home: bool,
    plots: Vec<PlotPane>,
    plot_idx: usize,
    focused_section: Option<String>,
    plot_row_scroll: usize,
    plot_visible_rows: usize,
    collapsed_sections: BTreeSet<String>,
    focus: Focus,
    mode: Mode,
    ema: f64,
    line_width: f32,
    show_preempted: bool,
    render_mode: RenderMode,
    kitty_supported: bool,
    kitty_plots: Vec<KittyPlot>,
    kitty_media: Option<(Rect, Vec<u8>)>,
    kitty_media_thumbs: Vec<(Rect, Vec<u8>)>,
    media_thumbs: BTreeMap<(String, String, u64), Vec<Vec<u8>>>,
    media_thumb_loading: BTreeSet<(String, String, u64)>,
    media_thumb_tx: mpsc::Sender<((String, String, u64), Vec<Vec<u8>>)>,
    media_thumb_rx: Receiver<((String, String, u64), Vec<Vec<u8>>)>,
    media_grid_frame: usize,
    media_grid_last_frame: Instant,
    media: MediaState,
    cmd_mode: bool,
    cmd_buf: String,
    /// Index into `config.cmd_history` while recalling with ↑/↓ (None = editing a fresh line).
    hist_idx: Option<usize>,
    /// What was typed before recall started; restored on ↓ past the newest entry and used as a prefix filter.
    hist_draft: String,
    ac_idx: usize,
    ac_scroll: usize,
    theme_preview_backup: Option<String>,
    theme_prev_mode: Option<Mode>,
    active_palette: Option<String>,
    palette_preview_backup: Option<Option<String>>,
    help_open: bool,
    help_scroll: usize,
    toast: Option<(String, bool, Instant)>,
    flash_btn: Option<(ActionBtn, Instant)>,
    pending_back: Option<(Instant, Mode)>,
    logo_anim_start: Option<Instant>,
    delete_mode: bool,
    tick: usize,
    spinner_hold: usize,
    refreshing: Arc<AtomicBool>,
    refresh_started_at: Option<Instant>,
    manual_refresh_until: Option<Instant>,
    refresh_rx: Option<Receiver<Vec<RunInfo>>>,
    run_color_map: HashMap<String, usize>,
    next_color_idx: usize,
    pulling_label: Option<String>,
    pull_rx: Option<Receiver<PullResult>>,
    media_check_rx: Option<Receiver<(PendingMediaSource, bool)>>,
    media_check_pending: Option<(PendingMediaSource, Instant)>,
    media_prompt: Option<MediaPromptState>,
    active_remote_pull: Option<ActiveRemotePull>,
    active_session: Option<RecentSource>,
    pending_launch: Option<TuiLaunchOpts>,
    ssh_auth: Option<SshAuthModal>,
    ssh_probe_rx: Option<Receiver<(String, String, Result<bool, String>)>>,
    ssh_dirs_rx: Option<Receiver<(String, Vec<RunDir>)>>,
    ssh_connect_error: Option<String>,
    available_update: Option<String>,
    update_check_rx: Option<Receiver<Option<String>>>,
    updating: bool,
    update_progress: Arc<Mutex<(u8, String)>>,
    update_rx: Option<Receiver<Result<String, String>>>,
    should_exec_restart: bool,
    mouse_capture: bool,
    pending_mouse_toggle: Option<bool>,
    last_refresh: Instant,
    started_at: Instant,
    last_seen_sync_ms: Option<u64>,
    hits: Hitboxes,
    drag_zoom: Option<DragZoom>,
    cell_px: (usize, usize),
    last_cols: u16,
}

#[derive(Clone)]
enum HomeAction {
    RunUpdate,
    OpenRecent(RecentSource),
    Prewrite(&'static str),
    OpenThemes,
}

impl App {
    fn home_items(&self) -> Vec<(String, &'static str, HomeAction)> {
        let mut items = Vec::new();
        if let Some(ref tag) = self.available_update {
            items.push((
                format!("↑ Update: v{} -> {tag}", env!("CARGO_PKG_VERSION")),
                "Enter to update & restart",
                HomeAction::RunUpdate,
            ));
        }
        for src in self.config.recent_sources.iter().take(6) {
            let warm = self.is_warm_session(src);
            let (lbl, default_desc) = match src.kind.as_deref() {
                Some("wandb") => (format!("wandb {}", truncate(&src.dir, 26)), "reopen W&B project"),
                Some("swanlab") => (format!("swanlab {}", truncate(&src.dir, 26)), "reopen SwanLab project"),
                Some("tensorboard") => (format!("tb {}", truncate(&src.dir, 28)), "reopen TensorBoard logs"),
                _ => match &src.ssh {
                    Some(s) if !s.is_empty() => (format!("ssh {}", truncate(s, 26)), "reopen recent project"),
                    _ => (format!("local {}", truncate(&src.dir, 26)), "reopen recent project"),
                },
            };
            let desc = if warm { "open" } else { default_desc };
            items.push((lbl, desc, HomeAction::OpenRecent(src.clone())));
        }
        items.push(("/dir ./runs".into(), "open local runs folder", HomeAction::Prewrite("/dir ")));
        items.push(("/ssh user@cluster:/path".into(), "stream remote cluster live", HomeAction::Prewrite("/ssh ")));
        items.push(("/wandb entity/project".into(), "pull & convert W&B runs", HomeAction::Prewrite("/wandb ")));
        items.push(("/swanlab user/project".into(), "pull & convert SwanLab runs", HomeAction::Prewrite("/swanlab ")));
        items.push(("/theme".into(), "switch terminal theme", HomeAction::OpenThemes));
        items
    }

    fn run_home_action(&mut self, action: HomeAction) -> bool {
        match action {
            HomeAction::RunUpdate => self.start_silent_update(),
            HomeAction::OpenRecent(src) => self.open_recent(src),
            HomeAction::Prewrite(prefix) => {
                self.cmd_mode = true;
                self.cmd_buf = prefix.to_string();
                self.ac_idx = 0;
            }
            HomeAction::OpenThemes => {
                let _ = self.execute_slash("/theme");
            }
        }
        false
    }
}

impl App {
    fn new(source: SourceManager, key: Option<MasterKey>, config: UserConfig) -> Self {
        let encrypted = key.is_some();
        let no_color = env::var("NO_COLOR").map(|v| !v.is_empty()).unwrap_or(false);
        let raw_theme = get_theme(&config.theme);
        let active_palette = config.palette.clone();
        let theme = ThemeColors::from_theme_and_palette(&raw_theme, active_palette.as_deref(), no_color);
        let ema = config.ema.clamp(0.0, 0.99);
        let line_width = config.effective_line_width();
        let show_preempted = config.show_preempted;
        let render_mode = config
            .render
            .as_deref()
            .and_then(RenderMode::from_str_opt)
            .unwrap_or_else(|| {
                if is_basic_terminal() {
                    RenderMode::Braille
                } else {
                    RenderMode::Auto
                }
            });
        let (thumb_tx, thumb_rx) = mpsc::channel();
        let mut app = Self {
            source,
            key,
            encrypted,
            config,
            keys: load_keybindings(),
            raw_theme,
            theme,
            runs: Vec::new(),
            data_rev: 0,
            series_cache: RefCell::new(BTreeMap::new()),
            selected: BTreeSet::new(),
            known_runs: BTreeSet::new(),
            user_cleared_all: false,
            active_filter: None,
            search_query: String::new(),
            search_mode: false,
            focused_run: None,
            run_cursor: 0,
            run_scroll: 0,
            runs_visible: 10,
            theme_scroll: 0,
            recent_cursor: 0,
            explicit_home: false,
            plots: Vec::new(),
            plot_idx: 0,
            focused_section: None,
            plot_row_scroll: 0,
            plot_visible_rows: 2,
            collapsed_sections: BTreeSet::new(),
            focus: Focus::Sidebar,
            mode: Mode::Home,
            ema,
            line_width,
            show_preempted,
            render_mode,
            kitty_supported: detect_kitty_graphics(),
            kitty_plots: Vec::new(),
            kitty_media: None,
            kitty_media_thumbs: Vec::new(),
            media_thumbs: BTreeMap::new(),
            media_thumb_loading: BTreeSet::new(),
            media_thumb_tx: thumb_tx,
            media_thumb_rx: thumb_rx,
            media_grid_frame: 0,
            media_grid_last_frame: Instant::now(),
            media: MediaState::default(),
            cmd_mode: false,
            cmd_buf: String::new(),
            hist_idx: None,
            hist_draft: String::new(),
            ac_idx: 0,
            ac_scroll: 0,
            theme_preview_backup: None,
            theme_prev_mode: None,
            active_palette,
            palette_preview_backup: None,
            help_open: false,
            help_scroll: 0,
            toast: None,
            flash_btn: None,
            pending_back: None,
            logo_anim_start: Some(Instant::now()),
            delete_mode: false,
            tick: 0,
            spinner_hold: 0,
            refreshing: Arc::new(AtomicBool::new(false)),
            refresh_started_at: None,
            manual_refresh_until: None,
            refresh_rx: None,
            run_color_map: HashMap::new(),
            next_color_idx: 0,
            pulling_label: None,
            pull_rx: None,
            media_check_rx: None,
            media_check_pending: None,
            media_prompt: None,
            active_remote_pull: None,
            active_session: None,
            pending_launch: None,
            ssh_auth: None,
            ssh_probe_rx: None,
            ssh_dirs_rx: None,
            ssh_connect_error: None,
            available_update: None,
            update_check_rx: None,
            updating: false,
            update_progress: Arc::new(Mutex::new((0, String::new()))),
            update_rx: None,
            should_exec_restart: false,
            mouse_capture: true,
            pending_mouse_toggle: None,
            last_refresh: Instant::now(),
            started_at: Instant::now(),
            last_seen_sync_ms: None,
            hits: Hitboxes::default(),
            drag_zoom: None,
            cell_px: query_cell_pixel_size(),
            last_cols: 120,
        };
        app.trigger_refresh();
        let (utx, urx) = mpsc::channel();
        app.update_check_rx = Some(urx);
        thread::spawn(move || {
            let _ = utx.send(check_newer_release());
        });
        app
    }

    fn start_silent_update(&mut self) {
        if self.updating {
            return;
        }
        self.updating = true;
        if let Ok(mut p) = self.update_progress.lock() {
            *p = (2, "starting".into());
        }
        self.pulling_label = Some("Updating tinytrack...".into());
        let prog = Arc::clone(&self.update_progress);
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        thread::spawn(move || {
            let res = run_update_with_progress(false, false, |pct, stage| {
                if let Ok(mut p) = prog.lock() {
                    *p = (pct, stage.to_string());
                }
            })
            .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
    }

    fn apply_pending_launch(&mut self) {
        let Some(opts) = self.pending_launch.take() else {
            return;
        };
        if let Some(ref expr) = opts.filter {
            if apply_select_expr(&self.runs, &mut self.selected, expr).is_ok() {
                self.active_filter = Some(expr.clone());
                self.user_cleared_all = self.selected.is_empty();
            }
        }
        if !opts.plots.is_empty() {
            self.plots = opts
                .plots
                .iter()
                .map(|(y, x)| {
                    let mut p = PlotPane::new(
                        y.clone(),
                        x.as_deref().map(XAxis::parse).unwrap_or(XAxis::Step),
                    );
                    p.x_range = opts.xrange;
                    p.y_range = opts.yrange;
                    p
                })
                .collect();
            self.plot_idx = 0;
        } else if opts.xrange.is_some() || opts.yrange.is_some() {
            for p in &mut self.plots {
                if !p.is_media {
                    if opts.xrange.is_some() {
                        p.x_range = opts.xrange;
                    }
                    if opts.yrange.is_some() {
                        p.y_range = opts.yrange;
                    }
                }
            }
        }
        if let Some(zidx) = opts.zoom {
            if !self.plots.is_empty() {
                let idx = zidx.min(self.plots.len() - 1);
                self.plot_idx = idx;
                self.focus = Focus::Grid;
                self.mode = Mode::Fullscreen(idx);
            }
        }
    }

    fn bump_data_rev(&mut self) {
        self.data_rev = self.data_rev.wrapping_add(1);
        self.series_cache.borrow_mut().clear();
    }

    /// Sort `self.runs` strictly by creation time: newest at top (index 0), oldest at bottom,
    /// with deterministic tie-breaker on `(id, run_dir)`. Never sorts by `updated_ms`/mtime.
    fn sort_runs_by_created(&mut self) {
        sort_runs_newest_first(&mut self.runs);
    }

    /// Assign persistent deterministic palette indices to newly discovered runs,
    /// sorted by `(created_ms, run_dir)`. Existing runs NEVER change color on live updates.
    fn assign_run_colors(&mut self) {
        let mut unseen: Vec<(u64, String)> = self
            .runs
            .iter()
            .filter(|r| !self.run_color_map.contains_key(&r.run_dir))
            .map(|r| (r.created_ms, r.run_dir.clone()))
            .collect();
        unseen.sort();
        for (_, rd) in unseen {
            if !self.run_color_map.contains_key(&rd) {
                self.run_color_map.insert(rd, self.next_color_idx);
                self.next_color_idx += 1;
            }
        }
    }

    fn reset_run_colors(&mut self) {
        self.run_color_map.clear();
        self.next_color_idx = 0;
    }

    fn run_color_idx(&self, run_dir_or_id: &str) -> usize {
        if let Some(&idx) = self.run_color_map.get(run_dir_or_id) {
            return idx;
        }
        if let Some(r) = self.runs.iter().find(|r| r.id == run_dir_or_id) {
            if let Some(&idx) = self.run_color_map.get(&r.run_dir) {
                return idx;
            }
        }
        0
    }

    fn set_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.toast = Some((msg.into(), is_err, Instant::now()));
    }

    fn sync_plots(&mut self) {
        for m in self.all_metrics() {
            if !self.plots.iter().any(|p| !p.is_media && p.y_metric == m) {
                self.plots.push(PlotPane::new(m, XAxis::Step));
            }
        }
        for m in self.all_media_metrics() {
            if !self.plots.iter().any(|p| p.is_media && p.y_metric == m) {
                self.plots.push(PlotPane::new_media(m));
            }
        }
        self.clamp_visible_plot_focus();
    }

    /// Plot indices whose metric/media exists in at least one currently active (selected or focused) run.
    fn visible_plot_indices(&self) -> BTreeSet<usize> {
        let active = self.active_runs(usize::MAX);
        if active.is_empty() {
            return BTreeSet::new();
        }
        let mut scalar_metrics: BTreeSet<&str> = BTreeSet::new();
        let mut media_metrics: BTreeSet<&str> = BTreeSet::new();
        for r in &active {
            for m in &r.metrics {
                scalar_metrics.insert(m.as_str());
            }
            for m in &r.media {
                media_metrics.insert(m.metric.as_str());
            }
        }
        self.plots
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let keep = if p.is_media {
                    media_metrics.contains(p.y_metric.as_str())
                } else {
                    scalar_metrics.contains(p.y_metric.as_str())
                };
                keep.then_some(i)
            })
            .collect()
    }

    fn clamp_visible_plot_focus(&mut self) {
        let vis = self.visible_plot_indices();
        if vis.is_empty() {
            self.plot_idx = 0;
            self.focused_section = None;
            self.plot_row_scroll = 0;
            return;
        }
        if !vis.contains(&self.plot_idx) {
            self.plot_idx = *vis.iter().next().unwrap_or(&0);
        }
        if let Some(ref fsec) = self.focused_section {
            let still_exists = group_plot_sections_filtered(&self.plots, Some(&vis))
                .iter()
                .any(|(s, _)| s == fsec);
            if !still_exists {
                self.focused_section = None;
            }
        }
    }

    fn trigger_refresh(&mut self) {
        if self.refreshing.swap(true, Ordering::SeqCst) { return; }
        let store: Arc<Mutex<Store>> = self.source.store();
        let flag = Arc::clone(&self.refreshing);
        let (tx, rx) = mpsc::channel();
        self.refresh_rx = Some(rx);
        self.last_refresh = Instant::now();
        self.refresh_started_at = Some(Instant::now());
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

    fn stop_remote_pull(&mut self) {
        if let Some(active) = self.active_remote_pull.take() {
            active.stop.store(true, Ordering::SeqCst);
        }
    }

    fn start_remote_pull_loop(
        &mut self,
        provider: &'static str,
        source: LiveSource,
        out_dir: PathBuf,
        include_media: bool,
    ) {
        self.stop_remote_pull();
        let stop = Arc::new(AtomicBool::new(false));
        let sync_secs = Arc::new(AtomicU64::new(self.source.sync_secs));
        let force_now = Arc::new(AtomicBool::new(false));
        let syncing = Arc::new(AtomicBool::new(false));
        let media_downloading = Arc::new(AtomicBool::new(false));
        let updated = Arc::new(AtomicBool::new(false));

        let stop_bg = Arc::clone(&stop);
        let sync_bg = Arc::clone(&sync_secs);
        let force_bg = Arc::clone(&force_now);
        let syncing_bg = Arc::clone(&syncing);
        let media_dl_bg = Arc::clone(&media_downloading);
        let updated_bg = Arc::clone(&updated);
        let source_bg = source.clone();
        let min_secs = source.min_secs();
        let key = self.key.clone();
        let store = self.source.store();

        thread::spawn(move || {
            // Phase 2 for W&B: immediately fetch media in background after fast scalar load
            let media_phase = provider == "wandb" && matches!(source_bg, LiveSource::Remote(_));
            if media_phase && include_media && !stop_bg.load(Ordering::Relaxed) {
                media_dl_bg.store(true, Ordering::Relaxed);
                syncing_bg.store(true, Ordering::Relaxed);
                if source_bg.pull(provider, &out_dir, key.clone(), true).is_ok() {
                    if let Ok(mut s) = store.lock() {
                        let _ = s.refresh();
                    }
                    updated_bg.store(true, Ordering::Release);
                }
                media_dl_bg.store(false, Ordering::Relaxed);
                syncing_bg.store(false, Ordering::Relaxed);
            }
            let mut last_pull = Instant::now();
            while !stop_bg.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(250));
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let forced = force_bg.swap(false, Ordering::SeqCst);
                let secs = sync_bg.load(Ordering::Relaxed);
                let due = secs > 0 && last_pull.elapsed() >= Duration::from_secs(secs.max(min_secs));
                if !forced && !due {
                    continue;
                }
                syncing_bg.store(true, Ordering::Relaxed);
                if source_bg.pull(provider, &out_dir, key.clone(), include_media).is_ok() {
                    if let Ok(mut s) = store.lock() {
                        let _ = s.refresh();
                    }
                    updated_bg.store(true, Ordering::Release);
                }
                syncing_bg.store(false, Ordering::Relaxed);
                last_pull = Instant::now();
            }
        });

        self.active_remote_pull = Some(ActiveRemotePull {
            provider,
            source,
            stop,
            sync_secs,
            force_now,
            syncing,
            media_downloading,
            updated,
        });
    }

    fn start_pull(&mut self, provider: &'static str, spec: String) {
        if self.pull_rx.is_some() || self.media_check_rx.is_some() {
            self.set_toast("A pull is already in progress", true);
            return;
        }
        let expanded = expand_tilde_path(&spec);
        if provider == "wandb" && !expanded.exists() {
            if let Ok(remote) = parse_remote_spec(&spec) {
                if let Some(inc) = self.config.sync_media {
                    self.start_pull_with_media(provider, spec, inc);
                    return;
                }
                let (tx, rx) = mpsc::channel();
                let pending = PendingMediaSource::Wandb { spec: spec.clone() };
                self.pulling_label = Some("Checking remote media...".into());
                self.media_check_rx = Some(rx);
                self.media_check_pending = Some((pending, Instant::now()));
                thread::spawn(move || {
                    let has = wandb_has_media(&remote);
                    let _ = tx.send((PendingMediaSource::Wandb { spec }, has));
                });
                return;
            }
        }
        let inc = self.config.sync_media.unwrap_or(true);
        self.start_pull_with_media(provider, spec, inc);
    }

    fn start_pull_with_media(&mut self, provider: &'static str, spec: String, include_media: bool) {
        if self.pull_rx.is_some() {
            self.set_toast("A pull is already in progress", true);
            return;
        }
        self.stop_remote_pull();
        let out_dir = import_cache_dir(provider, &spec);
        let _ = fs::create_dir_all(&out_dir);
        // If this canonical cache dir already has runs on disk, show them immediately
        // while the background pull fetches incremental updates.
        let dir_str = out_dir.display().to_string();
        let secs = self.source.sync_secs;
        if self.source.switch(String::new(), dir_str, secs).is_ok() {
            let cached_runs = if let Ok(mut s) = self.source.store().lock() {
                let _ = s.refresh();
                s.list_runs()
            } else {
                Vec::new()
            };
            if !cached_runs.is_empty() {
                self.runs.clear();
                self.selected.clear();
                self.known_runs.clear();
                self.reset_run_colors();
                self.plots.clear();
                self.focused_section = None;
                self.media_thumbs.clear();
                self.media_thumb_loading.clear();
                self.active_filter = None;
                self.search_query.clear();
                self.search_mode = false;
                self.user_cleared_all = false;
                self.explicit_home = false;
                self.focused_run = None;
                self.run_cursor = 0;
                self.run_scroll = 0;
                self.runs = cached_runs;
                self.sort_runs_by_created();
                self.assign_run_colors();
                self.bump_data_rev();
                self.auto_select_new_runs();
                self.sync_plots();
                self.mode = Mode::Workspace;
            }
        }
        let key = self.key.clone();
        let (tx, rx) = mpsc::channel();
        self.pulling_label = Some(format!("Pulling from {provider}..."));
        self.pull_rx = Some(rx);

        thread::spawn(move || {
            let mut focus_single = false;
            let mut live: Option<LiveSource> = None;
            let expanded = expand_tilde_path(&spec);
            let outcome: Result<Vec<String>, String> =
                if provider == "tensorboard" {
                    // The logdir is read again at each refresh: the new points of a training that is still
                    // writing show without opening it again.
                    let res = convert_tensorboard_dir(&expanded, &out_dir, key);
                    if res.is_ok() {
                        live = Some(LiveSource::TensorBoard(expanded.clone()));
                    }
                    res.map_err(|e| e.to_string())
                } else if provider == "wandb" && expanded.exists() {
                    convert_wandb_dir(&expanded, &out_dir, key).map_err(|e| e.to_string())
                } else {
                    match parse_remote_spec(&spec) {
                        Ok(remote) => {
                            focus_single = remote.run_id.is_some();
                            let res = if provider == "wandb" {
                                // Phase 1: fast scalars first so Workspace opens immediately;
                                // media downloads in Phase 2 on background thread if include_media.
                                pull_wandb_with_opts(&remote, &out_dir, key, false)
                            } else {
                                pull_swanlab(&remote, &out_dir, key)
                            };
                            if res.is_ok() {
                                live = Some(LiveSource::Remote(remote));
                            }
                            res.map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e),
                    }
                };
            let _ = tx.send(PullResult {
                provider,
                spec,
                out_dir,
                focus_single,
                include_media,
                live,
                outcome,
            });
        });
    }

    fn execute_pending_media_source(&mut self, src: PendingMediaSource, include_media: bool) {
        match src {
            PendingMediaSource::Wandb { spec } => {
                self.start_pull_with_media("wandb", spec, include_media);
            }
            PendingMediaSource::Ssh { spec, dir } => {
                self.complete_ssh_switch(spec, dir, include_media);
            }
        }
    }

    fn resolve_media_prompt(&mut self, include_media: Option<bool>) {
        let Some(prompt) = self.media_prompt.take() else {
            return;
        };
        self.mode = prompt.prev_mode;
        if let Some(inc) = include_media {
            if prompt.never_ask {
                self.config.sync_media = Some(inc);
                let _ = save_config(&self.config);
            }
            self.execute_pending_media_source(prompt.source, inc);
        } else {
            self.set_toast("Cancelled", false);
        }
    }

    fn record_current_source(&mut self) {
        let snap = self.source.status();
        let ssh = if snap.mode == "ssh" && !snap.ssh.is_empty() {
            Some(snap.ssh)
        } else {
            None
        };
        record_recent_source(&mut self.config, snap.dir, ssh);
        let _ = save_config(&self.config);
    }

    fn begin_ssh_connect(&mut self, spec: String, dir: String) {
        self.ssh_connect_error = None;
        match ssh_master_alive(&spec, &dir) {
            Ok(true) => {
                self.finish_ssh_switch(spec, dir, Ok(()));
                return;
            }
            Ok(false) => {}
            Err(e) => {
                self.ssh_connect_error = Some(e);
                self.mode = Mode::ErrorModal { scroll: 0 };
                return;
            }
        }
        if self.ssh_probe_rx.is_some() {
            self.set_toast("SSH connection already in progress...", false);
            return;
        }
        let label = format!("Connecting to {spec}...");
        self.pulling_label = Some(label.clone());
        self.set_toast(label, false);
        let (tx, rx) = mpsc::channel();
        self.ssh_probe_rx = Some(rx);
        thread::spawn(move || {
            let res = try_ssh_master_noninteractive(&spec, &dir);
            let _ = tx.send((spec, dir, res));
        });
    }

    fn open_ssh_auth_modal(&mut self, spec: String, dir: String) {
        match start_ssh_master_pty(&spec, &dir) {
            Ok(pty) => {
                let prev_mode = if self.mode == Mode::SshAuth {
                    Mode::Home
                } else {
                    self.mode.clone()
                };
                self.cmd_mode = false;
                self.cmd_buf.clear();
                self.ssh_auth = Some(SshAuthModal {
                    spec,
                    dir,
                    pty,
                    input: String::new(),
                    sent_notice: None,
                    failed: None,
                    scroll: 0,
                    prev_mode,
                });
                self.mode = Mode::SshAuth;
            }
            Err(e) => {
                self.ssh_connect_error = Some(format!("ssh auth failed: {e}"));
                self.mode = Mode::ErrorModal { scroll: 0 };
            }
        }
    }

    fn is_warm_session(&self, target: &RecentSource) -> bool {
        is_same_recent_session(self.active_session.as_ref(), target)
    }

    fn open_recent(&mut self, src: RecentSource) {
        if self.is_warm_session(&src) {
            let ssh_still_alive = match src.ssh.as_deref().map(str::trim) {
                Some(s) if !s.is_empty() => ssh_master_alive(s, &src.dir).unwrap_or(false),
                _ => true,
            };
            if ssh_still_alive {
                self.explicit_home = false;
                self.mode = Mode::Workspace;
                self.focus = Focus::Sidebar;
                return;
            }
            self.active_session = None;
        }
        self.stop_remote_pull();
        match src.kind.as_deref() {
            Some("wandb") => {
                self.start_pull("wandb", src.dir);
                return;
            }
            Some("swanlab") => {
                self.start_pull("swanlab", src.dir);
                return;
            }
            Some("tensorboard") => {
                self.start_pull("tensorboard", src.dir);
                return;
            }
            _ => {}
        }
        if let Some(ssh) = src.ssh.filter(|s| !s.trim().is_empty()) {
            self.begin_ssh_connect(ssh, src.dir);
            return;
        }
        let secs = self.source.sync_secs;
        match self.source.switch(String::new(), src.dir.clone(), secs) {
            Ok(_) => {
                self.runs.clear();
                self.selected.clear();
                self.known_runs.clear();
                self.reset_run_colors();
                self.user_cleared_all = false;
                self.active_filter = None;
                self.search_query.clear();
                self.search_mode = false;
                self.plots.clear();
                self.focused_section = None;
                self.media_thumbs.clear();
                self.media_thumb_loading.clear();
                self.focused_run = None;
                self.explicit_home = false;
                self.mode = Mode::Workspace;
                self.focus = Focus::Sidebar;
                self.active_session = Some(RecentSource {
                    kind: None,
                    dir: src.dir.clone(),
                    ssh: None,
                });
                self.spinner_hold = 3;
                self.record_current_source();
                self.trigger_refresh();
                self.set_toast(format!("✓ Opened {}", src.dir), false);
            }
            Err(e) => self.set_toast(format!("open error: {e}"), true),
        }
    }

    fn finish_ssh_switch(&mut self, spec: String, dir: String, auth_res: Result<(), String>) {
        if let Err(e) = auth_res {
            self.set_toast(format!("ssh auth failed: {e}"), true);
            return;
        }
        if ssh_spec_has_no_dir(&spec, &dir) {
            // No directory given: look for the ones that hold runs and let the user choose.
            let (tx, rx) = mpsc::channel();
            self.pulling_label = Some(format!("Looking for runs on {spec}..."));
            self.ssh_dirs_rx = Some(rx);
            thread::spawn(move || {
                let dirs = ssh_list_run_dirs(&spec, &dir);
                let _ = tx.send((spec, dirs));
            });
            return;
        }
        self.open_ssh_dir(spec, dir);
    }

    fn open_ssh_dir(&mut self, spec: String, dir: String) {
        if let Some(inc) = self.config.sync_media {
            self.complete_ssh_switch(spec, dir, inc);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let pending = PendingMediaSource::Ssh { spec: spec.clone(), dir: dir.clone() };
        self.pulling_label = Some("Checking remote media...".into());
        self.media_check_rx = Some(rx);
        self.media_check_pending = Some((pending, Instant::now()));
        thread::spawn(move || {
            let has = ssh_remote_has_media(&spec, &dir);
            let _ = tx.send((PendingMediaSource::Ssh { spec, dir }, has));
        });
    }

    fn complete_ssh_switch(&mut self, spec: String, dir: String, include_media: bool) {
        self.stop_remote_pull();
        self.source.set_include_media(include_media);
        let secs = self.source.sync_secs;
        match self.source.switch(spec.clone(), dir.clone(), secs) {
            Ok(_) => {
                self.runs.clear();
                self.selected.clear();
                self.known_runs.clear();
                self.reset_run_colors();
                self.user_cleared_all = false;
                self.active_filter = None;
                self.search_query.clear();
                self.search_mode = false;
                self.plots.clear();
                self.focused_section = None;
                self.media_thumbs.clear();
                self.media_thumb_loading.clear();
                self.focused_run = None;
                self.explicit_home = false;
                self.mode = Mode::Workspace;
                self.focus = Focus::Sidebar;
                self.active_session = Some(RecentSource {
                    kind: None,
                    dir,
                    ssh: Some(spec.clone()),
                });
                self.spinner_hold = 6;
                self.record_current_source();
                self.trigger_refresh();
                self.set_toast(format!("✓ Connected to {} (12h session)", truncate(&spec, 28)), false);
            }
            Err(e) => self.set_toast(format!("ssh error: {e}"), true),
        }
    }

    fn poll_background(&mut self) -> bool {
        let mut dirty = false;
        let mut completed_ok = false;
        if let Some(ref mut modal) = self.ssh_auth {
            if modal.failed.is_none() {
                let (_, _, done) = modal.pty.snapshot();
                self.tick = self.tick.wrapping_add(1);
                dirty = true;
                match done {
                    Some(Ok(())) => completed_ok = true,
                    Some(Err(err)) => {
                        modal.failed = Some(err);
                        modal.scroll = usize::MAX;
                    }
                    None => {}
                }
            }
        }
        if completed_ok {
            if let Some(finished) = self.ssh_auth.take() {
                self.mode = finished.prev_mode;
                self.finish_ssh_switch(finished.spec, finished.dir, Ok(()));
            }
        }
        if let Some((_, _, t)) = self.toast {
            if t.elapsed() >= Duration::from_secs(3) {
                self.toast = None;
                dirty = true;
            }
        }
        if let Some((_, t)) = self.flash_btn {
            if t.elapsed() >= Duration::from_millis(160) {
                self.flash_btn = None;
            }
            dirty = true;
        }
        if let Some((t, ref target)) = self.pending_back {
            if t.elapsed() >= Duration::from_millis(90) {
                let next_mode = target.clone();
                self.pending_back = None;
                if !matches!(self.mode, Mode::SshAuth | Mode::MediaPrompt) {
                    if matches!(self.mode, Mode::ConfigTable { .. })
                        && next_mode == Mode::Workspace
                        && self.selected.is_empty()
                        && self.focused_run.is_none()
                    {
                        self.focus = Focus::Sidebar;
                    }
                    self.mode = next_mode;
                }
            }
            dirty = true;
        }
        if let Some(t0) = self.logo_anim_start {
            if t0.elapsed() >= Duration::from_millis(1150) {
                self.logo_anim_start = None;
                dirty = true;
            } else if self.mode == Mode::Home {
                dirty = true;
            }
        }
        if let Some(rx) = &self.refresh_rx {
            if let Ok(runs) = rx.try_recv() {
                let had_runs = !self.runs.is_empty();
                self.runs = runs;
                self.sort_runs_by_created();
                self.assign_run_colors();
                self.bump_data_rev();
                self.auto_select_new_runs();
                if self.run_cursor >= self.runs.len() {
                    self.run_cursor = self.runs.len().saturating_sub(1);
                }
                self.sync_plots();
                if !self.runs.is_empty() {
                    if !had_runs && self.active_remote_pull.is_none() && !self.explicit_home {
                        self.record_current_source();
                    }
                    if self.mode == Mode::Home && !self.explicit_home {
                        self.mode = Mode::Workspace;
                    }
                    if self.pull_rx.is_none() && self.media_check_rx.is_none() {
                        self.apply_pending_launch();
                    }
                }
                self.refresh_rx = None;
                self.refresh_started_at = None;
                dirty = true;
            }
        }
        if let Some(rx) = &self.ssh_probe_rx {
            if let Ok((spec, dir, res)) = rx.try_recv() {
                self.ssh_probe_rx = None;
                self.pulling_label = None;
                match res {
                    Ok(true) => {
                        // Non-interactive key/agent auth succeeded silently: skip auth modal completely.
                        self.finish_ssh_switch(spec, dir, Ok(()));
                    }
                    Ok(false) => {
                        // Interactive auth (password/OTP/Duo) is genuinely required.
                        self.open_ssh_auth_modal(spec, dir);
                    }
                    Err(msg) => {
                        self.ssh_connect_error = Some(msg);
                        self.mode = Mode::ErrorModal { scroll: 0 };
                    }
                }
                dirty = true;
            }
        }
        if let Some(rx) = &self.ssh_dirs_rx {
            if let Ok((spec, dirs)) = rx.try_recv() {
                self.ssh_dirs_rx = None;
                self.pulling_label = None;
                if dirs.is_empty() {
                    self.open_ssh_dir(spec, String::new());
                } else {
                    self.mode = Mode::SshDirs { spec, dirs, idx: 0, query: String::new() };
                }
                dirty = true;
            }
        }
        if let Some(rx) = &self.media_check_rx {
            if let Ok((src, has_media)) = rx.try_recv() {
                self.media_check_rx = None;
                self.media_check_pending = None;
                self.pulling_label = None;
                if has_media {
                    let prev_mode = if self.mode == Mode::MediaPrompt {
                        Mode::Home
                    } else {
                        self.mode.clone()
                    };
                    self.media_prompt = Some(MediaPromptState {
                        source: src,
                        never_ask: false,
                        focus: 1,
                        prev_mode,
                    });
                    self.mode = Mode::MediaPrompt;
                } else {
                    self.execute_pending_media_source(src, true);
                }
                dirty = true;
            } else if self
                .media_check_pending
                .as_ref()
                .map_or(false, |(_, t)| t.elapsed() >= Duration::from_secs(15))
            {
                self.media_check_rx = None;
                self.pulling_label = None;
                if let Some((src, _)) = self.media_check_pending.take() {
                    self.execute_pending_media_source(src, true);
                }
                dirty = true;
            }
        }
        if let Some(rx) = &self.pull_rx {
            if let Ok(res) = rx.try_recv() {
                self.pull_rx = None;
                self.pulling_label = None;
                match res.outcome {
                    Ok(ids) => {
                        let n = ids.len();
                        let secs = self.source.sync_secs;
                        let dir_str = res.out_dir.display().to_string();
                        let already_loaded = self.source.status().mode == "local"
                            && self.source.status().dir == dir_str
                            && !self.runs.is_empty();
                        if !already_loaded {
                            if let Err(e) = self.source.switch(String::new(), dir_str, secs) {
                                self.set_toast(format!("{} switch error: {e}", res.provider), true);
                                dirty = true;
                                return dirty;
                            }
                            self.runs.clear();
                            self.selected.clear();
                            self.known_runs.clear();
                            self.reset_run_colors();
                            self.plots.clear();
                            self.focused_section = None;
                            self.media_thumbs.clear();
                            self.media_thumb_loading.clear();
                            self.active_filter = None;
                            self.search_query.clear();
                            self.search_mode = false;
                            self.user_cleared_all = false;
                            self.explicit_home = false;
                            self.focused_run = None;
                            self.run_cursor = 0;
                            self.run_scroll = 0;
                        }
                        if let Ok(mut s) = self.source.store().lock() {
                            let _ = s.refresh();
                            self.runs = s.list_runs();
                        }
                        self.sort_runs_by_created();
                        self.assign_run_colors();
                        self.bump_data_rev();
                        self.auto_select_new_runs();
                        for id in &ids {
                            if let Ok(r) = resolve_run(&self.runs, id) {
                                self.selected.insert(r.run_dir.clone());
                                self.known_runs.insert(r.run_dir.clone());
                            }
                        }
                        if res.focus_single && ids.len() == 1 {
                            if let Ok(r) = resolve_run(&self.runs, &ids[0]) {
                                self.focused_run = Some(r.run_dir.clone());
                            }
                        }
                        self.sync_plots();
                        self.mode = Mode::Workspace;
                        self.focus = Focus::Sidebar;
                        self.apply_pending_launch();
                        record_recent_entry(
                            &mut self.config,
                            Some(res.provider.to_string()),
                            res.spec.clone(),
                            None,
                        );
                        let _ = save_config(&self.config);
                        self.active_session = Some(RecentSource {
                            kind: Some(res.provider.to_string()),
                            dir: res.spec,
                            ssh: None,
                        });
                        if let Some(source) = res.live {
                            let min_secs = source.min_secs();
                            self.start_remote_pull_loop(res.provider, source, res.out_dir, res.include_media);
                            if secs == 0 {
                                self.set_toast(
                                    format!("✓ Loaded {n} run(s) from {} (auto-sync paused)", res.provider),
                                    false,
                                );
                            } else {
                                self.set_toast(
                                    format!(
                                        "✓ Loaded {n} run(s) from {} (live sync every {}s)",
                                        res.provider,
                                        secs.max(min_secs)
                                    ),
                                    false,
                                );
                            }
                        } else {
                            self.set_toast(format!("✓ Loaded {n} run(s) from {}", res.provider), false);
                        }
                    }
                    Err(e) => {
                        self.sync_plots();
                        self.set_toast(format!("{} error: {e}", res.provider), true);
                    }
                }
                dirty = true;
            }
        }
        if let Some(rx) = &self.update_check_rx {
            if let Ok(opt) = rx.try_recv() {
                self.update_check_rx = None;
                if let Some(tag) = opt {
                    if is_newer_version(&tag, env!("CARGO_PKG_VERSION")) {
                        let first_time = self.available_update.is_none();
                        self.available_update = Some(tag.clone());
                        if first_time && self.mode != Mode::Home {
                            self.set_toast(
                                format!("↑ Update available: {tag} — run /update or click badge"),
                                false,
                            );
                        }
                        dirty = true;
                    }
                }
            }
        }
        if let Some(rx) = &self.update_rx {
            if let Ok(res) = rx.try_recv() {
                self.update_rx = None;
                self.updating = false;
                self.pulling_label = None;
                match res {
                    Ok(_) => self.should_exec_restart = true,
                    Err(e) => self.set_toast(format!("update failed: {e}"), true),
                }
                dirty = true;
            }
        }
        if self
            .active_remote_pull
            .as_ref()
            .map_or(false, |p| p.updated.swap(false, Ordering::AcqRel))
        {
            self.trigger_refresh();
            dirty = true;
        }
        let cur_sync_ms = self.source.status().last_sync_ms;
        if cur_sync_ms.is_some() && cur_sync_ms != self.last_seen_sync_ms {
            self.last_seen_sync_ms = cur_sync_ms;
            self.trigger_refresh();
            dirty = true;
        }
        if self.source.sync_secs > 0 {
            let interval = Duration::from_secs(self.source.sync_secs.max(2));
            if self.last_refresh.elapsed() >= interval && !self.refreshing.load(Ordering::Relaxed) {
                self.trigger_refresh();
            }
        }
        if let Some(rx) = &self.media.video_rx {
            if let Ok((key, res)) = rx.try_recv() {
                self.media.video_rx = None;
                self.media.video_loading = false;
                if self.media.loaded_key.as_ref() == Some(&key) {
                    match res {
                        Ok(frames) if !frames.is_empty() => {
                            self.media.video_frames = frames;
                            self.media.frame_idx = 0;
                            self.media.playing = true;
                            self.media.last_frame = Instant::now();
                            self.media.preview_note = None;
                        }
                        Ok(_) => {
                            self.media.preview_note = Some("No frames extracted; press [o] Open to play in OS viewer".into());
                        }
                        Err(e) => {
                            self.media.preview_note = Some(format!("{e}  (press [o] Open to play in OS viewer)"));
                        }
                    }
                }
                dirty = true;
            }
        }
        while let Ok((key, frames)) = self.media_thumb_rx.try_recv() {
            self.media_thumb_loading.remove(&key);
            self.media_thumbs.insert(key, frames);
            dirty = true;
        }
        if self.mode == Mode::Workspace
            && !self.collapsed_sections.contains("media")
            && self.media_thumbs.values().any(|f| f.len() > 1)
            && self.media_grid_last_frame.elapsed() >= Duration::from_millis(125)
        {
            self.media_grid_frame = self.media_grid_frame.wrapping_add(1);
            self.media_grid_last_frame = Instant::now();
            dirty = true;
        }
        if self.mode == Mode::Media
            && self.media.playing
            && !self.media.video_frames.is_empty()
            && self.media.last_frame.elapsed() >= Duration::from_millis(110)
        {
            self.media.frame_idx = (self.media.frame_idx + 1) % self.media.video_frames.len();
            self.media.last_frame = Instant::now();
            dirty = true;
        }
        if self.manual_refresh_until.map_or(false, |t| Instant::now() >= t) {
            self.manual_refresh_until = None;
            dirty = true;
        }
        let busy = self.is_busy();
        let empty_shimmer = self.is_empty_shimmer();
        if busy || empty_shimmer {
            self.tick = self.tick.wrapping_add(1);
            dirty = true;
        }
        self.spinner_hold = self.spinner_hold.saturating_sub(1);
        dirty
    }

    fn is_empty_shimmer(&self) -> bool {
        self.mode == Mode::Workspace
            && !self.help_open
            && (self.runs.is_empty() || (self.selected.is_empty() && self.focused_run.is_none()))
    }

    fn is_animating_smooth(&self) -> bool {
        (self.mode == Mode::Home && self.logo_anim_start.is_some()) || self.is_empty_shimmer()
    }

    fn is_busy(&self) -> bool {
        let in_flight_ms = if self.refreshing.load(Ordering::Relaxed)
            || self.source.status().syncing
            || self.active_remote_pull.as_ref().map_or(false, |p| p.syncing.load(Ordering::Relaxed))
        {
            Some(
                self.refresh_started_at
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(0),
            )
        } else {
            None
        };
        let manual_active = self.manual_refresh_until.map_or(false, |t| Instant::now() < t);
        let remote_pull_active = self.pulling_label.is_some()
            || self
                .active_remote_pull
                .as_ref()
                .map_or(false, |p| p.media_downloading.load(Ordering::Relaxed));
        should_show_sync_indicator(
            in_flight_ms,
            manual_active,
            remote_pull_active,
            self.media.video_loading || self.updating,
        )
    }

    fn all_metrics(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for r in &self.runs {
            for m in &r.metrics { set.insert(m.clone()); }
        }
        set.into_iter().collect()
    }

    fn all_media_metrics(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for r in &self.runs {
            for m in &r.media { set.insert(m.metric.clone()); }
        }
        set.into_iter().collect()
    }

    fn open_media_for_metric(&mut self, metric: &str) {
        let groups = self.media_groups();
        if let Some(pos) = groups.iter().position(|g| g.metric == metric) {
            self.media.tag_idx = pos;
            self.media.step_idx = groups[pos].items.len().saturating_sub(1);
        } else {
            self.media.tag_idx = 0;
            self.media.step_idx = 0;
        }
        self.mode = Mode::Media;
        self.ensure_media_loaded();
        if !self.media.video_frames.is_empty() {
            self.media.playing = true;
            self.media.last_frame = Instant::now();
        }
    }

    fn run_names(&self) -> Vec<String> { self.runs.iter().map(|r| r.id.clone()).collect() }
    fn theme_names(&self) -> Vec<String> { load_all_themes().into_iter().map(|t| t.name).collect() }

    fn all_tags(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for r in &self.runs {
            for t in &r.tags {
                set.insert(t.clone());
            }
        }
        set.into_iter().collect()
    }

    fn all_projects(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for r in &self.runs {
            if !r.project.is_empty() {
                set.insert(r.project.clone());
            }
        }
        set.into_iter().collect()
    }

    fn all_config_keys(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for r in &self.runs {
            let mut kv = BTreeMap::new();
            flatten_json(&r.config, "", &mut kv);
            for k in kv.into_keys() {
                set.insert(k);
            }
        }
        set.into_iter().collect()
    }

    fn auto_select_new_runs(&mut self) {
        let should_auto = self.active_filter.is_none() && !self.user_cleared_all;
        for r in &self.runs {
            if self.known_runs.insert(r.run_dir.clone()) && should_auto {
                self.selected.insert(r.run_dir.clone());
            }
        }
    }

    fn toggle_mouse_capture(&mut self, target: Option<bool>) {
        let next = target.unwrap_or(!self.mouse_capture);
        self.mouse_capture = next;
        self.pending_mouse_toggle = Some(next);
        if next {
            self.set_toast("✓ Mouse capture ON (click & scroll enabled)", false);
        } else {
            self.set_toast("Mouse capture OFF — drag to select & copy text (press m to re-enable)", false);
        }
    }

    fn active_runs(&self, max: usize) -> Vec<&RunInfo> {
        if let Some(ref rd) = self.focused_run {
            if let Some(r) = self.runs.iter().find(|r| &r.run_dir == rd) {
                return vec![r];
            }
        }
        self.runs
            .iter()
            .filter(|r| self.selected.contains(&r.run_dir))
            .take(max)
            .collect()
    }

    fn cmd_context(&self) -> CmdContext {
        if self.runs.is_empty() || self.mode == Mode::Home {
            return CmdContext::Home { has_runs: !self.runs.is_empty() };
        }
        match self.mode {
            Mode::Fullscreen(_) => CmdContext::Fullscreen,
            Mode::Workspace if self.focus == Focus::Grid && !self.plots.is_empty() => {
                CmdContext::WorkspacePlot
            }
            _ => CmdContext::WorkspaceSidebar,
        }
    }

    fn current_suggestions(&self) -> Vec<Suggestion> {
        if !self.cmd_mode { return Vec::new(); }
        autocomplete_with_meta(
            &self.cmd_buf,
            &self.run_names(),
            &self.all_metrics(),
            &self.theme_names(),
            &self.all_tags(),
            &self.all_projects(),
            &self.all_config_keys(),
            self.cmd_context(),
            self.active_filter.is_some(),
        )
    }

    fn focus_border_color(&self) -> Color {
        if self.active_filter.is_some() && !self.theme.no_color {
            self.theme.filter_accent
        } else {
            self.theme.accent
        }
    }

    fn run_matches_search(r: &RunInfo, q_lc: &str) -> bool {
        if q_lc.is_empty() {
            return true;
        }
        if r.id.to_ascii_lowercase().contains(q_lc)
            || r.project.to_ascii_lowercase().contains(q_lc)
            || r.tags.iter().any(|t| t.to_ascii_lowercase().contains(q_lc))
        {
            return true;
        }
        let mut kv = BTreeMap::new();
        flatten_json(&r.config, "", &mut kv);
        kv.iter().any(|(k, v)| {
            k.to_ascii_lowercase().contains(q_lc) || v.to_ascii_lowercase().contains(q_lc)
        })
    }

    fn ordered_run_indices(&self) -> Vec<usize> {
        let q_lc = self.search_query.trim().to_ascii_lowercase();
        if self.active_filter.is_none() {
            return self
                .runs
                .iter()
                .enumerate()
                .filter(|(_, r)| Self::run_matches_search(r, &q_lc))
                .map(|(i, _)| i)
                .collect();
        }
        let mut matched = Vec::with_capacity(self.runs.len());
        let mut rest = Vec::new();
        for (i, r) in self.runs.iter().enumerate() {
            if !Self::run_matches_search(r, &q_lc) {
                continue;
            }
            if self.selected.contains(&r.run_dir) {
                matched.push(i);
            } else {
                rest.push(i);
            }
        }
        matched.extend(rest);
        matched
    }

    fn run_at_display_row(&self, display_row: usize) -> Option<&RunInfo> {
        let order = self.ordered_run_indices();
        order.get(display_row).and_then(|&idx| self.runs.get(idx))
    }

    fn collect_pane_series(&self, pane: &PlotPane, max_points: usize) -> Vec<(String, Vec<(f64, f64)>)> {
        let cap = self.theme.palette.len().max(12) * 4;
        let runs: Vec<&RunInfo> = self
            .active_runs(cap)
            .into_iter()
            .filter(|r| r.metrics.iter().any(|m| m == &pane.y_metric))
            .collect();
        if runs.is_empty() { return Vec::new(); }
        let run_dirs: Vec<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
        let mut sh = DefaultHasher::new();
        run_dirs.hash(&mut sh);
        let cache_key = (
            self.data_rev,
            pane.y_metric.clone(),
            pane.x_axis.label().to_string(),
            self.ema.to_bits(),
            self.show_preempted,
            sh.finish(),
            max_points,
        );
        if let Some(cached) = self.series_cache.borrow().get(&cache_key) {
            return cached.clone();
        }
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
        self.series_cache.borrow_mut().insert(cache_key, out.clone());
        out
    }

    fn effective_svg_theme(&self) -> Theme {
        let mut t = self.raw_theme.clone();
        t.palette = resolve_palette(&self.raw_theme, self.active_palette.as_deref());
        t
    }

    fn write_plot_png(&self, pane: &PlotPane, series: &[(String, Vec<(f64, f64)>)], png_path: &Path) -> io::Result<()> {
        let mut bounds = series_bounds(series);
        if let Some((lo, hi)) = pane.x_range {
            bounds.0 = lo;
            bounds.1 = hi;
        }
        if let Some((lo, hi)) = pane.y_range {
            bounds.2 = lo;
            bounds.3 = hi;
        }
        let zoomed = pane.x_range.is_some() || pane.y_range.is_some();
        let c_idxs: Vec<usize> = series.iter().map(|(id, _)| self.run_color_idx(id)).collect();
        let png = render_terminal_plot_png(
            &pane.display_title(),
            pane.x_axis.label(),
            series,
            &c_idxs,
            bounds,
            self.ema,
            zoomed,
            self.line_width,
            &self.theme,
        );
        fs::write(png_path, png)
    }

    fn copy_plot_to_clipboard(&mut self) {
        let Some(pane) = self.plots.get(self.plot_idx).cloned() else {
            self.set_toast("No plot pane focused", true);
            return;
        };
        let series = self.collect_pane_series(&pane, 0);
        if series.is_empty() {
            self.set_toast("No points to copy", true);
            return;
        }
        let tmp_png = env::temp_dir().join(format!("tinytrack-clip-{}.png", std::process::id()));
        if let Err(e) = self.write_plot_png(&pane, &series, &tmp_png) {
            self.set_toast(format!("copy failed: {e}"), true);
            return;
        }
        let copy_res = copy_png_file_to_clipboard(&tmp_png);
        let _ = fs::remove_file(&tmp_png);
        match copy_res {
            Ok(()) => self.set_toast("✓ Copied plot PNG to clipboard", false),
            Err(e) => self.set_toast(format!("clipboard error: {e}"), true),
        }
    }

    fn export_focused_plot(&mut self, fmt: &str, custom_path: Option<&str>) {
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
        let out_path = resolve_export_path(custom_path, &base, fmt);
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(e) = fs::create_dir_all(parent) {
                self.set_toast(format!("export failed: {e}"), true);
                return;
            }
        }
        match fmt {
            "tsv" => {
                let res = (|| -> io::Result<()> {
                    let mut f = File::create(&out_path)?;
                    writeln!(f, "run\t{}\t{}", pane.x_axis.label(), pane.y_metric)?;
                    for (run_id, pts) in &series {
                        for (x, y) in pts { writeln!(f, "{run_id}\t{x}\t{y}")?; }
                    }
                    Ok(())
                })();
                match res {
                    Ok(()) => self.set_toast(format!("✓ Saved {}", out_path.display()), false),
                    Err(e) => self.set_toast(format!("export failed: {e}"), true),
                }
            }
            "jsonl" => {
                let res = (|| -> io::Result<()> {
                    let mut f = File::create(&out_path)?;
                    let x_lbl = pane.x_axis.label();
                    for (run_id, pts) in &series {
                        for (x, y) in pts {
                            let row = serde_json::json!({
                                "run": run_id,
                                "x_axis": x_lbl,
                                "y_metric": pane.y_metric,
                                "x": x,
                                "y": y,
                            });
                            writeln!(f, "{row}")?;
                        }
                    }
                    Ok(())
                })();
                match res {
                    Ok(()) => self.set_toast(format!("✓ Saved {}", out_path.display()), false),
                    Err(e) => self.set_toast(format!("export failed: {e}"), true),
                }
            }
            "svg" => {
                let svg_theme = self.effective_svg_theme();
                let svg = render_plot_svg(&pane.display_title(), pane.x_axis.label(), &series, &svg_theme);
                match fs::write(&out_path, &svg) {
                    Ok(()) => self.set_toast(format!("✓ Saved {}", out_path.display()), false),
                    Err(e) => self.set_toast(format!("export failed: {e}"), true),
                }
            }
            "png" => match self.write_plot_png(&pane, &series, &out_path) {
                Ok(()) => self.set_toast(format!("✓ Saved {}", out_path.display()), false),
                Err(e) => self.set_toast(format!("export failed: {e}"), true),
            },
            _ => self.set_toast(format!("unknown export format '{fmt}'"), true),
        }
    }

    fn preview_theme(&mut self, t: &Theme) {
        self.theme = ThemeColors::from_theme_and_palette(t, self.active_palette.as_deref(), self.theme.no_color);
        self.raw_theme = t.clone();
    }

    fn preview_palette(&mut self, name: Option<&str>) {
        self.active_palette = name.map(String::from);
        self.theme = ThemeColors::from_theme_and_palette(
            &self.raw_theme,
            self.active_palette.as_deref(),
            self.theme.no_color,
        );
    }

    fn restore_theme_preview(&mut self) {
        if let Some(prev) = self.theme_preview_backup.take() {
            let t = get_theme(&prev);
            self.preview_theme(&t);
        }
        if let Some(prev_pal) = self.palette_preview_backup.take() {
            self.preview_palette(prev_pal.as_deref());
        }
    }

    fn sync_ac_theme_preview(&mut self) {
        let sugs = self.current_suggestions();
        let target_theme = sugs.get(self.ac_idx).and_then(|s| {
            s.text
                .strip_prefix("/theme ")
                .or_else(|| s.text.strip_prefix("/set theme "))
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(String::from)
        });
        if let Some(name) = target_theme {
            if self.theme_preview_backup.is_none() {
                self.theme_preview_backup = Some(self.theme.name.clone());
            }
            let t = get_theme(&name);
            self.preview_theme(&t);
            return;
        }
        let target_pal = sugs.get(self.ac_idx).and_then(|s| {
            s.text
                .strip_prefix("/palette ")
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(String::from)
        });
        if let Some(name) = target_pal {
            if self.palette_preview_backup.is_none() {
                self.palette_preview_backup = Some(self.active_palette.clone());
            }
            let ov = if name.eq_ignore_ascii_case("theme") { None } else { Some(name.as_str()) };
            self.preview_palette(ov);
        } else {
            self.restore_theme_preview();
        }
    }

    fn apply_palette_by_name(&mut self, name: &str) -> Result<String, String> {
        let trimmed = name.trim();
        if trimmed.eq_ignore_ascii_case("theme") || trimmed.eq_ignore_ascii_case("default") {
            self.palette_preview_backup = None;
            self.config.palette = None;
            self.preview_palette(None);
            let note = if save_config(&self.config).is_ok() { "saved" } else { "session" };
            return Ok(format!("✓ Palette → theme default ({note})"));
        }
        let matched = builtin_palettes()
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(trimmed))
            .map(|p| p.name.to_string())
            .or_else(|| {
                load_all_themes()
                    .into_iter()
                    .find(|t| t.name.eq_ignore_ascii_case(trimmed))
                    .map(|t| t.name)
            })
            .ok_or_else(|| format!("unknown palette '{trimmed}' (run /palette to list)"))?;
        self.palette_preview_backup = None;
        self.config.palette = Some(matched.clone());
        self.preview_palette(Some(&matched));
        let note = if save_config(&self.config).is_ok() { "saved" } else { "session" };
        Ok(format!("✓ Palette → {matched} ({note})"))
    }

    fn apply_theme_by_name(&mut self, name: &str) -> Result<String, String> {
        let found = load_all_themes()
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("unknown theme '{name}' (run /theme to list)"))?;
        self.preview_theme(&found);
        self.config.theme = found.name.clone();
        let note = if save_config(&self.config).is_ok() { "saved" } else { "session" };
        Ok(format!("✓ Theme → {} ({note})", found.name))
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
                XAxis::Time => metrics.iter().find(|m| *m != &p.y_metric).map(|m| XAxis::Metric(m.clone())).unwrap_or(XAxis::Step),
                XAxis::Metric(cur) => {
                    let pos = metrics.iter().position(|m| m == cur).unwrap_or(0);
                    metrics.iter().skip(pos + 1).find(|m| *m != &p.y_metric).map(|m| XAxis::Metric(m.clone())).unwrap_or(XAxis::Step)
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

    fn clear_filter(&mut self) {
        self.active_filter = None;
        self.focused_run = None;
        self.user_cleared_all = false;
        self.selected.clear();
        for r in &self.runs {
            self.selected.insert(r.run_dir.clone());
        }
        self.set_toast(format!("✓ Filter cleared (showing all {} runs)", self.runs.len()), false);
    }

    fn is_flashing(&self, btn: ActionBtn) -> bool {
        self.flash_btn
            .map_or(false, |(b, t)| b == btn && t.elapsed() < Duration::from_millis(160))
    }

    fn duplicate_focused_pane(&mut self) {
        let Some(orig) = self.plots.get(self.plot_idx).cloned() else {
            self.set_toast("No plot pane focused", true);
            return;
        };
        let mut copy = orig.clone();
        copy.title = Some(format!("{} (copy)", orig.display_title()));
        let insert_at = (self.plot_idx + 1).min(self.plots.len());
        self.plots.insert(insert_at, copy);
        self.plot_idx = insert_at;
        if matches!(self.mode, Mode::Fullscreen(_)) {
            self.mode = Mode::Fullscreen(self.plot_idx);
        }
        self.set_toast(format!("✓ Duplicated pane \"{}\"", orig.display_title()), false);
    }

    fn toggle_section_fold(&mut self, section: &str, force: Option<bool>) {
        let should_fold = force.unwrap_or_else(|| !self.collapsed_sections.contains(section));
        if should_fold {
            self.collapsed_sections.insert(section.to_string());
        } else {
            self.collapsed_sections.remove(section);
        }
        // If current plot is now inside a folded section, move focus to first visible plot
        if let Some(cur) = self.plots.get(self.plot_idx) {
            if self.collapsed_sections.contains(&plot_section_name(cur)) {
                if let Some((ni, _)) = self
                    .plots
                    .iter()
                    .enumerate()
                    .find(|(_, p)| !self.collapsed_sections.contains(&plot_section_name(p)))
                {
                    self.plot_idx = ni;
                }
            }
        }
    }

    fn delete_pane(&mut self, idx: usize) {
        if idx >= self.plots.len() {
            self.delete_mode = false;
            return;
        }
        let title = self.plots[idx].display_title();
        self.plots.remove(idx);
        self.delete_mode = false;
        if self.plot_idx >= self.plots.len() {
            self.plot_idx = self.plots.len().saturating_sub(1);
        }
        if self.plots.is_empty() {
            self.focus = Focus::Sidebar;
        }
        self.set_toast(format!("✓ Deleted pane \"{title}\""), false);
    }

    fn media_groups(&self) -> Vec<MediaGroup> {
        let active_runs: Vec<&RunInfo> = if !self.selected.is_empty() {
            self.runs.iter().filter(|r| self.selected.contains(&r.run_dir)).collect()
        } else {
            self.runs.iter().collect()
        };
        let mut by_key: BTreeMap<(String, String, String), Vec<MediaItem>> = BTreeMap::new();
        for r in active_runs {
            for m in &r.media {
                by_key
                    .entry((r.id.clone(), m.metric.clone(), r.run_dir.clone()))
                    .or_default()
                    .push(m.clone());
            }
        }
        by_key
            .into_iter()
            .map(|((run_id, metric, run_dir), mut items)| {
                items.sort_by_key(|m| (m.step, m.wall_ms));
                MediaGroup { run_dir, run_id, metric, items }
            })
            .collect()
    }

    fn current_media_entry(&mut self) -> Option<(String, String, MediaItem, usize)> {
        let groups = self.media_groups();
        if groups.is_empty() {
            self.media.tag_idx = 0;
            self.media.step_idx = 0;
            return None;
        }
        if self.media.tag_idx >= groups.len() {
            self.media.tag_idx = groups.len() - 1;
        }
        let g = &groups[self.media.tag_idx];
        if g.items.is_empty() {
            return None;
        }
        if self.media.step_idx >= g.items.len() {
            self.media.step_idx = g.items.len() - 1;
        }
        Some((g.run_dir.clone(), g.run_id.clone(), g.items[self.media.step_idx].clone(), g.items.len()))
    }

    fn ensure_media_loaded(&mut self) {
        let Some((run_dir, _run_id, item, _total)) = self.current_media_entry() else {
            self.media.loaded_key = None;
            self.media.preview_png = None;
            self.media.video_frames.clear();
            self.media.playing = false;
            return;
        };
        let key = (run_dir.clone(), item.rel_path.clone(), item.step);
        if self.media.loaded_key.as_ref() == Some(&key) {
            return;
        }
        self.media.loaded_key = Some(key.clone());
        self.media.preview_png = None;
        self.media.video_frames.clear();
        self.media.frame_idx = 0;
        self.media.playing = false;
        self.media.video_loading = false;
        self.media.video_rx = None;
        self.media.preview_note = None;

        let raw = self
            .source
            .store()
            .lock()
            .ok()
            .and_then(|s| s.read_media(&run_dir, &item.rel_path).ok());
        let Some(bytes) = raw else {
            self.media.preview_note = Some("Could not read/decrypt media file".into());
            return;
        };
        let mime = item.mime.to_ascii_lowercase();
        if mime == "image/png" {
            self.media.preview_png = Some(bytes);
        } else if mime == "image/jpeg" || mime == "image/jpg" || mime == "image/webp" {
            let ext = mime_to_ext(&mime);
            let h = stable_hash_hex(&format!("{run_dir}:{}:{}", item.rel_path, item.step));
            let dir = env::temp_dir().join(format!("tt-img-{h}"));
            let _ = fs::create_dir_all(&dir);
            let src = dir.join(format!("src.{ext}"));
            let dst = dir.join("out.png");
            if fs::write(&src, &bytes).is_ok() {
                let ok_sips = Command::new("sips")
                    .args(["-s", "format", "png"])
                    .arg(&src)
                    .arg("--out")
                    .arg(&dst)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                let ok = if ok_sips {
                    true
                } else {
                    Command::new("ffmpeg")
                        .args(["-v", "error", "-y", "-i"])
                        .arg(&src)
                        .arg(&dst)
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                };
                if ok {
                    if let Ok(png) = fs::read(&dst) {
                        self.media.preview_png = Some(png);
                        return;
                    }
                }
            }
            self.media.preview_note = Some("Install ffmpeg/sips for inline preview, or press [o] Open".into());
        } else if mime.starts_with("video/") || mime == "image/gif" {
            let ext = mime_to_ext(&mime);
            let h = stable_hash_hex(&format!("{run_dir}:{}:{}", item.rel_path, item.step));
            let dir = env::temp_dir().join(format!("tt-vid-{h}"));
            let (tx, rx) = mpsc::channel();
            self.media.video_loading = true;
            self.media.video_rx = Some(rx);
            thread::spawn(move || {
                let res = (|| -> Result<Vec<Vec<u8>>, String> {
                    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    let src = dir.join(format!("src.{ext}"));
                    fs::write(&src, &bytes).map_err(|e| e.to_string())?;
                    let pat = dir.join("f_%04d.png");
                    let status = Command::new("ffmpeg")
                        .args(["-v", "error", "-y", "-i"])
                        .arg(&src)
                        .args(["-vf", "fps=8,scale='min(960,iw)':-2", "-frames:v", "48"])
                        .arg(&pat)
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map_err(|_| "ffmpeg not found".to_string())?;
                    if !status.success() {
                        return Err("ffmpeg could not decode video".into());
                    }
                    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
                        .map_err(|e| e.to_string())?
                        .filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .map_or(false, |n| n.starts_with("f_") && n.ends_with(".png"))
                        })
                        .collect();
                    paths.sort();
                    let mut frames = Vec::with_capacity(paths.len());
                    for p in paths {
                        if let Ok(b) = fs::read(&p) {
                            frames.push(b);
                        }
                    }
                    Ok(frames)
                })();
                let _ = tx.send((key, res));
            });
        } else {
            self.media.preview_note = Some(format!("Unsupported inline MIME '{mime}' — press [o] Open or [s] Save"));
        }
    }

    fn media_open_external(&mut self) {
        let Some((run_dir, run_id, item, _)) = self.current_media_entry() else {
            self.set_toast("No media selected", true);
            return;
        };
        let bytes = match self.source.store().lock().ok().and_then(|s| s.read_media(&run_dir, &item.rel_path).ok()) {
            Some(b) => b,
            None => {
                self.set_toast("Could not read media file", true);
                return;
            }
        };
        let ext = mime_to_ext(&item.mime);
        let fname = format!(
            "tt-media-{}-{}-s{}.{ext}",
            sanitize_filename(&run_id),
            sanitize_filename(&item.metric),
            item.step
        );
        let path = env::temp_dir().join(fname);
        if let Err(e) = fs::write(&path, &bytes) {
            self.set_toast(format!("open failed: {e}"), true);
            return;
        }
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        match Command::new(opener)
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => self.set_toast(format!("✓ Opened {} in OS viewer", path.display()), false),
            Err(e) => self.set_toast(format!("{opener} failed: {e}"), true),
        }
    }

    fn media_save_file(&mut self) {
        let Some((run_dir, run_id, item, _)) = self.current_media_entry() else {
            self.set_toast("No media selected", true);
            return;
        };
        let bytes = match self.source.store().lock().ok().and_then(|s| s.read_media(&run_dir, &item.rel_path).ok()) {
            Some(b) => b,
            None => {
                self.set_toast("Could not read media file", true);
                return;
            }
        };
        let ext = mime_to_ext(&item.mime);
        let fname = format!(
            "./{}_{}_step{}.{ext}",
            sanitize_filename(&run_id),
            sanitize_filename(&item.metric),
            item.step
        );
        match fs::write(&fname, &bytes) {
            Ok(()) => self.set_toast(format!("✓ Saved {fname} ({} bytes)", bytes.len()), false),
            Err(e) => self.set_toast(format!("save failed: {e}"), true),
        }
    }

    fn open_error_modal(&mut self) {
        self.mode = Mode::ErrorModal { scroll: 0 };
    }

    fn zoom_pane_in_2x(&mut self, plot_idx: usize) {
        let current_bounds = self
            .hits
            .plot_canvases
            .iter()
            .find(|c| c.plot_idx == plot_idx)
            .map(|c| (c.x_bounds, c.y_bounds))
            .or_else(|| {
                let pane = self.plots.get(plot_idx)?.clone();
                let series = self.collect_pane_series(&pane, 400);
                if series.is_empty() {
                    return None;
                }
                let mut b = series_bounds(&series);
                if let Some((lo, hi)) = pane.x_range { b.0 = lo; b.1 = hi; }
                if let Some((lo, hi)) = pane.y_range { b.2 = lo; b.3 = hi; }
                Some(((b.0, b.1), (b.2, b.3)))
            });
        let Some(((x0, x1), (y0, y1))) = current_bounds else {
            return;
        };
        if let Some(pane) = self.plots.get_mut(plot_idx) {
            let Some((sx0, sx1)) = sanitize_zoom_range(x0, x1) else {
                self.set_toast("Already at max zoom (press 0 to reset)", false);
                return;
            };
            let Some((sy0, sy1)) = sanitize_zoom_range(y0, y1) else {
                self.set_toast("Already at max zoom (press 0 to reset)", false);
                return;
            };
            let cx = (sx0 + sx1) * 0.5;
            let cy = (sy0 + sy1) * 0.5;
            let hx = (sx1 - sx0) * 0.25;
            let hy = (sy1 - sy0) * 0.25;
            let (Some(nx), Some(ny)) = (
                sanitize_zoom_range(cx - hx, cx + hx),
                sanitize_zoom_range(cy - hy, cy + hy),
            ) else {
                self.set_toast("Already at max zoom (press 0 to reset)", false);
                return;
            };
            pane.zoom_stack.push((pane.x_range, pane.y_range));
            pane.x_range = Some(nx);
            pane.y_range = Some(ny);
            self.set_toast("✓ Zoomed in 2× (- zoom out, 0 reset)", false);
        }
    }

    fn zoom_pane_out(&mut self, plot_idx: usize) {
        if let Some(pane) = self.plots.get_mut(plot_idx) {
            if let Some((px, py)) = pane.zoom_stack.pop() {
                pane.x_range = px;
                pane.y_range = py;
                self.set_toast("✓ Zoomed out", false);
            } else if pane.x_range.is_some() || pane.y_range.is_some() {
                pane.x_range = None;
                pane.y_range = None;
                self.set_toast("✓ Zoom reset", false);
            }
        }
    }

    fn zoom_pane_reset(&mut self, plot_idx: usize) {
        if let Some(pane) = self.plots.get_mut(plot_idx) {
            if pane.x_range.is_some() || pane.y_range.is_some() || !pane.zoom_stack.is_empty() {
                pane.zoom_stack.clear();
                pane.x_range = None;
                pane.y_range = None;
                self.set_toast("✓ Zoom reset", false);
            }
        }
    }

    fn trigger_action(&mut self, btn: ActionBtn) {
        match btn {
            ActionBtn::Ema => self.cycle_ema(),
            ActionBtn::XAxis => self.cycle_xaxis(),
            ActionBtn::YAxis => self.cycle_yaxis(),
            ActionBtn::Rename => { self.cmd_mode = true; self.cmd_buf = "/rename ".into(); self.ac_idx = 0; }
            ActionBtn::Tsv => self.export_focused_plot("tsv", None),
            ActionBtn::PngSvg => self.export_focused_plot("png", None),
            ActionBtn::Copy => self.copy_plot_to_clipboard(),
            ActionBtn::ZoomOut => {
                self.flash_btn = Some((ActionBtn::ZoomOut, Instant::now()));
                self.zoom_pane_out(self.plot_idx);
            }
            ActionBtn::Back => match self.mode {
                Mode::Fullscreen(_) | Mode::ConfigTable { .. } => {
                    self.pending_back = Some((Instant::now(), Mode::Workspace));
                }
                Mode::RunDetail { from_table, .. } => {
                    let target = if from_table {
                        Mode::ConfigTable { row: self.run_cursor, col_scroll: 0, diff_only: false }
                    } else {
                        Mode::Workspace
                    };
                    self.pending_back = Some((Instant::now(), target));
                }
                _ => self.mode = Mode::Workspace,
            },
            ActionBtn::SelectAll => {
                self.active_filter = None;
                self.focused_run = None;
                self.user_cleared_all = false;
                let _ = apply_select_expr(&self.runs, &mut self.selected, "all");
                self.set_toast(format!("✓ Selected {}/{} runs", self.selected.len(), self.runs.len()), false);
            }
            ActionBtn::SelectNone => {
                self.active_filter = None;
                self.focused_run = None;
                self.user_cleared_all = true;
                let _ = apply_select_expr(&self.runs, &mut self.selected, "none");
                self.set_toast(format!("✓ Selected 0/{} runs", self.runs.len()), false);
            }
            ActionBtn::ClearFilter => self.clear_filter(),
            ActionBtn::ShowError => self.open_error_modal(),
            ActionBtn::TableDiff => {
                if let Mode::ConfigTable { row, diff_only, .. } = self.mode {
                    let next = !diff_only;
                    self.mode = Mode::ConfigTable { row, col_scroll: 0, diff_only: next };
                    self.set_toast(
                        if next { "Config table: diff-only columns" } else { "Config table: all columns" },
                        false,
                    );
                }
            }
            ActionBtn::TablePlots => {
                self.mode = Mode::Workspace;
                self.focus = if self.selected.is_empty() && self.focused_run.is_none() {
                    Focus::Sidebar
                } else {
                    Focus::Grid
                };
            }
            ActionBtn::TableInspect => {
                if let Mode::ConfigTable { row, .. } = self.mode {
                    if let Some(rd) = self.run_at_display_row(row).map(|r| r.run_dir.clone()) {
                        self.run_cursor = row;
                        self.mode = Mode::RunDetail { run_dir: rd, scroll: 0, from_table: true };
                    }
                }
            }
            ActionBtn::TableToggle => {
                if let Mode::ConfigTable { row, .. } = self.mode {
                    if let Some(rd) = self.run_at_display_row(row).map(|r| r.run_dir.clone()) {
                        self.focused_run = None;
                        if !self.selected.remove(&rd) {
                            self.selected.insert(rd);
                            self.user_cleared_all = false;
                        } else if self.selected.is_empty() {
                            self.user_cleared_all = true;
                        }
                    }
                }
            }
            ActionBtn::RunUpdate => self.start_silent_update(),
            ActionBtn::MediaPrevStep => {
                self.media.step_idx = self.media.step_idx.saturating_sub(1);
                self.ensure_media_loaded();
            }
            ActionBtn::MediaNextStep => {
                if let Some((_, _, _, total)) = self.current_media_entry() {
                    if total > 0 {
                        self.media.step_idx = (self.media.step_idx + 1).min(total - 1);
                        self.ensure_media_loaded();
                    }
                }
            }
            ActionBtn::MediaPlayPause => {
                if !self.media.video_frames.is_empty() {
                    self.media.playing = !self.media.playing;
                    self.media.last_frame = Instant::now();
                }
            }
            ActionBtn::MediaOpen => self.media_open_external(),
            ActionBtn::MediaSave => self.media_save_file(),
            ActionBtn::MediaPromptToggle => {
                if let Some(ref mut p) = self.media_prompt {
                    p.never_ask = !p.never_ask;
                }
            }
            ActionBtn::MediaPromptSkip => self.resolve_media_prompt(Some(false)),
            ActionBtn::MediaPromptLoad => self.resolve_media_prompt(Some(true)),
            ActionBtn::MediaPromptCancel => self.resolve_media_prompt(None),
        }
        // Record flash timestamp AFTER synchronous actions (e.g. Copy/PNG export) finish
        self.flash_btn = Some((btn, Instant::now()));
    }

    /// Run a command typed (or picked) in the command bar and remember it in the history.
    fn submit_cmd(&mut self, cmd: &str) -> bool {
        record_cmd_history(&mut self.config, cmd);
        let _ = save_config(&self.config);
        self.execute_slash(cmd)
    }

    /// Move one step through the command history (`older` = ↑). Entries are filtered by the
    /// draft typed before recall began, so `/the` + ↑ only cycles through past `/theme ...` calls.
    fn history_step(&mut self, older: bool) {
        if self.hist_idx.is_none() {
            if !older {
                return;
            }
            self.hist_draft = self.cmd_buf.clone();
        }
        let hist = &self.config.cmd_history;
        let prefix = self.hist_draft.as_str();
        let hit = |c: &String| c.starts_with(prefix) && c != prefix;
        let next = match (self.hist_idx, older) {
            (None, _) => hist.iter().rposition(hit),
            (Some(i), true) => hist[..i].iter().rposition(hit),
            (Some(i), false) => hist[i + 1..].iter().position(hit).map(|j| i + 1 + j),
        };
        match next {
            Some(i) => {
                self.hist_idx = Some(i);
                self.cmd_buf = hist[i].clone();
            }
            None if older => return, // already at the oldest match: stay put, like a shell
            None => {
                self.hist_idx = None;
                self.cmd_buf = std::mem::take(&mut self.hist_draft);
            }
        }
        self.ac_idx = 0;
        self.sync_ac_theme_preview();
    }

    fn execute_slash(&mut self, input: &str) -> bool {
        let parsed = parse_slash_command(input);
        if let Ok(ref cmd) = parsed {
            let ctx = self.cmd_context();
            let requires_workspace = matches!(
                cmd,
                SlashCmd::Table
                    | SlashCmd::Select(_)
                    | SlashCmd::Show(_)
                    | SlashCmd::Plot(_)
                    | SlashCmd::NewPlot { .. }
                    | SlashCmd::Fold(_)
                    | SlashCmd::Unfold(_)
                    | SlashCmd::Delete
                    | SlashCmd::Diff
                    | SlashCmd::Media
                    | SlashCmd::Ema(_)
                    | SlashCmd::Preempted
                    | SlashCmd::Render(_)
                    | SlashCmd::Refresh
                    | SlashCmd::ExportRun { .. }
            );
            let requires_plot = matches!(
                cmd,
                SlashCmd::XAxis(_)
                    | SlashCmd::YAxis(_)
                    | SlashCmd::XRange(_)
                    | SlashCmd::YRange(_)
                    | SlashCmd::Rename(_)
                    | SlashCmd::Dup
                    | SlashCmd::ExportPlot { .. }
                    | SlashCmd::Copy
            );
            if matches!(cmd, SlashCmd::Ls) && matches!(ctx, CmdContext::Home { has_runs: false }) {
                self.set_toast("Open a project first (/dir or /ssh)", true);
                return false;
            }
            if (requires_workspace || requires_plot) && matches!(ctx, CmdContext::Home { .. }) {
                self.set_toast("Open a project first (/dir or /ssh)", true);
                return false;
            }
            if requires_plot && ctx == CmdContext::WorkspaceSidebar {
                self.set_toast("Focus or zoom a plot pane first", true);
                return false;
            }
        }
        match parsed {
            Ok(SlashCmd::Ls) => { self.mode = Mode::Workspace; self.focus = Focus::Sidebar; }
            Ok(SlashCmd::Table) => {
                self.mode = Mode::ConfigTable { row: self.run_cursor, col_scroll: 0, diff_only: false };
            }
            Ok(SlashCmd::Select(expr)) => {
                let lc = expr.trim().to_ascii_lowercase();
                if lc == "reset" {
                    self.clear_filter();
                } else if lc == "all" || lc == "*" {
                    self.active_filter = None;
                    self.focused_run = None;
                    self.user_cleared_all = false;
                    let _ = apply_select_expr(&self.runs, &mut self.selected, "all");
                    self.set_toast(
                        format!("✓ Filter cleared (showing all {} runs)", self.runs.len()),
                        false,
                    );
                } else if lc == "none" || lc == "clear" {
                    self.active_filter = None;
                    self.focused_run = None;
                    self.user_cleared_all = true;
                    self.selected.clear();
                    self.set_toast(format!("✓ Selected 0/{} runs", self.runs.len()), false);
                } else {
                    self.focused_run = None;
                    match apply_select_expr(&self.runs, &mut self.selected, &expr) {
                        Ok(n) => {
                            self.user_cleared_all = n == 0;
                            self.active_filter = Some(expr.trim().to_string());
                            self.set_toast(format!("✓ Selected {n}/{} runs", self.runs.len()), false);
                        }
                        Err(e) => self.set_toast(e, true),
                    }
                }
            }
            Ok(SlashCmd::Show(q)) => match resolve_run(&self.runs, &q) {
                Ok(r) => {
                    let mut rows = vec![
                        format!("{}/{}  status={}  a{}  {}", r.project, r.id, r.status, r.attempts.max(1), fmt_age(r.updated_ms)),
                        String::new(),
                    ];
                    let mut cfg = BTreeMap::new();
                    flatten_json(&r.config, "", &mut cfg);
                    if !cfg.is_empty() {
                        rows.push("Config".into());
                        for (k, v) in cfg.iter().take(8) { rows.push(format!("  {:<22} {v}", truncate(k, 22))); }
                        rows.push(String::new());
                    }
                    rows.push(format!("{:<22} {:>9} {:>9} {:>9}  Trend", "Metric", "Min", "Last", "Max"));
                    if let Ok(store) = self.source.store().lock() {
                        for m in &r.metrics {
                            let map = store.query_series(std::slice::from_ref(&r.run_dir), m, 256, self.ema, self.show_preempted);
                            let pts = map.get(&r.run_dir).map(Vec::as_slice).unwrap_or(&[]);
                            let vals: Vec<f64> = pts.iter().map(|p| p.value).filter(|v| v.is_finite()).collect();
                            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
                            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                            let last = vals.last().copied().unwrap_or(f64::NAN);
                            rows.push(format!("{:<22} {:>9} {:>9} {:>9}  {}", truncate(m, 22), fmt_num(min), fmt_num(last), fmt_num(max), sparkline(&vals, 16)));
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
                        self.plots.push(PlotPane::new(m, XAxis::Step));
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
                self.plots.push(PlotPane::new(y.clone(), x_axis));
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
            Ok(SlashCmd::XRange(range)) => {
                let sanitized = match range {
                    Some((lo, hi)) => match sanitize_zoom_range(lo, hi) {
                        Some(r) => Some(r),
                        None => {
                            self.set_toast("Invalid X-range (must be finite with span >= 1e-9)", true);
                            return false;
                        }
                    },
                    None => None,
                };
                if let Some(p) = self.plots.get_mut(self.plot_idx) {
                    p.x_range = sanitized;
                    let msg = match sanitized {
                        Some((lo, hi)) => format!("✓ X-range → [{}, {}]", fmt_tick(lo), fmt_tick(hi)),
                        None => "✓ X-range → auto".into(),
                    };
                    self.set_toast(msg, false);
                }
            }
            Ok(SlashCmd::YRange(range)) => {
                let sanitized = match range {
                    Some((lo, hi)) => match sanitize_zoom_range(lo, hi) {
                        Some(r) => Some(r),
                        None => {
                            self.set_toast("Invalid Y-range (must be finite with span >= 1e-9)", true);
                            return false;
                        }
                    },
                    None => None,
                };
                if let Some(p) = self.plots.get_mut(self.plot_idx) {
                    p.y_range = sanitized;
                    let msg = match sanitized {
                        Some((lo, hi)) => format!("✓ Y-range → [{}, {}]", fmt_tick(lo), fmt_tick(hi)),
                        None => "✓ Y-range → auto".into(),
                    };
                    self.set_toast(msg, false);
                }
            }
            Ok(SlashCmd::Rename(title)) => {
                if let Some(p) = self.plots.get_mut(self.plot_idx) {
                    p.title = Some(title.clone());
                    self.set_toast(format!("✓ Renamed → {title}"), false);
                }
            }
            Ok(SlashCmd::Dup) => self.duplicate_focused_pane(),
            Ok(SlashCmd::Fold(target)) => {
                let secs: Vec<String> = group_plot_sections(&self.plots).into_iter().map(|(s, _)| s).collect();
                match target.as_deref() {
                    Some("all") => {
                        for s in &secs { self.collapsed_sections.insert(s.clone()); }
                        self.set_toast("✓ Folded all plot sections", false);
                    }
                    Some(name) => {
                        if let Some(found) = secs.iter().find(|s| s.eq_ignore_ascii_case(name)).cloned() {
                            self.toggle_section_fold(&found, Some(true));
                            self.set_toast(format!("✓ Folded section {found}"), false);
                        } else {
                            self.set_toast(format!("unknown section '{name}'"), true);
                        }
                    }
                    None => {
                        if let Some(p) = self.plots.get(self.plot_idx) {
                            let sec = plot_section_name(p);
                            self.toggle_section_fold(&sec, Some(true));
                            self.set_toast(format!("✓ Folded section {sec}"), false);
                        }
                    }
                }
            }
            Ok(SlashCmd::Unfold(target)) => {
                let secs: Vec<String> = group_plot_sections(&self.plots).into_iter().map(|(s, _)| s).collect();
                match target.as_deref() {
                    None | Some("all") => {
                        self.collapsed_sections.clear();
                        self.set_toast("✓ Unfolded all plot sections", false);
                    }
                    Some(name) => {
                        if let Some(found) = secs.iter().find(|s| s.eq_ignore_ascii_case(name)).cloned() {
                            self.toggle_section_fold(&found, Some(false));
                            self.set_toast(format!("✓ Unfolded section {found}"), false);
                        } else {
                            self.set_toast(format!("unknown section '{name}'"), true);
                        }
                    }
                }
            }
            Ok(SlashCmd::Delete) => {
                if self.plots.is_empty() {
                    self.set_toast("No plot panes to delete", true);
                } else if let Mode::Fullscreen(idx) = self.mode {
                    self.delete_pane(idx);
                    self.mode = Mode::Workspace;
                } else {
                    self.mode = Mode::Workspace;
                    self.focus = Focus::Grid;
                    self.delete_mode = true;
                }
            }
            Ok(SlashCmd::Diff) => {
                if self.runs.len() < 2 {
                    self.set_toast("Need at least 2 runs to diff", true);
                } else {
                    self.mode = Mode::Diff { scroll: 0 };
                }
            }
            Ok(SlashCmd::Media) => {
                if self.runs.is_empty() {
                    self.set_toast("No runs loaded", true);
                } else {
                    self.mode = Mode::Media;
                    self.ensure_media_loaded();
                }
            }
            Ok(SlashCmd::Ema(v)) => { self.ema = v; self.set_toast(format!("✓ EMA → {v:.2}"), false); }
            Ok(SlashCmd::Preempted) => {
                self.show_preempted = !self.show_preempted;
                self.set_toast(format!("Preempted tails: {}", if self.show_preempted { "shown" } else { "masked" }), false);
            }
            Ok(SlashCmd::Render(m)) => {
                self.render_mode = m;
                self.config.render = Some(m.label().to_string());
                let _ = save_config(&self.config);
                self.set_toast(
                    format!(
                        "✓ Renderer → {} ({})",
                        m.label(),
                        if self.use_kitty() { "kitty" } else { m.label() }
                    ),
                    false,
                );
            }
            Ok(SlashCmd::Theme(None)) => {
                let themes = load_all_themes();
                let idx = themes
                    .iter()
                    .position(|t| t.name.eq_ignore_ascii_case(&self.theme.name))
                    .unwrap_or(0);
                let prev = self.theme.name.clone();
                if !matches!(self.mode, Mode::ThemePicker { .. }) {
                    self.theme_prev_mode = Some(self.mode.clone());
                }
                self.theme_scroll = 0;
                self.mode = Mode::ThemePicker { themes, idx, prev };
            }
            Ok(SlashCmd::Theme(Some(name))) => match self.apply_theme_by_name(&name) {
                Ok(msg) => self.set_toast(msg, false),
                Err(e) => self.set_toast(e, true),
            },
            Ok(SlashCmd::ThemeNew { name, as_json }) => {
                match create_theme_template(&name, &self.raw_theme, as_json) {
                    Ok(path) => {
                        let _ = load_all_themes();
                        self.set_toast(format!("✓ Created {}", path.display()), false);
                    }
                    Err(e) => self.set_toast(format!("theme new failed: {e}"), true),
                }
            }
            Ok(SlashCmd::Palette(None)) => {
                let active = self.config.palette.as_deref().unwrap_or("theme");
                let mut rows = vec![format!("Active palette: {active}"), String::new()];
                for p in builtin_palettes() {
                    let mark = if active.eq_ignore_ascii_case(p.name) { "▎ " } else { "  " };
                    rows.push(format!("{mark}{:<14} {}", p.name, p.desc));
                }
                rows.push(String::new());
                rows.push("Tip: use /palette <preset|theme_name> (live preview on ↑↓ in autocomplete)".into());
                self.mode = Mode::Info { title: "Plot Line Palettes".into(), lines: rows };
            }
            Ok(SlashCmd::Palette(Some(name))) => match self.apply_palette_by_name(&name) {
                Ok(msg) => self.set_toast(msg, false),
                Err(e) => self.set_toast(e, true),
            },
            Ok(SlashCmd::Vim(target)) => {
                let next = target.unwrap_or(!self.config.vim_keys);
                self.config.vim_keys = next;
                let note = if save_config(&self.config).is_ok() { "saved" } else { "session" };
                self.set_toast(
                    format!(
                        "✓ Vim keybindings {} ({note})",
                        if next { "ON (hjkl / G / Ctrl+d/u / :)" } else { "OFF (arrows)" }
                    ),
                    false,
                );
            }
            Ok(SlashCmd::Config) => {
                let rows = vec![
                    format!("{:<18} {}", "theme", self.config.theme),
                    format!("{:<18} {}", "palette", self.config.palette.as_deref().unwrap_or("theme")),
                    format!("{:<18} {:.2}", "ema", self.config.ema),
                    format!("{:<18} {}s", "sync_secs", self.config.sync_secs),
                    format!("{:<18} {}", "show_preempted", self.config.show_preempted),
                    format!("{:<18} {}", "vim_keys", self.config.vim_keys),
                    format!("{:<18} {}", "render", self.render_mode.label()),
                    format!(
                        "{:<18} {}",
                        "sync_media",
                        match self.config.sync_media {
                            None => "ask",
                            Some(true) => "true",
                            Some(false) => "false",
                        }
                    ),
                    String::new(),
                    format!("{:<18} {}", "themes_dir", themes_dir().display()),
                    format!("{:<18} {}", "keybindings", keybindings_path().display()),
                ];
                self.mode = Mode::Info { title: "Persisted Configuration".into(), lines: rows };
            }
            Ok(SlashCmd::Keys(sub)) => match sub.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
                Some("init") | Some("new") => match create_keybindings_template() {
                    Ok(path) => {
                        self.keys = load_keybindings();
                        self.set_toast(format!("✓ Created {}", path.display()), false);
                    }
                    Err(e) => self.set_toast(format!("keys init failed: {e}"), true),
                },
                Some("reload") | None => {
                    self.keys = load_keybindings();
                    self.set_toast(format!("✓ Reloaded keybindings ({})", keybindings_path().display()), false);
                }
                Some(other) => self.set_toast(format!("usage: /keys [init|reload] (got '{other}')"), true),
            },
            Ok(SlashCmd::Set { key, val }) => match key.as_str() {
                "theme" => match self.apply_theme_by_name(&val) {
                    Ok(msg) => self.set_toast(msg, false),
                    Err(e) => self.set_toast(e, true),
                },
                "palette" => match self.apply_palette_by_name(&val) {
                    Ok(msg) => self.set_toast(msg, false),
                    Err(e) => self.set_toast(e, true),
                },
                "vim_keys" | "vim" => match val.to_ascii_lowercase().as_str() {
                    "true" | "1" | "on" | "yes" => {
                        self.config.vim_keys = true;
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved vim_keys=true", false);
                    }
                    "false" | "0" | "off" | "no" => {
                        self.config.vim_keys = false;
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved vim_keys=false", false);
                    }
                    _ => self.set_toast("vim_keys expects true or false", true),
                },
                "sync_media" => match val.to_ascii_lowercase().as_str() {
                    "ask" | "prompt" | "auto" | "reset" => {
                        self.config.sync_media = None;
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved sync_media=ask", false);
                    }
                    "true" | "1" | "on" | "yes" | "load" => {
                        self.config.sync_media = Some(true);
                        self.source.set_include_media(true);
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved sync_media=true (always load)", false);
                    }
                    "false" | "0" | "off" | "no" | "skip" => {
                        self.config.sync_media = Some(false);
                        self.source.set_include_media(false);
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved sync_media=false (always skip)", false);
                    }
                    _ => self.set_toast("sync_media expects ask, true, or false", true),
                },
                "render" => match RenderMode::from_str_opt(&val) {
                    Some(m) => {
                        self.render_mode = m;
                        self.config.render = Some(m.label().to_string());
                        let _ = save_config(&self.config);
                        self.set_toast(format!("✓ Saved render={}", m.label()), false);
                    }
                    None => self.set_toast("render expects kitty, braille, halfblock, or auto", true),
                },
                "cache_dir" | "cache" => {
                    let lower = val.to_ascii_lowercase();
                    if matches!(lower.as_str(), "reset" | "default" | "clear") {
                        self.config.cache_dir = None;
                        let _ = save_config(&self.config);
                        let resolved = crate::theme::cache_root_dir();
                        self.set_toast(format!("✓ Cache dir reset to {}", resolved.display()), false);
                    } else {
                        self.config.cache_dir = Some(val.clone());
                        let _ = save_config(&self.config);
                        let env_override = env::var("TINYTRACK_CACHE_DIR")
                            .ok()
                            .filter(|s| !s.trim().is_empty());
                        let resolved = crate::theme::cache_root_dir();
                        if env_override.is_some() {
                            self.set_toast(
                                format!("✓ Saved cache_dir={val} (TINYTRACK_CACHE_DIR active: {})", resolved.display()),
                                false,
                            );
                        } else {
                            self.set_toast(format!("✓ Cache dir set to {}", resolved.display()), false);
                        }
                    }
                }
                "line_width" | "linewidth" => {
                    let lower = val.to_ascii_lowercase();
                    if matches!(lower.as_str(), "reset" | "default") {
                        self.config.line_width = None;
                        self.line_width = 1.0;
                        let _ = save_config(&self.config);
                        self.bump_data_rev();
                        self.set_toast("✓ Line width reset to 1.00x", false);
                    } else if let Ok(v) = val.parse::<f32>() {
                        if v.is_finite() && v > 0.0 {
                            let clamped = v.clamp(0.4, 3.0);
                            self.config.line_width = Some(clamped);
                            self.line_width = clamped;
                            let _ = save_config(&self.config);
                            self.bump_data_rev();
                            self.set_toast(format!("✓ Line width set to {clamped:.2}x"), false);
                        } else {
                            self.set_toast("line_width must be a finite positive number (0.4..3.0)", true);
                        }
                    } else {
                        self.set_toast("line_width expects a number (0.4..3.0) or reset", true);
                    }
                }
                "ema" => match val.parse::<f64>() {
                    Ok(v) if (0.0..1.0).contains(&v) => {
                        self.ema = v; self.config.ema = v; let _ = save_config(&self.config);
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
                        self.show_preempted = true; self.config.show_preempted = true;
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved show_preempted=true", false);
                    }
                    "false" | "0" | "off" | "no" => {
                        self.show_preempted = false; self.config.show_preempted = false;
                        let _ = save_config(&self.config);
                        self.set_toast("✓ Saved show_preempted=false", false);
                    }
                    _ => self.set_toast("show_preempted expects true or false", true),
                },
                other => self.set_toast(format!("unknown option '{other}'"), true),
            },
            Ok(SlashCmd::Cache(arg)) => match arg {
                None => {
                    let resolved = crate::theme::cache_root_dir();
                    self.set_toast(format!("Cache dir: {}", resolved.display()), false);
                }
                Some(raw) => {
                    let trimmed = raw.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    if matches!(lower.as_str(), "reset" | "default" | "clear") {
                        self.config.cache_dir = None;
                        let _ = save_config(&self.config);
                        let resolved = crate::theme::cache_root_dir();
                        self.set_toast(format!("✓ Cache dir reset to {}", resolved.display()), false);
                    } else {
                        self.config.cache_dir = Some(trimmed.to_string());
                        let _ = save_config(&self.config);
                        let env_override = env::var("TINYTRACK_CACHE_DIR")
                            .ok()
                            .filter(|s| !s.trim().is_empty());
                        let resolved = crate::theme::cache_root_dir();
                        if env_override.is_some() {
                            self.set_toast(
                                format!("✓ Saved cache_dir={trimmed} (TINYTRACK_CACHE_DIR active: {})", resolved.display()),
                                false,
                            );
                        } else {
                            self.set_toast(format!("✓ Cache dir set to {}", resolved.display()), false);
                        }
                    }
                }
            },
            Ok(SlashCmd::LineWidth(arg)) => match arg {
                None => {
                    self.set_toast(format!("Line width: {:.2}x (range 0.4..3.0)", self.line_width), false);
                }
                Some(raw) => {
                    let trimmed = raw.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    if matches!(lower.as_str(), "reset" | "default") {
                        self.config.line_width = None;
                        self.line_width = 1.0;
                        let _ = save_config(&self.config);
                        self.bump_data_rev();
                        self.set_toast("✓ Line width reset to 1.00x", false);
                    } else if let Ok(v) = trimmed.parse::<f32>() {
                        if v.is_finite() && v > 0.0 {
                            let clamped = v.clamp(0.4, 3.0);
                            self.config.line_width = Some(clamped);
                            self.line_width = clamped;
                            let _ = save_config(&self.config);
                            self.bump_data_rev();
                            self.set_toast(format!("✓ Line width set to {clamped:.2}x"), false);
                        } else {
                            self.set_toast("line_width must be a finite positive number (0.4..3.0)", true);
                        }
                    } else {
                        self.set_toast("usage: /linewidth <0.4..3.0|reset>", true);
                    }
                }
            },
            Ok(SlashCmd::Ssh(spec)) => {
                self.begin_ssh_connect(spec, String::new());
            }
            Ok(SlashCmd::Dir(path)) => {
                self.stop_remote_pull();
                let secs = self.source.sync_secs;
                match self.source.switch(String::new(), path.clone(), secs) {
                    Ok(_) => {
                        self.runs.clear();
                        self.selected.clear();
                        self.known_runs.clear();
                        self.user_cleared_all = false;
                        self.active_filter = None;
                        self.search_query.clear();
                        self.search_mode = false;
                        self.plots.clear();
                        self.focused_section = None;
                        self.media_thumbs.clear();
                        self.media_thumb_loading.clear();
                        self.focused_run = None;
                        self.explicit_home = false;
                        self.mode = Mode::Workspace;
                        self.active_session = Some(RecentSource {
                            kind: None,
                            dir: path.clone(),
                            ssh: None,
                        });
                        self.spinner_hold = 3; self.record_current_source(); self.trigger_refresh();
                        self.set_toast(format!("✓ Dir → {path}"), false);
                    }
                    Err(e) => self.set_toast(format!("dir error: {e}"), true),
                }
            }
            Ok(SlashCmd::Wandb(spec)) => self.start_pull("wandb", spec),
            Ok(SlashCmd::Swanlab(spec)) => self.start_pull("swanlab", spec),
            Ok(SlashCmd::Tensorboard(spec)) => self.start_pull("tensorboard", spec),
            Ok(SlashCmd::ExportPlot { fmt, path }) => self.export_focused_plot(&fmt, path.as_deref()),
            Ok(SlashCmd::Copy) => self.copy_plot_to_clipboard(),
            Ok(SlashCmd::ExportRun { run, metric, fmt }) => match resolve_run(&self.runs, &run) {
                Ok(r) => {
                    let pts: Vec<Point> = self
                        .source.store().lock().ok()
                        .and_then(|s| s.query_series(std::slice::from_ref(&r.run_dir), &metric, 0, 0.0, self.show_preempted).remove(&r.run_dir))
                        .unwrap_or_default();
                    let fname = format!("./{}_{}.{fmt}", sanitize_filename(&r.id), sanitize_filename(&metric));
                    match write_export(&fname, &fmt, &pts) {
                        Ok(()) => self.set_toast(format!("✓ Saved {fname} ({} pts)", pts.len()), false),
                        Err(e) => self.set_toast(format!("export failed: {e}"), true),
                    }
                }
                Err(e) => self.set_toast(e, true),
            },
            Ok(SlashCmd::Refresh) => {
                self.manual_refresh_until = Some(Instant::now() + Duration::from_millis(600));
                self.source.trigger_sync();
                if let Some(ref active) = self.active_remote_pull {
                    active.force_now.store(true, Ordering::SeqCst);
                }
                self.trigger_refresh();
            }
            Ok(SlashCmd::Rate(secs)) => {
                self.source.set_sync_secs(secs);
                if let Some(ref active) = self.active_remote_pull {
                    active.sync_secs.store(secs, Ordering::Relaxed);
                }
                self.config.sync_secs = secs;
                let _ = save_config(&self.config);
                if secs == 0 {
                    self.set_toast("✓ Auto-sync paused (use /refresh)", false);
                } else {
                    self.set_toast(format!("✓ Sync rate → every {secs}s"), false);
                }
            }
            Ok(SlashCmd::Error) => self.open_error_modal(),
            Ok(SlashCmd::Mouse(target)) => self.toggle_mouse_capture(target),
            Ok(SlashCmd::Update) => self.start_silent_update(),
            Ok(SlashCmd::Help) => {
                self.help_open = !self.help_open;
                self.help_scroll = 0;
            }
            Ok(SlashCmd::Quit) => return true,
            Err(e) => self.set_toast(e, true),
        }
        false
    }

    fn handle_paste(&mut self, raw: &str) {
        let cleaned = raw.replace("\r\n", " ").replace(['\r', '\n'], " ");
        let text = cleaned.trim();
        if text.is_empty() { return; }
        if self.mode == Mode::SshAuth {
            if let Some(ref mut modal) = self.ssh_auth {
                modal.input.push_str(text);
                modal.sent_notice = None;
            }
            return;
        }
        self.help_open = false;
        if !self.cmd_mode {
            self.cmd_mode = true;
            self.cmd_buf.clear();
        }
        self.cmd_buf.push_str(text);
        self.ac_idx = 0;
    }

    fn handle_mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        let spec = LayoutSpec::compute(self.last_cols);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.help_open {
                    self.help_open = false;
                    self.help_scroll = 0;
                    return;
                }
                if let Some(ac) = self.hits.ac_popup {
                    if rect_contains(ac, x, y) && y > ac.y && y + 1 < ac.y + ac.height {
                        let idx = self.ac_scroll + (y - ac.y - 1) as usize;
                        let sugs = self.current_suggestions();
                        if let Some(s) = sugs.get(idx) {
                            if s.text.ends_with(' ') || (!s.text.contains(' ') && cmd_takes_args(&s.text)) {
                                self.cmd_buf = if s.text.ends_with(' ') { s.text.clone() } else { format!("{} ", s.text) };
                                self.ac_idx = 0;
                                self.sync_ac_theme_preview();
                            } else {
                                let cmd = s.text.clone();
                                self.theme_preview_backup = None;
                                self.cmd_mode = false;
                                self.cmd_buf.clear();
                                self.ac_idx = 0;
                                let _ = self.submit_cmd(&cmd);
                            }
                        }
                        return;
                    }
                }
                if let Some(tl) = self.hits.theme_list {
                    if rect_contains(tl, x, y) {
                        let clicked = self.theme_scroll + (y - tl.y) as usize;
                        if let Mode::ThemePicker { themes, .. } = self.mode.clone() {
                            if let Some(t) = themes.get(clicked) {
                                let name = t.name.clone();
                                match self.apply_theme_by_name(&name) {
                                    Ok(msg) => self.set_toast(msg, false),
                                    Err(e) => self.set_toast(e, true),
                                }
                                self.mode = self.theme_prev_mode.take().unwrap_or_else(|| {
                                    if self.runs.is_empty() { Mode::Home } else { Mode::Workspace }
                                });
                            }
                        }
                        return;
                    }
                }
                if let Some(sc) = self.hits.search_clear {
                    if rect_contains(sc, x, y) {
                        self.search_query.clear();
                        self.search_mode = false;
                        self.run_cursor = 0;
                        self.run_scroll = 0;
                        return;
                    }
                }
                if let Some(sb) = self.hits.search_bar {
                    if rect_contains(sb, x, y) {
                        self.search_mode = true;
                        self.cmd_mode = false;
                        return;
                    }
                }
                if self.search_mode {
                    self.search_mode = false;
                }
                if let Some(ib) = self.hits.input_box {
                    if rect_contains(ib, x, y) {
                        self.cmd_mode = true;
                        return;
                    }
                }
                if self.cmd_mode {
                    self.cmd_mode = false;
                    self.restore_theme_preview();
                }
                for &(btn, r) in &self.hits.buttons.clone() {
                    if rect_contains(r, x, y) {
                        self.trigger_action(btn);
                        return;
                    }
                }
                if let Some(ml) = self.hits.media_list {
                    if rect_contains(ml, x, y) {
                        let clicked = self.media.list_scroll + (y - ml.y) as usize;
                        let groups = self.media_groups();
                        if clicked < groups.len() {
                            self.media.tag_idx = clicked;
                            self.media.step_idx = groups[clicked].items.len().saturating_sub(1);
                            self.ensure_media_loaded();
                        }
                        return;
                    }
                }
                if let Some(rec) = self.hits.recent_list {
                    if rect_contains(rec, x, y) {
                        let idx = (y - rec.y) as usize;
                        let items = self.home_items();
                        if let Some((_, _, act)) = items.into_iter().nth(idx) {
                            self.recent_cursor = idx;
                            let _ = self.run_home_action(act);
                        }
                        return;
                    }
                }
                if let Some(tr) = self.hits.table_rows {
                    if rect_contains(tr, x, y) {
                        let row_idx = self.hits.table_offset + (y - tr.y) as usize;
                        if let Some(rd) = self.run_at_display_row(row_idx).map(|r| r.run_dir.clone()) {
                            self.run_cursor = row_idx;
                            if x < tr.x + 6 {
                                // Click on [■]/[ ] checkbox toggles selection
                                self.focused_run = None;
                                if !self.selected.remove(&rd) {
                                    self.selected.insert(rd);
                                    self.user_cleared_all = false;
                                } else if self.selected.is_empty() {
                                    self.user_cleared_all = true;
                                }
                            } else {
                                // Click on run name/row zooms into full Run Config & Stats view
                                self.mode = Mode::RunDetail {
                                    run_dir: rd,
                                    scroll: 0,
                                    from_table: true,
                                };
                            }
                        }
                        return;
                    }
                }
                if let Some(rl) = self.hits.runs_list {
                    if rect_contains(rl, x, y) {
                        self.focus = Focus::Sidebar;
                        let row_idx = self.hits.runs_offset + (y - rl.y) as usize;
                        if let Some(run) = self.run_at_display_row(row_idx) {
                            let rd = run.run_dir.clone();
                            self.run_cursor = row_idx;
                            self.focused_run = None;
                            if !self.selected.remove(&rd) {
                                self.selected.insert(rd);
                                self.user_cleared_all = false;
                            } else if self.selected.is_empty() {
                                self.user_cleared_all = true;
                            }
                        }
                        return;
                    }
                }
                for (sec, r) in self.hits.section_headers.clone() {
                    if rect_contains(r, x, y) {
                        self.toggle_section_fold(&sec, None);
                        return;
                    }
                }
                if !self.delete_mode {
                    for &ch in &self.hits.plot_canvases.clone() {
                        if rect_contains(ch.rect, x, y) {
                            self.focused_section = None;
                            self.drag_zoom = Some(DragZoom {
                                hit: ch,
                                start_x: x,
                                start_y: y,
                                cur_x: x,
                                cur_y: y,
                                from_grid: self.mode == Mode::Workspace,
                            });
                            return;
                        }
                    }
                }
                for &(idx, r) in &self.hits.plot_cards.clone() {
                    if rect_contains(r, x, y) {
                        self.focused_section = None;
                        if self.delete_mode {
                            self.delete_pane(idx);
                            return;
                        }
                        if let Some(p) = self.plots.get(idx).cloned() {
                            if p.is_media {
                                self.focus = Focus::Grid;
                                self.plot_idx = idx;
                                self.open_media_for_metric(&p.y_metric);
                                return;
                            }
                        }
                        if self.focus == Focus::Grid && self.plot_idx == idx {
                            self.mode = Mode::Fullscreen(idx);
                        } else {
                            self.focus = Focus::Grid;
                            self.plot_idx = idx;
                        }
                        return;
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(ref mut dz) = self.drag_zoom {
                    let rx = dz.hit.rect.x.saturating_add(dz.hit.rect.width.saturating_sub(1));
                    let by = dz.hit.rect.y.saturating_add(dz.hit.rect.height.saturating_sub(1));
                    dz.cur_x = x.clamp(dz.hit.rect.x, rx);
                    dz.cur_y = y.clamp(dz.hit.rect.y, by);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(dz) = self.drag_zoom.take() {
                    let dx = dz.cur_x.abs_diff(dz.start_x);
                    let dy = dz.cur_y.abs_diff(dz.start_y);
                    if dx >= 2 || dy >= 2 {
                        let ((nx0, nx1), (ny0, ny1)) = drag_cells_to_bounds(
                            dz.hit.rect,
                            dz.hit.x_bounds,
                            dz.hit.y_bounds,
                            dz.start_x,
                            dz.start_y,
                            dz.cur_x,
                            dz.cur_y,
                        );
                        if let (Some(xr), Some(yr)) = (
                            sanitize_zoom_range(nx0, nx1),
                            sanitize_zoom_range(ny0, ny1),
                        ) {
                            if let Some(pane) = self.plots.get_mut(dz.hit.plot_idx) {
                                pane.zoom_stack.push((pane.x_range, pane.y_range));
                                pane.x_range = Some(xr);
                                pane.y_range = Some(yr);
                                self.plot_idx = dz.hit.plot_idx;
                                if dz.from_grid {
                                    self.focus = Focus::Grid;
                                }
                                self.set_toast("✓ Zoomed in (press - to zoom out, 0 to reset)", false);
                            }
                        }
                    } else if dz.from_grid {
                        let idx = dz.hit.plot_idx;
                        if self.focus == Focus::Grid && self.plot_idx == idx {
                            self.mode = Mode::Fullscreen(idx);
                        } else {
                            self.focus = Focus::Grid;
                            self.plot_idx = idx;
                        }
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                if self.help_open {
                    self.help_scroll = self.help_scroll.saturating_sub(2);
                } else if self.cmd_mode && self.hits.ac_popup.is_some() {
                    let len = self.current_suggestions().len();
                    if len > 0 {
                        self.ac_idx = if self.ac_idx == 0 { len - 1 } else { self.ac_idx - 1 };
                        self.sync_ac_theme_preview();
                    }
                } else if let Mode::ThemePicker { themes, idx, prev } = self.mode.clone() {
                    let next = idx.saturating_sub(1);
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                } else if self.mode == Mode::Home {
                    self.recent_cursor = self.recent_cursor.saturating_sub(1);
                } else if self.mode == Mode::SshAuth {
                    if let Some(ref mut m) = self.ssh_auth {
                        if m.failed.is_some() {
                            m.scroll = m.scroll.saturating_sub(3);
                        }
                    }
                } else if let Mode::ErrorModal { scroll } = self.mode {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_sub(3) };
                } else if self.mode == Mode::Media {
                    if self.media.tag_idx > 0 {
                        self.media.tag_idx -= 1;
                        self.media.step_idx = 0;
                        self.ensure_media_loaded();
                    }
                } else if let Mode::RunDetail { run_dir, scroll, from_table } = self.mode.clone() {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_sub(2), from_table };
                } else if let Mode::Diff { scroll } = self.mode {
                    self.mode = Mode::Diff { scroll: scroll.saturating_sub(1) };
                } else if self.hits.runs_list.map_or(false, |r| rect_contains(r, x, y))
                    || (self.focus == Focus::Sidebar
                        && !self.hits.plot_grid.map_or(false, |r| rect_contains(r, x, y)))
                {
                    self.run_cursor = self.run_cursor.saturating_sub(1);
                    self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                } else if self.hits.plot_grid.map_or(false, |r| rect_contains(r, x, y))
                    || self.focus == Focus::Grid
                {
                    let (_, ni) = grid_move(Focus::Grid, self.plot_idx, self.plots.len(), spec.grid_cols, NavDir::Up);
                    self.plot_idx = ni;
                    let gc = spec.grid_cols.max(1);
                    self.plot_row_scroll = clamp_scroll(
                        self.plot_idx / gc,
                        self.plot_row_scroll,
                        self.plots.len().div_ceil(gc),
                        self.plot_visible_rows,
                    );
                }
            }
            MouseEventKind::ScrollDown => {
                if self.help_open {
                    self.help_scroll = self.help_scroll.saturating_add(2);
                } else if self.cmd_mode && self.hits.ac_popup.is_some() {
                    let len = self.current_suggestions().len();
                    if len > 0 {
                        self.ac_idx = (self.ac_idx + 1) % len;
                        self.sync_ac_theme_preview();
                    }
                } else if let Mode::ThemePicker { themes, idx, prev } = self.mode.clone() {
                    let next = if themes.is_empty() { 0 } else { (idx + 1).min(themes.len() - 1) };
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                } else if self.mode == Mode::Home {
                    let len = self.home_items().len();
                    if len > 0 {
                        self.recent_cursor = (self.recent_cursor + 1).min(len - 1);
                    }
                } else if self.mode == Mode::SshAuth {
                    if let Some(ref mut m) = self.ssh_auth {
                        if m.failed.is_some() {
                            m.scroll = m.scroll.saturating_add(3);
                        }
                    }
                } else if let Mode::ErrorModal { scroll } = self.mode {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_add(3) };
                } else if self.mode == Mode::Media {
                    let count = self.media_groups().len();
                    if count > 0 && self.media.tag_idx + 1 < count {
                        self.media.tag_idx += 1;
                        self.media.step_idx = 0;
                        self.ensure_media_loaded();
                    }
                } else if let Mode::RunDetail { run_dir, scroll, from_table } = self.mode.clone() {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_add(2), from_table };
                } else if let Mode::Diff { scroll } = self.mode {
                    self.mode = Mode::Diff { scroll: scroll + 1 };
                } else if self.hits.runs_list.map_or(false, |r| rect_contains(r, x, y))
                    || (self.focus == Focus::Sidebar
                        && !self.hits.plot_grid.map_or(false, |r| rect_contains(r, x, y)))
                {
                    if !self.runs.is_empty() {
                        self.run_cursor = (self.run_cursor + 1).min(self.runs.len() - 1);
                        self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                    }
                } else if self.hits.plot_grid.map_or(false, |r| rect_contains(r, x, y))
                    || self.focus == Focus::Grid
                {
                    let (_, ni) = grid_move(Focus::Grid, self.plot_idx, self.plots.len(), spec.grid_cols, NavDir::Down);
                    self.plot_idx = ni;
                    let gc = spec.grid_cols.max(1);
                    self.plot_row_scroll = clamp_scroll(
                        self.plot_idx / gc,
                        self.plot_row_scroll,
                        self.plots.len().div_ceil(gc),
                        self.plot_visible_rows,
                    );
                }
            }
            _ => {}
        }
    }

    /// Keys of the remote directory picker: every printable key goes to the search, so no global hotkey applies.
    fn handle_ssh_dirs_key(&mut self, key: KeyEvent) {
        let Mode::SshDirs { spec, dirs, mut idx, mut query } = self.mode.clone() else { return };
        let back = if self.runs.is_empty() { Mode::Home } else { Mode::Workspace };
        let last = ssh_dirs_view(&dirs, &query).len().saturating_sub(1);
        match key.code {
            KeyCode::Enter => {
                let chosen = ssh_dirs_view(&dirs, &query).get(idx).map(|d| d.dir.clone());
                self.mode = back;
                if let Some(dir) = chosen {
                    self.open_ssh_dir(spec, dir);
                }
                return;
            }
            KeyCode::Esc => {
                self.mode = back;
                return;
            }
            KeyCode::Up => idx = idx.saturating_sub(1),
            KeyCode::Down => idx = (idx + 1).min(last),
            KeyCode::Home => idx = 0,
            KeyCode::End => idx = last,
            KeyCode::Backspace => {
                query.pop();
                idx = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                query.push(c);
                idx = 0;
            }
            _ => {}
        }
        self.mode = Mode::SshDirs { spec, dirs, idx, query };
    }

    fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press { return false; }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q'))
        {
            return true;
        }
        if matches!(self.mode, Mode::SshDirs { .. }) {
            self.handle_ssh_dirs_key(key);
            return false;
        }
        if self.mode == Mode::SshAuth {
            let is_failed = self.ssh_auth.as_ref().map_or(false, |m| m.failed.is_some());
            if is_failed {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(m) = self.ssh_auth.take() {
                            self.mode = m.prev_mode;
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(m) = self.ssh_auth.take() {
                            self.mode = m.prev_mode;
                            self.begin_ssh_connect(m.spec, m.dir);
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if let Some(ref mut m) = self.ssh_auth {
                            m.scroll = m.scroll.saturating_sub(1);
                        }
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if let Some(ref mut m) = self.ssh_auth {
                            m.scroll = m.scroll.saturating_add(1);
                        }
                    }
                    KeyCode::PageUp => {
                        if let Some(ref mut m) = self.ssh_auth {
                            m.scroll = m.scroll.saturating_sub(8);
                        }
                    }
                    KeyCode::PageDown => {
                        if let Some(ref mut m) = self.ssh_auth {
                            m.scroll = m.scroll.saturating_add(8);
                        }
                    }
                    KeyCode::Home => {
                        if let Some(ref mut m) = self.ssh_auth {
                            m.scroll = 0;
                        }
                    }
                    KeyCode::End => {
                        if let Some(ref mut m) = self.ssh_auth {
                            m.scroll = usize::MAX;
                        }
                    }
                    KeyCode::Char('m') => self.toggle_mouse_capture(None),
                    _ => {}
                }
                return false;
            }
            match key.code {
                KeyCode::Esc => {
                    if let Some(m) = self.ssh_auth.take() {
                        m.pty.cancel();
                        self.mode = m.prev_mode;
                        self.set_toast("SSH authentication cancelled", false);
                    }
                }
                KeyCode::Enter => {
                    if let Some(ref mut m) = self.ssh_auth {
                        let line = std::mem::take(&mut m.input);
                        let _ = m.pty.send_line(&line);
                        m.sent_notice = Some("Sent — waiting for approval...".into());
                    }
                }
                KeyCode::Backspace => {
                    if let Some(ref mut m) = self.ssh_auth {
                        m.input.pop();
                    }
                }
                KeyCode::Char(c) => {
                    if let Some(ref mut m) = self.ssh_auth {
                        m.input.push(c);
                        m.sent_notice = None;
                    }
                }
                _ => {}
            }
            return false;
        }
        let vim = self.config.vim_keys;
        let ctrl_d = vim && key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('d');
        let ctrl_u = vim && key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u');
        if self.help_open {
            match key.code {
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => {
                    self.help_open = false;
                    self.help_scroll = 0;
                }
                KeyCode::Up | KeyCode::Char('k') => self.help_scroll = self.help_scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => self.help_scroll = self.help_scroll.saturating_add(1),
                KeyCode::PageUp => self.help_scroll = self.help_scroll.saturating_sub(10),
                KeyCode::PageDown => self.help_scroll = self.help_scroll.saturating_add(10),
                _ if ctrl_u => self.help_scroll = self.help_scroll.saturating_sub(8),
                _ if ctrl_d => self.help_scroll = self.help_scroll.saturating_add(8),
                KeyCode::End | KeyCode::Char('G') => self.help_scroll = usize::MAX,
                KeyCode::Home => self.help_scroll = 0,
                _ => {}
            }
            return false;
        }
        if self.search_mode {
            match key.code {
                KeyCode::Esc => {
                    self.search_mode = false;
                    self.search_query.clear();
                    self.run_cursor = 0;
                    self.run_scroll = 0;
                }
                KeyCode::Enter => {
                    self.search_mode = false;
                }
                KeyCode::Backspace => {
                    self.search_query.pop();
                    self.run_cursor = 0;
                    self.run_scroll = 0;
                }
                KeyCode::Char(c) => {
                    self.search_query.push(c);
                    self.run_cursor = 0;
                    self.run_scroll = 0;
                }
                _ => {}
            }
            return false;
        }
        if self.cmd_mode {
            // Shell-style history: ↑ recalls older commands (prefix-filtered by what was typed),
            // ↓ walks back to newer ones and finally the original draft. ↑ only takes over from the
            // autocomplete list when its selection is already at the top; Ctrl+P / Ctrl+N always recall.
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            if self.hist_idx.map_or(false, |i| self.config.cmd_history.get(i) != Some(&self.cmd_buf)) {
                self.hist_idx = None;
            }
            let browsing = self.hist_idx.is_some();
            let up = matches!(key.code, KeyCode::Up) && (browsing || self.ac_idx == 0)
                || ctrl && matches!(key.code, KeyCode::Char('p'));
            let down = matches!(key.code, KeyCode::Down) && browsing
                || ctrl && matches!(key.code, KeyCode::Char('n'));
            if up || down {
                self.history_step(up);
                return false;
            }
            if !matches!(key.code, KeyCode::Enter) {
                self.hist_idx = None;
            }
            match key.code {
                KeyCode::Esc => {
                    self.cmd_mode = false;
                    self.cmd_buf.clear();
                    self.ac_idx = 0;
                    self.restore_theme_preview();
                }
                KeyCode::Enter => {
                    if self.hist_idx.take().is_some() {
                        // A recalled command runs exactly as it was submitted before.
                        let cmd = std::mem::take(&mut self.cmd_buf);
                        self.theme_preview_backup = None;
                        self.cmd_mode = false;
                        self.ac_idx = 0;
                        return self.submit_cmd(&cmd);
                    }
                    let sugs = self.current_suggestions();
                    if let Some(s) = sugs.get(self.ac_idx).or_else(|| sugs.first()) {
                        if !self.cmd_buf.contains(' ') {
                            if cmd_takes_args(&s.text) {
                                self.cmd_buf = format!("{} ", s.text);
                                self.ac_idx = 0;
                                self.sync_ac_theme_preview();
                                return false;
                            }
                            let cmd = s.text.clone();
                            self.theme_preview_backup = None;
                            self.cmd_mode = false;
                            self.cmd_buf.clear();
                            self.ac_idx = 0;
                            return self.submit_cmd(&cmd);
                        } else if s.text.ends_with(' ') {
                            self.cmd_buf = s.text.clone();
                            self.ac_idx = 0;
                            self.sync_ac_theme_preview();
                            return false;
                        } else {
                            let cmd = s.text.clone();
                            self.theme_preview_backup = None;
                            self.cmd_mode = false;
                            self.cmd_buf.clear();
                            self.ac_idx = 0;
                            return self.submit_cmd(&cmd);
                        }
                    }
                    let cmd = std::mem::take(&mut self.cmd_buf);
                    self.theme_preview_backup = None;
                    self.cmd_mode = false;
                    self.ac_idx = 0;
                    return self.submit_cmd(&cmd);
                }
                KeyCode::Tab | KeyCode::Right => {
                    let sugs = self.current_suggestions();
                    if let Some(s) = sugs.get(self.ac_idx).or_else(|| sugs.first()) {
                        self.cmd_buf = s.text.clone();
                        if !self.cmd_buf.contains(' ') && cmd_takes_args(&self.cmd_buf) {
                            self.cmd_buf.push(' ');
                        }
                        self.ac_idx = 0;
                        self.sync_ac_theme_preview();
                    }
                }
                KeyCode::Up => {
                    self.ac_idx = self.ac_idx.saturating_sub(1);
                    self.sync_ac_theme_preview();
                }
                KeyCode::Down => {
                    let len = self.current_suggestions().len();
                    if len > 0 {
                        self.ac_idx = (self.ac_idx + 1).min(len - 1);
                        self.sync_ac_theme_preview();
                    }
                }
                KeyCode::Backspace => {
                    self.cmd_buf.pop();
                    self.ac_idx = 0;
                    if self.cmd_buf.is_empty() {
                        self.cmd_mode = false;
                        self.restore_theme_preview();
                    } else {
                        self.sync_ac_theme_preview();
                    }
                }
                KeyCode::Char(c) => {
                    self.cmd_buf.push(c);
                    self.ac_idx = 0;
                    self.sync_ac_theme_preview();
                }
                _ => {}
            }
            return false;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('f')) {
            if matches!(self.mode, Mode::Workspace | Mode::ConfigTable { .. }) {
                self.search_mode = true;
                self.cmd_mode = false;
                return false;
            }
        }
        let kb = self.keys.clone();
        match key.code {
            KeyCode::Char('/') => { self.cmd_mode = true; self.cmd_buf = "/".into(); self.ac_idx = 0; return false; }
            KeyCode::Char(':') if vim => { self.cmd_mode = true; self.cmd_buf = "/".into(); self.ac_idx = 0; return false; }
            KeyCode::Char(c) if c == kb.search && matches!(self.mode, Mode::Workspace | Mode::ConfigTable { .. }) => {
                self.search_mode = true;
                self.cmd_mode = false;
                return false;
            }
            KeyCode::Char(c) if c == kb.help => { self.help_open = true; self.help_scroll = 0; return false; }
            KeyCode::Char(c) if c == kb.quit && self.mode != Mode::Home => return true,
            KeyCode::Char(c) if c == kb.refresh && self.mode != Mode::Home => {
                self.manual_refresh_until = Some(Instant::now() + Duration::from_millis(600));
                self.source.trigger_sync();
                self.trigger_refresh();
                return false;
            }
            KeyCode::Char(c) if c == kb.mouse && self.mode != Mode::Home => { self.toggle_mouse_capture(None); return false; }
            _ => {}
        }

        let spec = LayoutSpec::compute(self.last_cols);
        match self.mode.clone() {
            Mode::Home => match key.code {
                KeyCode::Up => self.recent_cursor = self.recent_cursor.saturating_sub(1),
                KeyCode::Char('k') if vim => self.recent_cursor = self.recent_cursor.saturating_sub(1),
                KeyCode::Down => {
                    let len = self.home_items().len();
                    if len > 0 {
                        self.recent_cursor = (self.recent_cursor + 1).min(len - 1);
                    }
                }
                KeyCode::Char('j') if vim => {
                    let len = self.home_items().len();
                    if len > 0 {
                        self.recent_cursor = (self.recent_cursor + 1).min(len - 1);
                    }
                }
                KeyCode::Char('G') if vim => {
                    self.recent_cursor = self.home_items().len().saturating_sub(1);
                }
                KeyCode::Enter => {
                    let items = self.home_items();
                    if let Some((_, _, act)) = items.into_iter().nth(self.recent_cursor) {
                        return self.run_home_action(act);
                    }
                }
                KeyCode::Right => {
                    if self.active_session.is_some() {
                        self.explicit_home = false;
                        self.mode = Mode::Workspace;
                    } else {
                        let items = self.home_items();
                        if let Some((_, _, act)) = items.into_iter().nth(self.recent_cursor) {
                            return self.run_home_action(act);
                        }
                    }
                }
                KeyCode::Char('l') if vim => {
                    if self.active_session.is_some() {
                        self.explicit_home = false;
                        self.mode = Mode::Workspace;
                    } else {
                        let items = self.home_items();
                        if let Some((_, _, act)) = items.into_iter().nth(self.recent_cursor) {
                            return self.run_home_action(act);
                        }
                    }
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.cmd_mode = true;
                    self.cmd_buf.clear();
                    self.cmd_buf.push(c);
                    self.ac_idx = 0;
                    self.ac_scroll = 0;
                    self.sync_ac_theme_preview();
                }
                _ => {}
            },
            Mode::Workspace => match self.focus {
                Focus::Sidebar => match key.code {
                    KeyCode::Left => {
                        self.explicit_home = true;
                        self.logo_anim_start = Some(Instant::now());
                        self.mode = Mode::Home;
                    }
                    KeyCode::Char('h') if vim => {
                        self.explicit_home = true;
                        self.logo_anim_start = Some(Instant::now());
                        self.mode = Mode::Home;
                    }
                    KeyCode::Up => {
                        self.run_cursor = self.run_cursor.saturating_sub(1);
                        self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                    }
                    KeyCode::Char('k') if vim => {
                        self.run_cursor = self.run_cursor.saturating_sub(1);
                        self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                    }
                    KeyCode::Down => {
                        if !self.runs.is_empty() {
                            self.run_cursor = (self.run_cursor + 1).min(self.runs.len() - 1);
                            self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                        }
                    }
                    KeyCode::Char('j') if vim => {
                        if !self.runs.is_empty() {
                            self.run_cursor = (self.run_cursor + 1).min(self.runs.len() - 1);
                            self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                        }
                    }
                    KeyCode::PageUp => {
                        self.run_cursor = self.run_cursor.saturating_sub(self.runs_visible.max(1));
                        self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                    }
                    KeyCode::PageDown => {
                        if !self.runs.is_empty() {
                            self.run_cursor = (self.run_cursor + self.runs_visible.max(1)).min(self.runs.len() - 1);
                            self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                        }
                    }
                    _ if ctrl_u => {
                        self.run_cursor = self.run_cursor.saturating_sub((self.runs_visible / 2).max(1));
                        self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                    }
                    _ if ctrl_d => {
                        if !self.runs.is_empty() {
                            self.run_cursor = (self.run_cursor + (self.runs_visible / 2).max(1)).min(self.runs.len() - 1);
                            self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                        }
                    }
                    KeyCode::Home => {
                        self.run_cursor = 0;
                        self.run_scroll = 0;
                    }
                    KeyCode::End => {
                        if !self.runs.is_empty() {
                            self.run_cursor = self.runs.len() - 1;
                            self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                        }
                    }
                    KeyCode::Char('G') if vim => {
                        if !self.runs.is_empty() {
                            self.run_cursor = self.runs.len() - 1;
                            self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), self.runs_visible);
                        }
                    }
                    KeyCode::Right => {
                        if self.selected.is_empty() && self.focused_run.is_none() {
                            self.mode = Mode::ConfigTable {
                                row: self.run_cursor,
                                col_scroll: 0,
                                diff_only: false,
                            };
                        } else {
                            let (nf, ni) = grid_move(Focus::Sidebar, self.plot_idx, self.plots.len(), spec.grid_cols, NavDir::Right);
                            self.focus = nf; self.plot_idx = ni;
                        }
                    }
                    KeyCode::Char('l') if vim => {
                        if self.selected.is_empty() && self.focused_run.is_none() {
                            self.mode = Mode::ConfigTable {
                                row: self.run_cursor,
                                col_scroll: 0,
                                diff_only: false,
                            };
                        } else {
                            let (nf, ni) = grid_move(Focus::Sidebar, self.plot_idx, self.plots.len(), spec.grid_cols, NavDir::Right);
                            self.focus = nf; self.plot_idx = ni;
                        }
                    }
                    KeyCode::Char(' ') | KeyCode::Enter => {
                        if let Some(rd) = self.run_at_display_row(self.run_cursor).map(|r| r.run_dir.clone()) {
                            self.focused_run = None;
                            if !self.selected.remove(&rd) {
                                self.selected.insert(rd);
                                self.user_cleared_all = false;
                            } else if self.selected.is_empty() {
                                self.user_cleared_all = true;
                            }
                        }
                    }
                    KeyCode::Char(c) if c == kb.select_all => self.trigger_action(ActionBtn::SelectAll),
                    KeyCode::Char(c) if c == kb.select_none => self.trigger_action(ActionBtn::SelectNone),
                    KeyCode::Esc => {
                        if self.focused_run.take().is_some() { self.set_toast("Unfocused run", false); }
                    }
                    KeyCode::Char(c) if c == kb.diff_only && self.runs.len() >= 2 => self.mode = Mode::Diff { scroll: 0 },
                    KeyCode::Char(c) if c == kb.ema => self.cycle_ema(),
                    KeyCode::Char(c) if c == kb.zoom_out && self.focused_section.is_none() && !self.plots.is_empty() => {
                        self.trigger_action(ActionBtn::ZoomOut);
                    }
                    KeyCode::Char(c) if (c == kb.zoom_in || c == '=') && self.focused_section.is_none() && !self.plots.is_empty() => {
                        self.zoom_pane_in_2x(self.plot_idx);
                    }
                    KeyCode::Char(c) if c == kb.zoom_reset && self.focused_section.is_none() && !self.plots.is_empty() => {
                        self.zoom_pane_reset(self.plot_idx);
                    }
                    _ => {}
                },
                Focus::Grid => {
                    let vis = self.visible_plot_indices();
                    match key.code {
                    KeyCode::Left => {
                        let (nf, ni, ns, _) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Left);
                        self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                    }
                    KeyCode::Char('h') if vim => {
                        let (nf, ni, ns, _) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Left);
                        self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                    }
                    KeyCode::Right => {
                        let (nf, ni, ns, hit_right) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Right);
                        if hit_right {
                            self.mode = Mode::ConfigTable { row: self.run_cursor, col_scroll: 0, diff_only: false };
                        } else {
                            self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                        }
                    }
                    KeyCode::Char('l') if vim => {
                        let (nf, ni, ns, hit_right) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Right);
                        if hit_right {
                            self.mode = Mode::ConfigTable { row: self.run_cursor, col_scroll: 0, diff_only: false };
                        } else {
                            self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                        }
                    }
                    KeyCode::Up => {
                        let (nf, ni, ns, _) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Up);
                        self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                    }
                    KeyCode::Char('k') if vim => {
                        let (nf, ni, ns, _) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Up);
                        self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                    }
                    KeyCode::Down => {
                        let (nf, ni, ns, _) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Down);
                        self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                    }
                    KeyCode::Char('j') if vim => {
                        let (nf, ni, ns, _) = move_grid_nav_filtered(&self.plots, Some(&vis), &self.collapsed_sections, self.plot_idx, self.focused_section.as_deref(), spec.grid_cols, NavDir::Down);
                        self.focus = nf; self.plot_idx = ni; self.focused_section = ns;
                    }
                    KeyCode::Char('G') if vim && !vis.is_empty() => {
                        self.focused_section = None;
                        if let Some(&last) = vis.iter().next_back() {
                            self.plot_idx = last;
                        }
                    }
                    KeyCode::Enter | KeyCode::Char(' ') if self.focused_section.is_some() => {
                        if let Some(sec) = self.focused_section.clone() {
                            self.toggle_section_fold(&sec, None);
                        }
                    }
                    KeyCode::Char('z') => {
                        if let Some(sec) = self.focused_section.clone() {
                            self.toggle_section_fold(&sec, None);
                        } else if let Some(p) = self.plots.get(self.plot_idx) {
                            let sec = plot_section_name(p);
                            self.toggle_section_fold(&sec, None);
                            if self.collapsed_sections.contains(&sec) {
                                self.focused_section = Some(sec);
                            }
                        }
                    }
                    KeyCode::Char('Z') => {
                        let secs: Vec<String> = group_plot_sections_filtered(&self.plots, Some(&vis)).into_iter().map(|(s, _)| s).collect();
                        if self.collapsed_sections.len() >= secs.len() {
                            self.collapsed_sections.clear();
                            self.set_toast("✓ Unfolded all plot sections", false);
                        } else {
                            for s in secs { self.collapsed_sections.insert(s); }
                            self.set_toast("✓ Folded all plot sections", false);
                        }
                    }
                    KeyCode::PageUp => {
                        let gc = spec.grid_cols.max(1);
                        let step = gc * self.plot_visible_rows.max(1);
                        self.plot_idx = self.plot_idx.saturating_sub(step);
                        self.plot_row_scroll = clamp_scroll(
                            self.plot_idx / gc,
                            self.plot_row_scroll,
                            self.plots.len().div_ceil(gc),
                            self.plot_visible_rows,
                        );
                    }
                    KeyCode::PageDown => {
                        if !self.plots.is_empty() {
                            let gc = spec.grid_cols.max(1);
                            let step = gc * self.plot_visible_rows.max(1);
                            self.plot_idx = (self.plot_idx + step).min(self.plots.len() - 1);
                            self.plot_row_scroll = clamp_scroll(
                                self.plot_idx / gc,
                                self.plot_row_scroll,
                                self.plots.len().div_ceil(gc),
                                self.plot_visible_rows,
                            );
                        }
                    }
                    KeyCode::Enter if self.delete_mode && !self.plots.is_empty() => {
                        self.delete_pane(self.plot_idx);
                    }
                    KeyCode::Enter if !self.plots.is_empty() => {
                        if let Some(p) = self.plots.get(self.plot_idx).cloned() {
                            if p.is_media {
                                self.open_media_for_metric(&p.y_metric);
                            } else {
                                self.mode = Mode::Fullscreen(self.plot_idx);
                            }
                        }
                    }
                    KeyCode::Esc => {
                        if self.delete_mode {
                            self.delete_mode = false;
                            self.set_toast("Delete cancelled", false);
                        } else {
                            self.focus = Focus::Sidebar;
                        }
                    }
                    KeyCode::Char('e') => self.trigger_action(ActionBtn::Ema),
                    KeyCode::Char('x') => self.trigger_action(ActionBtn::XAxis),
                    KeyCode::Char('y') => self.trigger_action(ActionBtn::YAxis),
                    KeyCode::Char('n') => self.trigger_action(ActionBtn::Rename),
                    KeyCode::Char('t') => self.trigger_action(ActionBtn::Tsv),
                    KeyCode::Char('g') => self.trigger_action(ActionBtn::PngSvg),
                    KeyCode::Char('c') => self.trigger_action(ActionBtn::Copy),
                    KeyCode::Char('d') if self.delete_mode && !self.plots.is_empty() => {
                        self.delete_pane(self.plot_idx);
                    }
                    KeyCode::Char('d') if self.runs.len() >= 2 => self.mode = Mode::Diff { scroll: 0 },
                    _ => {}
                }
                },
            },
            Mode::Fullscreen(idx) => {
                self.plot_idx = idx.min(self.plots.len().saturating_sub(1));
                match key.code {
                    KeyCode::Esc | KeyCode::Backspace | KeyCode::Enter => self.trigger_action(ActionBtn::Back),
                    KeyCode::Left if !self.plots.is_empty() => {
                        self.plot_idx = if self.plot_idx == 0 { self.plots.len() - 1 } else { self.plot_idx - 1 };
                        self.mode = Mode::Fullscreen(self.plot_idx);
                    }
                    KeyCode::Char('h') if vim && !self.plots.is_empty() => {
                        self.plot_idx = if self.plot_idx == 0 { self.plots.len() - 1 } else { self.plot_idx - 1 };
                        self.mode = Mode::Fullscreen(self.plot_idx);
                    }
                    KeyCode::Right if !self.plots.is_empty() => {
                        self.plot_idx = (self.plot_idx + 1) % self.plots.len();
                        self.mode = Mode::Fullscreen(self.plot_idx);
                    }
                    KeyCode::Char('l') if vim && !self.plots.is_empty() => {
                        self.plot_idx = (self.plot_idx + 1) % self.plots.len();
                        self.mode = Mode::Fullscreen(self.plot_idx);
                    }
                    KeyCode::Char(c) if c == kb.ema => self.trigger_action(ActionBtn::Ema),
                    KeyCode::Char('[') => self.ema = ((self.ema - 0.1).max(0.0) * 100.0).round() / 100.0,
                    KeyCode::Char(']') => self.ema = ((self.ema + 0.1).min(0.95) * 100.0).round() / 100.0,
                    KeyCode::Char(c) if c == kb.xaxis => self.trigger_action(ActionBtn::XAxis),
                    KeyCode::Char(c) if c == kb.yaxis => self.trigger_action(ActionBtn::YAxis),
                    KeyCode::Char(c) if c == kb.rename => self.trigger_action(ActionBtn::Rename),
                    KeyCode::Char(c) if c == kb.export_tsv => self.trigger_action(ActionBtn::Tsv),
                    KeyCode::Char(c) if c == kb.export_png => self.trigger_action(ActionBtn::PngSvg),
                    KeyCode::Char(c) if c == kb.copy_png => self.trigger_action(ActionBtn::Copy),
                    KeyCode::Char(c) if c == kb.zoom_out => self.trigger_action(ActionBtn::ZoomOut),
                    KeyCode::Char(c) if c == kb.zoom_in || c == '=' => self.zoom_pane_in_2x(self.plot_idx),
                    KeyCode::Char(c) if c == kb.zoom_reset => self.zoom_pane_reset(self.plot_idx),
                    KeyCode::Char('p') => self.show_preempted = !self.show_preempted,
                    _ => {}
                }
            }
            Mode::ConfigTable { row, col_scroll, diff_only } => match key.code {
                KeyCode::Esc | KeyCode::Backspace => self.trigger_action(ActionBtn::Back),
                KeyCode::Up => {
                    let nr = row.saturating_sub(1);
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                KeyCode::Char('k') if vim => {
                    let nr = row.saturating_sub(1);
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                KeyCode::Down => {
                    let nr = if self.runs.is_empty() { 0 } else { (row + 1).min(self.runs.len() - 1) };
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                KeyCode::Char('j') if vim => {
                    let nr = if self.runs.is_empty() { 0 } else { (row + 1).min(self.runs.len() - 1) };
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                KeyCode::PageUp => {
                    let nr = row.saturating_sub(10);
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                KeyCode::PageDown => {
                    let nr = if self.runs.is_empty() { 0 } else { (row + 10).min(self.runs.len() - 1) };
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                _ if ctrl_u => {
                    let nr = row.saturating_sub(6);
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                _ if ctrl_d => {
                    let nr = if self.runs.is_empty() { 0 } else { (row + 6).min(self.runs.len() - 1) };
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                KeyCode::Char('G') if vim => {
                    let nr = self.runs.len().saturating_sub(1);
                    self.run_cursor = nr;
                    self.mode = Mode::ConfigTable { row: nr, col_scroll, diff_only };
                }
                KeyCode::Left => {
                    if col_scroll == 0 {
                        self.trigger_action(ActionBtn::TablePlots);
                    } else {
                        self.mode = Mode::ConfigTable { row, col_scroll: col_scroll - 1, diff_only };
                    }
                }
                KeyCode::Char('h') if vim => {
                    if col_scroll == 0 {
                        self.trigger_action(ActionBtn::TablePlots);
                    } else {
                        self.mode = Mode::ConfigTable { row, col_scroll: col_scroll - 1, diff_only };
                    }
                }
                KeyCode::Right => {
                    self.mode = Mode::ConfigTable { row, col_scroll: col_scroll + 1, diff_only };
                }
                KeyCode::Char('l') if vim => {
                    self.mode = Mode::ConfigTable { row, col_scroll: col_scroll + 1, diff_only };
                }
                KeyCode::Char(' ') => self.trigger_action(ActionBtn::TableToggle),
                KeyCode::Enter => self.trigger_action(ActionBtn::TableInspect),
                KeyCode::Char('a') => self.trigger_action(ActionBtn::SelectAll),
                KeyCode::Char('c') => self.trigger_action(ActionBtn::SelectNone),
                KeyCode::Char('d') => self.trigger_action(ActionBtn::TableDiff),
                _ => {}
            },
            Mode::RunDetail { run_dir, scroll, from_table } => match key.code {
                KeyCode::Esc | KeyCode::Backspace => self.trigger_action(ActionBtn::Back),
                KeyCode::Up => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_sub(1), from_table };
                }
                KeyCode::Char('k') if vim => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_sub(1), from_table };
                }
                KeyCode::Down => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_add(1), from_table };
                }
                KeyCode::Char('j') if vim => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_add(1), from_table };
                }
                KeyCode::PageUp => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_sub(10), from_table };
                }
                KeyCode::PageDown => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_add(10), from_table };
                }
                _ if ctrl_u => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_sub(6), from_table };
                }
                _ if ctrl_d => {
                    self.mode = Mode::RunDetail { run_dir, scroll: scroll.saturating_add(6), from_table };
                }
                KeyCode::Char('G') if vim => {
                    self.mode = Mode::RunDetail { run_dir, scroll: usize::MAX, from_table };
                }
                KeyCode::Home => {
                    self.mode = Mode::RunDetail { run_dir, scroll: 0, from_table };
                }
                _ => {}
            },
            Mode::Diff { scroll } => match key.code {
                KeyCode::Esc | KeyCode::Backspace => self.mode = Mode::Workspace,
                KeyCode::Up => self.mode = Mode::Diff { scroll: scroll.saturating_sub(1) },
                KeyCode::Char('k') if vim => self.mode = Mode::Diff { scroll: scroll.saturating_sub(1) },
                KeyCode::Down => self.mode = Mode::Diff { scroll: scroll + 1 },
                KeyCode::Char('j') if vim => self.mode = Mode::Diff { scroll: scroll + 1 },
                _ if ctrl_u => self.mode = Mode::Diff { scroll: scroll.saturating_sub(6) },
                _ if ctrl_d => self.mode = Mode::Diff { scroll: scroll.saturating_add(6) },
                _ => {}
            },
            Mode::Media => match key.code {
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('q') => {
                    self.media.playing = false;
                    self.mode = Mode::Workspace;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if self.media.tag_idx > 0 {
                        self.media.tag_idx -= 1;
                        self.media.step_idx = 0;
                        self.ensure_media_loaded();
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let count = self.media_groups().len();
                    if count > 0 && self.media.tag_idx + 1 < count {
                        self.media.tag_idx += 1;
                        self.media.step_idx = 0;
                        self.ensure_media_loaded();
                    }
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    self.media.step_idx = self.media.step_idx.saturating_sub(1);
                    self.ensure_media_loaded();
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if let Some((_, _, _, total)) = self.current_media_entry() {
                        if total > 0 {
                            self.media.step_idx = (self.media.step_idx + 1).min(total - 1);
                            self.ensure_media_loaded();
                        }
                    }
                }
                KeyCode::Char(' ') => {
                    if !self.media.video_frames.is_empty() {
                        self.media.playing = !self.media.playing;
                        self.media.last_frame = Instant::now();
                    }
                }
                KeyCode::Char('o') => self.media_open_external(),
                KeyCode::Char('s') => self.media_save_file(),
                _ => {}
            },
            Mode::ThemePicker { themes, idx, prev } => match key.code {
                KeyCode::Up => {
                    let next = idx.saturating_sub(1);
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::Char('k') if vim => {
                    let next = idx.saturating_sub(1);
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::Down => {
                    let next = if themes.is_empty() { 0 } else { (idx + 1).min(themes.len() - 1) };
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::Char('j') if vim => {
                    let next = if themes.is_empty() { 0 } else { (idx + 1).min(themes.len() - 1) };
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                _ if ctrl_u => {
                    let next = idx.saturating_sub(6);
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                _ if ctrl_d => {
                    let next = if themes.is_empty() { 0 } else { (idx + 6).min(themes.len() - 1) };
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::Char('G') if vim => {
                    let next = themes.len().saturating_sub(1);
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::PageUp => {
                    let next = idx.saturating_sub(8);
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::PageDown => {
                    let next = if themes.is_empty() { 0 } else { (idx + 8).min(themes.len() - 1) };
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::Home => {
                    if let Some(t) = themes.first() { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: 0, prev };
                }
                KeyCode::End => {
                    let next = themes.len().saturating_sub(1);
                    if let Some(t) = themes.get(next) { self.preview_theme(t); }
                    self.mode = Mode::ThemePicker { themes, idx: next, prev };
                }
                KeyCode::Enter => {
                    if let Some(t) = themes.get(idx) {
                        let name = t.name.clone();
                        match self.apply_theme_by_name(&name) {
                            Ok(msg) => self.set_toast(msg, false),
                            Err(e) => self.set_toast(e, true),
                        }
                    }
                    self.mode = self.theme_prev_mode.take().unwrap_or_else(|| {
                        if self.runs.is_empty() { Mode::Home } else { Mode::Workspace }
                    });
                }
                KeyCode::Esc | KeyCode::Backspace => {
                    let restored = get_theme(&prev);
                    self.preview_theme(&restored);
                    self.mode = self.theme_prev_mode.take().unwrap_or_else(|| {
                        if self.runs.is_empty() { Mode::Home } else { Mode::Workspace }
                    });
                }
                _ => {}
            },
            Mode::Info { .. } => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Backspace | KeyCode::Enter) {
                    self.mode = Mode::Workspace;
                }
            }
            Mode::SshDirs { .. } => {}
            Mode::ErrorModal { scroll } => match key.code {
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('q') | KeyCode::Enter => {
                    self.ssh_connect_error = None;
                    self.mode = if self.runs.is_empty() { Mode::Home } else { Mode::Workspace };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_sub(1) };
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_add(1) };
                }
                _ if ctrl_u => {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_sub(8) };
                }
                _ if ctrl_d => {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_add(8) };
                }
                KeyCode::PageUp => {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_sub(8) };
                }
                KeyCode::PageDown => {
                    self.mode = Mode::ErrorModal { scroll: scroll.saturating_add(8) };
                }
                KeyCode::Home => {
                    self.mode = Mode::ErrorModal { scroll: 0 };
                }
                KeyCode::End | KeyCode::Char('G') => {
                    self.mode = Mode::ErrorModal { scroll: usize::MAX };
                }
                KeyCode::Char('m') => self.toggle_mouse_capture(None),
                _ => {}
            },
            Mode::MediaPrompt => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    if let Some(ref mut p) = self.media_prompt {
                        p.focus = 0;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if let Some(ref mut p) = self.media_prompt {
                        if p.focus == 0 {
                            p.focus = 1;
                        }
                    }
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    if let Some(ref mut p) = self.media_prompt {
                        if p.focus > 0 {
                            p.focus = if p.focus <= 1 { 3 } else { p.focus - 1 };
                        }
                    }
                }
                KeyCode::Right => {
                    if let Some(ref mut p) = self.media_prompt {
                        p.focus = if p.focus == 0 {
                            1
                        } else if p.focus >= 3 {
                            1
                        } else {
                            p.focus + 1
                        };
                    }
                }
                KeyCode::Tab => {
                    if let Some(ref mut p) = self.media_prompt {
                        p.focus = (p.focus + 1) % 4;
                    }
                }
                KeyCode::BackTab => {
                    if let Some(ref mut p) = self.media_prompt {
                        p.focus = (p.focus + 3) % 4;
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    let cur = self.media_prompt.as_ref().map(|p| p.focus).unwrap_or(1);
                    match cur {
                        0 => {
                            if let Some(ref mut p) = self.media_prompt {
                                p.never_ask = !p.never_ask;
                            }
                        }
                        1 => self.resolve_media_prompt(Some(false)),
                        2 => self.resolve_media_prompt(Some(true)),
                        _ => self.resolve_media_prompt(None),
                    }
                }
                KeyCode::Char('s') | KeyCode::Char('S') => {
                    self.resolve_media_prompt(Some(false));
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.resolve_media_prompt(Some(true));
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.resolve_media_prompt(None);
                }
                _ => {}
            },
            Mode::SshAuth => {}
        }
        false
    }

    fn kitty_enabled(&self) -> bool {
        !is_basic_terminal()
            && (self.render_mode == RenderMode::Kitty
                || (self.render_mode == RenderMode::Auto && self.kitty_supported))
    }

    /// Whether an image is drawn in `rect`: large enough, and not under the autocomplete popup.
    fn kitty_rect_shown(&self, rect: Rect) -> bool {
        rect.width >= 6
            && rect.height >= 3
            && !self.hits.ac_popup.map_or(false, |ac| rects_overlap(ac, rect))
    }

    /// A fullscreen plot gives way to the autocomplete popup.
    fn kitty_plots_suppressed(&self) -> bool {
        matches!(self.mode, Mode::Fullscreen(_)) && self.hits.ac_popup.is_some()
    }

    /// The rects of the images of this frame, in the order the main loop numbers them.
    fn kitty_slot_rects(&self) -> Vec<Rect> {
        let plots = !self.kitty_plots_suppressed();
        let plots = self.kitty_plots.iter().map(|kp| kp.rect).filter(|_| plots);
        let media = self.kitty_media.iter().map(|(rect, _)| *rect);
        let thumbs = self.kitty_media_thumbs.iter().map(|(rect, _)| *rect);
        plots.chain(media).chain(thumbs).filter(|rect| self.kitty_rect_shown(*rect)).collect()
    }

    fn use_kitty(&self) -> bool {
        !self.theme.no_color
            && !is_basic_terminal()
            && !self.help_open
            && !matches!(
                self.mode,
                Mode::SshAuth
                    | Mode::MediaPrompt
                    | Mode::ErrorModal { .. }
                    | Mode::ConfigTable { .. }
                    | Mode::RunDetail { .. }
                    | Mode::ThemePicker { .. }
                    | Mode::Info { .. }
                    | Mode::SshDirs { .. }
                    | Mode::Diff { .. }
                    | Mode::Media
            )
            && !self.selected.is_empty()
            && match self.render_mode {
                RenderMode::Auto => self.kitty_supported,
                RenderMode::Kitty => true,
                RenderMode::Braille | RenderMode::HalfBlock => false,
            }
    }

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        self.last_cols = area.width;
        self.hits = Hitboxes::default();
        self.kitty_plots.clear();
        self.kitty_media = None;
        self.kitty_media_thumbs.clear();

        // Fill root canvas background cleanly
        f.render_widget(
            Block::default().style(Style::default().bg(self.theme.canvas_bg)),
            area,
        );

        // Guard against tiny terminals (e.g. zoomed way in) to avoid layout underflow or 0x0 Kitty placements.
        if is_terminal_too_small(area.width, area.height) {
            let mut lines = vec![Line::from(Span::styled(
                "Terminal too small",
                Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
            ))
            .alignment(Alignment::Center)];
            if area.height >= 3 {
                lines.push(
                    Line::from(Span::styled(
                        format!("{}x{} (min 24x8)", area.width, area.height),
                        Style::default().fg(self.theme.muted),
                    ))
                    .alignment(Alignment::Center),
                );
            }
            let top = area.height.saturating_sub(lines.len() as u16) / 2;
            let msg_rect = Rect {
                x: area.x,
                y: area.y.saturating_add(top),
                width: area.width,
                height: (lines.len() as u16).min(area.height.saturating_sub(top)),
            };
            f.render_widget(Paragraph::new(lines), msg_rect);
            return;
        }

        let chunks = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // 0: header
                Constraint::Length(1), // 1: top header padding
                Constraint::Min(6),    // 2: main body
                Constraint::Length(1), // 3: live animated spinner status line
                Constraint::Length(3), // 4: rounded command prompt box
            ])
            .split(area);

        self.draw_header(f, chunks[0]);

        let body_area = Rect {
            x: chunks[2].x + 1,
            y: chunks[2].y,
            width: chunks[2].width.saturating_sub(2),
            height: chunks[2].height,
        };
        if self.help_open {
            let underlay = match self.mode {
                Mode::Home => Mode::Home,
                Mode::Fullscreen(i) => Mode::Fullscreen(i),
                Mode::ConfigTable { row, col_scroll, diff_only } => Mode::ConfigTable { row, col_scroll, diff_only },
                Mode::RunDetail { ref run_dir, scroll, from_table } => {
                    Mode::RunDetail { run_dir: run_dir.clone(), scroll, from_table }
                }
                Mode::Media => Mode::Media,
                _ if self.runs.is_empty() => Mode::Home,
                _ => Mode::Workspace,
            };
            self.draw_backdrop_underlay(f, body_area, underlay);
            self.draw_help(f, body_area);
        } else {
            match self.mode.clone() {
                Mode::Home => self.draw_home(f, body_area),
                Mode::Workspace => self.draw_workspace(f, body_area),
                Mode::Fullscreen(idx) => self.draw_fullscreen(f, body_area, idx),
                Mode::ConfigTable { row, col_scroll, diff_only } => {
                    self.draw_config_table(f, body_area, row, col_scroll, diff_only);
                }
                Mode::RunDetail { run_dir, scroll, from_table } => {
                    self.draw_run_detail(f, body_area, &run_dir, scroll, from_table);
                }
                Mode::Diff { scroll } => self.draw_diff(f, body_area, scroll),
                Mode::Media => self.draw_media(f, body_area),
                Mode::ThemePicker { themes, idx, .. } => {
                    let underlay = self.theme_prev_mode.clone().unwrap_or_else(|| {
                        if self.runs.is_empty() { Mode::Home } else { Mode::Workspace }
                    });
                    self.draw_backdrop_underlay(f, body_area, underlay);
                    self.draw_theme_picker(f, body_area, &themes, idx);
                }
                Mode::Info { title, lines } => self.draw_info(f, body_area, &title, &lines),
                Mode::SshDirs { spec, dirs, idx, query } => {
                    let underlay = if self.runs.is_empty() { Mode::Home } else { Mode::Workspace };
                    self.draw_backdrop_underlay(f, body_area, underlay);
                    self.draw_ssh_dirs(f, body_area, &spec, &dirs, idx, &query);
                }
                Mode::ErrorModal { scroll } => {
                    let underlay = if self.runs.is_empty() { Mode::Home } else { Mode::Workspace };
                    self.draw_backdrop_underlay(f, body_area, underlay);
                    self.draw_error_modal(f, body_area, scroll);
                }
                Mode::MediaPrompt => {
                    let underlay = self
                        .media_prompt
                        .as_ref()
                        .map(|p| p.prev_mode.clone())
                        .unwrap_or_else(|| if self.runs.is_empty() { Mode::Home } else { Mode::Workspace });
                    self.draw_backdrop_underlay(f, body_area, underlay);
                    self.draw_media_prompt(f, body_area);
                }
                Mode::SshAuth => {
                    let underlay = self
                        .ssh_auth
                        .as_ref()
                        .map(|m| m.prev_mode.clone())
                        .unwrap_or_else(|| if self.runs.is_empty() { Mode::Home } else { Mode::Workspace });
                    self.draw_backdrop_underlay(f, body_area, underlay);
                    self.draw_ssh_auth(f, body_area);
                }
            }
        }

        let status_area = Rect {
            x: chunks[3].x + 1,
            y: chunks[3].y,
            width: chunks[3].width.saturating_sub(2),
            height: 1,
        };
        self.draw_footer(f, status_area);

        let input_area = Rect {
            x: chunks[4].x + 1,
            y: chunks[4].y,
            width: chunks[4].width.saturating_sub(2),
            height: chunks[4].height,
        };
        self.draw_input_bar(f, input_area);

        // Floating borderless toast pill overlaid at bottom-right (matches cli.gif)
        if let Some((ref msg, is_err, _)) = self.toast {
            let tw = (msg.chars().count() as u16 + 4).min(body_area.width.saturating_sub(2));
            if tw >= 6 && status_area.y >= 1 {
                let toast_rect = Rect {
                    x: input_area.x + input_area.width.saturating_sub(tw),
                    y: status_area.y.saturating_sub(1),
                    width: tw,
                    height: 1,
                };
                let color = if is_err { self.theme.red } else { self.theme.green };
                f.render_widget(Clear, toast_rect);
                let pill = Paragraph::new(Line::from(Span::styled(
                    format!("  {msg}  "),
                    Style::default().fg(color).bg(self.theme.surface_focus_bg).add_modifier(Modifier::BOLD),
                )));
                f.render_widget(pill, toast_rect);
            }
        }

        if self.cmd_mode {
            let sugs = self.current_suggestions();
            if !sugs.is_empty() {
                if self.ac_idx >= sugs.len() {
                    self.ac_idx = sugs.len() - 1;
                }
                let max_vis = (chunks[2].height.saturating_sub(2) as usize).clamp(3, 10);
                let vis = sugs.len().min(max_vis);
                self.ac_scroll = clamp_scroll(self.ac_idx, self.ac_scroll, sugs.len(), vis);
                let pop_h = (vis as u16) + 2;
                let pop_w = input_area.width.min(68);
                let pop_rect = Rect {
                    x: input_area.x,
                    y: input_area.y.saturating_sub(pop_h + 1),
                    width: pop_w,
                    height: pop_h,
                };
                self.hits.ac_popup = Some(pop_rect);
                f.render_widget(Clear, pop_rect);
                let items: Vec<ListItem> = sugs
                    .iter()
                    .enumerate()
                    .skip(self.ac_scroll)
                    .take(vis)
                    .map(|(i, s)| {
                        let sel = i == self.ac_idx;
                        let ptr = if sel { "▎ " } else { "  " };
                        let (matched, rest) = split_match_prefix(&s.text, &self.cmd_buf, 24);
                        let pad = 24usize.saturating_sub(matched.chars().count() + rest.chars().count());
                        let match_st = Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD);
                        let rest_st = if sel {
                            Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(self.theme.fg)
                        };
                        let item = ListItem::new(Line::from(vec![
                            Span::styled(ptr, Style::default().fg(self.theme.accent)),
                            Span::styled(matched, match_st),
                            Span::styled(rest, rest_st),
                            Span::raw(" ".repeat(pad)),
                            Span::styled(s.desc.clone(), Style::default().fg(self.theme.muted)),
                        ]));
                        if sel { item.style(Style::default().bg(self.theme.row_hi_bg)) } else { item }
                    })
                    .collect();
                let mut block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(self.theme.border))
                    .padding(Padding::new(1, 1, 0, 0))
                    .style(Style::default().bg(self.theme.surface_focus_bg));
                if sugs.len() > vis {
                    block = block.title(Span::styled(
                        format!(" {}/{}  ↑↓ scroll ", self.ac_idx + 1, sugs.len()),
                        Style::default().fg(self.theme.muted),
                    ));
                }
                let list = List::new(items).block(block);
                f.render_widget(list, pop_rect);
            }
        }
    }

    fn draw_header(&mut self, f: &mut Frame, area: Rect) {
        let snap = self.source.status();
        let src = if let Some(ref rp) = self.active_remote_pull {
            format!("{} {}", rp.provider, truncate(&rp.source.label(), 36))
        } else if snap.mode == "ssh" {
            format!("ssh: {}", truncate(&snap.ssh, 36))
        } else {
            format!("local: {}", truncate(&snap.dir, 36))
        };
        let mut left = vec![
            Span::raw(" "),
            Span::styled("tinytrack", Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" v{}", env!("CARGO_PKG_VERSION")), Style::default().fg(self.theme.muted)),
            Span::styled(format!("   {src}"), Style::default().fg(self.theme.muted)),
        ];
        if self.encrypted {
            left.push(Span::styled("   XChaCha20-Poly1305", Style::default().fg(self.theme.green)));
        }
        let cols = RLayout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(10), Constraint::Length(30)])
            .split(area);
        if let Some(ref expr) = self.active_filter {
            let prefix_w: usize = left.iter().map(|s| s.content.chars().count()).sum();
            let chip = format!("[filter: {} ×]", truncate(expr, 18));
            let chip_x = cols[0].x.saturating_add((prefix_w + 3) as u16);
            let chip_w = chip.chars().count() as u16;
            if chip_x.saturating_add(chip_w) <= cols[0].x.saturating_add(cols[0].width) {
                self.hits.buttons.push((
                    ActionBtn::ClearFilter,
                    Rect { x: chip_x, y: cols[0].y, width: chip_w, height: 1 },
                ));
            }
            let filter_col = if self.theme.no_color { Color::Reset } else { Color::Rgb(229, 165, 75) };
            left.push(Span::raw("   "));
            left.push(Span::styled(
                chip,
                Style::default()
                    .fg(filter_col)
                    .bg(self.theme.surface_focus_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if snap.last_error.is_some() {
            let prefix_w: usize = left.iter().map(|s| s.content.chars().count()).sum();
            let chip = "[sync error]";
            let chip_x = cols[0].x.saturating_add((prefix_w + 3) as u16);
            let chip_w = chip.chars().count() as u16;
            if chip_x.saturating_add(chip_w) <= cols[0].x.saturating_add(cols[0].width) {
                self.hits.buttons.push((
                    ActionBtn::ShowError,
                    Rect { x: chip_x, y: cols[0].y, width: chip_w, height: 1 },
                ));
            }
            left.push(Span::raw("   "));
            left.push(Span::styled(
                chip,
                Style::default()
                    .fg(Color::Rgb(255, 255, 255))
                    .bg(Color::Rgb(239, 68, 68))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let right = if self.updating {
            let sp = SPINNER[self.tick % SPINNER.len()];
            let pct = self.update_progress.lock().map(|p| p.0).unwrap_or(0);
            Some(Line::from(Span::styled(
                format!("{sp} Updating {pct:3}%  "),
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            )))
        } else if self.is_busy() {
            let media_dl = self
                .active_remote_pull
                .as_ref()
                .map_or(false, |p| p.media_downloading.load(Ordering::Relaxed));
            if let Some(ref lbl) = self.pulling_label {
                let sp = SPINNER[self.tick % SPINNER.len()];
                Some(Line::from(Span::styled(
                    format!("{sp} {lbl}  "),
                    Style::default().fg(self.theme.accent),
                )))
            } else if media_dl {
                let sp = SPINNER[self.tick % SPINNER.len()];
                Some(Line::from(Span::styled(
                    format!("{sp} Downloading media...  "),
                    Style::default().fg(self.theme.muted),
                )))
            } else {
                // Calm, subtle dim indicator only shown when a sync exceeds 800ms or user pressed refresh.
                Some(Line::from(Span::styled(
                    "↻ syncing  ",
                    Style::default().fg(self.theme.muted).add_modifier(Modifier::DIM),
                )))
            }
        } else if let Some(ref tag) = self.available_update {
            // Sleek clickable update badge in top-right header when app is open.
            let badge = format!(" ↑ {tag}  /update ");
            let badge_w = badge.chars().count() as u16;
            let bx = cols[1].x.saturating_add(cols[1].width.saturating_sub(badge_w.saturating_add(1)));
            self.hits.buttons.push((
                ActionBtn::RunUpdate,
                Rect { x: bx, y: cols[1].y, width: badge_w.min(cols[1].width), height: 1 },
            ));
            let accent = if self.theme.no_color { Color::Reset } else { self.theme.accent };
            Some(Line::from(vec![
                Span::styled(
                    badge,
                    Style::default()
                        .fg(accent)
                        .bg(self.theme.surface_focus_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
            ]))
        } else {
            None
        };
        f.render_widget(Paragraph::new(Line::from(left)), cols[0]);
        if let Some(r) = right {
            f.render_widget(Paragraph::new(r).alignment(Alignment::Right), cols[1]);
        }
    }

    fn draw_home(&mut self, f: &mut Frame, area: Rect) {
        let items = self.home_items();
        let card_h = (items.len() as u16 + 4).min(area.height.saturating_sub(9)).max(7);
        let total_h = 5 + 1 + 1 + 1 + card_h;
        let top_pad = area.height.saturating_sub(total_h) / 2;

        let vchunks = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_pad),
                Constraint::Length(5),      // exact 5-row bitmap tinytrack
                Constraint::Length(1),      // gap
                Constraint::Length(1),      // subtitle
                Constraint::Length(1),      // gap
                Constraint::Length(card_h), // centered Quick Start / Recent Projects card
                Constraint::Min(0),
            ])
            .split(area);

        let wave_pos = self.logo_anim_start.and_then(|t0| {
            let elapsed = t0.elapsed().as_secs_f32();
            if elapsed < 1.1 {
                Some(-6.0 + (elapsed / 1.1) * 74.0)
            } else {
                None
            }
        });
        let logo_lines: Vec<Line> = BITMAP_LOGO
            .iter()
            .enumerate()
            .map(|(y, row)| {
                if let Some(wp) = wave_pos {
                    let spans: Vec<Span> = row
                        .chars()
                        .enumerate()
                        .map(|(x, ch)| {
                            let col = if ch == ' ' {
                                self.theme.fg
                            } else {
                                let d = (x as f32 + y as f32 * 2.0) - wp;
                                if d.abs() < 3.5 {
                                    self.theme.accent
                                } else if d > -7.5 && d <= -3.5 {
                                    self.theme.series(1)
                                } else {
                                    self.theme.fg
                                }
                            };
                            Span::styled(ch.to_string(), Style::default().fg(col).add_modifier(Modifier::BOLD))
                        })
                        .collect();
                    Line::from(spans).alignment(Alignment::Center)
                } else {
                    Line::from(Span::styled(
                        *row,
                        Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
                    ))
                    .alignment(Alignment::Center)
                }
            })
            .collect();
        f.render_widget(Paragraph::new(logo_lines), vchunks[1]);

        if let Some(ref tag) = self.available_update {
            let accent = if self.theme.no_color { Color::Reset } else { self.theme.accent };
            let pill = format!(" ↑ Update available: {tag} — press Enter to update & restart ");
            let pw = (pill.chars().count() as u16).min(area.width);
            let px = area.x + area.width.saturating_sub(pw) / 2;
            self.hits.buttons.push((
                ActionBtn::RunUpdate,
                Rect { x: px, y: vchunks[3].y, width: pw, height: 1 },
            ));
            f.render_widget(
                Paragraph::new(
                    Line::from(Span::styled(
                        pill,
                        Style::default()
                            .fg(accent)
                            .bg(self.theme.surface_focus_bg)
                            .add_modifier(Modifier::BOLD),
                    ))
                    .alignment(Alignment::Center),
                ),
                vchunks[3],
            );
        } else {
            f.render_widget(
                Paragraph::new(
                    Line::from(Span::styled(
                        format!("minimal experiment tracker for ML runs  v{}", env!("CARGO_PKG_VERSION")),
                        Style::default().fg(self.theme.muted),
                    ))
                    .alignment(Alignment::Center),
                ),
                vchunks[3],
            );
        }

        let box_w = area.width.min(68);
        let box_x = area.x + area.width.saturating_sub(box_w) / 2;
        let card_rect = Rect { x: box_x, y: vchunks[5].y, width: box_w, height: card_h };
        let title = if self.config.recent_sources.is_empty() {
            " Quick start "
        } else {
            " Recent & quick start "
        };
        let block = Block::default()
            .title(Span::styled(title, Style::default().fg(self.theme.muted)))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(self.theme.border))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_bg));
        let inner = block.inner(card_rect);
        self.hits.recent_list = Some(inner);
        f.render_widget(block, card_rect);

        let list_items: Vec<ListItem> = items
            .iter()
            .enumerate()
            .map(|(i, (cmd, desc, act))| {
                let active = i == self.recent_cursor;
                let ptr = if active { "▎ " } else { "  " };
                let cmd_st = if active {
                    Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.theme.accent)
                };
                let mut spans = vec![Span::styled(ptr, Style::default().fg(self.theme.accent))];
                if let HomeAction::OpenRecent(src) = act {
                    let (tag, name) = match src.kind.as_deref() {
                        Some("wandb") => ("[wandb]", src.dir.as_str()),
                        Some("swanlab") => ("[swanlab]", src.dir.as_str()),
                        Some("tensorboard") => ("[tb]", src.dir.as_str()),
                        _ => match src.ssh.as_deref().map(str::trim) {
                            Some(s) if !s.is_empty() => ("[ssh]", s),
                            _ => ("[local]", src.dir.as_str()),
                        },
                    };
                    spans.push(Span::styled(
                        format!("{tag:<10}"),
                        Style::default().fg(self.theme.muted).add_modifier(Modifier::DIM),
                    ));
                    spans.push(Span::styled(format!("{:<20}", truncate(name, 19)), cmd_st));
                } else {
                    spans.push(Span::styled(format!("{:<30}", truncate(cmd, 29)), cmd_st));
                }
                spans.push(Span::styled(*desc, Style::default().fg(self.theme.muted)));
                let item = ListItem::new(Line::from(spans));
                if active { item.style(Style::default().bg(self.theme.row_hi_bg)) } else { item }
            })
            .collect();
        f.render_widget(
            List::new(list_items).style(Style::default().bg(self.theme.surface_bg)),
            inner,
        );
    }

    fn draw_workspace(&mut self, f: &mut Frame, area: Rect) {
        let spec = LayoutSpec::compute(area.width);
        if spec.sidebar_w == 0 {
            match self.focus {
                Focus::Sidebar => self.draw_sidebar(f, area),
                Focus::Grid => self.draw_plot_grid(f, area, 1),
            }
            return;
        }
        let cols = RLayout::default()
            .direction(Direction::Horizontal)
            .spacing(1)
            .constraints([Constraint::Length(spec.sidebar_w), Constraint::Min(20)])
            .split(area);
        self.draw_sidebar(f, cols[0]);
        self.draw_plot_grid(f, cols[1], spec.grid_cols);
    }

    fn draw_search_bar(&mut self, f: &mut Frame, area: Rect) {
        self.hits.search_bar = Some(area);
        let bg = if self.search_mode { self.theme.row_hi_bg } else { self.theme.surface_focus_bg };
        let has_q = !self.search_query.is_empty();
        let mut spans = Vec::new();
        if self.search_mode || has_q {
            spans.push(Span::styled("search: ", Style::default().fg(self.theme.muted).bg(bg)));
            let max_q = area.width.saturating_sub(if has_q { 11 } else { 9 }) as usize;
            let disp_q = truncate(&self.search_query, max_q);
            spans.push(Span::styled(disp_q.clone(), Style::default().fg(self.theme.fg).bg(bg)));
            if has_q && area.width >= 12 {
                let clear_x = area.x + area.width.saturating_sub(2);
                self.hits.search_clear = Some(Rect { x: clear_x, y: area.y, width: 2, height: 1 });
                let used = 8 + disp_q.chars().count();
                let pad = (area.width as usize).saturating_sub(used + 2);
                spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
                spans.push(Span::styled("× ", Style::default().fg(self.theme.muted).bg(bg)));
            }
            if self.search_mode {
                let cx = (area.x + 8 + disp_q.chars().count() as u16)
                    .min(area.x + area.width.saturating_sub(2));
                f.set_cursor_position(Position::new(cx, area.y));
            }
        } else {
            spans.push(Span::styled("search... (f)", Style::default().fg(self.theme.muted).bg(bg)));
        }
        f.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(bg)), area);
    }

    fn draw_sidebar(&mut self, f: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Sidebar;
        let t_style = if focused {
            Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.theme.muted)
        };
        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .spacing(1)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area);

        let list_h = parts[0].height.saturating_sub(2) as usize;
        self.runs_visible = list_h.max(1);
        self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, self.runs.len(), list_h);
        let count_lbl = if self.runs.len() > list_h && list_h > 0 {
            format!("{}/{}", (self.run_cursor + 1).min(self.runs.len()), self.runs.len())
        } else {
            format!("{}", self.runs.len())
        };
        let title = if self.focused_run.is_some() {
            format!("  Runs ({count_lbl})  focused  ")
        } else {
            format!("  Runs ({count_lbl})  ")
        };

        let runs_border = if focused { self.focus_border_color() } else { self.theme.border };
        let runs_border_type = if focused { BorderType::Thick } else { BorderType::Rounded };
        let runs_bg = self.theme.surface_bg;
        let all_lbl = format!("[{}] all", self.keys.select_all);
        let none_lbl = format!("[{}] none", self.keys.select_none);
        let all_st = if self.is_flashing(ActionBtn::SelectAll) {
            Style::default().fg(self.theme.canvas_bg).bg(self.theme.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.theme.muted)
        };
        let none_st = if self.is_flashing(ActionBtn::SelectNone) {
            Style::default().fg(self.theme.canvas_bg).bg(self.theme.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.theme.muted)
        };
        let runs_block = Block::default()
            .title(Span::styled(title, t_style))
            .title_bottom(
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(all_lbl.clone(), all_st),
                    Span::raw(" "),
                    Span::styled(none_lbl.clone(), none_st),
                    Span::raw(" "),
                ])
                .right_aligned(),
            )
            .borders(Borders::ALL)
            .border_type(runs_border_type)
            .border_style(Style::default().fg(runs_border))
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(runs_bg));
        let runs_inner = runs_block.inner(parts[0]);
        if parts[0].width >= 20 && parts[0].height >= 3 {
            let by = parts[0].y + parts[0].height - 1;
            let right_edge = parts[0].x + parts[0].width.saturating_sub(2);
            let none_w = none_lbl.len() as u16;
            let all_w = all_lbl.len() as u16;
            let none_x = right_edge.saturating_sub(none_w);
            let all_x = none_x.saturating_sub(all_w + 1);
            self.hits.buttons.push((ActionBtn::SelectAll, Rect { x: all_x, y: by, width: all_w, height: 1 }));
            self.hits.buttons.push((ActionBtn::SelectNone, Rect { x: none_x, y: by, width: none_w, height: 1 }));
        }
        f.render_widget(runs_block, parts[0]);

        let (search_rect, list_rect) = if runs_inner.height >= 3 {
            let sp = RLayout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(runs_inner);
            (Some(sp[0]), sp[1])
        } else {
            (None, runs_inner)
        };
        if let Some(sr) = search_rect {
            self.draw_search_bar(f, sr);
        }

        let order = self.ordered_run_indices();
        let list_h = list_rect.height as usize;
        self.runs_visible = list_h.max(1);
        self.run_scroll = clamp_scroll(self.run_cursor, self.run_scroll, order.len(), list_h);
        let offset = self.run_scroll;
        self.hits.runs_list = Some(list_rect);
        self.hits.runs_offset = offset;

        let name_w = list_rect.width.saturating_sub(12) as usize;
        let has_filter = self.active_filter.is_some();
        let hi_col = self.focus_border_color();
        let items: Vec<ListItem> = order
            .iter()
            .enumerate()
            .skip(offset)
            .take(list_h.max(1))
            .filter_map(|(disp_i, &orig_i)| self.runs.get(orig_i).map(|r| (disp_i, orig_i, r)))
            .map(|(disp_i, _orig_i, r)| {
                let active = disp_i == self.run_cursor && focused;
                let ptr = if active { "▎ " } else { "  " };
                let is_sel = self.selected.contains(&r.run_dir);
                let is_foc = self.focused_run.as_deref() == Some(&r.run_dir);
                let dimmed = has_filter && !is_sel;
                let run_col = if dimmed { self.theme.muted } else { self.theme.series(self.run_color_idx(&r.run_dir)) };
                let (st_icon, st_col) = self.theme.status_badge(&r.status);
                let st_col = if dimmed { self.theme.muted } else { st_col };
                let name_st = if dimmed {
                    Style::default().fg(self.theme.muted)
                } else if active {
                    Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.theme.fg)
                };
                let (chk_sym, chk_col) = if is_foc {
                    ("★", hi_col)
                } else if is_sel {
                    ("■", hi_col)
                } else {
                    (" ", self.theme.muted)
                };
                let item = ListItem::new(Line::from(vec![
                    Span::styled(ptr, Style::default().fg(hi_col)),
                    Span::styled("[", Style::default().fg(self.theme.muted)),
                    Span::styled(chk_sym, Style::default().fg(chk_col)),
                    Span::styled("]", Style::default().fg(self.theme.muted)),
                    Span::raw(" "),
                    Span::styled("● ", Style::default().fg(run_col)),
                    Span::styled(format!("{:<w$}", truncate(&r.id, name_w), w = name_w), name_st),
                    Span::styled(format!(" {st_icon}a{}", r.attempts.max(1)), Style::default().fg(st_col)),
                ]));
                if active { item.style(Style::default().bg(self.theme.row_hi_bg)) } else { item }
            })
            .collect();
        f.render_widget(List::new(items).style(Style::default().bg(runs_bg)), list_rect);

        let cur_run = self.run_at_display_row(self.run_cursor).cloned();
        let cfg_title = cur_run
            .as_ref()
            .map(|r| format!("  Config  {}  ", truncate(&r.id, 14)))
            .unwrap_or_else(|| "  Config & summary  ".to_string());
        let cfg_block = Block::default()
            .title(Span::styled(cfg_title, Style::default().fg(self.theme.muted)))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(self.theme.border))
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(self.theme.surface_bg));
        let cfg_inner = cfg_block.inner(parts[1]);
        f.render_widget(cfg_block, parts[1]);

        let mut cfg_lines = Vec::new();
        if let Some(r) = cur_run.as_ref() {
            cfg_lines.push(Line::from(vec![
                Span::styled("proj ", Style::default().fg(self.theme.muted)),
                Span::styled(format!("{} (a{})", r.project, r.attempts.max(1)), Style::default().fg(self.theme.fg)),
            ]));
            let mut kv = BTreeMap::new();
            flatten_json(&r.config, "", &mut kv);
            flatten_json(&r.summary, "", &mut kv);
            for (k, v) in kv.iter().take(cfg_inner.height.saturating_sub(1) as usize) {
                cfg_lines.push(Line::from(vec![
                    Span::styled(format!("{}: ", truncate(k, 11)), Style::default().fg(self.theme.muted)),
                    Span::styled(truncate(v, cfg_inner.width.saturating_sub(13) as usize), Style::default().fg(self.theme.fg)),
                ]));
            }
        }
        f.render_widget(Paragraph::new(cfg_lines).style(Style::default().bg(self.theme.surface_bg)), cfg_inner);
    }

    fn draw_empty_selection_wave(&mut self, f: &mut Frame, area: Rect) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(self.theme.border))
            .style(Style::default().bg(self.theme.surface_bg));
        let inner = block.inner(area);
        f.render_widget(block, area);

        // Theme-tuned low-contrast watermark color for the 5x7 bitmap tinytrack logo
        let watermark_col = if self.theme.no_color {
            Color::Reset
        } else {
            let (r, g, b) = self.theme.surface_rgb;
            let lum = (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64) / 255.0;
            if lum > 0.5 {
                Color::Rgb(r.saturating_sub(28), g.saturating_sub(28), b.saturating_sub(32))
            } else {
                Color::Rgb(r.saturating_add(22), g.saturating_add(22), b.saturating_add(26))
            }
        };

        let mut lines: Vec<Line> = BITMAP_LOGO
            .iter()
            .map(|row| {
                Line::from(Span::styled(*row, Style::default().fg(watermark_col)))
                    .alignment(Alignment::Center)
            })
            .collect();
        lines.push(Line::default());

        let no_runs = self.runs.is_empty();
        let dots = match (self.tick / 5) % 4 {
            0 => "   ",
            1 => ".  ",
            2 => ".. ",
            _ => "...",
        };
        let headline = if no_runs {
            let snap = self.source.status();
            let src = if snap.mode == "ssh" {
                format!("ssh: {}", truncate(&snap.ssh, 32))
            } else {
                truncate(&snap.dir, 32)
            };
            format!("No runs found in {src}{dots}")
        } else {
            format!("No runs selected{dots}")
        };

        // Smooth wall-clock character-by-character shimmer wave gliding across the headline
        let chars: Vec<char> = headline.chars().collect();
        let span_len = (chars.len() + 14) as f32;
        let elapsed_ms = self.started_at.elapsed().as_millis() as f32;
        let glint = ((elapsed_ms / 45.0) % span_len) - 5.0;
        let shimmer_spans: Vec<Span> = chars
            .into_iter()
            .enumerate()
            .map(|(i, ch)| {
                let d = (i as f32 - glint).abs();
                let st = if d < 1.6 {
                    Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)
                } else if d < 3.4 {
                    Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.theme.muted)
                };
                Span::styled(ch.to_string(), st)
            })
            .collect();
        lines.push(Line::from(shimmer_spans).alignment(Alignment::Center));
        lines.push(Line::default());

        let sub_row_offset = lines.len() as u16;
        if no_runs {
            lines.push(
                Line::from(Span::styled(
                    "[r] refresh   [/dir] local   [/ssh] remote",
                    Style::default().fg(self.theme.muted),
                ))
                .alignment(Alignment::Center),
            );
        } else {
            let all_txt = " [a] select all ";
            let rest_txt = "  [Space] toggle run  [→] config table  [/] commands";
            let all_st = if self.is_flashing(ActionBtn::SelectAll) {
                Style::default()
                    .fg(self.theme.canvas_bg)
                    .bg(self.theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.fg).bg(self.theme.surface_focus_bg)
            };
            lines.push(
                Line::from(vec![
                    Span::styled(all_txt, all_st),
                    Span::styled(rest_txt, Style::default().fg(self.theme.muted)),
                ])
                .alignment(Alignment::Center),
            );
        }
        let top_pad = inner.height.saturating_sub(lines.len() as u16) / 2;
        if !no_runs {
            let all_w = " [a] select all ".chars().count() as u16;
            let total_w = all_w + "  [Space] toggle run  [→] config table  [/] commands".chars().count() as u16;
            let start_x = inner.x + inner.width.saturating_sub(total_w) / 2;
            let btn_y = inner.y + top_pad + sub_row_offset;
            if btn_y < inner.y + inner.height {
                self.hits.buttons.push((
                    ActionBtn::SelectAll,
                    Rect { x: start_x, y: btn_y, width: all_w, height: 1 },
                ));
            }
        }
        let box_rect = Rect {
            x: inner.x,
            y: inner.y + top_pad,
            width: inner.width,
            height: inner.height.saturating_sub(top_pad),
        };
        f.render_widget(Paragraph::new(lines).style(Style::default().bg(self.theme.surface_bg)), box_rect);
    }

    fn draw_plot_grid(&mut self, f: &mut Frame, area: Rect, grid_cols: usize) {
        self.hits.plot_grid = Some(area);
        if self.selected.is_empty() && self.focused_run.is_none() {
            self.draw_empty_selection_wave(f, area);
            return;
        }
        self.clamp_visible_plot_focus();
        let vis = self.visible_plot_indices();
        if self.plots.is_empty() || vis.is_empty() {
            let msg = if self.plots.is_empty() {
                "Waiting for metrics..."
            } else {
                "No metrics for selected runs"
            };
            let block = Block::default()
                .title(Span::styled("  Plots  ", Style::default().fg(self.theme.muted)))
                .borders(Borders::NONE)
                .padding(Padding::new(2, 2, 1, 1))
                .style(Style::default().bg(self.theme.surface_bg));
            f.render_widget(
                Paragraph::new(Span::styled(msg, Style::default().fg(self.theme.muted))).block(block),
                area,
            );
            return;
        }
        let gc = grid_cols.max(1);
        let rows = build_grid_rows_filtered(&self.plots, Some(&vis), &self.collapsed_sections, gc);
        let visible_card_rows = if area.height >= 26 { 2 } else { 1 };
        self.plot_visible_rows = visible_card_rows;
        let card_h: u16 = if visible_card_rows == 2 {
            (area.height.saturating_sub(3) / 2).max(9)
        } else {
            area.height.saturating_sub(2).max(8)
        };

        // Find the GridRow index containing the focused section header or plot_idx
        let focus_grid_row = if let Some(ref fsec) = self.focused_section {
            rows.iter()
                .position(|r| matches!(r, GridRow::Header { section, .. } if section == fsec))
                .unwrap_or(0)
        } else {
            rows.iter()
                .position(|r| matches!(r, GridRow::Plots(ids) if ids.contains(&self.plot_idx)))
                .unwrap_or(0)
        };
        // Ensure focused row (and its immediately preceding header if any) fits in viewport
        let mut start = self.plot_row_scroll.min(rows.len().saturating_sub(1));
        if focus_grid_row < start {
            start = if focus_grid_row > 0 && matches!(rows[focus_grid_row - 1], GridRow::Header { .. }) {
                focus_grid_row - 1
            } else {
                focus_grid_row
            };
        } else {
            // Advance start until focus_grid_row fits within area.height
            let row_height = |r: &GridRow| -> u16 {
                match r {
                    GridRow::Header { .. } => 1,
                    GridRow::Plots(_) => card_h + 1,
                }
            };
            loop {
                let needed: u16 = rows[start..=focus_grid_row].iter().map(row_height).sum();
                if needed <= area.height + 1 || start >= focus_grid_row {
                    break;
                }
                start += 1;
            }
        }
        self.plot_row_scroll = start;

        let mut y = area.y;
        let bottom = area.y.saturating_add(area.height);
        for row in &rows[start..] {
            if y >= bottom {
                break;
            }
            match row {
                GridRow::Header { section, count, folded } => {
                    let h_rect = Rect { x: area.x, y, width: area.width, height: 1 };
                    let is_hdr_focused = self.focus == Focus::Grid
                        && self.focused_section.as_deref() == Some(section.as_str());
                    let icon = if *folded { "+" } else { "−" };
                    let lbl = if is_hdr_focused {
                        format!("▎ {icon} {section} ({count}) ")
                    } else {
                        format!(" {icon} {section} ({count}) ")
                    };
                    let hint = if is_hdr_focused {
                        if *folded { " [Enter] unfold " } else { " [Enter] fold " }
                    } else if *folded {
                        " click / [z] unfold "
                    } else {
                        " click / [z] fold "
                    };
                    let lbl_w = lbl.chars().count();
                    let hint_w = hint.chars().count();
                    let avail = area.width as usize;
                    let row_bg = if is_hdr_focused { self.theme.row_hi_bg } else { self.theme.canvas_bg };
                    let lbl_st = if is_hdr_focused {
                        Style::default().fg(self.focus_border_color()).bg(row_bg).add_modifier(Modifier::BOLD)
                    } else if *folded {
                        Style::default().fg(self.theme.muted).bg(row_bg).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(self.theme.fg).bg(row_bg).add_modifier(Modifier::BOLD)
                    };
                    let hint_st = if is_hdr_focused {
                        Style::default().fg(self.theme.fg).bg(row_bg)
                    } else {
                        Style::default().fg(self.theme.muted).bg(row_bg)
                    };
                    let mut spans = vec![Span::styled(lbl, lbl_st)];
                    if avail > lbl_w + hint_w + 2 {
                        let rule_w = avail - lbl_w - hint_w;
                        spans.push(Span::styled("─".repeat(rule_w), Style::default().fg(self.theme.border).bg(row_bg)));
                        spans.push(Span::styled(hint, hint_st));
                    } else if avail > lbl_w {
                        spans.push(Span::styled("─".repeat(avail - lbl_w), Style::default().fg(self.theme.border).bg(row_bg)));
                    }
                    f.render_widget(
                        Paragraph::new(Line::from(spans)).style(Style::default().bg(row_bg)),
                        h_rect,
                    );
                    self.hits.section_headers.push((section.clone(), h_rect));
                    y = y.saturating_add(1);
                }
                GridRow::Plots(indices) => {
                    let rem = bottom.saturating_sub(y);
                    if rem < 6 {
                        break;
                    }
                    let h = card_h.min(rem);
                    let row_rect = Rect { x: area.x, y, width: area.width, height: h };
                    let col_constraints = vec![Constraint::Ratio(1, gc as u32); gc];
                    let col_rects = RLayout::default()
                        .direction(Direction::Horizontal)
                        .spacing(1)
                        .constraints(col_constraints)
                        .split(row_rect);
                    for (col, &idx) in indices.iter().enumerate() {
                        if let Some(pane) = self.plots.get(idx).cloned() {
                            let focused = self.focus == Focus::Grid
                                && self.focused_section.is_none()
                                && idx == self.plot_idx;
                            self.hits.plot_cards.push((idx, col_rects[col]));
                            self.draw_plot_card(f, col_rects[col], idx, &pane, focused);
                        }
                    }
                    y = y.saturating_add(h + 1);
                }
            }
        }
    }

    fn draw_media_card(&mut self, f: &mut Frame, area: Rect, pane: &PlotPane, focused: bool) {
        let card_bg = if focused { self.theme.surface_focus_bg } else { self.theme.surface_bg };
        let bdr = if self.delete_mode && focused {
            Color::Rgb(239, 68, 68)
        } else if focused {
            self.focus_border_color()
        } else {
            self.theme.border
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(if focused { BorderType::Thick } else { BorderType::Rounded })
            .border_style(Style::default().fg(bdr))
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(card_bg));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height < 2 || inner.width < 8 {
            return;
        }

        let active_runs: Vec<&RunInfo> = if !self.selected.is_empty() {
            self.runs.iter().filter(|r| self.selected.contains(&r.run_dir)).collect()
        } else {
            self.runs.iter().collect()
        };
        let mut latest: Option<(String, String, MediaItem)> = None;
        let mut count = 0usize;
        for r in active_runs {
            for m in &r.media {
                if m.metric == pane.y_metric {
                    count += 1;
                    let replace = match &latest {
                        None => true,
                        Some((_, _, cur)) => (m.step, m.wall_ms) >= (cur.step, cur.wall_ms),
                    };
                    if replace {
                        latest = Some((r.run_dir.clone(), r.id.clone(), m.clone()));
                    }
                }
            }
        }

        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(inner);

        let Some((run_dir, run_id, item)) = latest else {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    truncate(&pane.y_metric, parts[0].width as usize),
                    Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
                )))
                .style(Style::default().bg(card_bg)),
                parts[0],
            );
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "No media in selected runs",
                    Style::default().fg(self.theme.muted),
                )))
                .alignment(Alignment::Center)
                .style(Style::default().bg(card_bg)),
                parts[1],
            );
            return;
        };

        let is_video = item.mime.starts_with("video/") || item.mime == "image/gif";
        let kind_lbl = if is_video { "video" } else { "image" };
        let meta = format!("{kind_lbl}  step {} ({count})", item.step);
        let title_w = parts[0].width.saturating_sub(meta.chars().count() as u16 + 2) as usize;
        let hdr_cols = RLayout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(4), Constraint::Length(meta.chars().count() as u16 + 1)])
            .split(parts[0]);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate(&pane.y_metric, title_w.max(4)),
                Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
            )))
            .style(Style::default().bg(card_bg)),
            hdr_cols[0],
        );
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(meta, Style::default().fg(self.theme.accent))))
                .alignment(Alignment::Right)
                .style(Style::default().bg(card_bg)),
            hdr_cols[1],
        );

        let kitty_ok = !self.theme.no_color
            && !is_basic_terminal()
            && (self.kitty_supported || self.render_mode == RenderMode::Kitty);
        if kitty_ok && parts[1].height >= 3 && parts[1].width >= 6 {
            let key = (run_dir.clone(), item.rel_path.clone(), item.step);
            if let Some(frames) = self.media_thumbs.get(&key) {
                if !frames.is_empty() {
                    let frame = &frames[self.media_grid_frame % frames.len()];
                    self.kitty_media_thumbs.push((parts[1], frame.clone()));
                    return;
                }
            } else if item.mime.eq_ignore_ascii_case("image/png") {
                let bytes = self
                    .source
                    .store()
                    .lock()
                    .ok()
                    .and_then(|s| s.read_media(&run_dir, &item.rel_path).ok());
                if let Some(png) = bytes {
                    self.media_thumbs.insert(key, vec![png.clone()]);
                    self.kitty_media_thumbs.push((parts[1], png));
                    return;
                } else {
                    self.media_thumbs.insert(key, Vec::new());
                }
            } else if !self.media_thumb_loading.contains(&key) {
                self.media_thumb_loading.insert(key.clone());
                let store = self.source.store();
                let tx = self.media_thumb_tx.clone();
                let mime = item.mime.to_ascii_lowercase();
                let rel_path = item.rel_path.clone();
                let run_dir_bg = run_dir.clone();
                let step_bg = item.step;
                thread::spawn(move || {
                    let bytes = store
                        .lock()
                        .ok()
                        .and_then(|s| s.read_media(&run_dir_bg, &rel_path).ok());
                    let frames = match bytes {
                        Some(raw) => {
                            let ext = mime_to_ext(&mime);
                            let h = stable_hash_hex(&format!("thumb:{run_dir_bg}:{rel_path}:{step_bg}"));
                            let dir = env::temp_dir().join(format!("tt-thumb-{h}"));
                            let _ = fs::create_dir_all(&dir);
                            let src = dir.join(format!("src.{ext}"));
                            if fs::write(&src, &raw).is_ok() {
                                if mime.starts_with("video/") || mime == "image/gif" {
                                    let pat = dir.join("f_%04d.png");
                                    let ok = Command::new("ffmpeg")
                                        .args(["-v", "error", "-y", "-i"])
                                        .arg(&src)
                                        .args(["-vf", "fps=8,scale='min(480,iw)':-2", "-frames:v", "24"])
                                        .arg(&pat)
                                        .stdout(Stdio::null())
                                        .stderr(Stdio::null())
                                        .status()
                                        .map(|s| s.success())
                                        .unwrap_or(false);
                                    if ok {
                                        let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
                                            .ok()
                                            .into_iter()
                                            .flatten()
                                            .filter_map(|e| e.ok().map(|e| e.path()))
                                            .filter(|p| {
                                                p.file_name()
                                                    .and_then(|n| n.to_str())
                                                    .map_or(false, |n| n.starts_with("f_") && n.ends_with(".png"))
                                            })
                                            .collect();
                                        paths.sort();
                                        paths.into_iter().filter_map(|p| fs::read(p).ok()).collect()
                                    } else {
                                        Vec::new()
                                    }
                                } else {
                                    let dst = dir.join("out.png");
                                    let ok_sips = Command::new("sips")
                                        .args(["-s", "format", "png"])
                                        .arg(&src)
                                        .arg("--out")
                                        .arg(&dst)
                                        .stdout(Stdio::null())
                                        .stderr(Stdio::null())
                                        .status()
                                        .map(|s| s.success())
                                        .unwrap_or(false);
                                    let ok = ok_sips
                                        || Command::new("ffmpeg")
                                            .args(["-v", "error", "-y", "-i"])
                                            .arg(&src)
                                            .arg(&dst)
                                            .stdout(Stdio::null())
                                            .stderr(Stdio::null())
                                            .status()
                                            .map(|s| s.success())
                                            .unwrap_or(false);
                                    if ok {
                                        fs::read(&dst).map(|b| vec![b]).unwrap_or_default()
                                    } else {
                                        Vec::new()
                                    }
                                }
                            } else {
                                Vec::new()
                            }
                        }
                        None => Vec::new(),
                    };
                    let _ = tx.send((key, frames));
                });
            }
        }

        let mid_pad = parts[1].height.saturating_sub(3) / 2;
        let mut lines: Vec<Line> = (0..mid_pad).map(|_| Line::default()).collect();
        lines.push(Line::from(Span::styled(
            format!("[{kind_lbl}]  {}  ({})", truncate(&run_id, 20), item.mime),
            Style::default().fg(self.theme.fg),
        )));
        lines.push(Line::from(Span::styled(
            if is_video { "Enter / click to play in Media Viewer" } else { "Enter / click to open in Media Viewer" },
            Style::default().fg(self.theme.muted),
        )));
        f.render_widget(
            Paragraph::new(lines)
                .alignment(Alignment::Center)
                .style(Style::default().bg(card_bg)),
            parts[1],
        );
    }

    fn draw_plot_card(&mut self, f: &mut Frame, area: Rect, plot_idx: usize, pane: &PlotPane, focused: bool) {
        if pane.is_media {
            self.draw_media_card(f, area, pane, focused);
            return;
        }
        let series = self.collect_pane_series(pane, (area.width as usize) * 4);
        let latest = series.first().and_then(|(_, p)| p.last()).map(|p| fmt_num(p.1));
        let card_bg = if focused { self.theme.surface_focus_bg } else { self.theme.surface_bg };
        let card_rgb = if focused { self.theme.surface_focus_rgb } else { self.theme.surface_rgb };
        let border_col = if focused && self.delete_mode {
            Color::Rgb(239, 68, 68)
        } else if focused {
            self.focus_border_color()
        } else {
            self.theme.border
        };
        let border_type = if focused { BorderType::Thick } else { BorderType::Rounded };
        let t_style = if focused {
            Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.theme.muted)
        };
        let mut block = Block::default()
            .title(Span::styled(format!(" {} ", pane.display_title()), t_style))
            .borders(Borders::ALL)
            .border_type(border_type)
            .border_style(Style::default().fg(border_col))
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(card_bg));
        if focused {
            let right_lbl = match &latest {
                Some(v) => format!("  {v}  Enter ⤢  "),
                None => "  Enter ⤢  ".into(),
            };
            block = block.title_top(
                Line::from(Span::styled(right_lbl, Style::default().fg(self.theme.accent))).right_aligned(),
            );
        } else if let Some(ref val) = latest {
            block = block.title_top(
                Line::from(Span::styled(format!("  {val}  "), Style::default().fg(self.theme.muted)))
                    .right_aligned(),
            );
        }
        if series.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled("No points", Style::default().fg(self.theme.muted))).block(block),
                area,
            );
            return;
        }
        let mut bounds = series_bounds(&series);
        if let Some((lo, hi)) = pane.x_range { bounds.0 = lo; bounds.1 = hi; }
        if let Some((lo, hi)) = pane.y_range { bounds.2 = lo; bounds.3 = hi; }
        let (x_min, x_max, y_min, y_max) = bounds;
        if self.use_kitty() {
            let inner = block.inner(area);
            f.render_widget(block, area);
            self.draw_kitty_axes_and_record(f, inner, plot_idx, series, bounds, 9, false, None, card_bg, card_rgb);
            return;
        }
        let marker = self.render_mode.chart_marker();
        let datasets: Vec<Dataset> = series
            .iter()
            .map(|(name, pts)| {
                let cidx = self.run_color_idx(name);
                Dataset::default()
                    .name(truncate(name, 14))
                    .marker(marker)
                    .graph_type(GraphType::Line)
                    .style(Style::default().fg(self.theme.series(cidx)))
                    .data(pts)
            })
            .collect();
        let tick_st = Style::default().fg(self.theme.fg);
        let chart = Chart::new(datasets)
            .style(Style::default().bg(card_bg))
            .block(block)
            .x_axis(
                Axis::default()
                    .style(Style::default().fg(self.theme.muted))
                    .bounds([x_min, x_max])
                    .labels(vec![
                        Span::styled(fmt_tick(x_min), tick_st),
                        Span::styled(fmt_tick(x_max), tick_st),
                    ]),
            )
            .y_axis(
                Axis::default()
                    .style(Style::default().fg(self.theme.muted))
                    .bounds([y_min, y_max])
                    .labels(vec![
                        Span::styled(fmt_tick(y_min), tick_st),
                        Span::styled(fmt_tick((y_min + y_max) * 0.5), tick_st),
                        Span::styled(fmt_tick(y_max), tick_st),
                    ]),
            );
        f.render_widget(chart, area);
        let canvas_rect = Rect {
            x: area.x.saturating_add(9),
            y: area.y.saturating_add(1),
            width: area.width.saturating_sub(11),
            height: area.height.saturating_sub(3),
        };
        if canvas_rect.width >= 4 && canvas_rect.height >= 2 {
            self.hits.plot_canvases.push(PlotCanvasHit {
                plot_idx,
                rect: canvas_rect,
                x_bounds: (x_min, x_max),
                y_bounds: (y_min, y_max),
            });
            self.draw_drag_selection_overlay(f, plot_idx, canvas_rect);
        }
    }

    fn draw_drag_selection_overlay(&self, f: &mut Frame, plot_idx: usize, canvas_rect: Rect) {
        let Some(dz) = self.drag_zoom else {
            return;
        };
        if dz.hit.plot_idx != plot_idx || (dz.cur_x == dz.start_x && dz.cur_y == dz.start_y) {
            return;
        }
        let lx = dz.start_x.min(dz.cur_x).max(canvas_rect.x);
        let rx = dz.start_x.max(dz.cur_x).min(canvas_rect.x.saturating_add(canvas_rect.width.saturating_sub(1)));
        let ty = dz.start_y.min(dz.cur_y).max(canvas_rect.y);
        let by = dz.start_y.max(dz.cur_y).min(canvas_rect.y.saturating_add(canvas_rect.height.saturating_sub(1)));
        let buf = f.buffer_mut();
        for y in ty..=by {
            for x in lx..=rx {
                if x < buf.area.x + buf.area.width && y < buf.area.y + buf.area.height {
                    let cell = &mut buf[(x, y)];
                    let border = x == lx || x == rx || y == ty || y == by;
                    if border {
                        cell.set_fg(self.theme.accent);
                    }
                    cell.set_bg(self.theme.row_hi_bg);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_kitty_axes_and_record(
        &mut self,
        f: &mut Frame,
        inner: Rect,
        plot_idx: usize,
        series: Vec<(String, Vec<(f64, f64)>)>,
        bounds: (f64, f64, f64, f64),
        y_col_w: u16,
        show_mid_x: bool,
        x_axis_label: Option<&str>,
        card_bg: Color,
        bg_rgb: (u8, u8, u8),
    ) {
        let min_h = if x_axis_label.is_some() { 5 } else { 4 };
        if inner.width <= y_col_w + 6 || inner.height < min_h {
            return;
        }
        let vparts = if x_axis_label.is_some() {
            RLayout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(3), Constraint::Length(1), Constraint::Length(1)])
                .split(inner)
        } else {
            RLayout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(3), Constraint::Length(1)])
                .split(inner)
        };
        let top = RLayout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(y_col_w), Constraint::Min(6)])
            .split(vparts[0]);
        let bot = RLayout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(y_col_w), Constraint::Min(6)])
            .split(vparts[1]);

        let (x_min, x_max, y_min, y_max) = bounds;
        let tick_st = Style::default().fg(self.theme.fg);
        let h = top[0].height as usize;
        let mid_r = h / 2;
        let lbl_w = y_col_w.saturating_sub(1) as usize;
        let mut y_lines = Vec::with_capacity(h);
        for r in 0..h {
            let lbl = if r == 0 {
                fmt_tick(y_max)
            } else if r + 1 == h {
                fmt_tick(y_min)
            } else if r == mid_r && h >= 5 {
                fmt_tick((y_min + y_max) * 0.5)
            } else {
                String::new()
            };
            y_lines.push(Line::from(Span::styled(
                format!("{:>w$} ", truncate(&lbl, lbl_w), w = lbl_w),
                tick_st,
            )));
        }
        f.render_widget(
            Paragraph::new(y_lines).style(Style::default().bg(card_bg)),
            top[0],
        );

        let xw = bot[1].width as usize;
        let xl = fmt_tick(x_min);
        let xr = fmt_tick(x_max);
        let x_text = if show_mid_x && xw >= xl.len() + xr.len() + 12 {
            let xm = fmt_tick((x_min + x_max) * 0.5);
            let rem = xw.saturating_sub(xl.len() + xm.len() + xr.len());
            let left_g = rem / 2;
            let right_g = rem - left_g;
            format!("{xl}{}{xm}{}{xr}", " ".repeat(left_g), " ".repeat(right_g))
        } else {
            let gap = xw.saturating_sub(xl.len() + xr.len());
            format!("{xl}{}{xr}", " ".repeat(gap))
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(x_text, tick_st)))
                .style(Style::default().bg(card_bg)),
            bot[1],
        );

        if let Some(xlabel) = x_axis_label {
            let label_row = RLayout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(y_col_w), Constraint::Min(6)])
                .split(vparts[2]);
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(xlabel, Style::default().fg(self.theme.muted))))
                    .alignment(Alignment::Center)
                    .style(Style::default().bg(card_bg)),
                label_row[1],
            );
        }

        let canvas_rect = top[1];
        self.hits.plot_canvases.push(PlotCanvasHit {
            plot_idx,
            rect: canvas_rect,
            x_bounds: (x_min, x_max),
            y_bounds: (y_min, y_max),
        });
        let selection_norm = self.drag_zoom.and_then(|dz| {
            if dz.hit.plot_idx == plot_idx && (dz.cur_x != dz.start_x || dz.cur_y != dz.start_y) {
                let w = (canvas_rect.width.saturating_sub(1)).max(1) as f64;
                let h = (canvas_rect.height.saturating_sub(1)).max(1) as f64;
                let fx0 = dz.start_x.min(dz.cur_x).saturating_sub(canvas_rect.x) as f64 / w;
                let fx1 = dz.start_x.max(dz.cur_x).saturating_sub(canvas_rect.x) as f64 / w;
                let fy0 = dz.start_y.min(dz.cur_y).saturating_sub(canvas_rect.y) as f64 / h;
                let fy1 = dz.start_y.max(dz.cur_y).saturating_sub(canvas_rect.y) as f64 / h;
                Some((fx0, fy0, fx1, fy1))
            } else {
                None
            }
        });
        let color_indices: Vec<usize> = series.iter().map(|(id, _)| self.run_color_idx(id)).collect();
        self.kitty_plots.push(KittyPlot {
            rect: canvas_rect,
            series,
            color_indices,
            line_width_scale: self.line_width,
            bounds,
            bg_rgb,
            selection_norm,
        });
    }

    fn draw_fullscreen(&mut self, f: &mut Frame, area: Rect, idx: usize) {
        let Some(pane) = self.plots.get(idx).cloned() else {
            return;
        };
        let bg = self.theme.surface_bg;
        let f_col = self.focus_border_color();
        let outer = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(f_col))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(bg));
        let inner = outer.inner(area);
        f.render_widget(outer, area);

        let mut btns: Vec<(ActionBtn, String, bool)> = vec![
            (ActionBtn::Ema, format!(" [{}] EMA {:.2} ", self.keys.ema, self.ema), self.ema > 0.0),
            (ActionBtn::XAxis, format!(" [{}] X:{} ", self.keys.xaxis, pane.x_axis.label()), pane.x_axis != XAxis::Step),
            (ActionBtn::YAxis, format!(" [{}] Y-axis ", self.keys.yaxis), false),
            (ActionBtn::Rename, format!(" [{}] Rename ", self.keys.rename), false),
            (ActionBtn::Tsv, format!(" [{}] TSV ", self.keys.export_tsv), false),
            (ActionBtn::PngSvg, format!(" [{}] PNG ", self.keys.export_png), false),
            (ActionBtn::Copy, format!(" [{}] Copy ", self.keys.copy_png), false),
        ];
        if pane.x_range.is_some() || pane.y_range.is_some() || !pane.zoom_stack.is_empty() {
            btns.push((ActionBtn::ZoomOut, format!(" [{}] Zoom out ", self.keys.zoom_out), true));
        }
        btns.push((ActionBtn::Back, " [Esc] Back ".into(), false));
        let total_btn_w: u16 = btns
            .iter()
            .map(|(_, lbl, _)| lbl.chars().count() as u16 + 1)
            .sum::<u16>()
            .saturating_sub(1);
        let btn_rows: u16 = if inner.width > 0 && total_btn_w > inner.width { 2 } else { 1 };
        let extra_gap = u16::from(inner.height >= 15 + btn_rows);
        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),         // 0: metric stats + ema/X-axis header
                Constraint::Length(1),         // 1: top padding before plot canvas
                Constraint::Min(6),            // 2: chart + Y/X ticks + X-axis label
                Constraint::Length(1),         // 3: bottom padding before legend
                Constraint::Length(1),         // 4: legend
                Constraint::Length(extra_gap), // 5: breathing room before action pills
                Constraint::Length(btn_rows),  // 6: pill action buttons (1 or 2 rows)
            ])
            .split(inner);

        let series = self.collect_pane_series(&pane, (parts[2].width as usize) * 4);
        let mut header_left = vec![Span::styled(
            format!("{}  ", pane.display_title()),
            Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
        )];
        if let Some((_, pts)) = series.first() {
            let mn = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
            let mx = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
            let ls = pts.last().map(|p| p.1).unwrap_or(f64::NAN);
            header_left.push(Span::styled(format!("min {}  last ", fmt_num(mn)), Style::default().fg(self.theme.muted)));
            header_left.push(Span::styled(fmt_num(ls), Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)));
            header_left.push(Span::styled(format!("  max {}", fmt_num(mx)), Style::default().fg(self.theme.muted)));
        }
        let header_right = Span::styled(
            format!("ema={:.2}  X: {}", self.ema, pane.x_axis.label()),
            Style::default().fg(self.theme.muted),
        );
        let hcols = RLayout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(10), Constraint::Length(30)])
            .split(parts[0]);
        f.render_widget(Paragraph::new(Line::from(header_left)), hcols[0]);
        f.render_widget(Paragraph::new(Line::from(header_right)).alignment(Alignment::Right), hcols[1]);

        if series.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled("No finite points", Style::default().fg(self.theme.muted))),
                parts[2],
            );
        } else {
            let mut bounds = series_bounds(&series);
            if let Some((lo, hi)) = pane.x_range { bounds.0 = lo; bounds.1 = hi; }
            if let Some((lo, hi)) = pane.y_range { bounds.2 = lo; bounds.3 = hi; }
            let (x_min, x_max, y_min, y_max) = bounds;
            let mut leg_spans = vec![];
            for (i, (id, pts)) in series.iter().enumerate() {
                let cidx = self.run_color_idx(id);
                let ls = pts.last().map(|p| p.1).unwrap_or(f64::NAN);
                let glyph = LineStyle::for_index(cidx, self.theme.palette.len()).legend_glyph();
                leg_spans.push(Span::styled(format!("{glyph} "), Style::default().fg(self.theme.series(cidx))));
                leg_spans.push(Span::styled(format!("{} ", truncate(id, 14)), Style::default().fg(self.theme.fg)));
                leg_spans.push(Span::styled(
                    format!("{}   ", fmt_num(ls)),
                    Style::default().fg(if i == 0 { self.theme.accent } else { self.theme.muted }),
                ));
            }
            let plot_area = RLayout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(5)])
                .split(parts[2]);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("y: ", Style::default().fg(self.theme.muted)),
                    Span::styled(pane.y_metric.clone(), Style::default().fg(self.theme.fg)),
                ]))
                .style(Style::default().bg(bg)),
                plot_area[0],
            );
            if self.use_kitty() {
                self.draw_kitty_axes_and_record(
                    f,
                    plot_area[1],
                    idx,
                    series,
                    bounds,
                    10,
                    true,
                    Some(pane.x_axis.label()),
                    bg,
                    self.theme.surface_rgb,
                );
            } else {
                let chart_parts = RLayout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(4), Constraint::Length(1)])
                    .split(plot_area[1]);
                let marker = self.render_mode.chart_marker();
                let tick_st = Style::default().fg(self.theme.fg);
                let datasets: Vec<Dataset> = series
                    .iter()
                    .map(|(name, pts)| {
                        let cidx = self.run_color_idx(name);
                        Dataset::default()
                            .name(truncate(name, 16))
                            .marker(marker)
                            .graph_type(GraphType::Line)
                            .style(Style::default().fg(self.theme.series(cidx)))
                            .data(pts)
                    })
                    .collect();
                let chart = Chart::new(datasets)
                    .style(Style::default().bg(bg))
                    .x_axis(
                        Axis::default()
                            .style(Style::default().fg(self.theme.muted))
                            .bounds([x_min, x_max])
                            .labels(vec![
                                Span::styled(fmt_tick(x_min), tick_st),
                                Span::styled(fmt_tick((x_min + x_max) * 0.5), tick_st),
                                Span::styled(fmt_tick(x_max), tick_st),
                            ]),
                    )
                    .y_axis(
                        Axis::default()
                            .style(Style::default().fg(self.theme.muted))
                            .bounds([y_min, y_max])
                            .labels(vec![
                                Span::styled(format!("{:>9} ", fmt_tick(y_min)), tick_st),
                                Span::styled(format!("{:>9} ", fmt_tick((y_min + y_max) * 0.5)), tick_st),
                                Span::styled(format!("{:>9} ", fmt_tick(y_max)), tick_st),
                            ]),
                    );
                f.render_widget(chart, chart_parts[0]);
                let canvas_rect = Rect {
                    x: chart_parts[0].x.saturating_add(10),
                    y: chart_parts[0].y,
                    width: chart_parts[0].width.saturating_sub(11),
                    height: chart_parts[0].height.saturating_sub(2),
                };
                if canvas_rect.width >= 4 && canvas_rect.height >= 2 {
                    self.hits.plot_canvases.push(PlotCanvasHit {
                        plot_idx: idx,
                        rect: canvas_rect,
                        x_bounds: (x_min, x_max),
                        y_bounds: (y_min, y_max),
                    });
                    self.draw_drag_selection_overlay(f, idx, canvas_rect);
                }
                f.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        pane.x_axis.label(),
                        Style::default().fg(self.theme.muted),
                    )))
                    .alignment(Alignment::Center)
                    .style(Style::default().bg(bg)),
                    chart_parts[1],
                );
            }
            f.render_widget(Paragraph::new(Line::from(leg_spans)), parts[4]);
        }

        // Clickable pill action buttons rendered at exact recorded hitboxes
        for (act, lbl, active, rect) in layout_action_pills(parts[6], &btns) {
            self.hits.buttons.push((act, rect));
            let st = if self.is_flashing(act) {
                Style::default()
                    .fg(self.theme.canvas_bg)
                    .bg(self.theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else if active {
                Style::default()
                    .fg(self.theme.accent)
                    .bg(self.theme.surface_focus_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.fg).bg(self.theme.surface_focus_bg)
            };
            f.render_widget(Paragraph::new(Line::from(Span::styled(lbl, st))), rect);
        }
    }

    fn draw_config_table(&mut self, f: &mut Frame, area: Rect, row: usize, col_scroll: usize, diff_only: bool) {
        let (cfg_cols, sum_cols) = config_table_columns(&self.runs, diff_only);
        let all_cols: Vec<(String, bool)> = cfg_cols
            .into_iter()
            .map(|k| (k, false))
            .chain(sum_cols.into_iter().map(|k| (k, true)))
            .collect();

        let mode_lbl = if diff_only { "diff-only" } else { "all columns" };
        let f_col = self.focus_border_color();
        let title = format!("  Runs & Config Table ({mode_lbl})  ");
        let block = Block::default()
            .title(Span::styled(title, Style::default().fg(f_col).add_modifier(Modifier::BOLD)))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(f_col))
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(self.theme.surface_bg));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height < 5 || inner.width < 24 {
            return;
        }

        let btns: Vec<(ActionBtn, String, bool)> = vec![
            (ActionBtn::TableInspect, " [Enter] Inspect ".into(), false),
            (ActionBtn::TableToggle, " [Space] Toggle ".into(), false),
            (ActionBtn::TableDiff, format!(" [{}] Diff only ", self.keys.diff_only), diff_only),
            (ActionBtn::SelectAll, format!(" [{}] all ", self.keys.select_all), false),
            (ActionBtn::SelectNone, format!(" [{}] none ", self.keys.select_none), false),
            (ActionBtn::TablePlots, " [←] Back ".into(), false),
        ];
        let total_btn_w: u16 = btns
            .iter()
            .map(|(_, lbl, _)| lbl.chars().count() as u16 + 1)
            .sum::<u16>()
            .saturating_sub(1);
        let btn_rows: u16 = if total_btn_w > inner.width { 2 } else { 1 };
        let tparts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(3),
                Constraint::Length(1),
                Constraint::Length(btn_rows),
            ])
            .split(inner);
        self.draw_search_bar(f, tparts[0]);

        let fixed_w: usize = 39; // Run(22) + Status(13) + Att(4)
        let col_w: usize = 14;
        let dyn_avail = tparts[1].width.saturating_sub(fixed_w as u16) as usize;
        let visible_cols = (dyn_avail / col_w).max(1);
        let max_cscroll = all_cols.len().saturating_sub(visible_cols);
        let cscroll = col_scroll.min(max_cscroll);
        if let Mode::ConfigTable { row: r, diff_only: d, .. } = self.mode {
            self.mode = Mode::ConfigTable { row: r, col_scroll: cscroll, diff_only: d };
        }

        let shown_cols: &[(String, bool)] = if cscroll < all_cols.len() {
            &all_cols[cscroll..(cscroll + visible_cols).min(all_cols.len())]
        } else {
            &[]
        };

        let mut hdr_spans = vec![
            Span::styled(format!("{:<22}", "Run"), Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{:<13}", "Status"), Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{:<4}", "Att"), Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
        ];
        for (cname, is_sum) in shown_cols {
            let st = if *is_sum {
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)
            };
            hdr_spans.push(Span::styled(format!("{:<w$}", truncate(cname, col_w - 1), w = col_w), st));
        }
        let mut lines = vec![
            Line::from(hdr_spans),
            Line::from(Span::styled("─".repeat(tparts[1].width as usize), Style::default().fg(self.theme.border))),
        ];

        let body_h = tparts[1].height.saturating_sub(2) as usize;
        let order = self.ordered_run_indices();
        let has_filter = self.active_filter.is_some();
        let cur_row = row.min(order.len().saturating_sub(1));
        let rscroll = clamp_scroll(cur_row, self.run_scroll, order.len(), body_h);
        self.run_scroll = rscroll;
        self.hits.table_rows = Some(Rect {
            x: tparts[1].x,
            y: tparts[1].y.saturating_add(2),
            width: tparts[1].width,
            height: tparts[1].height.saturating_sub(2),
        });
        self.hits.table_offset = rscroll;

        for (disp_i, &orig_i) in order.iter().enumerate().skip(rscroll).take(body_h.max(1)) {
            let Some(r) = self.runs.get(orig_i) else { continue; };
            let active = disp_i == cur_row;
            let ptr = if active { "▎ " } else { "  " };
            let is_sel = self.selected.contains(&r.run_dir);
            let dimmed = has_filter && !is_sel;
            let run_col = if dimmed { self.theme.muted } else { self.theme.series(self.run_color_idx(&r.run_dir)) };
            let mut cm = BTreeMap::new();
            flatten_json(&r.config, "", &mut cm);
            let mut sm = BTreeMap::new();
            flatten_json(&r.summary, "", &mut sm);

            let row_bg = if active { self.theme.row_hi_bg } else { self.theme.surface_bg };
            let fg_st = if dimmed {
                Style::default().fg(self.theme.muted).bg(row_bg)
            } else if active {
                Style::default().fg(self.theme.fg).bg(row_bg).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.fg).bg(row_bg)
            };
            let (st_icon, st_col) = self.theme.status_badge(&r.status);
            let st_col = if dimmed { self.theme.muted } else { st_col };
            let st_label = format!("{st_icon} {}", truncate(&r.status, 10));
            let mut spans = vec![
                Span::styled(ptr, Style::default().fg(f_col).bg(row_bg)),
                Span::styled("[", Style::default().fg(self.theme.muted).bg(row_bg)),
                Span::styled(
                    if is_sel { "■" } else { " " },
                    Style::default().fg(if is_sel { f_col } else { self.theme.muted }).bg(row_bg),
                ),
                Span::styled("]", Style::default().fg(self.theme.muted).bg(row_bg)),
                Span::styled(" ● ", Style::default().fg(run_col).bg(row_bg)),
                Span::styled(format!("{:<14}", truncate(&r.id, 13)), fg_st),
                Span::styled(format!("{:<13}", st_label), Style::default().fg(st_col).bg(row_bg)),
                Span::styled(format!("a{:<3}", r.attempts.max(1)), Style::default().fg(self.theme.muted).bg(row_bg)),
            ];
            for (cname, is_sum) in shown_cols {
                let raw = if *is_sum { sm.get(cname) } else { cm.get(cname) };
                let val = raw.map(|s| s.as_str()).unwrap_or("-");
                spans.push(Span::styled(
                    format!("{:<w$}", truncate(val, col_w - 1), w = col_w),
                    if raw.is_some() { fg_st } else { Style::default().fg(self.theme.muted).bg(row_bg) },
                ));
            }
            if active {
                let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
                let rem = (tparts[1].width as usize).saturating_sub(used + 2);
                if rem > 0 {
                    spans.push(Span::styled(" ".repeat(rem), Style::default().bg(row_bg)));
                }
                spans.push(Span::styled("⤢ ", Style::default().fg(self.theme.muted).bg(row_bg)));
            }
            lines.push(Line::from(spans));
        }

        f.render_widget(Paragraph::new(lines).style(Style::default().bg(self.theme.surface_bg)), tparts[1]);

        for (act, lbl, active, rect) in layout_action_pills(tparts[3], &btns) {
            self.hits.buttons.push((act, rect));
            let st = if self.is_flashing(act) {
                Style::default()
                    .fg(self.theme.canvas_bg)
                    .bg(self.theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else if active {
                Style::default()
                    .fg(f_col)
                    .bg(self.theme.surface_focus_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.fg).bg(self.theme.surface_focus_bg)
            };
            f.render_widget(Paragraph::new(Line::from(Span::styled(lbl, st))), rect);
        }
    }

    fn draw_run_detail(&mut self, f: &mut Frame, area: Rect, run_dir: &str, scroll: usize, from_table: bool) {
        let Some(r) = self.runs.iter().find(|r| r.run_dir == run_dir).cloned() else {
            self.mode = Mode::Workspace;
            return;
        };
        let f_col = self.focus_border_color();
        let title = format!("  Run  {}/{}  ", r.project, r.id);
        let block = Block::default()
            .title(Span::styled(title, Style::default().fg(f_col).add_modifier(Modifier::BOLD)))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(f_col))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_bg));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height < 4 || inner.width < 20 {
            return;
        }

        let dparts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(1), Constraint::Length(1)])
            .split(inner);

        let (st_icon, st_col) = self.theme.status_badge(&r.status);
        let mut lines: Vec<Line> = vec![
            Line::from(vec![
                Span::styled(format!("{st_icon} {}  ", r.status), Style::default().fg(st_col).add_modifier(Modifier::BOLD)),
                Span::styled(format!("attempt a{}  ", r.attempts.max(1)), Style::default().fg(self.theme.fg)),
                Span::styled(format!("updated {}  ", fmt_age(r.updated_ms)), Style::default().fg(self.theme.muted)),
                Span::styled(
                    if r.tags.is_empty() { String::new() } else { format!("tags: {}", r.tags.join(", ")) },
                    Style::default().fg(self.theme.accent),
                ),
            ]),
            Line::default(),
            Line::from(Span::styled("Config", Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD))),
        ];
        let mut cfg = BTreeMap::new();
        flatten_json(&r.config, "", &mut cfg);
        if cfg.is_empty() {
            lines.push(Line::from(Span::styled("  (empty)", Style::default().fg(self.theme.muted))));
        } else {
            for (k, v) in cfg {
                lines.push(Line::from(vec![
                    Span::styled(format!("  {:<24} ", truncate(&k, 24)), Style::default().fg(self.theme.muted)),
                    Span::styled(v, Style::default().fg(self.theme.fg)),
                ]));
            }
        }

        let mut sum = BTreeMap::new();
        flatten_json(&r.summary, "", &mut sum);
        if !sum.is_empty() {
            lines.push(Line::default());
            lines.push(Line::from(Span::styled("Summary", Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD))));
            for (k, v) in sum {
                lines.push(Line::from(vec![
                    Span::styled(format!("  {:<24} ", truncate(&k, 24)), Style::default().fg(self.theme.muted)),
                    Span::styled(v, Style::default().fg(self.theme.fg)),
                ]));
            }
        }

        if !r.metrics.is_empty() {
            lines.push(Line::default());
            lines.push(Line::from(Span::styled("Metrics", Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD))));
            lines.push(Line::from(Span::styled(
                format!("  {:<22} {:>10} {:>10} {:>10}  {}", "Metric", "Min", "Last", "Max", "Trend"),
                Style::default().fg(self.theme.muted),
            )));
            let store_arc = self.source.store();
            if let Ok(store) = store_arc.lock() {
                for m in &r.metrics {
                    let pts = store
                        .query_series(std::slice::from_ref(&r.run_dir), m, 200, self.ema, self.show_preempted)
                        .remove(&r.run_dir)
                        .unwrap_or_default();
                    let vals: Vec<f64> = pts.iter().map(|p| p.value).filter(|v| v.is_finite()).collect();
                    if vals.is_empty() {
                        continue;
                    }
                    let mn = vals.iter().copied().fold(f64::INFINITY, f64::min);
                    let mx = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    let ls = *vals.last().unwrap_or(&f64::NAN);
                    let sp = sparkline(&vals, 16);
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {:<22} ", truncate(m, 22)), Style::default().fg(self.theme.fg)),
                        Span::styled(format!("{:>10} ", fmt_tick(mn)), Style::default().fg(self.theme.muted)),
                        Span::styled(format!("{:>10} ", fmt_tick(ls)), Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)),
                        Span::styled(format!("{:>10}  ", fmt_tick(mx)), Style::default().fg(self.theme.muted)),
                        Span::styled(sp, Style::default().fg(self.theme.accent)),
                    ]));
                }
            };
        }

        let view_h = dparts[0].height as usize;
        let max_scroll = lines.len().saturating_sub(view_h.max(1));
        let clamped = scroll.min(max_scroll);
        if clamped != scroll {
            self.mode = Mode::RunDetail { run_dir: r.run_dir, scroll: clamped, from_table };
        }
        f.render_widget(
            Paragraph::new(lines)
                .scroll((clamped as u16, 0))
                .style(Style::default().bg(self.theme.surface_bg)),
            dparts[0],
        );

        let btns = vec![(ActionBtn::Back, " [Esc] Back ".into(), false)];
        for (act, lbl, _, rect) in layout_action_pills(dparts[2], &btns) {
            self.hits.buttons.push((act, rect));
            let st = if self.is_flashing(act) {
                Style::default()
                    .fg(self.theme.canvas_bg)
                    .bg(self.theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.fg).bg(self.theme.surface_focus_bg)
            };
            f.render_widget(Paragraph::new(Line::from(Span::styled(lbl, st))), rect);
        }
    }

    fn draw_media(&mut self, f: &mut Frame, area: Rect) {
        self.ensure_media_loaded();
        let groups = self.media_groups();
        if groups.is_empty() {
            let block = Block::default()
                .title(Span::styled(
                    " Media Viewer  (Esc back) ",
                    Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(self.theme.border))
                .padding(Padding::new(2, 2, 1, 1))
                .style(Style::default().bg(self.theme.surface_bg));
            let msg = vec![
                Line::from(Span::styled(
                    "No logged images or videos found in the selected runs.",
                    Style::default().fg(self.theme.fg),
                )),
                Line::default(),
                Line::from(Span::styled(
                    "Log images with run.log_image(...) / wandb.Image or videos with run.log_video(...) / wandb.Video.",
                    Style::default().fg(self.theme.muted),
                )),
            ];
            f.render_widget(Paragraph::new(msg).block(block), area);
            return;
        }

        let left_w = ((area.width as usize * 32) / 100).max(24).min(42) as u16;
        let panes = RLayout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(left_w), Constraint::Min(30)])
            .split(area);

        let left_block = Block::default()
            .title(Span::styled(
                format!(" Media ({}) ", groups.len()),
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(self.theme.border_focus))
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(self.theme.surface_bg));
        let left_inner = left_block.inner(panes[0]);
        f.render_widget(left_block, panes[0]);
        self.hits.media_list = Some(left_inner);

        let vis_h = left_inner.height as usize;
        self.media.list_scroll = clamp_scroll(self.media.tag_idx, self.media.list_scroll, groups.len(), vis_h);
        let name_w = left_inner.width.saturating_sub(11) as usize;
        let list_items: Vec<ListItem> = groups
            .iter()
            .enumerate()
            .skip(self.media.list_scroll)
            .take(vis_h.max(1))
            .map(|(i, g)| {
                let sel = i == self.media.tag_idx;
                let ptr = if sel { "▎ " } else { "  " };
                let is_vid = g
                    .items
                    .first()
                    .map_or(false, |m| m.mime.starts_with("video/") || m.mime == "image/gif");
                let badge = if is_vid { "vid" } else { "img" };
                let label = format!("{} / {}", g.run_id, g.metric);
                let line = Line::from(vec![
                    Span::styled(ptr, Style::default().fg(self.theme.accent)),
                    Span::styled(
                        format!("{:<width$}", truncate(&label, name_w), width = name_w),
                        if sel {
                            Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(self.theme.fg)
                        },
                    ),
                    Span::styled(
                        format!(" {badge} {:>2}", g.items.len()),
                        Style::default().fg(self.theme.muted),
                    ),
                ]);
                let item = ListItem::new(line);
                if sel { item.style(Style::default().bg(self.theme.row_hi_bg)) } else { item }
            })
            .collect();
        f.render_widget(List::new(list_items).style(Style::default().bg(self.theme.surface_bg)), left_inner);

        let g = &groups[self.media.tag_idx.min(groups.len() - 1)];
        let item = &g.items[self.media.step_idx.min(g.items.len() - 1)];
        let is_video = item.mime.starts_with("video/") || item.mime == "image/gif";
        let right_block = Block::default()
            .title(Span::styled(
                format!(
                    " {} / {}   step {} ({}/{}) ",
                    g.run_id,
                    g.metric,
                    item.step,
                    self.media.step_idx + 1,
                    g.items.len()
                ),
                Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(self.theme.border))
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(self.theme.surface_focus_bg));
        let right_inner = right_block.inner(panes[1]);
        f.render_widget(right_block, panes[1]);

        let rparts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(4),
                Constraint::Length(2),
            ])
            .split(right_inner);

        let state_str = if is_video {
            if self.media.video_loading {
                format!("{} extracting frames...", SPINNER[self.tick % SPINNER.len()])
            } else if !self.media.video_frames.is_empty() {
                format!(
                    "{} frame {}/{}",
                    if self.media.playing { "▶ playing" } else { "⏸ paused" },
                    self.media.frame_idx + 1,
                    self.media.video_frames.len()
                )
            } else {
                "video".into()
            }
        } else {
            item.mime.clone()
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!("{}  ", item.rel_path), Style::default().fg(self.theme.muted)),
                Span::styled(state_str, Style::default().fg(self.theme.accent)),
            ]))
            .style(Style::default().bg(self.theme.surface_focus_bg)),
            rparts[0],
        );

        let png_bytes: Option<Vec<u8>> = if is_video {
            self.media.video_frames.get(self.media.frame_idx).cloned()
        } else {
            self.media.preview_png.clone()
        };
        let kitty_ok = !self.theme.no_color
            && !is_basic_terminal()
            && (self.kitty_supported || self.render_mode == RenderMode::Kitty);
        if kitty_ok {
            if let Some(png) = png_bytes {
                self.kitty_media = Some((rparts[1], png));
            } else {
                let note = self
                    .media
                    .preview_note
                    .as_deref()
                    .unwrap_or(if self.media.video_loading {
                        "Extracting video frames via ffmpeg..."
                    } else {
                        "Press [o] Open to view in native OS viewer or [s] Save."
                    });
                f.render_widget(
                    Paragraph::new(vec![
                        Line::default(),
                        Line::from(Span::styled(note, Style::default().fg(self.theme.muted))),
                    ])
                    .alignment(Alignment::Center)
                    .style(Style::default().bg(self.theme.surface_focus_bg)),
                    rparts[1],
                );
            }
        } else {
            let note = self
                .media
                .preview_note
                .as_deref()
                .unwrap_or("Terminal does not advertise Kitty graphics — press [o] Open to view or [s] Save.");
            f.render_widget(
                Paragraph::new(vec![
                    Line::default(),
                    Line::from(Span::styled(
                        format!("{}  ({})  step {}", g.metric, item.mime, item.step),
                        Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
                    )),
                    Line::default(),
                    Line::from(Span::styled(note, Style::default().fg(self.theme.muted))),
                ])
                .alignment(Alignment::Center)
                .style(Style::default().bg(self.theme.surface_focus_bg)),
                rparts[1],
            );
        }

        let mut pill_defs: Vec<(ActionBtn, String, bool)> = vec![
            (ActionBtn::MediaPrevStep, " [←] Prev ".into(), false),
            (ActionBtn::MediaNextStep, " [→] Next ".into(), false),
        ];
        if is_video {
            pill_defs.push((
                ActionBtn::MediaPlayPause,
                if self.media.playing { " [Space] Pause ".into() } else { " [Space] Play ".into() },
                self.media.playing,
            ));
        }
        pill_defs.push((ActionBtn::MediaOpen, " [o] Open ".into(), false));
        pill_defs.push((ActionBtn::MediaSave, " [s] Save ".into(), false));
        pill_defs.push((ActionBtn::Back, " [Esc] Back ".into(), false));

        let pills = layout_action_pills(rparts[2], &pill_defs);
        for (act, lbl, active, r) in pills {
            self.hits.buttons.push((act, r));
            let st = if active {
                Style::default()
                    .fg(self.theme.surface_focus_bg)
                    .bg(self.theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.fg).bg(self.theme.row_hi_bg)
            };
            f.render_widget(Paragraph::new(Line::from(Span::styled(lbl, st))), r);
        }
    }

    fn draw_diff(&self, f: &mut Frame, area: Rect, scroll: usize) {
        let runs = self.active_runs(4);
        let block = Block::default()
            .title(Span::styled("  Config & Metrics Diff (Esc back)  ", Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)))
            .borders(Borders::NONE)
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_bg));
        if runs.len() < 2 {
            f.render_widget(Paragraph::new(" Select at least 2 runs to compare.").block(block), area);
            return;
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
        let mut lines = Vec::new();
        let mut hdr = vec![Span::styled(format!("{:<22}", "Key"), Style::default().fg(self.theme.muted))];
        for r in &runs {
            let cidx = self.run_color_idx(&r.run_dir);
            hdr.push(Span::styled(format!(" {:<16}", truncate(&r.id, 16)), Style::default().fg(self.theme.series(cidx))));
        }
        lines.push(Line::from(hdr));
        for k in cfg_keys {
            let vals: Vec<String> = flat_cfgs.iter().map(|m| m.get(&k).cloned().unwrap_or_else(|| "-".into())).collect();
            if vals.iter().any(|v| v != &vals[0]) {
                let mut row = format!("{:<22}", truncate(&k, 22));
                for v in vals { row.push_str(&format!(" {:<16}", truncate(&v, 16))); }
                lines.push(Line::from(Span::styled(row, Style::default().fg(self.theme.fg))));
            }
        }
        lines.push(Line::default());
        lines.push(Line::from(Span::styled("Latest metrics", Style::default().fg(self.theme.muted))));
        let run_dirs: Vec<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
        if let Ok(store) = self.source.store().lock() {
            for mk in metric_keys {
                let map = store.query_series(&run_dirs, &mk, 0, self.ema, self.show_preempted);
                let mut row = format!("{:<22}", truncate(&mk, 22));
                for rd in &run_dirs {
                    let v = map.get(rd).and_then(|pts| pts.last()).map(|p| fmt_num(p.value)).unwrap_or_else(|| "-".into());
                    row.push_str(&format!(" {:<16}", truncate(&v, 16)));
                }
                lines.push(Line::from(Span::styled(row, Style::default().fg(self.theme.fg))));
            }
        }
        f.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)).block(block), area);
    }

    fn draw_backdrop_underlay(&mut self, f: &mut Frame, area: Rect, underlay: Mode) {
        match underlay {
            Mode::Home => self.draw_home(f, area),
            Mode::Fullscreen(idx) => self.draw_fullscreen(f, area, idx),
            Mode::ConfigTable { row, col_scroll, diff_only } => {
                self.draw_config_table(f, area, row, col_scroll, diff_only);
            }
            Mode::RunDetail { run_dir, scroll, from_table } => {
                self.draw_run_detail(f, area, &run_dir, scroll, from_table);
            }
            Mode::Media => self.draw_media(f, area),
            _ => self.draw_workspace(f, area),
        }
        self.hits = Hitboxes::default();
        self.kitty_plots.clear();
        self.kitty_media = None;
        self.kitty_media_thumbs.clear();
        dim_backdrop(f.buffer_mut(), area, self.theme.canvas_bg);
    }

    fn draw_theme_picker(&mut self, f: &mut Frame, area: Rect, themes: &[Theme], idx: usize) {
        let box_w = ((area.width as usize * 80) / 100)
            .max(48)
            .min(area.width as usize) as u16;
        let box_h = ((area.height as usize * 80) / 100)
            .max(12)
            .min(area.height as usize) as u16;
        let card = Rect {
            x: area.x + area.width.saturating_sub(box_w) / 2,
            y: area.y + area.height.saturating_sub(box_h) / 2,
            width: box_w,
            height: box_h,
        };
        f.render_widget(Clear, card);
        let block = Block::default()
            .title(Span::styled(
                format!(" Themes ({})  ↑↓ live preview  Enter save  Esc cancel ", themes.len()),
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(self.theme.accent))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_focus_bg));
        let inner = block.inner(card);
        f.render_widget(block, card);

        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(2)])
            .split(inner);
        self.hits.theme_list = Some(parts[0]);

        let vis_h = parts[0].height as usize;
        self.theme_scroll = clamp_scroll(idx, self.theme_scroll, themes.len(), vis_h);
        let items: Vec<ListItem> = themes
            .iter()
            .enumerate()
            .skip(self.theme_scroll)
            .take(vis_h.max(1))
            .map(|(i, t)| {
                let sel = i == idx;
                let ptr = if sel { "▎ " } else { "  " };
                let name_st = if sel {
                    Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.theme.fg)
                };
                let mut spans = vec![
                    Span::styled(ptr, Style::default().fg(self.theme.accent)),
                    Span::styled(format!("{:<20}", truncate(&t.name, 20)), name_st),
                ];
                for hex in t.palette.iter().take(6) {
                    if let Some((r, g, b)) = parse_hex_rgb(hex) {
                        spans.push(Span::styled("● ", Style::default().fg(Color::Rgb(r, g, b))));
                    }
                }
                spans.push(Span::styled(format!("  bg={}  accent={}", t.bg, t.accent), Style::default().fg(self.theme.muted)));
                let item = ListItem::new(Line::from(spans));
                if sel { item.style(Style::default().bg(self.theme.row_hi_bg)) } else { item }
            })
            .collect();
        f.render_widget(List::new(items).style(Style::default().bg(self.theme.surface_focus_bg)), parts[0]);
        let dir_hint = Paragraph::new(Line::from(vec![
            Span::styled("Custom themes folder: ", Style::default().fg(self.theme.muted)),
            Span::styled(themes_dir().display().to_string(), Style::default().fg(self.theme.fg)),
        ]))
        .style(Style::default().bg(self.theme.surface_focus_bg));
        f.render_widget(dir_hint, parts[1]);
    }

    fn draw_ssh_auth(&mut self, f: &mut Frame, area: Rect) {
        let Some(ref mut modal) = self.ssh_auth else {
            return;
        };
        let (lines, prompt, _) = modal.pty.snapshot();
        if let Some(ref err) = modal.failed {
            let red = Color::Rgb(239, 68, 68);
            let box_w = ((area.width as usize * 86) / 100)
                .max(52)
                .min(area.width as usize) as u16;
            let box_h = ((area.height as usize * 80) / 100)
                .max(14)
                .min(area.height as usize) as u16;
            let card = Rect {
                x: area.x + area.width.saturating_sub(box_w) / 2,
                y: area.y + area.height.saturating_sub(box_h) / 2,
                width: box_w,
                height: box_h,
            };
            f.render_widget(Clear, card);
            let block = Block::default()
                .title(Span::styled(
                    format!(" SSH authentication failed  {} ", modal.spec),
                    Style::default().fg(red).add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Thick)
                .border_style(Style::default().fg(red))
                .padding(Padding::new(2, 2, 1, 1))
                .style(Style::default().bg(self.theme.surface_focus_bg));
            let inner = block.inner(card);
            f.render_widget(block, card);

            let parts = RLayout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(4),    // command + error + scrollable PTY log
                    Constraint::Length(1), // spacer
                    Constraint::Length(1), // action hint
                ])
                .split(inner);

            let mut body: Vec<Line> = Vec::new();
            body.push(Line::from(vec![
                Span::styled("cmd: ", Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
                Span::styled(modal.pty.cmd_display.clone(), Style::default().fg(self.theme.muted)),
            ]));
            body.push(Line::default());
            body.push(Line::from(Span::styled(
                "Failed:",
                Style::default().fg(red).add_modifier(Modifier::BOLD),
            )));
            for err_line in err.lines() {
                body.push(Line::from(Span::styled(
                    format!("  {err_line}"),
                    Style::default().fg(red).add_modifier(Modifier::BOLD),
                )));
            }
            body.push(Line::default());
            body.push(Line::from(Span::styled(
                "SSH output:",
                Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD),
            )));
            let mut all_pty = lines.clone();
            if !prompt.trim().is_empty() {
                all_pty.push(prompt.clone());
            }
            if all_pty.is_empty() {
                body.push(Line::from(Span::styled(
                    "  (no output captured from ssh)",
                    Style::default().fg(self.theme.muted),
                )));
            } else {
                for l in &all_pty {
                    body.push(Line::from(Span::styled(
                        format!("  {l}"),
                        Style::default().fg(self.theme.fg),
                    )));
                }
            }
            let view_h = parts[0].height as usize;
            let total_visual = wrapped_visual_lines(&body, parts[0].width);
            let max_scroll = total_visual.saturating_sub(view_h.max(1));
            modal.scroll = modal.scroll.min(max_scroll);
            f.render_widget(
                Paragraph::new(body)
                    .wrap(Wrap { trim: false })
                    .scroll((modal.scroll.min(u16::MAX as usize) as u16, 0))
                    .style(Style::default().bg(self.theme.surface_focus_bg)),
                parts[0],
            );
            let footer_text = if max_scroll > 0 {
                format!(
                    "Enter retry   ↑↓/PgUp/PgDn/wheel scroll ({}/{})   m toggle mouse to copy   Esc close",
                    modal.scroll + 1,
                    max_scroll + 1
                )
            } else {
                "Enter retry   ↑↓/PgUp/PgDn scroll   m toggle mouse to copy   Esc close".into()
            };
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    footer_text,
                    Style::default().fg(self.theme.muted),
                )))
                .style(Style::default().bg(self.theme.surface_focus_bg)),
                parts[2],
            );
            return;
        }
        let box_w = area.width.min(82).max(44);
        let box_h = area.height.min(22).max(12);
        let card = Rect {
            x: area.x + area.width.saturating_sub(box_w) / 2,
            y: area.y + area.height.saturating_sub(box_h) / 2,
            width: box_w,
            height: box_h,
        };
        f.render_widget(Clear, card);
        let block = Block::default()
            .title(Span::styled(
                format!(" SSH authentication  {} ", truncate(&modal.spec, 46)),
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(self.theme.accent))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_focus_bg));
        let inner = block.inner(card);
        f.render_widget(block, card);

        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),    // live SSH / Duo output
                Constraint::Length(1), // active prompt
                Constraint::Length(1), // input field
                Constraint::Length(1), // spacer
                Constraint::Length(1), // spinner + key hints
            ])
            .split(inner);

        let mut out_lines: Vec<Line> = lines
            .iter()
            .map(|l| Line::from(Span::styled(l.clone(), Style::default().fg(self.theme.fg))))
            .collect();
        if out_lines.is_empty() {
            out_lines.push(Line::from(Span::styled(
                "Connecting to remote SSH host...",
                Style::default().fg(self.theme.muted),
            )));
        }
        let total_vis = wrapped_visual_lines(&out_lines, parts[0].width);
        let scroll_y = total_vis.saturating_sub(parts[0].height as usize) as u16;
        f.render_widget(
            Paragraph::new(out_lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll_y, 0))
                .style(Style::default().bg(self.theme.surface_focus_bg)),
            parts[0],
        );

        let prompt_disp = if !prompt.trim().is_empty() {
            prompt.clone()
        } else if modal.sent_notice.is_some() {
            "Waiting for remote authentication...".into()
        } else {
            "Response (password, Duo option, or OTP code):".into()
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                prompt_disp,
                Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
            )))
            .style(Style::default().bg(self.theme.surface_focus_bg)),
            parts[1],
        );

        let secret = is_secret_prompt(&prompt, &lines);
        let shown = if secret {
            "•".repeat(modal.input.chars().count())
        } else {
            modal.input.clone()
        };
        let input_line = Line::from(vec![
            Span::styled("› ", Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)),
            Span::styled(shown.clone(), Style::default().fg(self.theme.fg)),
        ]);
        f.render_widget(
            Paragraph::new(input_line).style(Style::default().bg(self.theme.row_hi_bg)),
            parts[2],
        );
        let cx = (parts[2].x + 2 + shown.chars().count() as u16)
            .min(parts[2].x + parts[2].width.saturating_sub(1));
        f.set_cursor_position(Position::new(cx, parts[2].y));

        let sp = SPINNER[self.tick % SPINNER.len()];
        let status_txt = modal
            .sent_notice
            .as_deref()
            .unwrap_or("Waiting for response / Duo Push approval...");
        let footer_cols = RLayout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(10), Constraint::Length(24)])
            .split(parts[4]);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("{sp} {status_txt}"),
                Style::default().fg(self.theme.accent),
            )))
            .style(Style::default().bg(self.theme.surface_focus_bg)),
            footer_cols[0],
        );
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Enter send  Esc cancel",
                Style::default().fg(self.theme.muted),
            )))
            .alignment(Alignment::Right)
            .style(Style::default().bg(self.theme.surface_focus_bg)),
            footer_cols[1],
        );
    }

    fn draw_media_prompt(&mut self, f: &mut Frame, area: Rect) {
        let Some(ref prompt) = self.media_prompt else {
            return;
        };
        let never_ask = prompt.never_ask;
        let focus = prompt.focus;
        let box_w = area.width.min(68).max(40);
        let box_h = area.height.min(12).max(10);
        let card = Rect {
            x: area.x + area.width.saturating_sub(box_w) / 2,
            y: area.y + area.height.saturating_sub(box_h) / 2,
            width: box_w,
            height: box_h,
        };
        f.render_widget(Clear, card);
        let block = Block::default()
            .title(Span::styled(
                " Media detected (images / videos) ",
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(self.theme.accent))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_focus_bg));
        let inner = block.inner(card);
        f.render_widget(block, card);

        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(2),    // explanation
                Constraint::Length(1), // spacer
                Constraint::Length(1), // checkbox
                Constraint::Length(1), // spacer
                Constraint::Length(2), // action pills
            ])
            .split(inner);

        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "This remote source contains images or videos, which may be slow to download.",
                Style::default().fg(self.theme.fg),
            )))
            .wrap(Wrap { trim: false })
            .style(Style::default().bg(self.theme.surface_focus_bg)),
            parts[0],
        );

        let cb_focused = focus == 0;
        let box_ch = if never_ask { "[■]" } else { "[ ]" };
        let cb_line = Line::from(vec![
            Span::styled(
                if cb_focused { "▎ " } else { "  " },
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{box_ch} "),
                Style::default()
                    .fg(if never_ask || cb_focused { self.theme.accent } else { self.theme.muted })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Never ask again",
                if cb_focused {
                    Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.theme.fg)
                },
            ),
            Span::styled("  (↑↓/Tab navigate  Space toggle)", Style::default().fg(self.theme.muted)),
        ]);
        self.hits.buttons.push((ActionBtn::MediaPromptToggle, parts[2]));
        f.render_widget(
            Paragraph::new(cb_line).style(Style::default().bg(if cb_focused {
                self.theme.row_hi_bg
            } else {
                self.theme.surface_focus_bg
            })),
            parts[2],
        );

        let pill_defs = vec![
            (ActionBtn::MediaPromptSkip, " [s] Skip media (faster) ".into(), focus == 1),
            (ActionBtn::MediaPromptLoad, " [l] Load media ".into(), focus == 2),
            (ActionBtn::MediaPromptCancel, " [Esc] Cancel ".into(), focus == 3),
        ];
        let pills = layout_action_pills(parts[4], &pill_defs);
        for (act, lbl, active, r) in pills {
            self.hits.buttons.push((act, r));
            let st = if active {
                Style::default()
                    .fg(self.theme.surface_focus_bg)
                    .bg(self.theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(self.theme.fg).bg(self.theme.row_hi_bg)
            };
            f.render_widget(Paragraph::new(Line::from(Span::styled(lbl, st))), r);
        }
    }

    fn draw_error_modal(&mut self, f: &mut Frame, area: Rect, scroll: usize) {
        let snap = self.source.status();
        let active_err = self.ssh_connect_error.as_deref().or(snap.last_error.as_deref());
        let has_err = active_err.is_some();
        let red = Color::Rgb(239, 68, 68);
        let accent = if has_err { red } else { self.theme.accent };
        let box_w = ((area.width as usize * 86) / 100)
            .max(52)
            .min(area.width as usize) as u16;
        let box_h = ((area.height as usize * 80) / 100)
            .max(14)
            .min(area.height as usize) as u16;
        let card = Rect {
            x: area.x + area.width.saturating_sub(box_w) / 2,
            y: area.y + area.height.saturating_sub(box_h) / 2,
            width: box_w,
            height: box_h,
        };
        f.render_widget(Clear, card);
        let block = Block::default()
            .title(Span::styled(
                " Sync & Connection Error Details ",
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(accent))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_focus_bg));
        let inner = block.inner(card);
        f.render_widget(block, card);

        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(4),    // metadata + full wrapped error lines
                Constraint::Length(1), // spacer
                Constraint::Length(1), // footer hint
            ])
            .split(inner);

        let mut body: Vec<Line> = vec![
            Line::from(vec![
                Span::styled("Mode:   ", Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
                Span::styled(snap.mode.clone(), Style::default().fg(self.theme.fg)),
            ]),
            Line::from(vec![
                Span::styled("Dir:    ", Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
                Span::styled(snap.dir.clone(), Style::default().fg(self.theme.fg)),
            ]),
        ];
        if !snap.ssh.is_empty() {
            body.push(Line::from(vec![
                Span::styled("SSH:    ", Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
                Span::styled(snap.ssh.clone(), Style::default().fg(self.theme.fg)),
            ]));
        }
        if let Some(ref c) = snap.cache_dir {
            body.push(Line::from(vec![
                Span::styled("Cache:  ", Style::default().fg(self.theme.muted).add_modifier(Modifier::BOLD)),
                Span::styled(c.display().to_string(), Style::default().fg(self.theme.fg)),
            ]));
        }
        body.push(Line::default());
        if let Some(err) = active_err {
            body.push(Line::from(Span::styled(
                "Failed:",
                Style::default().fg(red).add_modifier(Modifier::BOLD),
            )));
            for raw_line in err.lines() {
                body.push(Line::from(Span::styled(
                    format!("  {raw_line}"),
                    Style::default().fg(self.theme.fg),
                )));
            }
            let lc = err.to_ascii_lowercase();
            if lc.contains("permission denied")
                || lc.contains("authentication failed")
                || lc.contains("host key")
                || lc.contains("controlpath")
                || lc.contains("connection closed")
                || lc.contains("timed out")
            {
                body.push(Line::default());
                let reauth = if !snap.ssh.is_empty() {
                    format!("Hint: SSH session may have expired — run /ssh {} to re-authenticate.", snap.ssh)
                } else {
                    "Hint: SSH session may have expired — run /ssh <spec> to re-authenticate.".into()
                };
                body.push(Line::from(Span::styled(
                    reauth,
                    Style::default().fg(self.theme.filter_accent).add_modifier(Modifier::BOLD),
                )));
            }
        } else {
            body.push(Line::from(Span::styled(
                "No sync or connection errors reported.",
                Style::default().fg(self.theme.muted),
            )));
        }
        body.push(Line::default());
        body.push(Line::from(Span::styled(
            "Tip: press m to toggle mouse capture and drag-copy text, or run /ssh to reconnect.",
            Style::default().fg(self.theme.muted),
        )));

        let view_h = parts[0].height as usize;
        let total_visual = wrapped_visual_lines(&body, parts[0].width);
        let max_scroll = total_visual.saturating_sub(view_h.max(1));
        let clamped = scroll.min(max_scroll);
        if clamped != scroll {
            self.mode = Mode::ErrorModal { scroll: clamped };
        }
        f.render_widget(
            Paragraph::new(body)
                .wrap(Wrap { trim: false })
                .scroll((clamped.min(u16::MAX as usize) as u16, 0))
                .style(Style::default().bg(self.theme.surface_focus_bg)),
            parts[0],
        );
        let footer_text = if max_scroll > 0 {
            format!(
                "↑↓/PgUp/PgDn/wheel scroll ({}/{})   m toggle mouse to copy   Esc close",
                clamped + 1,
                max_scroll + 1
            )
        } else {
            "↑↓/PgUp/PgDn scroll   m toggle mouse to copy   Esc close".into()
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                footer_text,
                Style::default().fg(self.theme.muted),
            )))
            .style(Style::default().bg(self.theme.surface_focus_bg)),
            parts[2],
        );
    }

    fn draw_info(&self, f: &mut Frame, area: Rect, title: &str, lines: &[String]) {
        let block = Block::default()
            .title(Span::styled(format!("  {title} (Esc back)  "), Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)))
            .borders(Borders::NONE)
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_bg));
        let text: Vec<Line> = lines.iter().map(|l| Line::from(Span::styled(l.clone(), Style::default().fg(self.theme.fg)))).collect();
        f.render_widget(Paragraph::new(text).block(block), area);
    }

    fn draw_ssh_dirs(&self, f: &mut Frame, area: Rect, spec: &str, dirs: &[RunDir], idx: usize, query: &str) {
        let view = ssh_dirs_view(dirs, query);
        let box_w = (area.width as usize * 80 / 100).max(48).min(area.width as usize) as u16;
        let box_h = (dirs.len() + 6).clamp(9, (area.height as usize).max(9)).min(area.height as usize) as u16;
        let card = Rect {
            x: area.x + area.width.saturating_sub(box_w) / 2,
            y: area.y + area.height.saturating_sub(box_h) / 2,
            width: box_w,
            height: box_h,
        };
        f.render_widget(Clear, card);
        let block = Block::default()
            .title(Span::styled(
                format!(" Runs on {} ({}/{})  ↑↓ choose  Enter open  Esc cancel ", truncate(spec, 28), view.len(), dirs.len()),
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(self.theme.accent))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_focus_bg));
        let inner = block.inner(card);
        f.render_widget(block, card);
        let parts = RLayout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(2), Constraint::Min(1)])
            .split(inner);

        let muted = Style::default().fg(self.theme.muted);
        let search = if query.is_empty() {
            Span::styled("type to search", muted)
        } else {
            Span::styled(query.to_string(), Style::default().fg(self.theme.fg))
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![Span::styled("› ", Style::default().fg(self.theme.accent)), search])),
            parts[0],
        );

        let vis_h = (parts[1].height as usize).max(1);
        let name_w = (parts[1].width as usize).saturating_sub(34).max(8);
        let items: Vec<ListItem> = view
            .iter()
            .enumerate()
            .skip(idx.saturating_sub(vis_h - 1))
            .take(vis_h)
            .map(|(i, d)| {
                let sel = i == idx;
                let name_st = if sel {
                    Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.theme.fg)
                };
                let badge = match (d.native, d.tensorboard) {
                    (true, true) => "[tt+tb]",
                    (false, true) => "[tb]",
                    _ => "[tt]",
                };
                let age = if d.modified_s > 0 { fmt_age(d.modified_s * 1000) } else { String::new() };
                let item = ListItem::new(Line::from(vec![
                    Span::styled(if sel { "▎ " } else { "  " }, Style::default().fg(self.theme.accent)),
                    Span::styled(format!("{badge:<8}"), Style::default().fg(self.theme.accent)),
                    Span::styled(format!("{:<name_w$}", truncate(&d.dir, name_w)), name_st),
                    Span::styled(format!("  {:>3} run{:<1}  {age:>8}", d.runs, if d.runs == 1 { "" } else { "s" }), muted),
                ]));
                if sel { item.style(Style::default().bg(self.theme.row_hi_bg)) } else { item }
            })
            .collect();
        f.render_widget(List::new(items), parts[1]);
    }

    fn draw_help(&mut self, f: &mut Frame, area: Rect) {
        let allowed = allowed_commands(self.cmd_context());
        let is_unlocked = |cmd: &str| allowed.iter().any(|(c, _)| *c == cmd);

        const GROUPS: &[(&str, &[(&str, &str, &str, &str)])] = &[
            (
                "Sources & app",
                &[
                    ("/dir", "/dir <path>", "Open a local runs folder", "/dir ./runs"),
                    ("/ssh", "/ssh <spec>", "Live-sync remote cluster (password & 2FA push)", "/ssh mila:/scratch/runs"),
                    ("/wandb", "/wandb <spec|url|dir>", "Import & convert W&B runs", "/wandb team/proj/abc123"),
                    ("/swanlab", "/swanlab <spec|url>", "Import & convert SwanLab runs", "/swanlab user/proj"),
                    ("/tensorboard", "/tensorboard <path>", "Import TensorBoard .tfevents (alias /tb)", "/tensorboard ./tb_logs"),
                    ("/theme", "/theme [name]", "Open live-preview theme picker or switch", "/theme nord"),
                    ("/palette", "/palette [name|theme]", "Set standalone plot line palette (live preview)", "/palette viridis  /palette theme"),
                    ("/vim", "/vim [on|off]", "Toggle optional Vim keybindings (hjkl/G/Ctrl-d/u/:)", "/vim on"),
                    ("/config", "/config", "Show persisted config & themes folder", "/config"),
                    ("/keys", "/keys [init|reload]", "Create or reload custom keybindings.toml", "/keys init"),
                    ("/set", "/set <key> <val>", "Persist config option", "/set sync_secs 5"),
                    ("/cache", "/cache [path|reset]", "Show or change cache directory for imports & SSH", "/cache ~/scratch/tt  /cache reset"),
                    ("/linewidth", "/linewidth [0.4..3.0|reset]", "Scale plot line thickness (alias /lw)", "/linewidth 1.4  /lw reset"),
                    ("/rate", "/rate <secs|off>", "Set cluster auto-sync rate or pause (alias /sync)", "/rate 15  /rate off"),
                    ("/error", "/error", "Show full sync / connection error details", "/error"),
                    ("/mouse", "/mouse [on|off]", "Toggle mouse capture to drag-copy text (or press m)", "/mouse off"),
                    ("/update", "/update", "Pull & reinstall latest tinytrack", "/update"),
                    ("/help", "/help", "Toggle this help overlay (or press ?)", "/help"),
                    ("/quit", "/quit", "Exit tinytrack cleanly", "/quit"),
                ],
            ),
            (
                "Workspace & filtering",
                &[
                    ("/ls", "/ls", "Return to Runs sidebar & Plot grid", "/ls"),
                    ("/table", "/table", "Expandable runs, config & metrics table (or → past plots)", "/table"),
                    ("/filter", "/filter [expr|reset]", "Filter runs by name, tag, config, status, regex", "/filter name:llama  /filter reset"),
                    ("/show", "/show <run>", "Inspect run config, summary & metrics", "/show exp-01"),
                    ("/diff", "/diff", "Side-by-side config & metric diff", "/diff"),
                    ("/media", "/media", "Browse logged images & videos (Kitty + OS viewer)", "/media"),
                    ("/plot", "/plot <metric>", "Open a metric fullscreen", "/plot train/loss"),
                    ("/newplot", "/newplot <y> [x]", "Add custom X/Y plot pane", "/newplot train/loss train/tokens"),
                    ("/fold", "/fold [section|all]", "Fold a plot section (or press z / Z)", "/fold sys"),
                    ("/unfold", "/unfold [section|all]", "Unfold a plot section or all", "/unfold all"),
                    ("/ema", "/ema <0..0.99>", "Set EMA curve smoothing", "/ema 0.85"),
                    ("/preempted", "/preempted", "Toggle masked preemption tails", "/preempted"),
                    ("/render", "/render <mode>", "Switch plot renderer (auto|kitty|braille|halfblock)", "/render kitty"),
                    ("/refresh", "/refresh", "Trigger immediate local/SSH refresh", "/refresh"),
                ],
            ),
            (
                "Plot controls",
                &[
                    ("/xaxis", "/xaxis <step|time|m>", "Change focused plot X-axis", "/xaxis time"),
                    ("/yaxis", "/yaxis <metric>", "Change focused plot Y-axis", "/yaxis val/loss"),
                    ("/xrange", "/xrange <lo> <hi>|auto", "Slice focused plot X-axis range (alias /xlim)", "/xrange 1000 5000"),
                    ("/yrange", "/yrange <lo> <hi>|auto", "Slice focused plot Y-axis range (alias /ylim)", "/yrange 0 2.5"),
                    ("/rename", "/rename <title>", "Visually rename focused plot", "/rename Pretrain Loss"),
                    ("/dup", "/dup", "Duplicate focused plot pane (alias /clone)", "/dup"),
                    ("/delete", "/delete", "Delete a plot pane (red-border interactive mode)", "/delete"),
                    ("/export", "/export <fmt> [path]", "Export TSV, JSONL, SVG, or PNG", "/export png ~/Desktop/loss.png"),
                    ("/copy", "/copy", "Copy focused plot PNG to clipboard", "/copy"),
                ],
            ),
        ];

        let mut lines: Vec<Line> = vec![
            Line::from(vec![
                Span::styled("● ", Style::default().fg(self.theme.green)),
                Span::styled("unlocked here   ", Style::default().fg(self.theme.muted)),
                Span::styled("○ ", Style::default().fg(self.theme.muted)),
                Span::styled("unlocks once a project or plot is focused", Style::default().fg(self.theme.muted)),
            ]),
            Line::default(),
        ];

        for (group_title, cmds) in GROUPS {
            lines.push(Line::from(Span::styled(
                *group_title,
                Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
            )));
            for &(cmd, syntax, desc, example) in *cmds {
                let unlocked = is_unlocked(cmd);
                let dot_st = if unlocked {
                    Style::default().fg(self.theme.green)
                } else {
                    Style::default().fg(self.theme.muted)
                };
                let syn_st = if unlocked {
                    Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.theme.accent)
                };
                lines.push(Line::from(vec![
                    Span::styled(if unlocked { "  ● " } else { "  ○ " }, dot_st),
                    Span::styled(format!("{syntax:<23} "), syn_st),
                    Span::styled(desc, Style::default().fg(self.theme.fg)),
                    Span::styled(format!("  e.g. {example}"), Style::default().fg(self.theme.muted)),
                ]));
            }
            lines.push(Line::default());
        }

        lines.push(Line::from(Span::styled(
            "Navigation & mouse",
            Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD),
        )));
        for (keys, desc) in [
            ("←/→/↑/↓ or hjkl", "Move between Runs sidebar, Plot grid & Home"),
            ("PgUp / PgDn / Wheel", "Scroll Runs list, Plot grid, Diff, or Help"),
            ("Click", "Click runs, checkboxes, [a] all/[c] none, plot cards, or pills"),
            ("Space / Enter", "Toggle run selection / Zoom focused plot fullscreen"),
            ("a / c", "Select all runs / Clear all selected runs (Runs sidebar)"),
            ("e / x / y / n", "Cycle EMA / X-axis / Y-axis / Rename focused plot"),
            ("t / g / c", "Export focused plot to TSV / PNG / Copy PNG to clipboard"),
            ("m / Shift+drag", "Toggle mouse capture to drag-select & copy any text"),
            ("/  Tab or →", "Open command bar, accept inline ghost completion"),
            ("↑ / ↓  (Ctrl+P / N)", "Command bar: recall previous / next command (prefix-filtered)"),
        ] {
            lines.push(Line::from(vec![
                Span::styled(format!("  {keys:<22} "), Style::default().fg(self.theme.accent)),
                Span::styled(desc, Style::default().fg(self.theme.fg)),
            ]));
        }

        let box_w = ((area.width as usize * 86) / 100)
            .max(56)
            .min(area.width as usize) as u16;
        let box_h = ((area.height as usize * 84) / 100)
            .max(14)
            .min(area.height as usize) as u16;
        let card = Rect {
            x: area.x + area.width.saturating_sub(box_w) / 2,
            y: area.y + area.height.saturating_sub(box_h) / 2,
            width: box_w,
            height: box_h,
        };
        f.render_widget(Clear, card);
        let inner_h = card.height.saturating_sub(4) as usize;
        let max_scroll = lines.len().saturating_sub(inner_h.max(1));
        self.help_scroll = self.help_scroll.min(max_scroll);

        let title = if max_scroll > 0 {
            format!(
                " tinytrack Help ({}/{})  ↑↓/wheel scroll  Esc/?/q close ",
                self.help_scroll + 1,
                max_scroll + 1
            )
        } else {
            " tinytrack Help (Esc/?/q to close) ".into()
        };
        let block = Block::default()
            .title(Span::styled(title, Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(self.theme.accent))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.theme.surface_focus_bg));
        f.render_widget(
            Paragraph::new(lines).scroll((self.help_scroll as u16, 0)).block(block),
            card,
        );
    }

    fn draw_input_bar(&mut self, f: &mut Frame, area: Rect) {
        self.hits.input_box = Some(area);
        let b_col = if self.cmd_mode { self.theme.border_focus } else { self.theme.border };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(b_col))
            .title_bottom(
                Line::from(Span::styled(
                    format!(" tinytrack  {} ", self.theme.name),
                    Style::default().fg(self.theme.muted),
                ))
                .right_aligned(),
            )
            .padding(Padding::new(1, 1, 0, 0))
            .style(Style::default().bg(self.theme.surface_bg));
        let line = if self.cmd_mode {
            let sugs = self.current_suggestions();
            let ghost = sugs
                .get(self.ac_idx)
                .or_else(|| sugs.first())
                .and_then(|s| ghost_completion_suffix(&self.cmd_buf, &s.text));
            let mut spans = vec![
                Span::styled("› ", Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)),
                Span::styled(self.cmd_buf.clone(), Style::default().fg(self.theme.fg)),
            ];
            if let Some(suffix) = ghost {
                spans.push(Span::styled(suffix, Style::default().fg(self.theme.muted)));
            }
            Line::from(spans)
        } else {
            Line::from(vec![
                Span::styled("› ", Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)),
                Span::styled("Type / for commands, click to type, or paste a path / URL...", Style::default().fg(self.theme.muted)),
            ])
        };
        f.render_widget(Paragraph::new(line).block(block), area);
        if self.cmd_mode {
            let cx = (area.x + 4 + self.cmd_buf.chars().count() as u16).min(area.x + area.width.saturating_sub(2));
            let cy = area.y + 1;
            f.set_cursor_position(Position::new(cx, cy));
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let snap = self.source.status();
        let line = if self.updating {
            let sp = SPINNER[self.tick % SPINNER.len()];
            let (pct, stage) = self
                .update_progress
                .lock()
                .map(|p| p.clone())
                .unwrap_or_else(|_| (0, "updating".into()));
            let bar_w = 20usize;
            let filled = ((pct as usize).min(100) * bar_w) / 100;
            let empty = bar_w.saturating_sub(filled);
            Line::from(vec![
                Span::styled(format!(" {sp} Updating tinytrack  "), Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD)),
                Span::styled("█".repeat(filled), Style::default().fg(self.theme.accent)),
                Span::styled("░".repeat(empty), Style::default().fg(self.theme.muted)),
                Span::styled(format!("  {pct:3}%  "), Style::default().fg(self.theme.fg).add_modifier(Modifier::BOLD)),
                Span::styled(stage, Style::default().fg(self.theme.muted)),
            ])
        } else if let Some(dz) = self.drag_zoom {
            let ((x0, x1), (y0, y1)) = drag_cells_to_bounds(
                dz.hit.rect,
                dz.hit.x_bounds,
                dz.hit.y_bounds,
                dz.start_x,
                dz.start_y,
                dz.cur_x,
                dz.cur_y,
            );
            Line::from(Span::styled(
                format!(
                    " Drag zoom  X [{} .. {}]  Y [{} .. {}]  release to zoom",
                    fmt_tick(x0),
                    fmt_tick(x1),
                    fmt_tick(y0),
                    fmt_tick(y1)
                ),
                Style::default().fg(self.theme.accent).add_modifier(Modifier::BOLD),
            ))
        } else if self.delete_mode {
            Line::from(Span::styled(
                " Delete mode  arrows select pane  Enter or click to delete  Esc cancel",
                Style::default().fg(Color::Rgb(239, 68, 68)).add_modifier(Modifier::BOLD),
            ))
        } else if let Some(ref e) = snap.last_error {
            Line::from(Span::styled(format!(" {}", truncate(e, 72)), Style::default().fg(self.theme.red)))
        } else if self.mode == Mode::Home || self.runs.is_empty() {
            Line::from(Span::styled(" Type a /command or press ? for help", Style::default().fg(self.theme.muted)))
        } else if let Mode::Fullscreen(_) = self.mode {
            Line::from(Span::styled(
                " ←→ switch plot  / commands  ? help",
                Style::default().fg(self.theme.muted),
            ))
        } else {
            Line::from(Span::styled(
                " ↑↓←→ navigate  [Enter] toggle/zoom  [z] fold  [f] search  [/] commands  [?] help",
                Style::default().fg(self.theme.muted),
            ))
        };
        f.render_widget(Paragraph::new(line), area);
    }
}

pub(crate) fn drag_cells_to_bounds(
    rect: Rect,
    x_bounds: (f64, f64),
    y_bounds: (f64, f64),
    x0: u16,
    y0: u16,
    x1: u16,
    y1: u16,
) -> ((f64, f64), (f64, f64)) {
    let rx = rect.x.saturating_add(rect.width.saturating_sub(1));
    let by = rect.y.saturating_add(rect.height.saturating_sub(1));
    let c0 = x0.min(x1).clamp(rect.x, rx);
    let c1 = x0.max(x1).clamp(rect.x, rx);
    let r0 = y0.min(y1).clamp(rect.y, by);
    let r1 = y0.max(y1).clamp(rect.y, by);
    let w = (rect.width.saturating_sub(1)).max(1) as f64;
    let h = (rect.height.saturating_sub(1)).max(1) as f64;
    let fx0 = (c0 - rect.x) as f64 / w;
    let fx1 = (c1 - rect.x) as f64 / w;
    let fy_top = (r0 - rect.y) as f64 / h;
    let fy_bot = (r1 - rect.y) as f64 / h;
    let nx0 = x_bounds.0 + (x_bounds.1 - x_bounds.0) * fx0;
    let nx1 = x_bounds.0 + (x_bounds.1 - x_bounds.0) * fx1;
    let ny_hi = y_bounds.1 - (y_bounds.1 - y_bounds.0) * fy_top;
    let ny_lo = y_bounds.1 - (y_bounds.1 - y_bounds.0) * fy_bot;
    ((nx0, nx1), (ny_lo, ny_hi))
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
    if !x_min.is_finite() { x_min = 0.0; x_max = 1.0; }
    if !y_min.is_finite() { y_min = 0.0; y_max = 1.0; }
    if (x_max - x_min).abs() < 1e-12 { x_max = x_min + 1.0; }
    if (y_max - y_min).abs() < 1e-12 { let p = (y_min.abs() * 0.1).max(1.0); y_min -= p; y_max += p; }
    (x_min, x_max, y_min, y_max)
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop_remote_pull();
    }
}

fn blend_toward_rgb(c: Color, (tr, tg, tb): (u8, u8, u8)) -> Color {
    match c {
        Color::Rgb(r, g, b) => Color::Rgb(
            ((r as u16 * 4 + tr as u16 * 6) / 10) as u8,
            ((g as u16 * 4 + tg as u16 * 6) / 10) as u8,
            ((b as u16 * 4 + tb as u16 * 6) / 10) as u8,
        ),
        other => other,
    }
}

fn dim_backdrop(buf: &mut ratatui::buffer::Buffer, area: Rect, canvas_bg: Color) {
    let target = match canvas_bg {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (12, 12, 14),
    };
    let x_end = area.x.saturating_add(area.width).min(buf.area.x.saturating_add(buf.area.width));
    let y_end = area.y.saturating_add(area.height).min(buf.area.y.saturating_add(buf.area.height));
    for y in area.y..y_end {
        for x in area.x..x_end {
            let cell = &mut buf[(x, y)];
            cell.set_fg(blend_toward_rgb(cell.fg, target));
            cell.set_bg(blend_toward_rgb(cell.bg, target));
            cell.modifier.insert(Modifier::DIM);
        }
    }
}

pub(crate) fn is_same_recent_session(
    active: Option<&RecentSource>,
    target: &RecentSource,
) -> bool {
    let Some(a) = active else {
        return false;
    };
    if a.kind != target.kind {
        return false;
    }
    let a_ssh = a.ssh.as_deref().unwrap_or("").trim();
    let t_ssh = target.ssh.as_deref().unwrap_or("").trim();
    if a_ssh != t_ssh {
        return false;
    }
    if !a_ssh.is_empty() {
        let a_dir = a.dir.trim();
        let t_dir = target.dir.trim();
        a_dir.is_empty() || t_dir.is_empty() || a_dir == t_dir
    } else {
        a.dir.trim() == target.dir.trim()
    }
}

fn wrapped_visual_lines(lines: &[Line<'_>], width: u16) -> usize {
    let w = (width as usize).max(1);
    let mut total = 0usize;
    for line in lines {
        let lw = line.width();
        if lw == 0 {
            total += 1;
        } else {
            // Word-wrap can break slightly earlier than exact char width; add 1 extra
            // line slack on multi-line wrapped paragraphs so the bottom line is always reachable.
            let exact = lw.div_ceil(w);
            total += if exact > 1 { exact + 1 } else { 1 };
        }
    }
    total
}

fn mime_to_ext(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        _ => "bin",
    }
}

pub(crate) fn sort_runs_newest_first(runs: &mut [RunInfo]) {
    runs.sort_by(|a, b| {
        b.created_ms
            .cmp(&a.created_ms)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.run_dir.cmp(&b.run_dir))
    });
}

pub(crate) fn import_cache_dir(provider: &str, spec: &str) -> PathBuf {
    crate::import::import_cache_dir(provider, spec)
}

fn stable_hash_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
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

pub fn run_tui(opts: TuiLaunchOpts, key: Option<MasterKey>) -> io::Result<()> {
    let cfg = load_config();
    let effective_sync = if opts.sync_secs > 0 { opts.sync_secs } else { cfg.sync_secs };
    let has_explicit_ssh = opts.ssh.as_deref().map_or(false, |s| !s.trim().is_empty());
    let has_pull = opts.wandb.is_some() || opts.swanlab.is_some() || opts.tensorboard.is_some();
    let bare_home = opts.dir.is_none() && !has_explicit_ssh && !has_pull;
    let fallback_dir = opts.dir.clone().unwrap_or_else(|| PathBuf::from("./runs"));
    let mut deferred_ssh: Option<(String, String)> = None;
    let source = match opts.ssh.clone() {
        Some(spec) if !spec.trim().is_empty() => {
            let dir_str = opts
                .dir
                .as_ref()
                .map(|d| d.display().to_string())
                .unwrap_or_default();
            if ssh_master_alive(&spec, &dir_str).unwrap_or(false) && !ssh_spec_has_no_dir(&spec, &dir_str) {
                SourceManager::new_ssh(spec, dir_str, key.clone(), effective_sync)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
            } else {
                deferred_ssh = Some((spec, dir_str));
                SourceManager::new_local(fallback_dir, key.clone(), effective_sync)
            }
        }
        _ => SourceManager::new_local(fallback_dir, key.clone(), effective_sync),
    };

    let _guard = TermGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut app = App::new(source, key, cfg);
    if !app.kitty_supported && !is_basic_terminal() {
        let in_tmux = env::var("TMUX").map(|v| !v.is_empty()).unwrap_or(false);
        let can_probe = !in_tmux || tmux_passthrough_enabled();
        if can_probe && probe_kitty_graphics_tty(in_tmux) {
            if in_tmux {
                TMUX_KITTY.store(true, Ordering::Relaxed);
            }
            app.kitty_supported = true;
        }
    }
    if let Some(ref theme_name) = opts.theme {
        app.raw_theme = get_theme(theme_name);
        app.theme = ThemeColors::from_theme_and_palette(
            &app.raw_theme,
            app.active_palette.as_deref(),
            app.theme.no_color,
        );
    }
    if let Some(ref pal_name) = opts.palette {
        app.active_palette = if pal_name.eq_ignore_ascii_case("theme") {
            None
        } else {
            Some(pal_name.clone())
        };
        app.theme = ThemeColors::from_theme_and_palette(
            &app.raw_theme,
            app.active_palette.as_deref(),
            app.theme.no_color,
        );
    }
    if let Some(ema) = opts.ema {
        app.ema = ema.clamp(0.0, 0.99);
    }
    if let Some(lw) = opts.line_width {
        if lw.is_finite() && lw > 0.0 {
            app.line_width = lw.clamp(0.4, 3.0);
        }
    }
    if opts.filter.is_some()
        || !opts.plots.is_empty()
        || opts.xrange.is_some()
        || opts.yrange.is_some()
        || opts.zoom.is_some()
    {
        app.pending_launch = Some(opts.clone());
    }
    if bare_home {
        app.explicit_home = true;
        app.mode = Mode::Home;
        app.recent_cursor = 0;
    } else if let Some(spec) = opts.wandb.clone() {
        app.start_pull("wandb", spec);
    } else if let Some(spec) = opts.swanlab.clone() {
        app.start_pull("swanlab", spec);
    } else if let Some(spec) = opts.tensorboard.clone() {
        app.start_pull("tensorboard", spec);
    } else if has_explicit_ssh && deferred_ssh.is_none() {
        let snap = app.source.status();
        app.active_session = Some(RecentSource {
            kind: None,
            dir: snap.dir,
            ssh: Some(snap.ssh),
        });
    } else if let Some(ref d) = opts.dir {
        app.active_session = Some(RecentSource {
            kind: None,
            dir: d.display().to_string(),
            ssh: None,
        });
    }
    if let Some((spec, dir_str)) = deferred_ssh {
        app.begin_ssh_connect(spec, dir_str);
    }
    let mut last_term_size = crossterm::terminal::size().unwrap_or((120, 36));
    let mut last_kitty_hash: Option<u64> = None;
    let mut last_kitty_count: usize = 0;
    let mut last_slot_hashes: Vec<u64> = Vec::new();
    let mut kitty_plot_cache: HashMap<u64, String> = HashMap::new();
    let mut cached_data_rev: u64 = app.data_rev;
    let mut last_drag_kitty_emit: Option<Instant> = None;
    let mut needs_draw = true;

    loop {
        if let Ok(sz) = crossterm::terminal::size() {
            if sz != last_term_size {
                last_term_size = sz;
                last_kitty_hash = None;
                last_kitty_count = 0;
                last_slot_hashes.clear();
                kitty_plot_cache.clear();
                if EVER_EMITTED_KITTY.load(Ordering::Relaxed) {
                    let mut stdout = io::stdout();
                    let _ = write!(stdout, "{}", kitty_out("\x1b_Ga=d,d=A,q=2\x1b\\"));
                    let _ = stdout.flush();
                }
                let _ = terminal.autoresize();
                let _ = terminal.clear();
                app.cell_px = query_cell_pixel_size();
                app.last_cols = sz.0;
                needs_draw = true;
            }
        }
        if let Some(enable) = app.pending_mouse_toggle.take() {
            if enable {
                let _ = execute!(io::stdout(), EnableMouseCapture);
            } else {
                let _ = execute!(io::stdout(), DisableMouseCapture);
            }
            needs_draw = true;
        }
        if app.poll_background() {
            needs_draw = true;
        }
        if app.should_exec_restart {
            break;
        }
        if needs_draw {
            terminal.draw(|f| {
                app.draw(f);
                if TMUX_KITTY.load(Ordering::Relaxed) && app.kitty_enabled() {
                    stamp_kitty_placeholders(f.buffer_mut(), &app.kitty_slot_rects(), kitty_namespace());
                }
            })?;
            let kitty_enabled = app.kitty_enabled();
            if kitty_enabled || last_kitty_count > 0 {
                let suppress_fullscreen_kitty = app.kitty_plots_suppressed();
                let frame_hash = if kitty_enabled {
                    compute_kitty_frame_hash(
                        &app.kitty_plots,
                        app.kitty_media.as_ref(),
                        &app.kitty_media_thumbs,
                        &app.theme,
                        last_term_size,
                        app.hits.ac_popup,
                        suppress_fullscreen_kitty,
                    )
                } else {
                    0
                };
                let drag_throttled = app.drag_zoom.is_some()
                    && last_drag_kitty_emit
                        .map_or(false, |t| t.elapsed() < Duration::from_millis(150));
                if last_kitty_hash != Some(frame_hash) && !drag_throttled {
                    if app.data_rev != cached_data_rev {
                        kitty_plot_cache.clear();
                        cached_data_rev = app.data_rev;
                    }
                    if app.drag_zoom.is_some() {
                        last_drag_kitty_emit = Some(Instant::now());
                    } else {
                        last_drag_kitty_emit = None;
                    }
                    let mut kbuf = String::with_capacity(4096);
                    let mut new_slot_hashes: Vec<u64> = Vec::new();
                    let mut img_id = 0usize;
                    let ns = kitty_namespace();
                    if kitty_enabled {
                        for kp in &app.kitty_plots {
                            if suppress_fullscreen_kitty || !app.kitty_rect_shown(kp.rect) {
                                continue;
                            }
                            img_id += 1;
                            let slot_hash =
                                compute_single_plot_hash(kp, &app.theme, app.cell_px, img_id);
                            new_slot_hashes.push(slot_hash);
                            if last_slot_hashes.get(img_id - 1) == Some(&slot_hash) {
                                continue;
                            }
                            if let Some(cached_seq) = kitty_plot_cache.get(&slot_hash) {
                                kbuf.push_str(cached_seq);
                            } else {
                                let (px_w, px_h, rgba) =
                                    render_rgba_plot(kp, &app.theme, app.cell_px);
                                let mut seq = format!("\x1b[{};{}H", kp.rect.y + 1, kp.rect.x + 1);
                                seq.push_str(&kitty_transmit_rgba_id(
                                    kitty_image_id(ns, img_id),
                                    &rgba,
                                    px_w,
                                    px_h,
                                    kp.rect.width as usize,
                                    kp.rect.height as usize,
                                ));
                                kbuf.push_str(&seq);
                                if kitty_plot_cache.len() >= 32 {
                                    kitty_plot_cache.clear();
                                }
                                kitty_plot_cache.insert(slot_hash, seq);
                            }
                        }
                        if let Some((rect, ref png)) = app.kitty_media {
                            if app.kitty_rect_shown(rect) {
                                img_id += 1;
                                new_slot_hashes.push(0);
                                kbuf.push_str(&format!("\x1b[{};{}H", rect.y + 1, rect.x + 1));
                                kbuf.push_str(&kitty_transmit_png_id(
                                    kitty_image_id(ns, img_id),
                                    png,
                                    rect.width as usize,
                                    rect.height as usize,
                                ));
                            }
                        }
                        for (rect, png) in &app.kitty_media_thumbs {
                            if !app.kitty_rect_shown(*rect) {
                                continue;
                            }
                            img_id += 1;
                            new_slot_hashes.push(0);
                            kbuf.push_str(&format!("\x1b[{};{}H", rect.y + 1, rect.x + 1));
                            kbuf.push_str(&kitty_transmit_png_id(
                                kitty_image_id(ns, img_id),
                                png,
                                rect.width as usize,
                                rect.height as usize,
                            ));
                        }
                    }
                    let mut out = String::with_capacity(kbuf.len() + 128);
                    if img_id == 0 {
                        if last_kitty_count > 0 && EVER_EMITTED_KITTY.load(Ordering::Relaxed) {
                            out.push_str("\x1b[?2026h\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?2026l");
                        }
                    } else if !kbuf.is_empty() || img_id < last_kitty_count {
                        EVER_EMITTED_KITTY.store(true, Ordering::Relaxed);
                        out.push_str("\x1b[?2026h");
                        out.push_str(&kbuf);
                        for stale_id in (img_id + 1)..=last_kitty_count {
                            let stale_id = kitty_image_id(ns, stale_id);
                            out.push_str(&format!("\x1b_Ga=d,d=i,i={stale_id},q=2\x1b\\"));
                        }
                        if app.cmd_mode {
                            if let Some(ib) = app.hits.input_box {
                                let cx = (ib.x + 4 + app.cmd_buf.chars().count() as u16)
                                    .min(ib.x + ib.width.saturating_sub(2));
                                out.push_str(&format!("\x1b[{};{}H", ib.y + 2, cx + 1));
                            }
                        }
                        out.push_str("\x1b[?2026l");
                    }
                    if !out.is_empty() {
                        let mut stdout = io::stdout();
                        let _ = stdout.write_all(kitty_out(&out).as_bytes());
                        let _ = stdout.flush();
                    }
                    last_slot_hashes = new_slot_hashes;
                    last_kitty_count = img_id;
                    last_kitty_hash = Some(frame_hash);
                }
            }
            needs_draw = false;
        }
        let poll_ms = if app.is_animating_smooth() { 40 } else { 80 };
        if event::poll(Duration::from_millis(poll_ms))? {
            match event::read()? {
                Event::Key(k) => {
                    if app.handle_key(k) { break; }
                    needs_draw = true;
                }
                Event::Paste(text) => {
                    app.handle_paste(&text);
                    needs_draw = true;
                }
                Event::Mouse(mut m) => {
                    if matches!(m.kind, MouseEventKind::Drag(_)) {
                        while event::poll(Duration::ZERO)? {
                            match event::read()? {
                                Event::Mouse(next) if matches!(next.kind, MouseEventKind::Drag(_)) => {
                                    m = next;
                                }
                                Event::Mouse(next) => {
                                    app.handle_mouse(m);
                                    m = next;
                                    break;
                                }
                                Event::Key(k) => {
                                    app.handle_mouse(m);
                                    if app.handle_key(k) {
                                        break;
                                    }
                                    continue;
                                }
                                _ => break,
                            }
                        }
                    }
                    app.handle_mouse(m);
                    needs_draw = true;
                }
                Event::Resize(w, h) => {
                    last_term_size = (w, h);
                    last_kitty_hash = None;
                    last_kitty_count = 0;
                    last_slot_hashes.clear();
                    kitty_plot_cache.clear();
                    if EVER_EMITTED_KITTY.load(Ordering::Relaxed) {
                        let mut stdout = io::stdout();
                        let _ = write!(stdout, "{}", kitty_out("\x1b_Ga=d,d=A,q=2\x1b\\"));
                        let _ = stdout.flush();
                    }
                    let _ = terminal.autoresize();
                    let _ = terminal.clear();
                    app.cell_px = query_cell_pixel_size();
                    app.last_cols = w;
                    needs_draw = true;
                }
                _ => {}
            }
        }
    }
    let restart = app.should_exec_restart;
    drop(terminal);
    drop(_guard);
    if restart {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            if let Ok(exe) = env::current_exe() {
                let err = Command::new(exe).args(env::args().skip(1)).exec();
                return Err(err);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tensorboard_logdir_pulled_again_gets_the_points_written_since() {
        // One TensorBoard record: `loss` = 0.5 at `step`.
        fn record(step: u8) -> Vec<u8> {
            let mut val = vec![0x0A, 4, b'l', b'o', b's', b's', 0x15];
            val.extend_from_slice(&0.5f32.to_le_bytes());
            let mut ev = vec![0x10, step, 0x2A, val.len() as u8 + 2, 0x0A, val.len() as u8];
            ev.extend_from_slice(&val);
            let mut rec = (ev.len() as u64).to_le_bytes().to_vec();
            rec.extend_from_slice(&[0; 4]);
            rec.extend_from_slice(&ev);
            rec.extend_from_slice(&[0; 4]);
            rec
        }
        let base = env::temp_dir().join(format!("tinytrack-tb-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("logs/exp1")).unwrap();
        let (log, out) = (base.join("logs/exp1/events.out.tfevents.1.host"), base.join("out"));
        let source = LiveSource::TensorBoard(base.join("logs"));
        assert_eq!(source.min_secs(), 1, "a logdir on this machine is not held to the 10s of a remote API");

        let mut written: Vec<u8> = (1..4).flat_map(record).collect();
        fs::write(&log, &written).unwrap();
        let run = source.pull("tensorboard", &out, None, false).unwrap().remove(0);
        let mut store = Store::new(out.clone(), None);
        let mut points = || {
            store.refresh().unwrap();
            store.query_series(std::slice::from_ref(&run), "loss", 0, 0.0, false)[&run].len()
        };
        assert_eq!(points(), 3);

        written.extend((4..6).flat_map(record));
        fs::write(&log, &written).unwrap();
        assert_eq!(source.pull("tensorboard", &out, None, false).unwrap(), [run.clone()]);
        assert_eq!(points(), 5);
        let _ = fs::remove_dir_all(&base);
    }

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
        assert_eq!(parse_slash_command("/render auto").unwrap(), SlashCmd::Render(RenderMode::Auto));
        assert_eq!(parse_slash_command("/render kitty").unwrap(), SlashCmd::Render(RenderMode::Kitty));
        assert_eq!(parse_slash_command("/render halfblock").unwrap(), SlashCmd::Render(RenderMode::HalfBlock));
        assert_eq!(parse_slash_command("/render braille").unwrap(), SlashCmd::Render(RenderMode::Braille));
        assert_eq!(parse_slash_command("/export svg").unwrap(), SlashCmd::ExportPlot { fmt: "svg".into(), path: None });
        assert_eq!(parse_slash_command("/export png").unwrap(), SlashCmd::ExportPlot { fmt: "png".into(), path: None });
        assert_eq!(
            parse_slash_command("/export png ~/Desktop/loss.png").unwrap(),
            SlashCmd::ExportPlot { fmt: "png".into(), path: Some("~/Desktop/loss.png".into()) }
        );
        assert_eq!(
            parse_slash_command("/export tsv ./exports/run1.tsv").unwrap(),
            SlashCmd::ExportPlot { fmt: "tsv".into(), path: Some("./exports/run1.tsv".into()) }
        );
        assert_eq!(
            parse_slash_command("/export jsonl").unwrap(),
            SlashCmd::ExportPlot { fmt: "jsonl".into(), path: None }
        );
        assert_eq!(parse_slash_command("/theme nord").unwrap(), SlashCmd::Theme(Some("nord".into())));
        assert_eq!(parse_slash_command("/config").unwrap(), SlashCmd::Config);
        assert_eq!(parse_slash_command("/set ema 0.5").unwrap(), SlashCmd::Set { key: "ema".into(), val: "0.5".into() });
        assert_eq!(parse_slash_command("/cache").unwrap(), SlashCmd::Cache(None));
        assert_eq!(parse_slash_command("/cache ~/my-cache").unwrap(), SlashCmd::Cache(Some("~/my-cache".into())));
        assert_eq!(parse_slash_command("/cache reset").unwrap(), SlashCmd::Cache(Some("reset".into())));
        assert_eq!(parse_slash_command("/wandb alice/llm/exp-1").unwrap(), SlashCmd::Wandb("alice/llm/exp-1".into()));
        assert_eq!(parse_slash_command("/swanlab https://swanlab.cn/@bob/v/runs/r1").unwrap(), SlashCmd::Swanlab("https://swanlab.cn/@bob/v/runs/r1".into()));
        assert_eq!(parse_slash_command("/update").unwrap(), SlashCmd::Update);
        assert!(parse_slash_command("/nope").is_err());
    }

    #[test]
    fn autocomplete_commands_and_args() {
        let runs = vec!["exp-01".to_string(), "exp-02".to_string()];
        let metrics = vec!["train/loss".to_string(), "val/loss".to_string()];
        let themes = vec!["paper".to_string(), "nord".to_string()];

        assert_eq!(autocomplete("/xa", &runs, &metrics, &themes)[0].text, "/xaxis");
        assert!(autocomplete("/xaxis ", &runs, &metrics, &themes).iter().any(|s| s.text == "/xaxis time"));
        assert_eq!(autocomplete("/render h", &runs, &metrics, &themes)[0].text, "/render halfblock");
        assert_eq!(autocomplete("/theme no", &runs, &metrics, &themes)[0].text, "/theme nord");
        assert_eq!(autocomplete("/export sv", &runs, &metrics, &themes)[0].text, "/export svg");
        assert_eq!(autocomplete("/export j", &runs, &metrics, &themes)[0].text, "/export jsonl");
        assert!(autocomplete("/export png ", &runs, &metrics, &themes).iter().any(|s| s.text.contains("~/Desktop")));
        assert!(autocomplete("/ema ", &runs, &metrics, &themes).iter().any(|s| s.text == "/ema 0.6"));
        assert_eq!(autocomplete("/wa", &runs, &metrics, &themes)[0].text, "/wandb");
        assert_eq!(autocomplete("/up", &runs, &metrics, &themes)[0].text, "/update");
        assert!(cmd_takes_args("/dir"));
        assert!(cmd_takes_args("/ssh"));
        assert!(cmd_takes_args("/wandb"));
        assert!(!cmd_takes_args("/ls"));
        assert!(!cmd_takes_args("/diff"));
        assert_eq!(parse_slash_command("/theme new mytheme").unwrap(), SlashCmd::ThemeNew { name: "mytheme".into(), as_json: false });
        assert_eq!(parse_slash_command("/theme new mytheme json").unwrap(), SlashCmd::ThemeNew { name: "mytheme".into(), as_json: true });
        let mut custom = get_theme("midnight");
        custom.surface = Some("#112233".into());
        custom.surface_focus = Some("#223344".into());
        custom.row_highlight = Some("#334455".into());
        custom.filter_accent = Some("#ffaa00".into());
        let tc = ThemeColors::from_theme(&custom, false);
        assert_eq!(tc.surface_bg, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(tc.surface_focus_bg, Color::Rgb(0x22, 0x33, 0x44));
        assert_eq!(tc.row_hi_bg, Color::Rgb(0x33, 0x44, 0x55));
        assert_eq!(tc.filter_accent, Color::Rgb(0xff, 0xaa, 0x00));
        assert_eq!(parse_slash_command("/media").unwrap(), SlashCmd::Media);
        let wandb_src = RecentSource { kind: Some("wandb".into()), dir: "alice/llm".into(), ssh: None };
        let other_wandb = RecentSource { kind: Some("wandb".into()), dir: "bob/rl".into(), ssh: None };
        let ssh_a = RecentSource { kind: None, dir: String::new(), ssh: Some("mila:/scratch/runs".into()) };
        let ssh_b = RecentSource { kind: None, dir: "/scratch/runs".into(), ssh: Some("mila:/scratch/runs".into()) };
        assert!(is_same_recent_session(Some(&wandb_src), &wandb_src));
        assert!(!is_same_recent_session(Some(&wandb_src), &other_wandb));
        assert!(!is_same_recent_session(None, &wandb_src));
        assert!(is_same_recent_session(Some(&ssh_a), &ssh_b));
        let cache_a = import_cache_dir("wandb", "alice/proj-a");
        let cache_b = import_cache_dir("wandb", "alice/proj-b");
        let cache_c = import_cache_dir("swanlab", "alice/proj-a");
        assert_ne!(cache_a, cache_b);
        assert_ne!(cache_a, cache_c);
        assert_eq!(cache_a, import_cache_dir("wandb", " alice/proj-a "));
        assert_eq!(parse_slash_command("/images").unwrap(), SlashCmd::Media);
        assert_eq!(parse_slash_command("/videos").unwrap(), SlashCmd::Media);
        let kpng = kitty_transmit_png(b"\x89PNG\r\n\x1a\n", 40, 12);
        assert!(kpng.contains("a=T,i=1,f=100,c=40,r=12,q=2,C=1"));
        let krgba = kitty_transmit_rgba_id(3, &[0u8; 16], 2, 2, 10, 4);
        assert!(krgba.contains("a=T,f=32,o=z,i=3,s=2,v=2,c=10,r=4,q=2,C=1"));

        let theme = ThemeColors::from_theme(&get_theme("midnight"), false);
        let kp1 = KittyPlot {
            rect: Rect { x: 2, y: 2, width: 30, height: 10 },
            series: vec![("r1".into(), vec![(0.0, 1.0), (1.0, 0.5)])],
            color_indices: vec![],
            line_width_scale: 1.0,
            bounds: (0.0, 1.0, 0.0, 1.0),
            bg_rgb: theme.surface_rgb,
            selection_norm: None,
        };
        let kp2 = KittyPlot {
            rect: kp1.rect,
            series: kp1.series.clone(),
            color_indices: vec![],
            line_width_scale: 1.0,
            bounds: kp1.bounds,
            bg_rgb: kp1.bg_rgb,
            selection_norm: Some((0.1, 0.1, 0.5, 0.5)),
        };
        let h1 = compute_kitty_frame_hash(&[kp1], None, &[], &theme, (120, 36), None, false);
        let h1_same = compute_kitty_frame_hash(
            &[KittyPlot {
                rect: Rect { x: 2, y: 2, width: 30, height: 10 },
                series: vec![("r1".into(), vec![(0.0, 1.0), (1.0, 0.5)])],
                color_indices: vec![],
                line_width_scale: 1.0,
                bounds: (0.0, 1.0, 0.0, 1.0),
                bg_rgb: theme.surface_rgb,
                selection_norm: None,
            }],
            None,
            &[],
            &theme,
            (120, 36),
            None,
            false,
        );
        let h2 = compute_kitty_frame_hash(&[kp2], None, &[], &theme, (120, 36), None, false);
        assert_eq!(h1, h1_same);
        assert_ne!(h1, h2);
        assert!(!cmd_takes_args("/quit"));
    }

    #[test]
    fn responsive_layout_and_grid_navigation() {
        assert_eq!(LayoutSpec::compute(120), LayoutSpec { sidebar_w: 26, grid_cols: 2 });
        assert_eq!(LayoutSpec::compute(90), LayoutSpec { sidebar_w: 24, grid_cols: 1 });
        assert_eq!(LayoutSpec::compute(70), LayoutSpec { sidebar_w: 0, grid_cols: 1 });

        assert_eq!(grid_move(Focus::Sidebar, 0, 4, 2, NavDir::Right), (Focus::Grid, 0));
        assert_eq!(grid_move(Focus::Grid, 0, 4, 2, NavDir::Right), (Focus::Grid, 1));
        assert_eq!(grid_move(Focus::Grid, 1, 4, 2, NavDir::Down), (Focus::Grid, 3));
        assert_eq!(grid_move(Focus::Grid, 3, 4, 2, NavDir::Left), (Focus::Grid, 2));
        assert_eq!(grid_move(Focus::Grid, 2, 4, 2, NavDir::Left), (Focus::Sidebar, 2));
    }

    #[test]
    fn hitbox_and_light_theme_contrast_and_svg() {
        let r = Rect { x: 10, y: 5, width: 20, height: 8 };
        assert!(rect_contains(r, 10, 5));
        assert!(rect_contains(r, 29, 12));
        assert!(!rect_contains(r, 30, 5));
        assert!(!rect_contains(r, 10, 13));

        let paper = ThemeColors::from_theme(&get_theme("paper"), false);
        let midnight = ThemeColors::from_theme(&get_theme("midnight"), false);
        let nord = ThemeColors::from_theme(&get_theme("nord"), false);
        let gruvbox = ThemeColors::from_theme(&get_theme("gruvbox"), false);
        assert_ne!(paper.canvas_bg, midnight.canvas_bg);
        assert_ne!(midnight.canvas_bg, nord.canvas_bg);
        assert_ne!(nord.canvas_bg, gruvbox.canvas_bg);
        assert_ne!(paper.canvas_bg, paper.surface_bg);
        assert_ne!(paper.surface_bg, paper.surface_focus_bg);
        assert_ne!(midnight.canvas_bg, midnight.surface_bg);
        assert_ne!(midnight.surface_bg, midnight.surface_focus_bg);
        assert_eq!(paper.fg, Color::Rgb(62, 73, 82));
        assert_eq!(paper.accent, Color::Rgb(37, 99, 235));

        let kp = KittyPlot {
            rect: Rect { x: 0, y: 0, width: 10, height: 4 },
            series: vec![],
            color_indices: vec![],
            line_width_scale: 1.0,
            bounds: (0.0, 1.0, 0.0, 1.0),
            bg_rgb: midnight.surface_focus_rgb,
            selection_norm: None,
        };
        let (px_w, px_h, rgba) = render_rgba_plot(&kp, &midnight, (14, 28));
        assert_eq!((px_w, px_h), (140, 112));
        // Top-right pixel (away from left/bottom axes and horizontal gridlines) matches card bg
        let idx = (1 * px_w + px_w - 5) * 4;
        assert_eq!((rgba[idx], rgba[idx + 1], rgba[idx + 2]), midnight.surface_focus_rgb);

        let series = vec![("exp-01".to_string(), vec![(0.0, 2.5), (50.0, 1.1), (100.0, 0.4)])];
        let svg = render_plot_svg("train/loss", "step", &series, &get_theme("paper"));
        assert!(svg.starts_with("<svg ") && svg.contains("<polyline ") && svg.trim_end().ends_with("</svg>"));
    }

    #[test]
    fn drag_zoom_bounds_mapping_and_stack() {
        let rect = Rect { x: 10, y: 5, width: 21, height: 11 };
        let ((nx0, nx1), (ny0, ny1)) = drag_cells_to_bounds(
            rect,
            (0.0, 100.0),
            (0.0, 10.0),
            15, // 25% of width
            7,  // 20% from top -> y = 8.0
            25, // 75% of width
            13, // 80% from top -> y = 2.0
        );
        assert!((nx0 - 25.0).abs() < 1e-6);
        assert!((nx1 - 75.0).abs() < 1e-6);
        assert!((ny0 - 2.0).abs() < 1e-6);
        assert!((ny1 - 8.0).abs() < 1e-6);

        let mut pane = PlotPane::new("train/loss".into(), XAxis::Step);
        assert!(pane.zoom_stack.is_empty());
        pane.zoom_stack.push((pane.x_range, pane.y_range));
        pane.x_range = Some((nx0, nx1));
        pane.y_range = Some((ny0, ny1));
        pane.zoom_stack.push((pane.x_range, pane.y_range));
        pane.x_range = Some((40.0, 60.0));
        pane.y_range = Some((4.0, 6.0));
        let (px, py) = pane.zoom_stack.pop().unwrap();
        assert_eq!(px, Some((nx0, nx1)));
        assert_eq!(py, Some((ny0, ny1)));
        let (rx, ry) = pane.zoom_stack.pop().unwrap();
        assert_eq!(rx, None);
        assert_eq!(ry, None);
    }

    #[test]
    fn theme_autocomplete_selects_and_applies() {
        let themes = vec!["paper".to_string(), "midnight".to_string(), "nord".to_string(), "gruvbox".to_string()];
        let sugs = autocomplete("/theme ", &[], &[], &themes);
        assert_eq!(sugs.len(), 4);
        assert_eq!(sugs[2].text, "/theme nord");
        assert_eq!(parse_slash_command(&sugs[2].text).unwrap(), SlashCmd::Theme(Some("nord".into())));

        let dir = env::temp_dir().join(format!("tt-tui-theme-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        let orig = app.theme.name.clone();
        app.cmd_mode = true;
        app.cmd_buf = "/theme ".into();
        app.ac_idx = 0;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let previewed = app.current_suggestions()[1]
            .text
            .strip_prefix("/theme ")
            .unwrap()
            .to_string();
        assert_eq!(app.theme.name.to_ascii_lowercase(), previewed.to_ascii_lowercase());
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.theme.name.to_ascii_lowercase(), orig.to_ascii_lowercase());

        app.cmd_mode = true;
        app.cmd_buf = "/theme ".into();
        app.ac_idx = 2;
        let expected = app.current_suggestions()[2].text.clone();
        let expected_name = expected.strip_prefix("/theme ").unwrap().to_string();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.cmd_mode);
        assert_eq!(app.theme.name.to_ascii_lowercase(), expected_name.to_ascii_lowercase());
    }

    #[test]
    fn rgba_aa_line_rasterizer_and_kitty_chunking() {
        let mut cv = RgbaCanvas::new(32, 32, (18, 18, 18));
        cv.draw_aa_line(2.0, 2.0, 29.0, 29.0, (96, 165, 250), 1.05);
        let mid = (15 * 32 + 15) * 4;
        assert_eq!((cv.pixels[mid], cv.pixels[mid + 1], cv.pixels[mid + 2]), (96, 165, 250));
        let bg = (29 * 32 + 2) * 4;
        assert_eq!((cv.pixels[bg], cv.pixels[bg + 1], cv.pixels[bg + 2]), (18, 18, 18));

        assert_eq!(base64_encode(b"tinytrack"), "dGlueXRyYWNr");
        let rgba = vec![42u8; 40 * 40 * 4];
        let seq = kitty_transmit_rgba(&rgba, 40, 40, 4, 2);
        assert!(seq.starts_with("\x1b_Ga=T,f=32,o=z,i=1,s=40,v=40,c=4,r=2,q=2,C=1,m=0;"));
        assert!(seq.len() < 200);
        assert!(seq.ends_with("\x1b\\"));

        // Verify multi-chunk transmission on incompressible payload
        let mut noisy = vec![0u8; 8000];
        let mut x: u32 = 0x1234_5678;
        for b in &mut noisy {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = (x & 0xff) as u8;
        }
        let seq_multi = kitty_transmit_rgba(&noisy, 50, 40, 5, 2);
        assert!(seq_multi.starts_with("\x1b_Ga=T,f=32,o=z,i=1,s=50,v=40,c=5,r=2,q=2,C=1,m=1;"));
        assert!(seq_multi.contains("\x1b_Gm=0;"));
        assert!(seq_multi.ends_with("\x1b\\"));
    }

    #[test]
    fn tmux_image_ids_are_namespaced_by_pane() {
        // The example of the Kitty protocol: colour 42 with the third mark of 2 names image 42 + (2 << 24).
        assert_eq!(kitty_image_id(2, 42), 33554474);
        // No namespace outside tmux: the id is the slot.
        assert_eq!(kitty_image_id(0, 5), 5);
        // Every image of a pane is apart from every image of another.
        assert!(kitty_image_id(1, 255) < kitty_image_id(2, 1));

        assert_eq!(tmux_pane_namespace("%0", 9), 1);
        assert_eq!(tmux_pane_namespace("%254", 9), 255);
        assert_eq!(tmux_pane_namespace("%255", 9), 1);
        // Without a pane, the process id.
        assert_eq!(tmux_pane_namespace("", 9), 10);
    }

    #[test]
    fn tmux_passthrough_wrapping_and_placeholder_cells() {
        // Each command in its own passthrough with its ESCs doubled, an image as a virtual placement,
        // what is not a Kitty command left as it is.
        let seq = "\x1b[2;3H\x1b_Ga=T,i=1,c=4,r=2,q=2,C=1,m=1;AAAA\x1b\\\x1b_Gm=0;BBBB\x1b\\\x1b[?2026l";
        assert_eq!(
            tmux_wrap_kitty(seq),
            "\x1b[2;3H\x1bPtmux;\x1b\x1b_Ga=T,U=1,i=1,c=4,r=2,q=2,C=1,m=1;AAAA\x1b\x1b\\\x1b\\\
             \x1bPtmux;\x1b\x1b_Gm=0;BBBB\x1b\x1b\\\x1b\\\x1b[?2026l"
        );
        assert_eq!(
            tmux_wrap_kitty("\x1b_Ga=d,d=A,q=2\x1b\\"),
            "\x1bPtmux;\x1b\x1b_Ga=d,d=A,q=2\x1b\x1b\\\x1b\\"
        );

        // The second rect shows image 2 of namespace 2: its cell on row 1, column 2 carries the marks of 1, 2
        // and of the namespace.
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 6));
        stamp_kitty_placeholders(&mut buf, &[Rect::new(0, 0, 2, 2), Rect::new(4, 1, 3, 2)], 2);
        let cell = buf.cell((6, 2)).unwrap();
        assert_eq!(cell.symbol(), "\u{10EEEE}\u{030D}\u{030E}\u{030E}");
        assert_eq!(cell.fg, Color::Indexed(2));
        assert_eq!(buf.cell((0, 0)).unwrap().symbol(), "\u{10EEEE}\u{0305}\u{0305}\u{030E}");
        assert_eq!(buf.cell((7, 2)).unwrap().symbol(), " ");
        assert_eq!(buf.cell((6, 3)).unwrap().symbol(), " ");
    }

    #[test]
    fn tick_formatting_and_export_path_expansion() {
        assert_eq!(fmt_tick(0.0), "0");
        assert_eq!(fmt_tick(10_000.0), "10k");
        assert_eq!(fmt_tick(2_500_000.0), "2.5M");
        assert_eq!(fmt_tick(0.42), "0.42");
        assert_eq!(fmt_tick(0.00012), "1.2e-4");
        assert_eq!(fmt_tick(250.0), "250");

        let p = resolve_export_path(None, "train_loss", "tsv");
        assert_eq!(p, PathBuf::from("./train_loss.tsv"));
        let custom = resolve_export_path(Some("./exports/run1.tsv"), "train_loss", "tsv");
        assert_eq!(custom, PathBuf::from("./exports/run1.tsv"));
        let dir_only = resolve_export_path(Some("./exports/"), "train_loss", "png");
        assert_eq!(dir_only, PathBuf::from("./exports/train_loss.png"));
        if let Some(home) = env::var_os("HOME") {
            let tilde = expand_tilde_path("~/Desktop/loss.png");
            assert_eq!(tilde, PathBuf::from(home).join("Desktop/loss.png"));
        }
    }

    #[test]
    fn ghost_completion_and_prefix_split() {
        assert_eq!(ghost_completion_suffix("/th", "/theme"), Some("eme ".into()));
        assert_eq!(ghost_completion_suffix("/ls", "/ls"), None);
        assert_eq!(ghost_completion_suffix("/theme no", "/theme nord"), Some("rd".into()));
        assert_eq!(ghost_completion_suffix("/plot tr", "/plot train/loss"), Some("ain/loss".into()));
        assert_eq!(ghost_completion_suffix("/plot loss", "/plot train/loss"), None);
        assert_eq!(split_match_prefix("/theme nord", "/theme no", 24), ("/theme no".into(), "rd".into()));

        let dir = env::temp_dir().join(format!("tt-tui-ghost-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        app.cmd_mode = true;
        app.cmd_buf = "/th".into();
        app.ac_idx = 0;
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert!(app.cmd_mode);
        assert_eq!(app.cmd_buf, "/theme ");
    }

    #[test]
    fn scroll_clamping_for_runs_and_plot_grid() {
        // 24 runs, 8 visible rows
        let mut sc = 0;
        sc = clamp_scroll(0, sc, 24, 8);
        assert_eq!(sc, 0);
        sc = clamp_scroll(7, sc, 24, 8);
        assert_eq!(sc, 0);
        sc = clamp_scroll(8, sc, 24, 8);
        assert_eq!(sc, 1);
        sc = clamp_scroll(20, sc, 24, 8);
        assert_eq!(sc, 13);
        // Moving back up within viewport keeps scroll stable
        sc = clamp_scroll(15, sc, 24, 8);
        assert_eq!(sc, 13);
        // Moving above viewport scrolls up
        sc = clamp_scroll(12, sc, 24, 8);
        assert_eq!(sc, 12);

        // 10 plots in 2-col grid = 5 rows, 2 visible rows
        let mut ps = 0;
        ps = clamp_scroll(0, ps, 5, 2);
        assert_eq!(ps, 0);
        ps = clamp_scroll(2, ps, 5, 2);
        assert_eq!(ps, 1);
        ps = clamp_scroll(4, ps, 5, 2);
        assert_eq!(ps, 3);
        ps = clamp_scroll(3, ps, 5, 2);
        assert_eq!(ps, 3);
        ps = clamp_scroll(1, ps, 5, 2);
        assert_eq!(ps, 1);
    }

    #[test]
    fn select_runs_by_tag_glob_regex_and_delta() {
        let mk = |proj: &str, id: &str, status: &str, tags: &[&str], cfg: serde_json::Value| RunInfo {
            run_dir: format!("{proj}/{id}"),
            project: proj.into(),
            id: id.into(),
            config: cfg,
            tags: tags.iter().map(|s| (*s).into()).collect(),
            summary: serde_json::json!({}),
            metrics: vec!["train/loss".into()],
            media: vec![],
            status: status.into(),
            attempts: 1,
            created_ms: 0,
            updated_ms: 0,
        };
        let runs = vec![
            mk("llm", "llama-8b-v1", "running", &["prod", "baseline"], serde_json::json!({"lr": 0.0003, "batch_size": 512, "opt": "adamw"})),
            mk("llm", "llama-8b-v2", "finished", &["prod", "ablation"], serde_json::json!({"lr": 0.0001, "batch_size": 1024, "opt": "muon"})),
            mk("vision", "vit-large", "crashed", &["debug"], serde_json::json!({"lr": 0.0003, "batch_size": 256, "opt": "sgd"})),
        ];
        let mut sel = BTreeSet::new();

        // Tag filter
        assert_eq!(apply_select_expr(&runs, &mut sel, "tag:prod").unwrap(), 2);
        assert!(sel.contains("llm/llama-8b-v1") && sel.contains("llm/llama-8b-v2"));

        // Delta union (+) and subtract (-)
        assert_eq!(apply_select_expr(&runs, &mut sel, "+status:crashed").unwrap(), 3);
        assert_eq!(apply_select_expr(&runs, &mut sel, "-tag:ablation").unwrap(), 2);
        assert!(sel.contains("llm/llama-8b-v1") && sel.contains("vision/vit-large"));

        // Glob, anchored regex, name:/id:, and alternation
        assert_eq!(apply_select_expr(&runs, &mut sel, "^llm/.*-v2$").unwrap(), 1);
        assert!(sel.contains("llm/llama-8b-v2"));
        assert_eq!(apply_select_expr(&runs, &mut sel, "name:vit-*").unwrap(), 1);
        assert!(sel.contains("vision/vit-large"));
        assert_eq!(apply_select_expr(&runs, &mut sel, "id:llama-8b-v1").unwrap(), 1);
        assert!(sel.contains("llm/llama-8b-v1"));
        assert_eq!(apply_select_expr(&runs, &mut sel, "v1|vit-*").unwrap(), 2);

        // Config property numeric & string filters
        assert_eq!(apply_select_expr(&runs, &mut sel, "lr=3e-4").unwrap(), 2);
        assert!(sel.contains("llm/llama-8b-v1") && sel.contains("vision/vit-large"));
        assert_eq!(apply_select_expr(&runs, &mut sel, "batch_size>=512").unwrap(), 2);
        assert!(sel.contains("llm/llama-8b-v1") && sel.contains("llm/llama-8b-v2"));
        assert_eq!(apply_select_expr(&runs, &mut sel, "config.opt=muon").unwrap(), 1);
        assert!(sel.contains("llm/llama-8b-v2"));

        // All / none
        assert_eq!(apply_select_expr(&runs, &mut sel, "all").unwrap(), 3);
        assert_eq!(apply_select_expr(&runs, &mut sel, "none").unwrap(), 0);

        // Autocomplete includes tags, projects, status, config keys, and reset
        assert_eq!(parse_slash_command("/filter tag:prod").unwrap(), SlashCmd::Select("tag:prod".into()));
        assert_eq!(parse_slash_command("/select tag:prod").unwrap(), SlashCmd::Select("tag:prod".into()));
        assert_eq!(parse_slash_command("/filter").unwrap(), SlashCmd::Select("reset".into()));
        assert_eq!(parse_slash_command("/filter reset").unwrap(), SlashCmd::Select("reset".into()));
        assert_eq!(parse_slash_command("/unfilter").unwrap(), SlashCmd::Select("reset".into()));
        let sugs = autocomplete_with_meta(
            "/filter ",
            &[],
            &[],
            &[],
            &["prod".into()],
            &["llm".into()],
            &["lr".into(), "batch_size".into()],
            CmdContext::WorkspaceSidebar,
            false,
        );
        assert!(sugs.iter().any(|s| s.text == "/filter all"));
        assert!(sugs.iter().any(|s| s.text == "/filter tag:prod"));
        let active_sugs = autocomplete_with_meta(
            "/filter ",
            &[],
            &[],
            &[],
            &["prod".into()],
            &["llm".into()],
            &["lr".into()],
            CmdContext::WorkspaceSidebar,
            true,
        );
        assert_eq!(active_sugs[0].text, "/filter reset");
        let run_sugs = autocomplete_with_meta(
            "/filter llama",
            &["llama-8b-v1".into(), "vit-large".into()],
            &[],
            &[],
            &[],
            &[],
            &[],
            CmdContext::WorkspaceSidebar,
            false,
        );
        assert_eq!(run_sugs[0].text, "/filter llama-8b-v1");
        let name_sugs = autocomplete_with_meta(
            "/filter +name:ll",
            &["llama-8b-v1".into(), "vit-large".into()],
            &[],
            &[],
            &[],
            &[],
            &[],
            CmdContext::WorkspaceSidebar,
            false,
        );
        assert_eq!(name_sugs[0].text, "/filter +name:llama-8b-v1");
        let cfg_sugs = autocomplete_with_meta(
            "/filter lr",
            &[],
            &[],
            &[],
            &["prod".into()],
            &["llm".into()],
            &["lr".into(), "batch_size".into()],
            CmdContext::WorkspaceSidebar,
            false,
        );
        assert_eq!(cfg_sugs[0].text, "/filter lr=");
    }

    #[test]
    fn context_aware_slash_commands() {
        let home_empty = allowed_commands(CmdContext::Home { has_runs: false });
        assert!(home_empty.iter().any(|(c, _)| *c == "/dir"));
        assert!(home_empty.iter().any(|(c, _)| *c == "/ssh"));
        assert!(!home_empty.iter().any(|(c, _)| *c == "/ls"));
        assert!(!home_empty.iter().any(|(c, _)| *c == "/filter"));
        assert!(!home_empty.iter().any(|(c, _)| *c == "/xaxis"));

        let home_loaded = allowed_commands(CmdContext::Home { has_runs: true });
        assert!(home_loaded.iter().any(|(c, _)| *c == "/ls"));
        assert!(!home_loaded.iter().any(|(c, _)| *c == "/filter"));

        let ws_runs = allowed_commands(CmdContext::WorkspaceSidebar);
        assert!(ws_runs.iter().any(|(c, _)| *c == "/filter"));
        assert!(ws_runs.iter().any(|(c, _)| *c == "/plot"));
        assert!(!ws_runs.iter().any(|(c, _)| *c == "/xaxis"));
        assert!(!ws_runs.iter().any(|(c, _)| *c == "/export"));

        let ws_plot = allowed_commands(CmdContext::WorkspacePlot);
        assert!(ws_plot.iter().any(|(c, _)| *c == "/xaxis"));
        assert!(ws_plot.iter().any(|(c, _)| *c == "/export"));

        let fs_sugs = autocomplete_with_meta("/", &[], &[], &[], &[], &[], &[], CmdContext::Fullscreen, false);
        assert_eq!(fs_sugs[0].text, "/ema");
        assert_eq!(fs_sugs[1].text, "/xaxis");
        assert!(allowed_commands(CmdContext::Fullscreen).iter().any(|(c, _)| *c == "/export"));

        // Locked command on Home produces helpful toast
        let dir = env::temp_dir().join(format!("tt-tui-ctx-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        app.execute_slash("/xaxis time");
        assert!(app.toast.as_ref().map(|(m, is_err, _)| *is_err && m.contains("Open a project first")).unwrap_or(false));
    }

    #[test]
    fn native_rgba_png_encoder_and_copy_command() {
        let mut cv = RgbaCanvas::new(16, 12, (25, 25, 28));
        cv.draw_aa_line(1.0, 10.0, 14.0, 2.0, (96, 165, 250), 1.2);
        let png = encode_rgba_png(&cv.pixels, cv.width, cv.height);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(&png[12..16], b"IHDR");
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");

        assert_eq!(parse_slash_command("/copy").unwrap(), SlashCmd::Copy);
        assert!(!allowed_commands(CmdContext::Home { has_runs: false }).iter().any(|(c, _)| *c == "/copy"));
        assert!(!allowed_commands(CmdContext::WorkspaceSidebar).iter().any(|(c, _)| *c == "/copy"));
        assert!(allowed_commands(CmdContext::WorkspacePlot).iter().any(|(c, _)| *c == "/copy"));
        assert!(allowed_commands(CmdContext::Fullscreen).iter().any(|(c, _)| *c == "/copy"));
    }

    #[test]
    fn ssh_auth_prompt_masking_classification() {
        assert_eq!(parse_slash_command("/ssh mila").unwrap(), SlashCmd::Ssh("mila".into()));
        assert!(is_secret_prompt("user@mila's password: ", &[]));
        assert!(is_secret_prompt("Enter passphrase for key '/Users/x/.ssh/id_ed25519': ", &[]));
        assert!(is_secret_prompt("", &["Password:".into()]));
        assert!(!is_secret_prompt("Passcode or option (1-2): ", &[]));
        assert!(!is_secret_prompt("Are you sure you want to continue connecting (yes/no)? ", &[]));
    }

    #[test]
    fn fullscreen_action_pills_hitboxes_and_click() {
        let btns = vec![
            (ActionBtn::Ema, " [e] EMA 0.00 ".into(), false),
            (ActionBtn::XAxis, " [x] X:step ".into(), false),
            (ActionBtn::YAxis, " [y] Y-axis ".into(), false),
            (ActionBtn::Rename, " [n] Rename ".into(), false),
            (ActionBtn::Tsv, " [t] TSV ".into(), false),
            (ActionBtn::PngSvg, " [g] PNG ".into(), false),
            (ActionBtn::Copy, " [c] Copy ".into(), false),
            (ActionBtn::Back, " [Esc] Back ".into(), false),
        ];
        // Wide single-row bar
        let wide = Rect { x: 4, y: 20, width: 110, height: 1 };
        let laid = layout_action_pills(wide, &btns);
        assert_eq!(laid.len(), 8);
        for w in laid.windows(2) {
            assert_eq!(w[0].3.y, 20);
            assert_eq!(w[1].3.x, w[0].3.x + w[0].3.width + 1);
        }

        // Narrow 2-row wrap keeps all 8 buttons visible & clickable
        let narrow = Rect { x: 4, y: 20, width: 60, height: 2 };
        let wrapped = layout_action_pills(narrow, &btns);
        assert_eq!(wrapped.len(), 8);
        assert!(wrapped.iter().any(|(_, _, _, r)| r.y == 21));
        for (_, _, _, r) in &wrapped {
            assert!(r.x >= narrow.x && r.x + r.width <= narrow.x + narrow.width);
        }

        // Clicking recorded pills in Mode::Fullscreen triggers the exact actions
        let dir = env::temp_dir().join(format!("tt-tui-pills-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        app.plots.push(PlotPane::new("train/loss".into(), XAxis::Step));
        app.mode = Mode::Fullscreen(0);
        for (act, _, _, r) in &laid {
            app.hits.buttons.push((*act, *r));
        }

        let ema_r = laid[0].3;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: ema_r.x + 2,
            row: ema_r.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.ema > 0.0);

        let rename_r = laid[3].3;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rename_r.x + 2,
            row: rename_r.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.cmd_mode && app.cmd_buf == "/rename ");

        let back_r = laid[7].3;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: back_r.x + 2,
            row: back_r.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.is_flashing(ActionBtn::Back));
        assert!(app.pending_back.is_some());
        app.pending_back = Some((Instant::now() - Duration::from_millis(100), Mode::Workspace));
        app.poll_background();
        assert!(app.mode == Mode::Workspace);

        // /filter works inside Mode::Fullscreen without leaving Fullscreen
        app.runs.push(RunInfo {
            run_dir: "p/r1".into(),
            project: "p".into(),
            id: "r1".into(),
            config: serde_json::json!({"lr": 0.0003}),
            tags: vec!["prod".into()],
            summary: serde_json::json!({}),
            metrics: vec!["train/loss".into()],
            media: vec![],
            status: "running".into(),
            attempts: 1,
            created_ms: 0,
            updated_ms: 0,
        });
        app.runs.push(RunInfo {
            run_dir: "p/r2".into(),
            project: "p".into(),
            id: "r2".into(),
            config: serde_json::json!({"lr": 0.0001}),
            tags: vec!["dev".into()],
            summary: serde_json::json!({}),
            metrics: vec!["train/loss".into()],
            media: vec![],
            status: "finished".into(),
            attempts: 1,
            created_ms: 0,
            updated_ms: 0,
        });
        app.mode = Mode::Fullscreen(0);
        app.execute_slash("/filter lr=3e-4");
        assert!(app.mode == Mode::Fullscreen(0));
        assert_eq!(app.active_filter.as_deref(), Some("lr=3e-4"));
        assert_eq!(app.selected.len(), 1);
        assert!(app.selected.contains("p/r1"));
        app.execute_slash("/filter reset");
        assert_eq!(app.active_filter, None);
        assert_eq!(app.selected.len(), 2);
        app.execute_slash("/filter lr=3e-4");

        // Enter in Runs sidebar toggles multi-run selection (does not clear other runs)
        app.mode = Mode::Workspace;
        app.focus = Focus::Sidebar;
        app.run_cursor = 1;
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.selected.len(), 2);
        assert!(app.selected.contains("p/r1") && app.selected.contains("p/r2"));
    }

    #[test]
    fn xrange_yrange_and_config_table_diff_columns() {
        assert_eq!(parse_slash_command("/xrange 1000 5000").unwrap(), SlashCmd::XRange(Some((1000.0, 5000.0))));
        assert_eq!(parse_slash_command("/xlim auto").unwrap(), SlashCmd::XRange(None));
        assert_eq!(parse_slash_command("/yrange 0 2.5").unwrap(), SlashCmd::YRange(Some((0.0, 2.5))));
        assert_eq!(parse_slash_command("/ylim reset").unwrap(), SlashCmd::YRange(None));
        assert!(parse_slash_command("/yrange 5 2").is_err());
        assert_eq!(parse_slash_command("/table").unwrap(), SlashCmd::Table);
        assert_eq!(parse_slash_command("/mouse off").unwrap(), SlashCmd::Mouse(Some(false)));
        assert_eq!(parse_slash_command("/mouse").unwrap(), SlashCmd::Mouse(None));

        let mk = |id: &str, cfg: serde_json::Value, sum: serde_json::Value| RunInfo {
            run_dir: format!("p/{id}"),
            project: "p".into(),
            id: id.into(),
            config: cfg,
            tags: vec![],
            summary: sum,
            metrics: vec!["loss".into()],
            media: vec![],
            status: "finished".into(),
            attempts: 1,
            created_ms: 0,
            updated_ms: 0,
        };
        let runs = vec![
            mk("r1", serde_json::json!({"lr": 0.0003, "arch": "llama"}), serde_json::json!({"loss": 1.2})),
            mk("r2", serde_json::json!({"lr": 0.0001, "arch": "llama"}), serde_json::json!({"loss": 1.1})),
        ];
        // The keys that differ come first, then the ones that are the same in every run, each group by name.
        let (all_cfg, sum_cols) = config_table_columns(&runs, false);
        assert_eq!(all_cfg, vec!["lr".to_string(), "arch".to_string()]);
        assert_eq!(sum_cols, vec!["loss".to_string()]);
        let (diff_cfg, _) = config_table_columns(&runs, true);
        assert_eq!(diff_cfg, vec!["lr".to_string()]);
        let many = vec![
            mk("r1", serde_json::json!({"adam": 0.9, "bf16": true, "lr": 0.0003, "seed": 1}), serde_json::json!({})),
            mk("r2", serde_json::json!({"adam": 0.9, "bf16": true, "lr": 0.0001, "seed": 1}), serde_json::json!({})),
            mk("r3", serde_json::json!({"adam": 0.9, "lr": 0.0001, "seed": 2}), serde_json::json!({})),
        ];
        assert_eq!(config_table_columns(&many, false).0, ["bf16", "lr", "seed", "adam"]);
        assert_eq!(config_table_columns(&many[..1], false).0, ["adam", "bf16", "lr", "seed"], "one run: by name");

        assert_eq!(parse_slash_command("/dup").unwrap(), SlashCmd::Dup);
        assert_eq!(parse_slash_command("/clone").unwrap(), SlashCmd::Dup);
        assert_eq!(parse_slash_command("/delete").unwrap(), SlashCmd::Delete);
        assert_eq!(parse_slash_command("/rate 15").unwrap(), SlashCmd::Rate(15));
        assert_eq!(parse_slash_command("/rate 2m").unwrap(), SlashCmd::Rate(120));
        assert_eq!(parse_slash_command("/rate off").unwrap(), SlashCmd::Rate(0));
        assert_eq!(parse_slash_command("/sync 30s").unwrap(), SlashCmd::Rate(30));

        // Dashed RGBA line draws both painted and gap pixels
        let mut cv = RgbaCanvas::new(40, 10, (18, 18, 18));
        let mut arc = 0.0f32;
        cv.draw_aa_dashed_line(2.0, 5.0, 38.0, 5.0, (96, 165, 250), 1.0, LineStyle::Dashed, &mut arc);
        let on_px = (5 * 40 + 4) * 4;
        let gap_px = (5 * 40 + 13) * 4;
        assert_eq!((cv.pixels[on_px], cv.pixels[on_px + 1], cv.pixels[on_px + 2]), (96, 165, 250));
        assert_eq!((cv.pixels[gap_px], cv.pixels[gap_px + 1], cv.pixels[gap_px + 2]), (18, 18, 18));
    }

    #[test]
    fn retina_cell_scaling_and_non_compounding_coverage() {
        // Exact 1:1 TIOCGWINSZ cell dimensions are preserved (NO blind 2x doubling on 1x external monitors).
        assert_eq!(effective_retina_cell_px(9, 18), (9, 18));
        assert_eq!(effective_retina_cell_px(10, 20), (10, 20));
        assert_eq!(effective_retina_cell_px(18, 36), (18, 36));
        assert_eq!(effective_retina_cell_px(14, 28), (14, 28));

        // Per-series max-coverage compositing must produce identical AA fringe pixels whether
        // a horizontal line is drawn once or overlapped 20 times in dense polylines.
        let theme = ThemeColors::from_theme(&get_theme("midnight"), false);
        let single = vec![("r1".to_string(), vec![(0.0, 0.5), (1.0, 0.5)])];
        let mut dense_pts = Vec::new();
        for i in 0..20 {
            let x = if i % 2 == 0 { 0.0 } else { 1.0 };
            dense_pts.push((x, 0.5));
        }
        let dense = vec![("r1".to_string(), dense_pts)];
        let bounds = (0.0, 1.0, 0.0, 1.0);
        let px1 = render_rgba_plot_wh(100, 60, &single, bounds, (18, 18, 18), &theme, 0.52);
        let px20 = render_rgba_plot_wh(100, 60, &dense, bounds, (18, 18, 18), &theme, 0.52);
        // Check a column in the middle of the horizontal line across all rows: exact match!
        for y in 0..60 {
            let off = (y * 100 + 50) * 4;
            assert_eq!(&px1[off..off + 4], &px20[off..off + 4], "AA fringe compounded at y={y}");
        }
    }

    #[test]
    fn config_table_checkbox_vs_row_click_and_runs_click() {
        let dir = env::temp_dir().join(format!("tt-tui-tbl-click-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        for i in 0..3 {
            let rd = format!("p/r{i}");
            app.runs.push(RunInfo {
                run_dir: rd.clone(),
                project: "p".into(),
                id: format!("r{i}"),
                config: serde_json::json!({"lr": 0.0003}),
                tags: vec![],
                summary: serde_json::json!({}),
                metrics: vec!["loss".into()],
                media: vec![],
                status: "finished".into(),
                attempts: 1,
                created_ms: 0,
                updated_ms: 0,
            });
            app.selected.insert(rd);
        }

        // Config Table: click checkbox [■] toggles run WITHOUT leaving ConfigTable
        app.mode = Mode::ConfigTable { row: 0, col_scroll: 0, diff_only: false };
        let tr = Rect { x: 2, y: 6, width: 80, height: 10 };
        app.hits.table_rows = Some(tr);
        app.hits.table_offset = 1; // row y=6 corresponds to r1
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tr.x + 3, // inside [■]
            row: tr.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(app.mode, Mode::ConfigTable { .. }));
        assert!(!app.selected.contains("p/r1"));

        // Config Table: click run name/row (outside checkbox) zooms into RunDetail
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tr.x + 12,
            row: tr.y + 1, // r2
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(app.mode, Mode::RunDetail { ref run_dir, from_table: true, .. } if run_dir == "p/r2"));

        // Main tab Runs sidebar: click checkbox toggles selection (accounting for runs_offset)
        app.mode = Mode::Workspace;
        app.hits.table_rows = None;
        let rl = Rect { x: 2, y: 5, width: 22, height: 10 };
        app.hits.runs_list = Some(rl);
        app.hits.runs_offset = 1; // y=5 -> r1 (currently unselected)
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rl.x + 3,
            row: rl.y,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.selected.contains("p/r1"));
    }

    #[test]
    fn plot_sections_group_and_fold() {
        let plots = vec![
            PlotPane::new("sys/gpu_util".into(), XAxis::Step),
            PlotPane::new("train/loss".into(), XAxis::Step),
            PlotPane::new("train/lr".into(), XAxis::Step),
            PlotPane::new("val/loss".into(), XAxis::Step),
            PlotPane::new("loss".into(), XAxis::Step),
            PlotPane::new("train/loss".into(), XAxis::Time),
        ];
        let groups = group_plot_sections(&plots);
        let names: Vec<&str> = groups.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(names, vec!["custom", "train", "val", "metrics", "sys"]);
        assert_eq!(groups[1].1, vec![1, 2]);

        let mut collapsed = BTreeSet::new();
        collapsed.insert("train".into());
        let rows = build_grid_rows(&plots, &collapsed, 2);
        assert!(rows.iter().any(|r| matches!(r, GridRow::Header { section, count: 2, folded: true } if section == "train")));
        assert!(!rows.iter().any(|r| matches!(r, GridRow::Plots(ids) if ids.contains(&1))));

        assert_eq!(parse_slash_command("/fold sys").unwrap(), SlashCmd::Fold(Some("sys".into())));
        assert_eq!(parse_slash_command("/unfold all").unwrap(), SlashCmd::Unfold(Some("all".into())));
        assert_eq!(parse_slash_command("/tensorboard ./tb_logs").unwrap(), SlashCmd::Tensorboard("./tb_logs".into()));
        assert_eq!(parse_slash_command("/tensor-board ./tb_logs").unwrap(), SlashCmd::Tensorboard("./tb_logs".into()));
        assert_eq!(parse_slash_command("/tb ./tb_logs").unwrap(), SlashCmd::Tensorboard("./tb_logs".into()));
        assert_eq!(parse_slash_command("/palette viridis").unwrap(), SlashCmd::Palette(Some("viridis".into())));
        assert_eq!(parse_slash_command("/vim on").unwrap(), SlashCmd::Vim(Some(true)));
        assert_eq!(parse_slash_command("/vim off").unwrap(), SlashCmd::Vim(Some(false)));

        // Arrow traversal across section headers + Enter fold/unfold
        let dir = env::temp_dir().join(format!("tt-tui-secnav-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        app.runs.push(RunInfo {
            run_dir: "p/r0".into(),
            project: "p".into(),
            id: "r0".into(),
            config: serde_json::json!({}),
            tags: vec![],
            summary: serde_json::json!({}),
            metrics: vec!["train/loss".into(), "val/loss".into()],
            media: vec![],
            status: "running".into(),
            attempts: 1,
            created_ms: 1,
            updated_ms: 1,
        });
        app.selected.insert("p/r0".into());
        app.plots = vec![
            PlotPane::new("train/loss".into(), XAxis::Step),
            PlotPane::new("val/loss".into(), XAxis::Step),
        ];
        app.mode = Mode::Workspace;
        app.focus = Focus::Grid;
        app.plot_idx = 0; // train/loss
        // Up from train/loss lands on "train" section header
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.focused_section.as_deref(), Some("train"));
        // Enter folds "train"
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.collapsed_sections.contains("train"));
        // Down from folded "train" header jumps directly to "val" header
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.focused_section.as_deref(), Some("val"));
        // Down from unfolded "val" header enters val/loss (plot_idx = 1)
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.focused_section, None);
        assert_eq!(app.plot_idx, 1);
        // Left from header returns to Sidebar
        app.focused_section = Some("val".into());
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.focus, Focus::Sidebar);
    }

    #[test]
    fn command_bar_history_recall() {
        let mut cfg = UserConfig::default();
        record_cmd_history(&mut cfg, "/theme midnight");
        record_cmd_history(&mut cfg, "/ema 0.9");
        record_cmd_history(&mut cfg, "/theme dracula");
        record_cmd_history(&mut cfg, "/ema 0.9"); // dedup: moved to the end
        record_cmd_history(&mut cfg, "/"); // ignored
        assert_eq!(cfg.cmd_history, vec!["/theme midnight", "/theme dracula", "/ema 0.9"]);

        let dir = env::temp_dir().join(format!("tt-tui-hist-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, cfg);
        let key = |app: &mut App, code| { app.handle_key(KeyEvent::new(code, KeyModifiers::NONE)); };
        app.cmd_mode = true;
        app.cmd_buf = "/".into();

        // ↑ walks back from newest to oldest and stops at the oldest
        key(&mut app, KeyCode::Up);
        assert_eq!(app.cmd_buf, "/ema 0.9");
        key(&mut app, KeyCode::Up);
        assert_eq!(app.cmd_buf, "/theme dracula");
        key(&mut app, KeyCode::Up);
        assert_eq!(app.cmd_buf, "/theme midnight");
        key(&mut app, KeyCode::Up);
        assert_eq!(app.cmd_buf, "/theme midnight");
        // ↓ walks forward and finally restores the draft
        key(&mut app, KeyCode::Down);
        assert_eq!(app.cmd_buf, "/theme dracula");
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Down);
        assert_eq!(app.cmd_buf, "/");
        assert!(app.hist_idx.is_none());

        // Prefix filter: "/th" + ↑ only visits /theme entries
        app.cmd_buf = "/th".into();
        app.ac_idx = 0;
        key(&mut app, KeyCode::Up);
        assert_eq!(app.cmd_buf, "/theme dracula");
        key(&mut app, KeyCode::Up);
        assert_eq!(app.cmd_buf, "/theme midnight");
        // Typing leaves history mode; the edited line is the new draft
        key(&mut app, KeyCode::Char('x'));
        assert!(app.hist_idx.is_none());
        assert_eq!(app.cmd_buf, "/theme midnightx");

        // Autocomplete keeps ↑ while its selection is below the top
        app.cmd_buf = "/".into();
        app.ac_idx = 2;
        key(&mut app, KeyCode::Up);
        assert_eq!(app.cmd_buf, "/");
        assert_eq!(app.ac_idx, 1);
        // Ctrl+P always recalls
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.cmd_buf, "/ema 0.9");
    }

    #[test]
    fn terminal_resize_bounds_and_degenerate_plot_zoom_safety() {
        // Tiny terminals trigger safe guard; viable terminals pass.
        assert!(is_terminal_too_small(20, 10));
        assert!(is_terminal_too_small(40, 7));
        assert!(is_terminal_too_small(0, 0));
        assert!(!is_terminal_too_small(24, 8));
        assert!(!is_terminal_too_small(120, 40));

        // Huge terminal (zoomed way out) caps Kitty pixel size <= 2400x1600 without zero/overflow.
        let theme = ThemeColors::from_theme(&get_theme("midnight"), false);
        let huge_kp = KittyPlot {
            rect: Rect { x: 0, y: 0, width: 400, height: 150 },
            series: vec![("r1".into(), vec![(0.0, 1.0), (10.0, 0.2)])],
            color_indices: vec![0],
            line_width_scale: 1.0,
            bounds: (0.0, 10.0, 0.0, 1.0),
            bg_rgb: theme.surface_rgb,
            selection_norm: None,
        };
        let (px_w, px_h, rgba) = render_rgba_plot(&huge_kp, &theme, (18, 36));
        assert!(px_w >= 64 && px_w <= 2400);
        assert!(px_h >= 48 && px_h <= 1600);
        assert_eq!(rgba.len(), px_w * px_h * 4);

        // Degenerate / NaN / Inf zoom ranges are rejected safely.
        assert_eq!(sanitize_zoom_range(f64::NAN, 1.0), None);
        assert_eq!(sanitize_zoom_range(0.0, f64::INFINITY), None);
        assert_eq!(sanitize_zoom_range(5.0, 5.0), None);
        assert_eq!(sanitize_zoom_range(5.0, 5.0 + 1e-12), None);
        assert_eq!(sanitize_zoom_range(10.0, 2.0), Some((2.0, 10.0)));

        // Degenerate bounds in render_rgba_plot_wh must not panic or divide by zero.
        let flat = render_rgba_plot_wh(64, 48, &huge_kp.series, (1.0, 1.0, 0.0, 0.0), (18, 18, 18), &theme, 0.52);
        assert_eq!(flat.len(), 64 * 48 * 4);
    }

    #[test]
    fn persistent_run_color_map_survives_live_resorts_and_new_runs() {
        let dir = env::temp_dir().join(format!("tt-tui-colors-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        let mk = |id: &str, created_ms: u64, updated_ms: u64| RunInfo {
            run_dir: format!("p/{id}"),
            project: "p".into(),
            id: id.into(),
            config: serde_json::json!({}),
            tags: vec![],
            summary: serde_json::json!({}),
            metrics: vec!["loss".into()],
            media: vec![],
            status: "running".into(),
            attempts: 1,
            created_ms,
            updated_ms,
        };
        app.runs = vec![mk("b", 200, 300), mk("a", 100, 200)];
        app.assign_run_colors();
        // Deterministic by created_ms: "a" (100) -> 0, "b" (200) -> 1
        assert_eq!(app.run_color_idx("p/a"), 0);
        assert_eq!(app.run_color_idx("p/b"), 1);

        // Live update re-sorts runs and adds a new run "c" at index 0
        app.runs = vec![mk("c", 300, 999), mk("a", 100, 500), mk("b", 200, 400)];
        app.assign_run_colors();
        assert_eq!(app.run_color_idx("p/a"), 0);
        assert_eq!(app.run_color_idx("p/b"), 1);
        assert_eq!(app.run_color_idx("p/c"), 2);
    }

    #[test]
    fn unselecting_run_hides_exclusive_metrics_and_sections() {
        let dir = env::temp_dir().join(format!("tt-tui-hide-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());
        let mk = |id: &str, metrics: &[&str]| RunInfo {
            run_dir: format!("p/{id}"),
            project: "p".into(),
            id: id.into(),
            config: serde_json::json!({}),
            tags: vec![],
            summary: serde_json::json!({}),
            metrics: metrics.iter().map(|s| s.to_string()).collect(),
            media: vec![],
            status: "finished".into(),
            attempts: 1,
            created_ms: 1,
            updated_ms: 1,
        };
        app.runs = vec![
            mk("r1", &["train/loss"]),
            mk("r2", &["train/loss", "eval/fid"]),
        ];
        app.selected.insert("p/r1".into());
        app.selected.insert("p/r2".into());
        app.sync_plots();

        let vis_both = app.visible_plot_indices();
        let secs_both: Vec<String> = group_plot_sections_filtered(&app.plots, Some(&vis_both))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(secs_both, vec!["train", "eval"]);

        // Hide r2 -> exclusive metric eval/fid and the entire "eval" section disappear.
        app.selected.remove("p/r2");
        app.clamp_visible_plot_focus();
        let vis_r1 = app.visible_plot_indices();
        let secs_r1: Vec<String> = group_plot_sections_filtered(&app.plots, Some(&vis_r1))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(secs_r1, vec!["train"]);
        assert_eq!(vis_r1.len(), 1);

        // Hide r1 too -> 0 visible panels.
        app.selected.remove("p/r1");
        app.clamp_visible_plot_focus();
        assert!(app.visible_plot_indices().is_empty());
    }

    #[test]
    fn refresh_indicator_grace_delay_and_semver_update_check() {
        // Under 800ms grace threshold, routine background refresh stays completely silent.
        assert!(!should_show_sync_indicator(None, false, false, false));
        assert!(!should_show_sync_indicator(Some(0), false, false, false));
        assert!(!should_show_sync_indicator(Some(799), false, false, false));
        // At/above 800ms, or explicit manual refresh / remote pull / video load -> shown.
        assert!(should_show_sync_indicator(Some(800), false, false, false));
        assert!(should_show_sync_indicator(Some(10), true, false, false));
        assert!(should_show_sync_indicator(None, false, true, false));
        assert!(should_show_sync_indicator(None, false, false, true));

        // Semver update comparison.
        assert!(is_newer_version("v0.1.3", "0.1.2"));
        assert!(is_newer_version("v0.2.0", "v0.1.9"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(is_newer_version("v0.1.3", "0.1.3-rc1"));
        assert!(!is_newer_version("v0.1.2", "0.1.2"));
        assert!(!is_newer_version("v0.1.1", "0.1.2"));
        assert!(!is_newer_version("v0.1.3-rc1", "0.1.3"));
        assert!(!is_newer_version("invalid", "0.1.2"));
    }

    #[test]
    fn terminal_twin_copy_png_respects_theme_zoom_ema_and_colors() {
        let dark = ThemeColors::from_theme(&get_theme("midnight"), false);
        let light = ThemeColors::from_theme(&get_theme("paper"), false);
        let series = vec![
            (
                "run-alpha".to_string(),
                (0..40).map(|i| (i as f64 * 100.0, 2.5 * (-0.05 * i as f64).exp() + 0.1)).collect::<Vec<_>>(),
            ),
            (
                "run-beta".to_string(),
                (0..40).map(|i| (i as f64 * 100.0, 2.2 * (-0.065 * i as f64).exp() + 0.08)).collect::<Vec<_>>(),
            ),
        ];
        let full_bounds = series_bounds(&series);
        let zoomed_bounds = (500.0, 2500.0, 0.2, 1.8);

        let png_dark = render_terminal_plot_png("train/loss", "step", &series, &[0, 1], full_bounds, 0.6, false, 1.0, &dark);
        let png_light = render_terminal_plot_png("train/loss", "step", &series, &[0, 1], full_bounds, 0.6, false, 1.0, &light);
        let png_zoomed = render_terminal_plot_png("train/loss", "step", &series, &[0, 1], zoomed_bounds, 0.6, true, 1.0, &dark);
        let png_recolored = render_terminal_plot_png("train/loss", "step", &series, &[3, 4], full_bounds, 0.6, false, 1.0, &dark);

        for png in [&png_dark, &png_light, &png_zoomed, &png_recolored] {
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert_eq!(&png[12..16], b"IHDR");
            // Verify 1600x1000 2x Retina dimensions in IHDR
            let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
            let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
            assert_eq!((w, h), (1600, 1000));
            assert!(png.windows(4).any(|w| w == b"IDAT"));
            assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        }
        assert_ne!(png_dark, png_light, "dark vs light theme must produce distinct PNGs");
        assert_ne!(png_dark, png_zoomed, "zoomed bounds/badge must produce distinct PNG");
        assert_ne!(png_dark, png_recolored, "run_color_map indices must affect rendered PNG");
        if let Ok(out_path) = env::var("TT_COPY_PREVIEW_PATH") {
            let _ = fs::write(out_path, &png_dark);
        }
    }

    #[test]
    fn line_width_scales_rasterized_curve_thickness_and_slash_cmd() {
        assert_eq!(parse_slash_command("/linewidth").unwrap(), SlashCmd::LineWidth(None));
        assert_eq!(parse_slash_command("/lw 1.5").unwrap(), SlashCmd::LineWidth(Some("1.5".into())));
        assert_eq!(parse_slash_command("/linewidth reset").unwrap(), SlashCmd::LineWidth(Some("reset".into())));

        let theme = ThemeColors::from_theme(&get_theme("midnight"), false);
        let mk_kp = |lw: f32| KittyPlot {
            rect: Rect { x: 0, y: 0, width: 20, height: 10 },
            series: vec![("r1".into(), vec![(0.0, 0.5), (1.0, 0.5)])],
            color_indices: vec![0],
            line_width_scale: lw,
            bounds: (0.0, 1.0, 0.0, 1.0),
            bg_rgb: theme.surface_rgb,
            selection_norm: None,
        };
        let kp_thin = mk_kp(0.5);
        let kp_thick = mk_kp(2.0);
        // Hash must differ when line_width changes so cache invalidates immediately.
        assert_ne!(
            compute_single_plot_hash(&kp_thin, &theme, (16, 32), 1),
            compute_single_plot_hash(&kp_thick, &theme, (16, 32), 1),
        );
        let (pw, ph, rgba_thin) = render_rgba_plot(&kp_thin, &theme, (16, 32));
        let (_, _, rgba_thick) = render_rgba_plot(&kp_thick, &theme, (16, 32));
        let line_rgb = theme.series_rgb(0);
        let count_painted = |buf: &[u8]| -> usize {
            (0..ph)
                .filter(|&y| {
                    let off = (y * pw + pw / 2) * 4;
                    (buf[off], buf[off + 1], buf[off + 2]) == line_rgb
                })
                .count()
        };
        let thin_px = count_painted(&rgba_thin);
        let thick_px = count_painted(&rgba_thick);
        assert!(thin_px >= 1 && thick_px > thin_px, "expected thick ({thick_px}) > thin ({thin_px})");
    }

    #[test]
    fn runs_sorted_newest_top_oldest_bottom_and_stable_on_live_update() {
        let mk = |id: &str, created_ms: u64, updated_ms: u64| RunInfo {
            run_dir: format!("p/{id}"),
            project: "p".into(),
            id: id.into(),
            config: serde_json::json!({}),
            tags: vec![],
            summary: serde_json::json!({}),
            metrics: vec!["loss".into()],
            media: vec![],
            status: "running".into(),
            attempts: 1,
            created_ms,
            updated_ms,
        };
        let mut runs = vec![
            mk("old-run", 1_000, 9_999),
            mk("new-run", 3_000, 3_050),
            mk("mid-run", 2_000, 5_000),
        ];
        sort_runs_newest_first(&mut runs);
        let ids: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["new-run", "mid-run", "old-run"]);

        // Live update: old-run logs new steps and jumps to the largest updated_ms — order must NOT change.
        runs[2].updated_ms = 999_999;
        sort_runs_newest_first(&mut runs);
        let ids_after: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids_after, vec!["new-run", "mid-run", "old-run"]);
    }

    #[test]
    fn ssh_dirs_view_filters_by_path_and_puts_the_newest_first() {
        let dir = |dir: &str, modified_s| RunDir { dir: dir.into(), runs: 1, native: true, tensorboard: false, modified_s };
        let dirs = [dir("a/runs", 10), dir("b/Kiwi/runs", 30), dir("c/kiwi/tb", 20)];
        let names = |query: &str| -> Vec<&str> {
            ssh_dirs_view(&dirs, query).iter().map(|d| d.dir.as_str()).collect()
        };

        assert_eq!(names(""), ["b/Kiwi/runs", "c/kiwi/tb", "a/runs"]);
        assert_eq!(names("kiwi"), ["b/Kiwi/runs", "c/kiwi/tb"]);
        assert!(names("nothing").is_empty());
    }

    #[test]
    fn ssh_dir_picker_takes_hotkey_letters_as_search_and_opens_after_listing() {
        let dir = env::temp_dir().join(format!("tt-tui-ssh-dirs-{}", std::process::id()));
        let mut app = App::new(SourceManager::new_local(dir, None, 3), None, UserConfig::default());
        let found = |dir: &str, modified_s| RunDir { dir: dir.into(), runs: 1, native: true, tensorboard: false, modified_s };
        let press = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));

        // The listing of a host given without a directory opens the picker, newest first.
        let (tx, rx) = mpsc::channel();
        app.ssh_dirs_rx = Some(rx);
        tx.send(("host".to_string(), vec![found("a/quiet", 10), found("b/runs", 20)])).unwrap();
        assert!(app.poll_background());
        assert!(matches!(&app.mode, Mode::SshDirs { idx: 0, .. }));

        // q quits, m toggles the mouse and / opens the command bar elsewhere: here they are typed.
        for c in ['q', 'm', '/'] {
            assert!(!press(&mut app, KeyCode::Char(c)));
        }
        assert!(matches!(&app.mode, Mode::SshDirs { query, .. } if query == "qm/"));
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Down);
        assert!(matches!(&app.mode, Mode::SshDirs { query, idx: 0, .. } if query == "q"));

        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Home));
    }

    #[test]
    fn ssh_noninteractive_probe_skips_auth_modal_on_success_and_shows_error_modal_on_hard_error() {
        let dir = env::temp_dir().join(format!("tt-tui-ssh-probe-{}", std::process::id()));
        let src = SourceManager::new_local(dir, None, 3);
        let mut app = App::new(src, None, UserConfig::default());

        // Case 1: Hard SSH error (e.g. DNS failure) -> opens ErrorModal, never SshAuth
        let (tx, rx) = mpsc::channel();
        app.ssh_probe_rx = Some(rx);
        tx.send((
            "badhost:/runs".into(),
            String::new(),
            Err("ssh: Could not resolve hostname badhost".into()),
        ))
        .unwrap();
        assert!(app.poll_background());
        assert!(matches!(app.mode, Mode::ErrorModal { .. }));
        assert!(app.ssh_auth.is_none());
        assert_eq!(
            app.ssh_connect_error.as_deref(),
            Some("ssh: Could not resolve hostname badhost")
        );

        // Case 2: Silent key/agent success (Ok(true)) -> skips SshAuth modal completely
        app.mode = Mode::Home;
        app.ssh_connect_error = None;
        let (tx2, rx2) = mpsc::channel();
        app.ssh_probe_rx = Some(rx2);
        app.config.sync_media = None;
        tx2.send(("goodhost:/runs".into(), String::new(), Ok(true))).unwrap();
        assert!(app.poll_background());
        assert!(app.mode != Mode::SshAuth);
        assert!(app.ssh_auth.is_none());
        assert!(app.media_check_rx.is_some());
    }

    #[test]
    fn kitty_auto_detect_env_and_tty_probe_response() {
        // Fast env detection: recognizes herdr, GHOSTTY_RESOURCES_DIR, ghostty, kitty, wezterm
        assert!(detect_kitty_graphics_from_env("herdr", "xterm-256color", "", ""));
        assert!(detect_kitty_graphics_from_env("", "xterm-herdr", "", ""));
        assert!(detect_kitty_graphics_from_env("", "xterm-256color", "", "/Applications/Ghostty.app/Contents/Resources"));
        assert!(detect_kitty_graphics_from_env("ghostty", "xterm-256color", "", ""));
        assert!(detect_kitty_graphics_from_env("", "xterm-256color", "1", ""));
        // Inconclusive SSH env (xterm-256color, no TERM_PROGRAM) -> false from env (triggers TTY probe)
        assert!(!detect_kitty_graphics_from_env("", "xterm-256color", "", ""));
        // Basic terminals are ALWAYS blocked even if stray vars are present
        assert!(!detect_kitty_graphics_from_env("Apple_Terminal", "xterm-256color", "1", "/ghostty"));
        assert!(!detect_kitty_graphics_from_env("", "dumb", "1", "/ghostty"));

        // TTY Kitty Graphics protocol probe response parsing + DA1 completion
        let ok_reply = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c";
        assert!(parse_kitty_probe_response(ok_reply));
        assert!(da1_response_complete(ok_reply));

        let da1_only = b"\x1b[?62;22c";
        assert!(!parse_kitty_probe_response(da1_only));
        assert!(da1_response_complete(da1_only));

        assert!(!parse_kitty_probe_response(b""));
        assert!(!parse_kitty_probe_response(b"\x1b_Gi=31;EINVAL:bad\x1b\\\x1b[?62;c"));
        assert!(!da1_response_complete(b"\x1b_Gi=31;OK\x1b\\"));
    }
}
