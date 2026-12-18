use crate::crypto::{hex_encode, MasterKey};
use crate::reader::{Point, RunInfo, Store};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, thread};

pub(crate) const PALETTE: [(u8, u8, u8); 6] = [
    (37, 99, 235),  // #2563eb cobalt
    (217, 95, 54),  // #d95f36 terracotta
    (13, 148, 136), // #0d9488 teal
    (124, 58, 237), // #7c3aed violet
    (202, 138, 4),  // #ca8a04 ochre
    (190, 24, 93),  // #be185d crimson
];

#[derive(Clone, Copy)]
pub(crate) struct Style {
    pub(crate) color: bool,
}

impl Style {
    pub(crate) fn new(no_color_flag: bool) -> Self {
        let env_no_color = env::var("NO_COLOR").map(|v| !v.is_empty()).unwrap_or(false);
        Self {
            color: !no_color_flag && !env_no_color,
        }
    }

    pub(crate) fn rgb(&self, r: u8, g: u8, b: u8, text: &str) -> String {
        if self.color {
            format!("\x1b[38;2;{r};{g};{b}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub(crate) fn dim(&self, text: &str) -> String {
        if self.color {
            format!("\x1b[2m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub(crate) fn series(&self, idx: usize, text: &str) -> String {
        let (r, g, b) = PALETTE[idx % PALETTE.len()];
        self.rgb(r, g, b, text)
    }

    pub(crate) fn status(&self, s: &str) -> String {
        match s {
            "running" => self.rgb(13, 148, 136, s),
            "preempted" => self.rgb(202, 138, 4, s),
            "crashed" => self.rgb(190, 24, 93, s),
            _ => s.to_string(),
        }
    }
}

pub(crate) struct BrailleCanvas {
    cols: usize,
    rows: usize,
    cells: Vec<u8>,
    colors: Vec<Option<u8>>,
}

impl BrailleCanvas {
    pub(crate) fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(4);
        let rows = rows.max(2);
        let n = cols * rows;
        Self {
            cols,
            rows,
            cells: vec![0; n],
            colors: vec![None; n],
        }
    }

    pub(crate) fn px_width(&self) -> usize {
        self.cols * 2
    }

    pub(crate) fn px_height(&self) -> usize {
        self.rows * 4
    }

    pub(crate) fn set(&mut self, x: usize, y: usize, color_idx: u8) {
        if x >= self.px_width() || y >= self.px_height() {
            return;
        }
        let cx = x / 2;
        let cy = y / 4;
        let dx = x % 2;
        let dy = y % 4;
        let bit: u8 = match (dx, dy) {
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
        let idx = cy * self.cols + cx;
        self.cells[idx] |= bit;
        self.colors[idx] = Some(color_idx);
    }

    pub(crate) fn draw_line(&mut self, x0: isize, y0: isize, x1: isize, y1: isize, color_idx: u8) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let (mut x, mut y) = (x0, y0);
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

    pub(crate) fn render_row(&self, row: usize, style: Style) -> String {
        let mut out = String::with_capacity(self.cols * 4);
        for col in 0..self.cols {
            let idx = row * self.cols + col;
            let bits = self.cells[idx];
            let ch = char::from_u32(0x2800 + bits as u32).unwrap_or(' ');
            if bits == 0 {
                out.push(' ');
            } else if let Some(ci) = self.colors[idx] {
                let mut buf = [0u8; 4];
                out.push_str(&style.series(ci as usize, ch.encode_utf8(&mut buf)));
            } else {
                out.push(ch);
            }
        }
        out
    }
}

pub(crate) fn sparkline(values: &[f64], width: usize) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() || width == 0 {
        return "-".to_string();
    }
    let samples: Vec<f64> = if finite.len() <= width {
        finite
    } else {
        (0..width)
            .map(|i| {
                let a = i * finite.len() / width;
                let b = ((i + 1) * finite.len() / width).max(a + 1).min(finite.len());
                let sum: f64 = finite[a..b].iter().sum();
                sum / (b - a) as f64
            })
            .collect()
    };
    let min = samples.iter().copied().fold(f64::INFINITY, f64::min);
    let max = samples.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = max - min;
    samples
        .into_iter()
        .map(|v| {
            let idx = if span <= 0.0 {
                3
            } else {
                (((v - min) / span) * 7.0).round().clamp(0.0, 7.0) as usize
            };
            BARS[idx]
        })
        .collect()
}

pub(crate) fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "nan".to_string();
    }
    let a = v.abs();
    if a == 0.0 {
        "0".to_string()
    } else if !(1e-3..1e5).contains(&a) {
        format!("{v:.2e}")
    } else if a >= 100.0 {
        format!("{v:.1}")
    } else if a >= 1.0 {
        format!("{v:.3}")
    } else {
        format!("{v:.4}")
    }
}

pub(crate) fn fmt_age(ms: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = now.saturating_sub(ms) / 1000;
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

pub(crate) fn flatten_json(val: &Value, prefix: &str, out: &mut BTreeMap<String, String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten_json(v, &key, out);
            }
        }
        other => {
            if !prefix.is_empty() {
                let s = match other {
                    Value::String(s) => s.clone(),
                    _ => other.to_string(),
                };
                out.insert(prefix.to_string(), s);
            }
        }
    }
}

pub(crate) fn default_dir() -> PathBuf {
    env::var("TINYTRACK_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./runs"))
}

pub(crate) fn load_store(dir: &PathBuf) -> Result<Store, String> {
    let key = MasterKey::from_env_or_file(None).map_err(|e| format!("key error: {e}"))?;
    let mut store = Store::new(dir.clone(), key);
    store
        .refresh()
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
    Ok(store)
}

pub(crate) fn resolve_run<'a>(runs: &'a [RunInfo], query: &str) -> Result<&'a RunInfo, String> {
    if let Some(r) = runs
        .iter()
        .find(|r| r.run_dir == query || r.id == query || format!("{}/{}", r.project, r.id) == query)
    {
        return Ok(r);
    }
    let matches: Vec<&RunInfo> = runs
        .iter()
        .filter(|r| r.id.starts_with(query) || r.run_dir.starts_with(query))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(format!("run not found: {query}")),
        _ => Err(format!("ambiguous run '{query}' ({} matches)", matches.len())),
    }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        s.to_string()
    } else if max > 1 {
        let mut t: String = chars[..max - 1].iter().collect();
        t.push('…');
        t
    } else {
        "…".to_string()
    }
}

pub(crate) fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let mut out_path = env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".tinytrack.key"))
        .unwrap_or_else(|| PathBuf::from(".tinytrack.key"));
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out_path = PathBuf::from(args.get(i).ok_or("--out requires a path")?);
            }
            "--force" => force = true,
            other => return Err(format!("unknown flag for keygen: {other}")),
        }
        i += 1;
    }

    if out_path.exists() && !force {
        return Err(format!(
            "key file {} already exists (pass --force to overwrite)",
            out_path.display()
        ));
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create dir: {e}"))?;
        }
    }

    let key = MasterKey::random();
    let hex = format!("{}\n", hex_encode(&key.0));

    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&out_path)
        .map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
    file.write_all(hex.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(0o600));
    }

    println!("Wrote 32-byte key to {}", out_path.display());
    println!("export TINYTRACK_KEY_FILE={}", out_path.display());
    Ok(())
}

fn cmd_ls(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut project: Option<String> = None;
    let mut json = false;
    let mut no_color = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--project" => {
                i += 1;
                project = Some(args.get(i).ok_or("--project requires a value")?.clone());
            }
            "--json" => json = true,
            "--no-color" => no_color = true,
            other => return Err(format!("unknown flag for ls: {other}")),
        }
        i += 1;
    }

    let store = load_store(&dir)?;
    let mut runs = store.list_runs();
    if let Some(ref p) = project {
        runs.retain(|r| &r.project == p);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&runs).unwrap());
        return Ok(());
    }
    let style = Style::new(no_color);
    if runs.is_empty() {
        println!("No runs found in {}", dir.display());
        return Ok(());
    }

    println!(
        "{}",
        style.dim(&format!(
            "{:<14} {:<20} {:<10} {:>3} {:>7} {:<24} {:>8}",
            "PROJECT", "ID", "STATUS", "ATT", "METRICS", "SUMMARY", "UPDATED"
        ))
    );
    println!("{}", style.dim(&"─".repeat(92)));
    for r in &runs {
        let mut flat_sum = BTreeMap::new();
        flatten_json(&r.summary, "", &mut flat_sum);
        let sum_str = flat_sum
            .iter()
            .take(2)
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        let status_padded = format!("{:<10}", r.status);
        println!(
            "{:<14} {:<20} {} {:>3} {:>7} {:<24} {:>8}",
            truncate(&r.project, 14),
            truncate(&r.id, 20),
            style.status(&status_padded),
            r.attempts,
            r.metrics.len(),
            truncate(&sum_str, 24),
            fmt_age(r.updated_ms),
        );
    }
    Ok(())
}

fn cmd_show(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut json = false;
    let mut no_color = false;
    let mut target: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--json" => json = true,
            "--no-color" => no_color = true,
            s if !s.starts_with('-') && target.is_none() => target = Some(s.to_string()),
            other => return Err(format!("unknown arg for show: {other}")),
        }
        i += 1;
    }
    let query = target.ok_or("usage: tinytrack show <run_id_or_dir> [--dir PATH] [--json]")?;
    let store = load_store(&dir)?;
    let runs = store.list_runs();
    let run = resolve_run(&runs, &query)?;

    let mut metric_rows = Vec::new();
    for m in &run.metrics {
        let map = store.query_series(std::slice::from_ref(&run.run_dir), m, 256, 0.0, false);
        let pts = map.get(&run.run_dir).map(Vec::as_slice).unwrap_or(&[]);
        let vals: Vec<f64> = pts.iter().map(|p| p.value).filter(|v| v.is_finite()).collect();
        let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
        let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let last = vals.last().copied().unwrap_or(f64::NAN);
        let spark = sparkline(&vals, 16);
        metric_rows.push((m.clone(), min, last, max, spark, pts.len()));
    }

    if json {
        let stats: Vec<Value> = metric_rows
            .iter()
            .map(|(m, min, last, max, spark, n)| {
                serde_json::json!({
                    "metric": m, "min": min, "last": last, "max": max, "points": n, "sparkline": spark
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "run": run, "metric_stats": stats })).unwrap()
        );
        return Ok(());
    }

    let style = Style::new(no_color);
    let title = format!(" {}/{} ", run.project, run.id);
    let bar = "─".repeat(64usize.saturating_sub(title.chars().count()));
    println!("{}{}{}", style.dim("┌─"), title, style.dim(&format!("{bar}┐")));
    println!(
        "{} status={}  attempts={}  updated={}  dir={}",
        style.dim("│"),
        style.status(&run.status),
        run.attempts,
        fmt_age(run.updated_ms),
        style.dim(&run.run_dir)
    );
    println!("{}", style.dim(&format!("└{}┘", "─".repeat(65))));

    let mut cfg = BTreeMap::new();
    flatten_json(&run.config, "", &mut cfg);
    if !cfg.is_empty() {
        println!("\n{}", style.dim("CONFIG"));
        for (k, v) in &cfg {
            println!("  {:<24} {}", k, v);
        }
    }

    if !metric_rows.is_empty() {
        println!(
            "\n{}",
            style.dim(&format!(
                "{:<24} {:>10} {:>10} {:>10}  {}",
                "METRIC", "MIN", "LAST", "MAX", "TREND"
            ))
        );
        println!("{}", style.dim(&"─".repeat(76)));
        for (idx, (m, min, last, max, spark, _)) in metric_rows.iter().enumerate() {
            println!(
                "{:<24} {:>10} {:>10} {:>10}  {}",
                truncate(m, 24),
                fmt_num(*min),
                fmt_num(*last),
                fmt_num(*max),
                style.series(idx, spark),
            );
        }
    }
    Ok(())
}

fn render_plot(
    store: &Store,
    metric: &str,
    run_filters: &[String],
    ema: f64,
    width: usize,
    height: usize,
    show_preempted: bool,
    style: Style,
) -> Result<(), String> {
    let all_runs = store.list_runs();
    let selected: Vec<&RunInfo> = if run_filters.is_empty() {
        all_runs
            .iter()
            .filter(|r| r.metrics.iter().any(|m| m == metric))
            .take(6)
            .collect()
    } else {
        let mut out = Vec::with_capacity(run_filters.len());
        for q in run_filters {
            out.push(resolve_run(&all_runs, q)?);
        }
        out
    };

    if selected.is_empty() {
        println!("No runs contain metric '{metric}'.");
        return Ok(());
    }

    let run_dirs: Vec<String> = selected.iter().map(|r| r.run_dir.clone()).collect();
    let series_map = store.query_series(&run_dirs, metric, width * 2, ema, show_preempted);

    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;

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
        println!("No finite points for '{metric}'.");
        return Ok(());
    }
    if (x_max - x_min).abs() < 1e-12 {
        x_max = x_min + 1.0;
    }
    if (y_max - y_min).abs() < 1e-12 {
        let pad = (y_min.abs() * 0.1).max(1.0);
        y_min -= pad;
        y_max += pad;
    }

    let width = width.max(4);
    let height = height.max(2);
    let mut canvas = BrailleCanvas::new(width, height);
    let pw = (canvas.px_width() - 1) as f64;
    let ph = (canvas.px_height() - 1) as f64;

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
            } else if x >= 0 && y >= 0 {
                canvas.set(x as usize, y as usize, idx as u8);
            }
            prev = Some((x, y));
        }
        let last_str = pts.last().map(|p| fmt_num(p.value)).unwrap_or_else(|| "-".into());
        legend.push((idx, r.id.clone(), last_str));
    }

    println!(
        "{}  {}",
        metric,
        style.dim(&format!(
            "ema={ema:.2}  runs={}{}",
            selected.len(),
            if show_preempted { "  +preempted" } else { "" }
        ))
    );
    let mid_row = height / 2;
    let y_mid = (y_min + y_max) * 0.5;
    for row in 0..height {
        let label = if row == 0 {
            fmt_num(y_max)
        } else if row == mid_row {
            fmt_num(y_mid)
        } else if row + 1 == height {
            fmt_num(y_min)
        } else {
            String::new()
        };
        let y_col = if label.is_empty() {
            " ".repeat(10)
        } else {
            style.dim(&format!("{label:>10}"))
        };
        println!("{} {}{}", y_col, style.dim("│"), canvas.render_row(row, style));
    }
    println!(
        "{} {}{}",
        " ".repeat(10),
        style.dim("└"),
        style.dim(&"─".repeat(width))
    );
    let x_left = format!("{}", x_min as u64);
    let x_right = format!("{}", x_max as u64);
    let pad = width.saturating_sub(x_left.len() + x_right.len());
    println!(
        "{}{}{}{}",
        " ".repeat(12),
        style.dim(&x_left),
        " ".repeat(pad),
        style.dim(&x_right)
    );

    let legend_line = legend
        .iter()
        .map(|(idx, id, last)| format!("{} {} {}", style.series(*idx, "●"), id, style.dim(&format!("({last})"))))
        .collect::<Vec<_>>()
        .join("   ");
    println!("{legend_line}");
    Ok(())
}

fn cmd_plot(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut metric: Option<String> = None;
    let mut run_filters: Vec<String> = Vec::new();
    let mut ema: f64 = 0.0;
    let mut width: usize = 72;
    let mut height: usize = 18;
    let mut show_preempted = false;
    let mut watch: Option<f64> = None;
    let mut no_color = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--runs" => {
                i += 1;
                let v = args.get(i).ok_or("--runs requires a comma list")?;
                run_filters = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "--ema" => {
                i += 1;
                ema = args.get(i).and_then(|v| v.parse().ok()).ok_or("invalid --ema")?;
            }
            "--width" => {
                i += 1;
                width = args.get(i).and_then(|v| v.parse().ok()).ok_or("invalid --width")?;
            }
            "--height" => {
                i += 1;
                height = args.get(i).and_then(|v| v.parse().ok()).ok_or("invalid --height")?;
            }
            "--watch" => {
                i += 1;
                watch = Some(args.get(i).and_then(|v| v.parse().ok()).ok_or("invalid --watch")?);
            }
            "--show-preempted" => show_preempted = true,
            "--no-color" => no_color = true,
            s if !s.starts_with('-') && metric.is_none() => metric = Some(s.to_string()),
            other => return Err(format!("unknown arg for plot: {other}")),
        }
        i += 1;
    }

    let metric = metric.ok_or("usage: tinytrack plot <metric> [--dir PATH] [--runs r1,r2] [--ema 0.0] [--watch SECS]")?;
    let style = Style::new(no_color);
    let mut store = load_store(&dir)?;

    match watch {
        Some(secs) if secs > 0.0 => loop {
            print!("\x1b[2J\x1b[H");
            let _ = store.refresh();
            render_plot(&store, &metric, &run_filters, ema, width, height, show_preempted, style)?;
            thread::sleep(Duration::from_secs_f64(secs));
        },
        _ => render_plot(&store, &metric, &run_filters, ema, width, height, show_preempted, style),
    }
}

fn cmd_diff(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut show_all = false;
    let mut json = false;
    let mut no_color = false;
    let mut targets: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--all" => show_all = true,
            "--json" => json = true,
            "--no-color" => no_color = true,
            s if !s.starts_with('-') => targets.push(s.to_string()),
            other => return Err(format!("unknown arg for diff: {other}")),
        }
        i += 1;
    }
    if targets.len() < 2 {
        return Err("usage: tinytrack diff <run1> <run2> [...] [--dir PATH] [--all] [--json]".into());
    }
    let store = load_store(&dir)?;
    let all_runs = store.list_runs();
    let mut runs = Vec::with_capacity(targets.len());
    for q in &targets {
        runs.push(resolve_run(&all_runs, q)?);
    }

    let mut flat_cfgs: Vec<BTreeMap<String, String>> = Vec::new();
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

    let mut cfg_rows: Vec<(String, Vec<String>)> = Vec::new();
    for k in cfg_keys {
        let vals: Vec<String> = flat_cfgs
            .iter()
            .map(|m| m.get(&k).cloned().unwrap_or_else(|| "-".to_string()))
            .collect();
        let differs = vals.iter().any(|v| v != &vals[0]);
        if show_all || differs {
            cfg_rows.push((k, vals));
        }
    }

    let run_dirs: Vec<String> = runs.iter().map(|r| r.run_dir.clone()).collect();
    let mut metric_rows: Vec<(String, Vec<String>)> = Vec::new();
    for mk in metric_keys {
        let map = store.query_series(&run_dirs, &mk, 0, 0.0, false);
        let vals: Vec<String> = run_dirs
            .iter()
            .map(|rd| {
                map.get(rd)
                    .and_then(|pts| pts.last())
                    .map(|p| fmt_num(p.value))
                    .unwrap_or_else(|| "-".to_string())
            })
            .collect();
        metric_rows.push((mk, vals));
    }

    if json {
        let out = serde_json::json!({
            "runs": runs.iter().map(|r| &r.id).collect::<Vec<_>>(),
            "config": cfg_rows.iter().map(|(k, v)| (k, v)).collect::<BTreeMap<_, _>>(),
            "metrics": metric_rows.iter().map(|(k, v)| (k, v)).collect::<BTreeMap<_, _>>(),
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(());
    }

    let style = Style::new(no_color);
    let col_w = 16;
    print!("{}", style.dim(&format!("{:<24}", "KEY")));
    for (idx, r) in runs.iter().enumerate() {
        let col = format!("{:<col_w$}", truncate(&r.id, col_w));
        print!(" {}", style.series(idx, &col));
    }
    println!("\n{}", style.dim(&"─".repeat(24 + runs.len() * (col_w + 1))));

    if cfg_rows.is_empty() {
        println!("{}", style.dim("(all config keys identical; pass --all to view)"));
    } else {
        for (k, vals) in &cfg_rows {
            print!("{:<24}", truncate(k, 24));
            for v in vals {
                print!(" {:<col_w$}", truncate(v, col_w));
            }
            println!();
        }
    }

    if !metric_rows.is_empty() {
        println!("\n{}", style.dim("LATEST METRICS"));
        println!("{}", style.dim(&"─".repeat(24 + runs.len() * (col_w + 1))));
        for (k, vals) in &metric_rows {
            print!("{:<24}", truncate(k, 24));
            for v in vals {
                print!(" {:<col_w$}", truncate(v, col_w));
            }
            println!();
        }
    }
    Ok(())
}

fn cmd_export(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut format = "tsv".to_string();
    let mut show_preempted = false;
    let mut pos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--format" => {
                i += 1;
                format = args.get(i).ok_or("--format requires tsv|jsonl")?.clone();
            }
            "--show-preempted" => show_preempted = true,
            s if !s.starts_with('-') => pos.push(s.to_string()),
            other => return Err(format!("unknown arg for export: {other}")),
        }
        i += 1;
    }
    if pos.len() != 2 {
        return Err("usage: tinytrack export <run> <metric> [--dir PATH] [--format tsv|jsonl] [--show-preempted]".into());
    }
    let store = load_store(&dir)?;
    let runs = store.list_runs();
    let run = resolve_run(&runs, &pos[0])?;
    let map = store.query_series(std::slice::from_ref(&run.run_dir), &pos[1], 0, 0.0, show_preempted);
    let pts = map.get(&run.run_dir).map(Vec::as_slice).unwrap_or(&[]);

    match format.as_str() {
        "tsv" => {
            println!("step\twall_ms\tvalue");
            for p in pts {
                println!("{}\t{}\t{}", p.step, p.wall_ms, p.value);
            }
        }
        "jsonl" => {
            for p in pts {
                println!("{}", serde_json::to_string(p).unwrap());
            }
        }
        other => return Err(format!("unsupported format '{other}' (expected tsv or jsonl)")),
    }
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home).join(rest);
            }
        }
    }
    PathBuf::from(path)
}

/// Render a standalone themed SVG line chart for one or more runs.
pub fn render_plot_svg(
    title: &str,
    metric: &str,
    series: &[(String, Vec<Point>)],
    theme: &crate::theme::Theme,
    ema: f64,
) -> String {
    let w = 840.0_f64;
    let h = 460.0_f64;
    let pad_l = 76.0_f64;
    let pad_r = 28.0_f64;
    let pad_t = 58.0_f64;
    let pad_b = 74.0_f64;
    let pw = w - pad_l - pad_r;
    let ph = h - pad_t - pad_b;

    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for (_, pts) in series {
        for p in pts {
            if p.value.is_finite() {
                x_min = x_min.min(p.step as f64);
                x_max = x_max.max(p.step as f64);
                y_min = y_min.min(p.value);
                y_max = y_max.max(p.value);
            }
        }
    }
    if !x_min.is_finite() || !y_min.is_finite() {
        x_min = 0.0;
        x_max = 1.0;
        y_min = 0.0;
        y_max = 1.0;
    }
    if (x_max - x_min).abs() < 1e-12 {
        x_max = x_min + 1.0;
    }
    if (y_max - y_min).abs() < 1e-12 {
        let pad = (y_min.abs() * 0.1).max(1.0);
        y_min -= pad;
        y_max += pad;
    }

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n"
    ));
    // The size is written in pixels: macOS `sips`, which makes the PNG when `rsvg-convert` is missing, reads
    // `100%` as 100 px and leaves the rest of the plot without a background.
    svg.push_str(&format!(
        "  <rect width=\"{w}\" height=\"{h}\" fill=\"{}\" rx=\"{}\"/>\n",
        xml_escape(&theme.bg),
        theme.radius_px.min(8)
    ));
    let heading = if title.trim().is_empty() { metric } else { title };
    svg.push_str(&format!(
        "  <text x=\"{pad_l}\" y=\"32\" fill=\"{}\" font-family=\"{}\" font-size=\"15\">{}</text>\n",
        xml_escape(&theme.fg),
        xml_escape(&theme.font),
        xml_escape(heading)
    ));
    svg.push_str(&format!(
        "  <text x=\"{}\" y=\"32\" text-anchor=\"end\" fill=\"{}\" font-family=\"{}\" font-size=\"12\">ema={ema:.2}</text>\n",
        w - pad_r,
        xml_escape(&theme.muted),
        xml_escape(&theme.plot_font)
    ));

    // Horizontal gridlines + Y-axis labels
    for i in 0..=4 {
        let frac = i as f64 / 4.0;
        let y = pad_t + ph * frac;
        let val = y_max - (y_max - y_min) * frac;
        svg.push_str(&format!(
            "  <line x1=\"{pad_l:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"{}\" stroke-width=\"1\"/>\n",
            w - pad_r,
            xml_escape(&theme.border)
        ));
        svg.push_str(&format!(
            "  <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"{}\" font-family=\"{}\" font-size=\"11\">{}</text>\n",
            pad_l - 8.0,
            y + 4.0,
            xml_escape(&theme.muted),
            xml_escape(&theme.plot_font),
            xml_escape(&fmt_num(val))
        ));
    }

    // X-axis labels
    for i in 0..=4 {
        let frac = i as f64 / 4.0;
        let x = pad_l + pw * frac;
        let step = (x_min + (x_max - x_min) * frac).round() as u64;
        svg.push_str(&format!(
            "  <text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{}\" font-family=\"{}\" font-size=\"11\">{step}</text>\n",
            pad_t + ph + 18.0,
            xml_escape(&theme.muted),
            xml_escape(&theme.plot_font)
        ));
    }

    // Series polylines
    let default_pal = ["#60a5fa", "#fb923c", "#2dd4bf", "#c084fc", "#facc15", "#f472b6"];
    let pal_len = theme.palette.len().max(1);
    for (idx, (_, pts)) in series.iter().enumerate() {
        let color = theme
            .palette
            .get(idx % pal_len)
            .map(String::as_str)
            .unwrap_or(default_pal[idx % default_pal.len()]);
        let dash_attr = crate::theme::LineStyle::for_index(idx, pal_len)
            .svg_dasharray()
            .map(|d| format!(" stroke-dasharray=\"{d}\""))
            .unwrap_or_default();
        let mut coords = String::new();
        for p in pts {
            if !p.value.is_finite() {
                continue;
            }
            let x = pad_l + ((p.step as f64 - x_min) / (x_max - x_min)) * pw;
            let y = pad_t + ph - ((p.value - y_min) / (y_max - y_min)) * ph;
            if !coords.is_empty() {
                coords.push(' ');
            }
            coords.push_str(&format!("{x:.1},{y:.1}"));
        }
        if !coords.is_empty() {
            svg.push_str(&format!(
                "  <polyline fill=\"none\" stroke=\"{}\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"{dash_attr} points=\"{coords}\"/>\n",
                xml_escape(color)
            ));
        }
    }

    // Legend
    let mut lx = pad_l;
    let ly = h - 22.0;
    for (idx, (id, pts)) in series.iter().take(6).enumerate() {
        let color = theme
            .palette
            .get(idx % theme.palette.len().max(1))
            .map(String::as_str)
            .unwrap_or(default_pal[idx % default_pal.len()]);
        let last = pts
            .iter()
            .rev()
            .find(|p| p.value.is_finite())
            .map(|p| fmt_num(p.value))
            .unwrap_or_else(|| "-".into());
        let label = format!("{id} ({last})");
        svg.push_str(&format!(
            "  <circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"4\" fill=\"{}\"/>\n",
            lx + 4.0,
            ly - 4.0,
            xml_escape(color)
        ));
        svg.push_str(&format!(
            "  <text x=\"{:.1}\" y=\"{ly:.1}\" fill=\"{}\" font-family=\"{}\" font-size=\"11\">{}</text>\n",
            lx + 13.0,
            xml_escape(&theme.fg),
            xml_escape(&theme.plot_font),
            xml_escape(&label)
        ));
        lx += (label.len() as f64 * 6.8 + 28.0).max(96.0);
        if lx > w - pad_r - 80.0 {
            break;
        }
    }

    svg.push_str("</svg>\n");
    svg
}

fn cmd_query(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut metric: Option<String> = None;
    let mut run_filters: Vec<String> = Vec::new();
    let mut ema: f64 = 0.0;
    let mut points: usize = 500;
    let mut show_preempted = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--runs" => {
                i += 1;
                let v = args.get(i).ok_or("--runs requires a comma list")?;
                run_filters = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "--ema" => {
                i += 1;
                ema = args.get(i).and_then(|v| v.parse().ok()).ok_or("invalid --ema")?;
            }
            "--points" => {
                i += 1;
                points = args.get(i).and_then(|v| v.parse().ok()).ok_or("invalid --points")?;
            }
            "--show-preempted" => show_preempted = true,
            s if !s.starts_with('-') && metric.is_none() => metric = Some(s.to_string()),
            other => return Err(format!("unknown arg for query: {other}")),
        }
        i += 1;
    }
    let metric = metric.ok_or("usage: tinytrack query <metric> [--runs r1,r2] [--ema 0.0] [--points 500] [--show-preempted] [--dir PATH]")?;
    let store = load_store(&dir)?;
    let all_runs = store.list_runs();
    let selected: Vec<&RunInfo> = if run_filters.is_empty() {
        all_runs
            .iter()
            .filter(|r| r.metrics.iter().any(|m| m == &metric))
            .collect()
    } else {
        let mut out = Vec::with_capacity(run_filters.len());
        for q in &run_filters {
            out.push(resolve_run(&all_runs, q)?);
        }
        out
    };
    let run_dirs: Vec<String> = selected.iter().map(|r| r.run_dir.clone()).collect();
    let series_map = store.query_series(&run_dirs, &metric, points, ema, show_preempted);
    let mut runs_json = BTreeMap::new();
    for r in &selected {
        let pts = series_map.get(&r.run_dir).cloned().unwrap_or_default();
        runs_json.insert(r.id.clone(), pts);
    }
    let out = serde_json::json!({
        "metric": metric,
        "ema": ema,
        "runs": runs_json,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    Ok(())
}

fn cmd_export_plot(args: &[String]) -> Result<(), String> {
    let mut dir = default_dir();
    let mut metric: Option<String> = None;
    let mut out_arg: Option<String> = None;
    let mut run_filters: Vec<String> = Vec::new();
    let mut ema: f64 = 0.0;
    let mut title = String::new();
    let mut theme_name: Option<String> = None;
    let mut show_preempted = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(args.get(i).ok_or("--dir requires a path")?);
            }
            "--out" => {
                i += 1;
                out_arg = Some(args.get(i).ok_or("--out requires a path")?.clone());
            }
            "--runs" => {
                i += 1;
                let v = args.get(i).ok_or("--runs requires a comma list")?;
                run_filters = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "--ema" => {
                i += 1;
                ema = args.get(i).and_then(|v| v.parse().ok()).ok_or("invalid --ema")?;
            }
            "--title" => {
                i += 1;
                title = args.get(i).ok_or("--title requires a string")?.clone();
            }
            "--theme" => {
                i += 1;
                theme_name = Some(args.get(i).ok_or("--theme requires a name")?.clone());
            }
            "--show-preempted" => show_preempted = true,
            s if !s.starts_with('-') && metric.is_none() => metric = Some(s.to_string()),
            other => return Err(format!("unknown arg for export-plot: {other}")),
        }
        i += 1;
    }

    let metric = metric.ok_or("usage: tinytrack export-plot <metric> --out <path.svg|png> [--runs r1,r2] [--ema 0.0] [--title ...] [--theme ...]")?;
    let out_raw = out_arg.ok_or("--out <path.svg|path.png> is required")?;
    let out_path = expand_tilde(&out_raw);
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create dir: {e}"))?;
        }
    }

    let store = load_store(&dir)?;
    let all_runs = store.list_runs();
    let selected: Vec<&RunInfo> = if run_filters.is_empty() {
        all_runs
            .iter()
            .filter(|r| r.metrics.iter().any(|m| m == &metric))
            .take(6)
            .collect()
    } else {
        let mut out = Vec::with_capacity(run_filters.len());
        for q in &run_filters {
            out.push(resolve_run(&all_runs, q)?);
        }
        out
    };
    if selected.is_empty() {
        return Err(format!("no runs contain metric '{metric}'"));
    }

    let run_dirs: Vec<String> = selected.iter().map(|r| r.run_dir.clone()).collect();
    let series_map = store.query_series(&run_dirs, &metric, 1000, ema, show_preempted);
    let series: Vec<(String, Vec<Point>)> = selected
        .iter()
        .map(|r| (r.id.clone(), series_map.get(&r.run_dir).cloned().unwrap_or_default()))
        .collect();

    let tname = theme_name.unwrap_or_else(|| crate::theme::load_config().theme);
    let theme = crate::theme::get_theme(&tname);
    let svg = render_plot_svg(&title, &metric, &series, &theme, ema);

    let is_png = out_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("png"))
        .unwrap_or(false);

    if is_png {
        let tmp_svg = env::temp_dir().join(format!("tinytrack-plot-{}.svg", std::process::id()));
        fs::write(&tmp_svg, &svg).map_err(|e| format!("failed to write temp svg: {e}"))?;
        let rsvg = std::process::Command::new("rsvg-convert")
            .arg("-o")
            .arg(&out_path)
            .arg(&tmp_svg)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let converted = if rsvg {
            true
        } else {
            std::process::Command::new("sips")
                .args(["-s", "format", "png"])
                .arg(&tmp_svg)
                .arg("--out")
                .arg(&out_path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        let _ = fs::remove_file(&tmp_svg);
        if !converted {
            return Err(
                "PNG conversion requires `rsvg-convert` or macOS `sips` (or use --out <path>.svg)"
                    .into(),
            );
        }
    } else {
        fs::write(&out_path, &svg).map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
    }

    let run_ids: Vec<&str> = selected.iter().map(|r| r.id.as_str()).collect();
    println!(
        "{}",
        serde_json::json!({
            "path": out_path.display().to_string(),
            "metric": metric,
            "runs": run_ids,
        })
    );
    Ok(())
}

fn cmd_pull(args: &[String]) -> Result<(), String> {
    let provider = args
        .first()
        .map(String::as_str)
        .ok_or("usage: tinytrack pull <wandb|swanlab> <entity/project[/run_id]|url> [--dir PATH]")?;
    let mut explicit_dir: Option<PathBuf> = None;
    let mut spec: Option<String> = None;
    let mut entity: Option<String> = None;
    let mut project: Option<String> = None;
    let mut run_id: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                explicit_dir = Some(PathBuf::from(args.get(i).ok_or("--dir requires a path")?));
            }
            "--entity" => {
                i += 1;
                entity = Some(args.get(i).ok_or("--entity requires a value")?.clone());
            }
            "--project" => {
                i += 1;
                project = Some(args.get(i).ok_or("--project requires a value")?.clone());
            }
            "--run" => {
                i += 1;
                run_id = Some(args.get(i).ok_or("--run requires a value")?.clone());
            }
            s if !s.starts_with('-') && spec.is_none() => spec = Some(s.to_string()),
            other => return Err(format!("unknown arg for pull: {other}")),
        }
        i += 1;
    }

    let key = MasterKey::from_env_or_file(None).map_err(|e| format!("key error: {e}"))?;
    if matches!(provider, "tensorboard" | "tensor-board" | "tb") {
        let src_s = spec.ok_or("usage: tinytrack tensorboard <logdir_or_tfevents_file> [--dir PATH]")?;
        let dir = explicit_dir
            .unwrap_or_else(|| crate::import::import_cache_dir("tensorboard", &src_s));
        let p = expand_tilde(&src_s);
        let imported = crate::import::convert_tensorboard_dir(&p, &dir, key).map_err(|e| e.to_string())?;
        let mut cfg = crate::theme::load_config();
        crate::theme::record_recent_entry(&mut cfg, Some("tensorboard".to_string()), src_s, None);
        let _ = crate::theme::save_config(&cfg);
        println!(
            "Converted {} TensorBoard run(s) from {} into {}",
            imported.len(),
            p.display(),
            dir.display()
        );
        return Ok(());
    }
    if provider == "wandb" {
        if let Some(ref s) = spec {
            let p = expand_tilde(s);
            if p.exists() {
                let dir = explicit_dir
                    .unwrap_or_else(|| crate::import::import_cache_dir("wandb", s));
                let imported = crate::import::convert_wandb_dir(&p, &dir, key).map_err(|e| e.to_string())?;
                let mut cfg = crate::theme::load_config();
                crate::theme::record_recent_entry(&mut cfg, Some("wandb".to_string()), s.clone(), None);
                let _ = crate::theme::save_config(&cfg);
                println!(
                    "Converted {} local wandb run(s) from {} into {}",
                    imported.len(),
                    p.display(),
                    dir.display()
                );
                return Ok(());
            }
        }
    }

    let remote = if let Some(ref s) = spec {
        crate::import::parse_remote_spec(s)?
    } else {
        crate::import::RemoteRef {
            entity: entity.ok_or("missing entity (pass <entity/project[/run]> or --entity)")?,
            project: project.ok_or("missing project (pass <entity/project[/run]> or --project)")?,
            run_id,
        }
    };
    let recorded_spec = spec.unwrap_or_else(|| match &remote.run_id {
        Some(rid) => format!("{}/{}/{rid}", remote.entity, remote.project),
        None => format!("{}/{}", remote.entity, remote.project),
    });
    let dir = explicit_dir
        .unwrap_or_else(|| crate::import::import_cache_dir(provider, &recorded_spec));

    let imported = match provider {
        "wandb" => crate::import::pull_wandb(&remote, &dir, key).map_err(|e| e.to_string())?,
        "swanlab" => crate::import::pull_swanlab(&remote, &dir, key).map_err(|e| e.to_string())?,
        other => return Err(format!("unknown provider '{other}' (expected wandb or swanlab)")),
    };
    let mut cfg = crate::theme::load_config();
    crate::theme::record_recent_entry(&mut cfg, Some(provider.to_string()), recorded_spec, None);
    let _ = crate::theme::save_config(&cfg);
    println!(
        "Pulled {} run(s) from {provider} ({}/{}) into {}",
        imported.len(),
        remote.entity,
        remote.project,
        dir.display()
    );
    Ok(())
}

const GITHUB_REPO_URL: &str = "https://github.com/lucas-maes/tinytrack";
const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/lucas-maes/tinytrack/releases/latest";

fn parse_latest_release_tag(json_bytes: &[u8]) -> Option<String> {
    let val: Value = serde_json::from_slice(json_bytes).ok()?;
    if val.get("draft").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if val.get("prerelease").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    val.get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn current_target_triple() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-gnu")
    } else {
        None
    }
}

fn parse_release_asset_url(json: &str, target: &str) -> Option<(String, String)> {
    let val: Value = serde_json::from_str(json).ok()?;
    if val.get("draft").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if val.get("prerelease").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let tag = val
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let wanted = format!("tinytrack-{target}.tar.gz");
    let url = val
        .get("assets")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|a| {
            let name = a.get("name").and_then(Value::as_str)?;
            if name == wanted {
                a.get("browser_download_url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(String::from)
            } else {
                None
            }
        })?;
    Some((tag, url))
}

fn fetch_latest_release_json() -> std::io::Result<Option<String>> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "-sSL",
        "-w",
        "\n%{http_code}",
        "-K",
        "-",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "User-Agent: tinytrack",
        GITHUB_LATEST_RELEASE_API,
    ])
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("failed to launch curl: {e}"),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        if let Ok(tok) = env::var("GITHUB_TOKEN") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                let esc = trimmed
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace(['\r', '\n'], "");
                let _ = writeln!(stdin, "header = \"Authorization: Bearer {esc}\"");
            }
        }
    }

    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            if err.is_empty() {
                format!("curl failed ({})", out.status)
            } else {
                err
            },
        ));
    }

    let raw = String::from_utf8_lossy(&out.stdout);
    let (body, code_str) = match raw.rsplit_once('\n') {
        Some((b, c)) => (b, c.trim()),
        None => ("", raw.trim()),
    };
    let status_code: u16 = code_str.parse().unwrap_or(0);
    match status_code {
        200 => Ok(Some(body.to_string())),
        404 => Ok(None),
        code => Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("GitHub releases API returned HTTP {code}"),
        )),
    }
}

fn install_prebuilt_release<F: FnMut(u8, &str)>(
    url: &str,
    verbose: bool,
    on_progress: &mut F,
) -> std::io::Result<()> {
    on_progress(15, "fetching release");
    let pid = std::process::id();
    let tmp_dir = env::temp_dir().join(format!("tinytrack-upd-{pid}"));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;
    let tarball = tmp_dir.join("tinytrack.tar.gz");

    let mut run = || -> std::io::Result<()> {
        on_progress(40, "downloading binary");
        let mut dl = std::process::Command::new("curl");
        dl.args(["-fsSL", "-K", "-", "-o"])
            .arg(&tarball)
            .arg(url)
            .stdin(std::process::Stdio::piped())
            .stdout(if verbose {
                std::process::Stdio::inherit()
            } else {
                std::process::Stdio::null()
            })
            .stderr(if verbose {
                std::process::Stdio::inherit()
            } else {
                std::process::Stdio::piped()
            });
        let mut child = dl.spawn().map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("failed to launch curl: {e}"),
            )
        })?;
        if let Some(mut stdin) = child.stdin.take() {
            if let Ok(tok) = env::var("GITHUB_TOKEN") {
                let trimmed = tok.trim();
                if !trimmed.is_empty() {
                    let esc = trimmed
                        .replace('\\', "\\\\")
                        .replace('"', "\\\"")
                        .replace(['\r', '\n'], "");
                    let _ = writeln!(stdin, "header = \"Authorization: Bearer {esc}\"");
                }
            }
        }
        let dl_out = child.wait_with_output()?;
        if !dl_out.status.success() {
            let err = String::from_utf8_lossy(&dl_out.stderr).trim().to_string();
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                if err.is_empty() {
                    format!("curl download failed ({})", dl_out.status)
                } else {
                    err
                },
            ));
        }

        on_progress(75, "extracting");
        let tar_out = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(&tarball)
            .arg("-C")
            .arg(&tmp_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()?;
        if !tar_out.status.success() {
            let err = String::from_utf8_lossy(&tar_out.stderr).trim().to_string();
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                if err.is_empty() {
                    format!("tar extract failed ({})", tar_out.status)
                } else {
                    err
                },
            ));
        }

        on_progress(92, "installing");
        let install_dir = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(PathBuf::from))
            .unwrap_or_else(|| {
                env::var_os("HOME")
                    .filter(|h| !h.is_empty())
                    .map(|h| PathBuf::from(h).join(".local").join("bin"))
                    .unwrap_or_else(|| PathBuf::from("/usr/local/bin"))
            });
        fs::create_dir_all(&install_dir)?;

        let mut installed_any = false;
        for bin in ["tinytrack", "tt"] {
            let src = tmp_dir.join(bin);
            if !src.exists() {
                continue;
            }
            let tmp_dest = install_dir.join(format!(".{bin}.tmp.{pid}"));
            fs::copy(&src, &tmp_dest)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&tmp_dest, fs::Permissions::from_mode(0o755))?;
            }
            fs::rename(&tmp_dest, install_dir.join(bin))?;
            installed_any = true;
        }
        if !installed_any {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "release archive did not contain tinytrack or tt binary",
            ));
        }
        on_progress(100, "done");
        Ok(())
    };

    let res = run();
    let _ = fs::remove_dir_all(&tmp_dir);
    res
}

fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let core = s
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Silently check GitHub `/releases/latest` and return `Some(tag)` only if strictly newer
/// than the compiled `CARGO_PKG_VERSION`.
pub fn check_newer_release() -> Option<String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "-fsSL",
        "--max-time",
        "3",
        "-K",
        "-",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "User-Agent: tinytrack",
        GITHUB_LATEST_RELEASE_API,
    ])
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::null());

    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        if let Ok(tok) = env::var("GITHUB_TOKEN") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                let esc = trimmed
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace(['\r', '\n'], "");
                let _ = writeln!(stdin, "header = \"Authorization: Bearer {esc}\"");
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let tag = parse_latest_release_tag(&out.stdout)?;
    is_newer_version(&tag, env!("CARGO_PKG_VERSION")).then_some(tag)
}

/// Update `tinytrack` & `tt` from GitHub while reporting smooth `(pct, stage)` progress
/// without printing raw compiler logs (unless `verbose == true`).
pub fn run_update_with_progress<F: FnMut(u8, &str)>(
    main_branch: bool,
    verbose: bool,
    mut on_progress: F,
) -> std::io::Result<String> {
    let mut args: Vec<String> = vec!["install".into(), "--git".into(), GITHUB_REPO_URL.into()];
    on_progress(5, "checking release");
    let label = if main_branch {
        if verbose {
            println!("Updating tinytrack from main branch...");
        }
        args.extend(["--branch".into(), "main".into(), "--force".into()]);
        "main".to_string()
    } else {
        match fetch_latest_release_json()? {
            Some(json) => {
                if let Some(target) = current_target_triple() {
                    if let Some((tag, url)) = parse_release_asset_url(&json, target) {
                        if verbose {
                            println!("Downloading prebuilt tinytrack {tag} ({target})...");
                        }
                        install_prebuilt_release(&url, verbose, &mut on_progress)?;
                        return Ok(tag);
                    }
                }
                match parse_latest_release_tag(json.as_bytes()) {
                    Some(tag) => {
                        if verbose {
                            println!("Updating tinytrack to latest stable release {tag}...");
                        }
                        args.extend(["--tag".into(), tag.clone(), "--force".into()]);
                        tag
                    }
                    None => {
                        if verbose {
                            println!("No stable GitHub release published yet; installing latest main...");
                        }
                        args.extend(["--branch".into(), "main".into(), "--force".into()]);
                        "main".to_string()
                    }
                }
            }
            None => {
                if verbose {
                    println!("No stable GitHub release published yet; installing latest main...");
                }
                args.extend(["--branch".into(), "main".into(), "--force".into()]);
                "main".to_string()
            }
        }
    };

    if verbose {
        let status = std::process::Command::new("cargo")
            .args(&args)
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .status()?;
        if !status.success() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("cargo install failed ({status})"),
            ));
        }
        on_progress(100, "done");
        return Ok(label);
    }

    on_progress(8, "fetching");
    let mut child = std::process::Command::new("cargo")
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let mut pct: u8 = 8;
    let mut compiling_n: u32 = 0;
    let mut last_err_line: Option<String> = None;

    if let Some(stderr) = child.stderr.take() {
        use std::io::BufRead;
        let reader = std::io::BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            last_err_line = Some(trimmed.to_string());
            if trimmed.starts_with("Updating") {
                pct = pct.max(8);
                on_progress(pct, "fetching");
            } else if trimmed.starts_with("Downloading") || trimmed.starts_with("Downloaded") {
                pct = pct.max(16);
                on_progress(pct, "downloading");
            } else if trimmed.starts_with("Compiling tinytrack") {
                pct = pct.max(84);
                on_progress(pct, "compiling tinytrack");
            } else if trimmed.starts_with("Compiling") {
                compiling_n = compiling_n.saturating_add(1);
                let comp_pct = (18 + (64 * compiling_n) / (compiling_n + 35)).min(82) as u8;
                pct = pct.max(comp_pct);
                on_progress(pct, "compiling");
            } else if trimmed.starts_with("Finished") {
                pct = pct.max(93);
                on_progress(pct, "finalizing");
            } else if trimmed.starts_with("Installing") || trimmed.starts_with("Replacing") {
                pct = pct.max(97);
                on_progress(pct, "installing");
            }
        }
    }

    let status = child.wait()?;
    if !status.success() {
        let msg = last_err_line.unwrap_or_else(|| format!("cargo install failed ({status})"));
        return Err(std::io::Error::new(std::io::ErrorKind::Other, msg));
    }
    on_progress(100, "done");
    Ok(label)
}

/// Silently update `tinytrack` & `tt` to the latest stable GitHub release (hiding compiler output).
pub fn run_update_silent() -> std::io::Result<String> {
    run_update_with_progress(false, false, |_, _| {})
}

/// Update `tinytrack` & `tt` to the latest stable GitHub release silently by default.
pub fn run_update() -> std::io::Result<String> {
    let label = run_update_silent()?;
    Ok(format!("Updated tinytrack to {label}"))
}

fn cmd_update(args: &[String]) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let mut use_main = false;
    let mut verbose = false;
    for arg in args {
        match arg.as_str() {
            "--main" => use_main = true,
            "--verbose" | "-v" => verbose = true,
            other => {
                return Err(format!(
                    "unknown flag for update: {other} (supported: --main, --verbose)"
                ));
            }
        }
    }
    if verbose {
        let label = run_update_with_progress(use_main, true, |_, _| {}).map_err(|e| e.to_string())?;
        println!("✓ Updated tinytrack to {label}");
        return Ok(());
    }

    let progress = Arc::new(Mutex::new((5u8, "checking release".to_string())));
    let done = Arc::new(AtomicBool::new(false));
    let prog_ui = Arc::clone(&progress);
    let done_ui = Arc::clone(&done);

    let spinner_handle = thread::spawn(move || {
        const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        let mut tick = 0usize;
        while !done_ui.load(Ordering::Acquire) {
            let (pct, stage) = prog_ui
                .lock()
                .map(|g| g.clone())
                .unwrap_or((0, String::new()));
            let filled = ((pct as usize) * 20) / 100;
            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(20 - filled));
            let sp = SPINNER[tick % SPINNER.len()];
            tick = tick.wrapping_add(1);
            print!("\r\x1b[K{sp} Updating tinytrack  [{bar}] {:>3}%  {stage}", pct);
            let _ = std::io::stdout().flush();
            thread::sleep(Duration::from_millis(80));
        }
    });

    let prog_cb = Arc::clone(&progress);
    let res = run_update_with_progress(use_main, false, |pct, stage| {
        if let Ok(mut g) = prog_cb.lock() {
            *g = (pct, stage.to_string());
        }
    });
    done.store(true, Ordering::Release);
    let _ = spinner_handle.join();

    match res {
        Ok(label) => {
            println!(
                "\r\x1b[K✓ Updated tinytrack to {label}  [{}] 100%",
                "█".repeat(20)
            );
            Ok(())
        }
        Err(e) => {
            println!();
            Err(e.to_string())
        }
    }
}

fn cmd_theme(args: &[String]) -> Result<(), String> {
    let themes = crate::theme::load_all_themes();
    let mut cfg = crate::theme::load_config();
    if args.first().map(String::as_str) == Some("new") {
        let name = args
            .get(1)
            .ok_or("usage: tinytrack theme new <name> [--json|--toml]")?;
        let as_json = args
            .iter()
            .skip(2)
            .any(|a| matches!(a.as_str(), "--json" | "json"));
        let base = crate::theme::get_theme(&cfg.theme);
        let path = crate::theme::create_theme_template(name, &base, as_json)
            .map_err(|e| format!("failed to create theme template: {e}"))?;
        println!("Created theme template at {}", path.display());
        return Ok(());
    }
    if let Some(name) = args.first() {
        let found = themes
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| {
                let avail = themes
                    .iter()
                    .map(|t| t.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("unknown theme '{name}' (available: {avail})")
            })?;
        cfg.theme = found.name.clone();
        crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
        println!("Active theme set to {}", found.name);
        return Ok(());
    }
    for t in &themes {
        let marker = if t.name.eq_ignore_ascii_case(&cfg.theme) { "*" } else { " " };
        println!("{marker} {:<18} bg={}  fg={}  accent={}", t.name, t.bg, t.fg, t.accent);
    }
    Ok(())
}

fn cmd_palette(args: &[String]) -> Result<(), String> {
    let presets = crate::theme::builtin_palettes();
    let themes = crate::theme::load_all_themes();
    let mut cfg = crate::theme::load_config();
    if let Some(name) = args.first() {
        let trimmed = name.trim();
        if trimmed.eq_ignore_ascii_case("theme") {
            cfg.palette = None;
            crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
            println!("Plot palette reset to active theme ({})", cfg.theme);
            return Ok(());
        }
        let canonical = presets
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(trimmed))
            .map(|p| p.name.to_string())
            .or_else(|| {
                themes
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(trimmed))
                    .map(|t| t.name.clone())
            })
            .ok_or_else(|| {
                let avail = presets
                    .iter()
                    .map(|p| p.name)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("unknown palette '{trimmed}' (presets: {avail}, or any theme name)")
            })?;
        cfg.palette = Some(canonical.clone());
        crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
        println!("Plot palette set to {canonical}");
        return Ok(());
    }
    let active = cfg.palette.as_deref().unwrap_or("theme");
    for p in &presets {
        let marker = if p.name.eq_ignore_ascii_case(active) { "*" } else { " " };
        println!("{marker} {:<14} {}", p.name, p.desc);
    }
    if !presets.iter().any(|p| p.name.eq_ignore_ascii_case(active)) {
        println!("* {:<14} (borrowed from theme)", active);
    }
    Ok(())
}

fn cmd_vim(args: &[String]) -> Result<(), String> {
    let mut cfg = crate::theme::load_config();
    let next = match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
        None => !cfg.vim_keys,
        Some("on" | "1" | "true" | "yes") => true,
        Some("off" | "0" | "false" | "no") => false,
        Some(other) => return Err(format!("invalid vim flag '{other}' (expected on or off)")),
    };
    cfg.vim_keys = next;
    crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
    println!("Vim keybindings: {}", if next { "on" } else { "off" });
    Ok(())
}

fn cmd_config() -> Result<(), String> {
    let cfg = crate::theme::load_config();
    println!("theme          {}", cfg.theme);
    println!("palette        {}", cfg.palette.as_deref().unwrap_or("theme"));
    println!("ema            {:.2}", cfg.ema);
    println!("sync_secs      {}", cfg.sync_secs);
    println!("show_preempted {}", cfg.show_preempted);
    println!("vim_keys       {}", cfg.vim_keys);
    println!("line_width     {:.2}", cfg.effective_line_width());
    println!("themes_dir     {}", crate::theme::themes_dir().display());
    println!("cache_dir      {}", crate::theme::cache_root_dir().display());
    println!("keybindings    {}", crate::theme::keybindings_path().display());
    Ok(())
}

fn cmd_cache(args: &[String]) -> Result<(), String> {
    let mut cfg = crate::theme::load_config();
    let Some(arg) = args.first().map(String::as_str) else {
        let active = crate::theme::cache_root_dir();
        let source = if env::var("TINYTRACK_CACHE_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .is_some()
        {
            "TINYTRACK_CACHE_DIR"
        } else if cfg.cache_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
            "config"
        } else {
            "default"
        };
        println!("{} ({})", active.display(), source);
        return Ok(());
    };
    if matches!(arg.to_ascii_lowercase().as_str(), "default" | "reset" | "clear" | "none") {
        cfg.cache_dir = None;
        crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
        println!("Reset cache_dir to default: {}", crate::theme::cache_root_dir().display());
    } else {
        cfg.cache_dir = Some(arg.to_string());
        crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
        println!("Set cache_dir = {}", crate::theme::cache_root_dir().display());
    }
    Ok(())
}

fn cmd_keys(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("init") => {
            let path = crate::theme::create_keybindings_template()
                .map_err(|e| format!("failed to create keybindings.toml: {e}"))?;
            println!("Created keybindings config: {}", path.display());
            Ok(())
        }
        None => {
            let path = crate::theme::keybindings_path();
            let kb = crate::theme::load_keybindings();
            println!(
                "file           {} ({})",
                path.display(),
                if path.exists() { "loaded" } else { "defaults; run `tt keys init` to create" }
            );
            println!("ema            {}", kb.ema);
            println!("xaxis          {}", kb.xaxis);
            println!("yaxis          {}", kb.yaxis);
            println!("rename         {}", kb.rename);
            println!("export_tsv     {}", kb.export_tsv);
            println!("export_png     {}", kb.export_png);
            println!("copy_png       {}", kb.copy_png);
            println!("zoom_out       {}", kb.zoom_out);
            println!("zoom_in        {}", kb.zoom_in);
            println!("zoom_reset     {}", kb.zoom_reset);
            println!("select_all     {}", kb.select_all);
            println!("select_none    {}", kb.select_none);
            println!("search         {}", kb.search);
            println!("fold           {}", kb.fold);
            println!("fold_all       {}", kb.fold_all);
            println!("diff_only      {}", kb.diff_only);
            println!("mouse          {}", kb.mouse);
            println!("refresh        {}", kb.refresh);
            println!("help           {}", kb.help);
            println!("quit           {}", kb.quit);
            Ok(())
        }
        Some(other) => Err(format!("unknown subcommand for keys: '{other}' (expected `tt keys [init]`)")),
    }
}

pub fn parse_rate_secs(input: &str) -> Result<u64, String> {
    let s = input.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("missing rate value (e.g. 10, 30s, 2m, or off)".into());
    }
    if matches!(s.as_str(), "off" | "0" | "manual" | "none" | "pause") {
        return Ok(0);
    }
    if let Some(num) = s.strip_suffix('m') {
        let v: u64 = num.trim().parse().map_err(|_| format!("invalid rate '{input}'"))?;
        return Ok(v.saturating_mul(60));
    }
    if let Some(num) = s.strip_suffix('h') {
        let v: u64 = num.trim().parse().map_err(|_| format!("invalid rate '{input}'"))?;
        return Ok(v.saturating_mul(3600));
    }
    let num = s.strip_suffix('s').unwrap_or(&s);
    num.trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid rate '{input}' (expected e.g. 10, 30s, 2m, or off)"))
}

fn cmd_rate(args: &[String]) -> Result<(), String> {
    let mut cfg = crate::theme::load_config();
    let Some(arg) = args.first() else {
        if cfg.sync_secs == 0 {
            println!("Sync rate: off (manual /refresh only)");
        } else {
            println!("Sync rate: every {}s", cfg.sync_secs);
        }
        return Ok(());
    };
    let secs = parse_rate_secs(arg)?;
    cfg.sync_secs = secs;
    crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
    if secs == 0 {
        println!("Auto-sync paused (manual /refresh only)");
    } else {
        println!("Sync rate set to every {secs}s");
    }
    Ok(())
}

fn cmd_set(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: tinytrack set <theme|ema|sync_secs|show_preempted|vim_keys|cache_dir|line_width> <value>".into());
    }
    let key = args[0].as_str();
    let val = args[1].as_str();
    let mut cfg = crate::theme::load_config();
    match key {
        "theme" => {
            let themes = crate::theme::load_all_themes();
            let found = themes
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(val))
                .ok_or_else(|| format!("unknown theme '{val}'"))?;
            cfg.theme = found.name.clone();
        }
        "ema" => {
            let v: f64 = val.parse().map_err(|_| format!("invalid ema '{val}'"))?;
            if !(0.0..1.0).contains(&v) {
                return Err("ema must be in [0.0, 1.0)".into());
            }
            cfg.ema = v;
        }
        "sync_secs" => {
            cfg.sync_secs = parse_rate_secs(val)?;
        }
        "show_preempted" => {
            cfg.show_preempted = matches!(val.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
        }
        "vim_keys" => {
            cfg.vim_keys = matches!(val.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
        }
        "cache_dir" => {
            if matches!(val.to_ascii_lowercase().as_str(), "default" | "reset" | "clear" | "none") {
                cfg.cache_dir = None;
            } else {
                cfg.cache_dir = Some(val.to_string());
            }
        }
        "line_width" | "linewidth" => {
            if matches!(val.to_ascii_lowercase().as_str(), "default" | "reset" | "clear" | "none") {
                cfg.line_width = None;
            } else {
                let v: f32 = val
                    .parse()
                    .map_err(|_| format!("invalid line_width '{val}' (expected 0.4..=3.0)"))?;
                if !v.is_finite() || v <= 0.0 {
                    return Err("line_width must be a finite positive number (0.4..=3.0)".into());
                }
                cfg.line_width = Some(v.clamp(0.4, 3.0));
            }
        }
        other => {
            return Err(format!(
                "unknown config key '{other}' (expected theme, ema, sync_secs, show_preempted, or vim_keys)"
            ));
        }
    }
    crate::theme::save_config(&cfg).map_err(|e| format!("failed to save config: {e}"))?;
    println!("Set {key} = {val}");
    Ok(())
}

fn cmd_ssh_shortcut(args: &[String]) -> Result<(), String> {
    let spec = args
        .first()
        .ok_or("usage: tinytrack ssh <user@host:/remote/path | spec> [--dir PATH] [--sync-secs N]")?
        .clone();
    let mut fwd = vec!["--ssh".to_string(), spec];
    fwd.extend_from_slice(&args[1..]);
    cmd_tui(&fwd)
}

fn cmd_dir_shortcut(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .ok_or("usage: tinytrack dir <path> [--sync-secs N]")?;
    let expanded = expand_tilde(path).display().to_string();
    let mut fwd = vec!["--dir".to_string(), expanded];
    fwd.extend_from_slice(&args[1..]);
    cmd_tui(&fwd)
}

fn cmd_provider_shortcut(provider: &str, args: &[String]) -> Result<(), String> {
    let mut fwd = Vec::with_capacity(args.len() + 1);
    fwd.push(provider.to_string());
    fwd.extend_from_slice(args);
    cmd_pull(&fwd)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TuiLaunchOpts {
    pub dir: Option<PathBuf>,
    pub ssh: Option<String>,
    pub wandb: Option<String>,
    pub swanlab: Option<String>,
    pub tensorboard: Option<String>,
    pub sync_secs: u64,
    pub filter: Option<String>,
    pub ema: Option<f64>,
    pub plots: Vec<(String, Option<String>)>, // (y_metric, optional x_metric)
    pub xrange: Option<(f64, f64)>,
    pub yrange: Option<(f64, f64)>,
    pub zoom: Option<usize>,
    pub theme: Option<String>,
    pub palette: Option<String>,
    pub line_width: Option<f32>,
}

fn parse_range_pair(s: &str, flag: &str) -> Result<(f64, f64), String> {
    let (a, b) = s
        .split_once(':')
        .or_else(|| s.split_once(','))
        .ok_or_else(|| format!("{flag} expects min:max (got '{s}')"))?;
    let lo: f64 = a
        .trim()
        .parse()
        .map_err(|_| format!("invalid {flag} lower bound '{a}'"))?;
    let hi: f64 = b
        .trim()
        .parse()
        .map_err(|_| format!("invalid {flag} upper bound '{b}'"))?;
    if !lo.is_finite() || !hi.is_finite() || lo >= hi {
        return Err(format!("{flag} requires finite min < max (got '{s}')"));
    }
    Ok((lo, hi))
}

fn parse_plot_spec(s: &str) -> Result<(String, Option<String>), String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("--plot requires a metric name (y or y:x)".to_string());
    }
    if let Some((y, x)) = trimmed.split_once(':') {
        let y = y.trim();
        let x = x.trim();
        if y.is_empty() {
            return Err(format!("invalid --plot spec '{s}' (missing y metric)"));
        }
        let x_opt = if x.is_empty() { None } else { Some(x.to_string()) };
        Ok((y.to_string(), x_opt))
    } else {
        Ok((trimmed.to_string(), None))
    }
}

pub fn parse_tui_launch_opts(args: &[String]) -> Result<TuiLaunchOpts, String> {
    let mut opts = TuiLaunchOpts {
        dir: env::var("TINYTRACK_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| expand_tilde(&s)),
        sync_secs: 3,
        ..TuiLaunchOpts::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                opts.dir = Some(expand_tilde(args.get(i).ok_or("--dir requires a path")?));
            }
            "--ssh" => {
                i += 1;
                opts.ssh = Some(args.get(i).ok_or("--ssh requires a host/spec")?.clone());
            }
            "--wandb" => {
                i += 1;
                opts.wandb = Some(args.get(i).ok_or("--wandb requires entity/project or path")?.clone());
            }
            "--swanlab" => {
                i += 1;
                opts.swanlab = Some(args.get(i).ok_or("--swanlab requires entity/project")?.clone());
            }
            "--tensorboard" | "--tb" => {
                i += 1;
                opts.tensorboard = Some(args.get(i).ok_or("--tensorboard requires a logdir path")?.clone());
            }
            "--sync-secs" => {
                i += 1;
                opts.sync_secs = args
                    .get(i)
                    .and_then(|v| v.parse().ok())
                    .ok_or("invalid --sync-secs")?;
            }
            "--filter" => {
                i += 1;
                opts.filter = Some(args.get(i).ok_or("--filter requires an expression")?.clone());
            }
            "--ema" => {
                i += 1;
                let raw = args.get(i).ok_or("--ema requires a value in [0, 1)")?;
                let v: f64 = raw.parse().map_err(|_| format!("invalid --ema '{raw}'"))?;
                if !(0.0..1.0).contains(&v) {
                    return Err("--ema must be in [0.0, 1.0)".to_string());
                }
                opts.ema = Some(v);
            }
            "--plot" => {
                i += 1;
                let raw = args.get(i).ok_or("--plot requires y[:x]")?;
                opts.plots.push(parse_plot_spec(raw)?);
            }
            "--xrange" => {
                i += 1;
                let raw = args.get(i).ok_or("--xrange requires min:max")?;
                opts.xrange = Some(parse_range_pair(raw, "--xrange")?);
            }
            "--yrange" => {
                i += 1;
                let raw = args.get(i).ok_or("--yrange requires min:max")?;
                opts.yrange = Some(parse_range_pair(raw, "--yrange")?);
            }
            "--zoom" => {
                if let Some(next) = args.get(i + 1) {
                    if let Ok(idx) = next.parse::<usize>() {
                        opts.zoom = Some(idx);
                        i += 1;
                    } else {
                        opts.zoom = Some(0);
                    }
                } else {
                    opts.zoom = Some(0);
                }
            }
            "--theme" => {
                i += 1;
                opts.theme = Some(args.get(i).ok_or("--theme requires a name")?.clone());
            }
            "--palette" => {
                i += 1;
                opts.palette = Some(args.get(i).ok_or("--palette requires a name")?.clone());
            }
            "--line-width" | "--linewidth" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("--line-width requires a positive number (0.4..=3.0)")?;
                let v: f32 = raw
                    .parse()
                    .map_err(|_| format!("invalid --line-width '{raw}'"))?;
                if !v.is_finite() || v <= 0.0 {
                    return Err("--line-width must be a finite positive number (0.4..=3.0)".to_string());
                }
                opts.line_width = Some(v.clamp(0.4, 3.0));
            }
            "--no-color" => env::set_var("NO_COLOR", "1"),
            other => return Err(format!("unknown flag for tui: {other}")),
        }
        i += 1;
    }
    Ok(opts)
}

fn cmd_tui(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        usage();
        return Ok(());
    }
    let opts = parse_tui_launch_opts(args)?;
    let key = MasterKey::from_env_or_file(None).map_err(|e| format!("key error: {e}"))?;
    crate::tui::run_tui(opts, key).map_err(|e| e.to_string())
}

fn cmd_view(args: &[String]) -> Result<(), String> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        return Err(
            "usage: tinytrack view <file.csv|tsv|jsonl|-> [--x COL] [--y C1,C2] [--group COL] [--ema F] [--xrange MIN:MAX] [--yrange MIN:MAX] [--zoom [IDX]] [--theme NAME] [--palette NAME]".to_string(),
        );
    }
    let mut source: Option<String> = None;
    let mut x_col: Option<String> = None;
    let mut y_cols: Vec<String> = Vec::new();
    let mut group_col: Option<String> = None;
    let mut opts = TuiLaunchOpts {
        sync_secs: 0,
        ..TuiLaunchOpts::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--x" => {
                i += 1;
                x_col = Some(args.get(i).ok_or("--x requires a column name")?.clone());
            }
            "--y" => {
                i += 1;
                let raw = args.get(i).ok_or("--y requires column name(s)")?;
                for col in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    y_cols.push(col.to_string());
                }
            }
            "--group" => {
                i += 1;
                group_col = Some(args.get(i).ok_or("--group requires a column name")?.clone());
            }
            "--ema" => {
                i += 1;
                let raw = args.get(i).ok_or("--ema requires a value in [0, 1)")?;
                let v: f64 = raw.parse().map_err(|_| format!("invalid --ema '{raw}'"))?;
                if !(0.0..1.0).contains(&v) {
                    return Err("--ema must be in [0.0, 1.0)".to_string());
                }
                opts.ema = Some(v);
            }
            "--xrange" => {
                i += 1;
                let raw = args.get(i).ok_or("--xrange requires min:max")?;
                opts.xrange = Some(parse_range_pair(raw, "--xrange")?);
            }
            "--yrange" => {
                i += 1;
                let raw = args.get(i).ok_or("--yrange requires min:max")?;
                opts.yrange = Some(parse_range_pair(raw, "--yrange")?);
            }
            "--zoom" => {
                if let Some(next) = args.get(i + 1) {
                    if let Ok(idx) = next.parse::<usize>() {
                        opts.zoom = Some(idx);
                        i += 1;
                    } else {
                        opts.zoom = Some(0);
                    }
                } else {
                    opts.zoom = Some(0);
                }
            }
            "--theme" => {
                i += 1;
                opts.theme = Some(args.get(i).ok_or("--theme requires a name")?.clone());
            }
            "--palette" => {
                i += 1;
                opts.palette = Some(args.get(i).ok_or("--palette requires a name")?.clone());
            }
            "--line-width" | "--linewidth" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("--line-width requires a positive number (0.4..=3.0)")?;
                let v: f32 = raw
                    .parse()
                    .map_err(|_| format!("invalid --line-width '{raw}'"))?;
                if !v.is_finite() || v <= 0.0 {
                    return Err("--line-width must be a finite positive number (0.4..=3.0)".to_string());
                }
                opts.line_width = Some(v.clamp(0.4, 3.0));
            }
            "--no-color" => env::set_var("NO_COLOR", "1"),
            "-" if source.is_none() => source = Some("-".to_string()),
            s if !s.starts_with('-') && source.is_none() => source = Some(s.to_string()),
            other => return Err(format!("unknown arg for view: {other}")),
        }
        i += 1;
    }

    let src = source.ok_or("usage: tinytrack view <file.csv|tsv|jsonl|-> [options]")?;
    let (input, default_run, cache_key) = if src == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed to read stdin: {e}"))?;
        (buf, "stdin".to_string(), "stdin".to_string())
    } else {
        let p = expand_tilde(&src);
        let raw = fs::read_to_string(&p)
            .map_err(|e| format!("failed to read {}: {e}", p.display()))?;
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("table")
            .to_string();
        (raw, stem, p.display().to_string())
    };

    let out_dir = crate::import::view_cache_dir(&cache_key);
    let (y_metrics, x_metric) = crate::import::convert_table_to_runs(
        &input,
        &default_run,
        x_col.as_deref(),
        &y_cols,
        group_col.as_deref(),
        &out_dir,
    )
    .map_err(|e| e.to_string())?;

    opts.dir = Some(out_dir);
    if !y_cols.is_empty() || x_metric.is_some() {
        opts.plots = y_metrics
            .into_iter()
            .map(|y| (y, x_metric.clone()))
            .collect();
    }
    crate::tui::run_tui(opts, None).map_err(|e| e.to_string())
}

fn cmd_skill() -> Result<(), String> {
    print!("{}", include_str!("../SKILL.md"));
    Ok(())
}

fn usage() {
    eprintln!(
        "Usage: tinytrack [command] [options]   (short alias: tt)\n\
         \n\
         Run with no command (or `tt --dir PATH` / `tt --ssh SPEC`) to open the interactive terminal UI.\n\
         \n\
         Commands:\n\
           tui [--dir PATH] [--ssh SPEC] [--wandb SPEC] [--swanlab SPEC] [--tensorboard PATH] [--filter EXPR] [--ema F] [--plot Y[:X]] [--xrange MIN:MAX] [--yrange MIN:MAX] [--zoom [IDX]] [--theme NAME] [--palette NAME] [--line-width F]\n\
           view <file.csv|tsv|jsonl|-> [--x COL] [--y C1,C2] [--group COL] [--ema F] [--xrange MIN:MAX] [--yrange MIN:MAX] [--zoom [IDX]] [--theme NAME] [--palette NAME]\n\
           skill                                                              Print agent skill instructions (SKILL.md)\n\
           ls|runs [--dir PATH] [--project P] [--json]\n\
           show <run> [--dir PATH] [--json]\n\
           plot <metric> [--dir PATH] [--runs r1,r2] [--ema 0.0] [--width 72] [--height 18] [--show-preempted] [--watch SECS]\n\
           diff <run1> <run2> [...] [--dir PATH] [--all] [--json]\n\
           export <run> <metric> [--dir PATH] [--format tsv|jsonl] [--show-preempted]\n\
           query <metric> [--runs r1,r2] [--ema 0.0] [--points 500] [--show-preempted] [--dir PATH]\n\
           export-plot <metric> --out <path.svg|png> [--runs r1,r2] [--ema 0.0] [--title ...] [--theme ...]\n\
           pull|convert|import <wandb|swanlab|tensorboard> <spec|url|local_path> [--dir PATH]\n\
           wandb|swanlab|tensorboard|tb <spec|url|local_path> [--dir PATH]\n\
           ssh <spec> [--dir PATH] [--sync-secs 3]\n\
           dir <path> [--sync-secs 3]\n\
           theme [name | new <name> [--json|--toml]] | palette [name] | keys [init] | cache [path|reset] | vim [on|off] | config | set <key> <value> | rate <secs|off>\n\
           update [--main] [--verbose] | keygen [--out PATH] [--force]\n\
         \n\
         Global options: --cache-dir PATH\n\
         Environment: TINYTRACK_DIR, TINYTRACK_CACHE_DIR, TINYTRACK_KEY_FILE, TINYTRACK_KEY, NO_COLOR"
    );
}

fn strip_global_cache_dir(args: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(args.len());
    if let Some(first) = args.first() {
        out.push(first.clone());
    }
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--cache-dir" {
            i += 1;
            let val = args.get(i).ok_or("--cache-dir requires a path")?;
            env::set_var("TINYTRACK_CACHE_DIR", expand_tilde(val));
        } else if let Some(val) = args[i].strip_prefix("--cache-dir=") {
            if val.trim().is_empty() {
                return Err("--cache-dir requires a path".to_string());
            }
            env::set_var("TINYTRACK_CACHE_DIR", expand_tilde(val));
        } else {
            out.push(args[i].clone());
        }
        i += 1;
    }
    Ok(out)
}

pub fn main_with_args(args: &[String]) -> i32 {
    let args = match strip_global_cache_dir(args) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };
    let res: Result<(), String> = match args.get(1).map(String::as_str) {
        None => cmd_tui(&[]),
        Some("-h" | "--help" | "help") => {
            usage();
            Ok(())
        }
        Some(flag) if flag.starts_with("--") => cmd_tui(&args[1..]),
        Some("tui" | "repl" | "interactive") => cmd_tui(&args[2..]),
        Some("view") => cmd_view(&args[2..]),
        Some("skill") => cmd_skill(),
        Some("keygen") => cmd_keygen(&args[2..]),
        Some("update") => cmd_update(&args[2..]),
        Some("ls" | "runs") => cmd_ls(&args[2..]),
        Some("show") => cmd_show(&args[2..]),
        Some("plot") => cmd_plot(&args[2..]),
        Some("diff") => cmd_diff(&args[2..]),
        Some("export") => cmd_export(&args[2..]),
        Some("query") => cmd_query(&args[2..]),
        Some("export-plot") => cmd_export_plot(&args[2..]),
        Some("pull" | "convert" | "import") => cmd_pull(&args[2..]),
        Some("wandb") => cmd_provider_shortcut("wandb", &args[2..]),
        Some("swanlab") => cmd_provider_shortcut("swanlab", &args[2..]),
        Some("tensorboard" | "tensor-board" | "tb") => cmd_provider_shortcut("tensorboard", &args[2..]),
        Some("ssh") => cmd_ssh_shortcut(&args[2..]),
        Some("dir") => cmd_dir_shortcut(&args[2..]),
        Some("theme") => cmd_theme(&args[2..]),
        Some("palette") => cmd_palette(&args[2..]),
        Some("keys" | "keybindings") => cmd_keys(&args[2..]),
        Some("cache") => cmd_cache(&args[2..]),
        Some("vim") => cmd_vim(&args[2..]),
        Some("config") => cmd_config(),
        Some("set") => cmd_set(&args[2..]),
        Some("rate") => cmd_rate(&args[2..]),
        Some(other) => {
            eprintln!("error: unknown command '{other}'");
            usage();
            return 1;
        }
    };
    match res {
        Ok(()) => 0,
        Err(msg) => {
            eprintln!("error: {msg}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braille_dots_and_line() {
        let mut c = BrailleCanvas::new(4, 2);
        c.set(0, 0, 0);
        assert_eq!(c.cells[0], 0x01);
        c.set(1, 3, 0);
        assert_eq!(c.cells[0], 0x81);
        c.draw_line(2, 0, 7, 7, 1);
        assert_ne!(c.cells[1], 0);
        assert_ne!(c.cells[7], 0);
        let row0 = c.render_row(0, Style { color: false });
        assert_eq!(row0.chars().count(), 4);
        assert_eq!(row0.chars().next().unwrap(), '\u{2881}');
    }

    #[test]
    fn sparkline_basic() {
        let asc: Vec<f64> = (0..8).map(|i| i as f64).collect();
        assert_eq!(sparkline(&asc, 8), "▁▂▃▄▅▆▇█");
        assert_eq!(sparkline(&[5.0, 5.0, 5.0], 3), "▄▄▄");
        let many: Vec<f64> = (0..100).map(|i| i as f64).collect();
        assert_eq!(sparkline(&many, 16).chars().count(), 16);
        assert_eq!(sparkline(&[], 16), "-");
    }

    #[test]
    fn render_plot_svg_valid() {
        let theme = crate::theme::get_theme("midnight");
        let series = vec![(
            "run-a".to_string(),
            vec![
                Point { step: 0, wall_ms: 1000, value: 2.0 },
                Point { step: 10, wall_ms: 2000, value: 1.0 },
            ],
        )];
        let svg = render_plot_svg("Loss <A&B>", "train/loss", &series, &theme, 0.5);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("Loss &lt;A&amp;B&gt;"));
        assert!(svg.contains("<polyline "));
        assert!(svg.contains("run-a"));
    }

    #[test]
    fn render_plot_svg_background_covers_the_plot_in_pixels() {
        let theme = crate::theme::get_theme("midnight");
        let svg = render_plot_svg("", "train/loss", &[], &theme, 0.0);
        assert!(svg.contains("<rect width=\"840\" height=\"460\" fill=\"#111318\""), "{svg}");
        assert!(!svg.contains("100%"), "{svg}");
    }

    #[test]
    fn parse_latest_release_tag_handles_stable_and_prerelease() {
        assert_eq!(
            parse_latest_release_tag(
                br#"{"tag_name":"v0.2.1","draft":false,"prerelease":false}"#
            ),
            Some("v0.2.1".to_string())
        );
        assert_eq!(
            parse_latest_release_tag(
                br#"{"tag_name":"v0.3.0-rc1","draft":false,"prerelease":true}"#
            ),
            None
        );
        assert_eq!(
            parse_latest_release_tag(br#"{"tag_name":"v0.3.0","draft":true,"prerelease":false}"#),
            None
        );
        assert_eq!(parse_latest_release_tag(br#"{"message":"Not Found"}"#), None);
    }

    #[test]
    fn parse_rate_secs_values() {
        assert_eq!(parse_rate_secs("10").unwrap(), 10);
        assert_eq!(parse_rate_secs("30s").unwrap(), 30);
        assert_eq!(parse_rate_secs("2m").unwrap(), 120);
        assert_eq!(parse_rate_secs("off").unwrap(), 0);
        assert_eq!(parse_rate_secs("0").unwrap(), 0);
        assert!(parse_rate_secs("abc").is_err());
    }

    #[test]
    fn parse_release_asset_url_matches_target() {
        let json = r#"{
            "tag_name": "v0.1.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "tinytrack-aarch64-apple-darwin.tar.gz",
                    "browser_download_url": "https://github.com/lucas-maes/tinytrack/releases/download/v0.1.0/tinytrack-aarch64-apple-darwin.tar.gz"
                },
                {
                    "name": "tinytrack-x86_64-unknown-linux-gnu.tar.gz",
                    "browser_download_url": "https://github.com/lucas-maes/tinytrack/releases/download/v0.1.0/tinytrack-x86_64-unknown-linux-gnu.tar.gz"
                }
            ]
        }"#;
        assert_eq!(
            parse_release_asset_url(json, "aarch64-apple-darwin"),
            Some((
                "v0.1.0".to_string(),
                "https://github.com/lucas-maes/tinytrack/releases/download/v0.1.0/tinytrack-aarch64-apple-darwin.tar.gz".to_string()
            ))
        );
        assert_eq!(
            parse_release_asset_url(json, "x86_64-unknown-linux-gnu"),
            Some((
                "v0.1.0".to_string(),
                "https://github.com/lucas-maes/tinytrack/releases/download/v0.1.0/tinytrack-x86_64-unknown-linux-gnu.tar.gz".to_string()
            ))
        );
        assert_eq!(parse_release_asset_url(json, "riscv64-unknown-linux-gnu"), None);
        let pre = r#"{"tag_name":"v0.2.0-rc1","draft":false,"prerelease":true,"assets":[{"name":"tinytrack-aarch64-apple-darwin.tar.gz","browser_download_url":"https://example.com/a.tar.gz"}]}"#;
        assert_eq!(parse_release_asset_url(pre, "aarch64-apple-darwin"), None);
    }

    #[test]
    fn parse_tui_launch_opts_deep_links() {
        let args: Vec<String> = [
            "--dir",
            "/tmp/runs",
            "--filter",
            "lr=3e-4",
            "--ema",
            "0.85",
            "--plot",
            "train/loss",
            "--plot",
            "eval/reward:train/tokens",
            "--xrange",
            "1000:50000",
            "--yrange",
            "0:2.5",
            "--zoom",
            "1",
            "--theme",
            "midnight",
            "--palette",
            "okabe-ito",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let opts = parse_tui_launch_opts(&args).unwrap();
        assert_eq!(opts.dir, Some(PathBuf::from("/tmp/runs")));
        assert_eq!(opts.filter.as_deref(), Some("lr=3e-4"));
        assert_eq!(opts.ema, Some(0.85));
        assert_eq!(
            opts.plots,
            vec![
                ("train/loss".to_string(), None),
                ("eval/reward".to_string(), Some("train/tokens".to_string())),
            ]
        );
        assert_eq!(opts.xrange, Some((1000.0, 50000.0)));
        assert_eq!(opts.yrange, Some((0.0, 2.5)));
        assert_eq!(opts.zoom, Some(1));
        assert_eq!(opts.theme.as_deref(), Some("midnight"));
        assert_eq!(opts.palette.as_deref(), Some("okabe-ito"));

        // Bare --zoom without index defaults to Some(0)
        let bare: Vec<String> = ["--wandb", "alice/proj", "--zoom", "--theme", "nord"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let opts2 = parse_tui_launch_opts(&bare).unwrap();
        assert_eq!(opts2.wandb.as_deref(), Some("alice/proj"));
        assert_eq!(opts2.zoom, Some(0));
        assert_eq!(opts2.theme.as_deref(), Some("nord"));
    }

    #[test]
    fn semver_is_newer() {
        assert!(is_newer_version("v0.2.0", "0.1.0"));
        assert!(is_newer_version("v0.1.1", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("v0.1.0", "0.1.0"));
        assert!(!is_newer_version("v0.0.9", "0.1.0"));
        assert!(!is_newer_version("not-a-ver", "0.1.0"));
    }
}
