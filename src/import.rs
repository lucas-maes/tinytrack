use crate::crypto::{hex_encode, open_blob, seal_blob, MasterKey};
use crate::format::{LifecycleState, Record, RunMeta};
use crate::writer::{atomic_write, now_ms, store_media, FrameWriter, RunWriter, WriterConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs, io};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRef {
    pub entity: String,
    pub project: String,
    pub run_id: Option<String>,
}

fn expand_tilde_path(s: &str) -> PathBuf {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(h) = home_dir() {
            return h.join(rest);
        }
    } else if trimmed == "~" {
        if let Some(h) = home_dir() {
            return h;
        }
    }
    PathBuf::from(trimmed)
}

fn canonical_local_key(s: &str) -> String {
    let p = expand_tilde_path(s);
    let resolved = fs::canonicalize(&p).unwrap_or(p);
    let raw = resolved.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn canonical_import_key(provider: &str, spec: &str) -> (String, String) {
    let p_lc = provider.trim().to_ascii_lowercase();
    let norm_provider = match p_lc.as_str() {
        "tb" | "tensor-board" | "tensorboard" => "tensorboard".to_string(),
        other => other.to_string(),
    };
    let s = spec.trim();
    let looks_local = norm_provider == "tensorboard"
        || s.starts_with('/')
        || s.starts_with('~')
        || s.starts_with('.')
        || expand_tilde_path(s).exists();
    let norm_spec = if looks_local {
        canonical_local_key(s)
    } else if matches!(norm_provider.as_str(), "wandb" | "swanlab") {
        if let Ok(r) = parse_remote_spec(s) {
            let ent = r.entity.to_ascii_lowercase();
            let proj = r.project.to_ascii_lowercase();
            match r.run_id {
                Some(rid) => format!("{ent}/{proj}/{rid}"),
                None => format!("{ent}/{proj}"),
            }
        } else {
            s.trim_end_matches('/').to_string()
        }
    } else {
        s.trim_end_matches('/').to_string()
    };
    (norm_provider, norm_spec)
}

/// Deterministic per-source cache directory under `~/.cache/tinytrack/imports/<hash>/`
/// (fallback: `$TMPDIR/tinytrack-imports/<hash>/`).
/// Canonicalizes provider aliases, trailing slashes, URLs vs `entity/project`, and local paths
/// so reopening the same source always reuses the exact same cache directory.
pub fn import_cache_dir(provider: &str, spec: &str) -> PathBuf {
    let (norm_provider, norm_spec) = canonical_import_key(provider, spec);
    let key = format!("{norm_provider}:{norm_spec}");
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let hex = format!("{h:016x}");
    crate::theme::cache_root_dir().join("imports").join(hex)
}

/// Deterministic per-table cache directory under `<cache_root>/views/<hash>/` for `tt view`.
pub fn view_cache_dir(label: &str) -> PathBuf {
    let norm = if label.trim() == "stdin" {
        "stdin".to_string()
    } else {
        canonical_local_key(label)
    };
    let mut h: u64 = 0xcbf29ce484222325;
    for b in norm.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let hex = format!("{h:016x}");
    crate::theme::cache_root_dir().join("views").join(hex)
}

fn collect_stamp_files(path: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    if path.is_file() {
        out.push(path.to_path_buf());
    } else if path.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for e in entries.flatten() {
                collect_stamp_files(&e.path(), depth + 1, out);
            }
        }
    }
}

fn compute_source_stamp(paths: &[PathBuf]) -> String {
    let mut files = Vec::new();
    for p in paths {
        collect_stamp_files(p, 0, &mut files);
    }
    files.sort();
    let mut hasher = blake3::Hasher::new();
    for f in files {
        hasher.update(f.to_string_lossy().as_bytes());
        hasher.update(&[0u8]);
        if let Ok(meta) = fs::metadata(&f) {
            hasher.update(&meta.len().to_le_bytes());
            if let Ok(mtime) = meta.modified() {
                if let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH) {
                    hasher.update(&dur.as_secs().to_le_bytes());
                    hasher.update(&dur.subsec_nanos().to_le_bytes());
                }
            }
        }
    }
    crate::crypto::hex_encode(&hasher.finalize().as_bytes()[..8])
}

fn expected_run_dir_name(project: &str, run_id: &str, key: Option<&MasterKey>) -> String {
    match key {
        Some(k) => k.hash_run_dir(project, run_id),
        None => crate::crypto::plain_run_dir(project, run_id),
    }
}

fn check_import_stamp(
    out_dir: &Path,
    project: &str,
    run_id: &str,
    key: Option<&MasterKey>,
    stamp: &str,
) -> Option<String> {
    let run_dir = expected_run_dir_name(project, run_id, key);
    let dir_path = out_dir.join(&run_dir);
    let stamp_ok = fs::read_to_string(dir_path.join(".import_stamp"))
        .map(|s| s.trim() == stamp)
        .unwrap_or(false);
    if stamp_ok && dir_path.join("events").join("r0000_a0001.bin").exists() {
        Some(run_dir)
    } else {
        None
    }
}

fn write_import_stamp(out_dir: &Path, run_dir: &str, stamp: &str) {
    let _ = fs::write(out_dir.join(run_dir).join(".import_stamp"), stamp);
}

fn split_csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '"' if cur.trim().is_empty() => {
                    cur.clear();
                    in_quotes = true;
                }
                ',' => {
                    out.push(cur.trim().to_string());
                    cur.clear();
                }
                _ => cur.push(c),
            }
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn parse_nonneg_int_step(s: &str) -> Option<u64> {
    let t = s.trim();
    if let Ok(u) = t.parse::<u64>() {
        return Some(u);
    }
    let f: f64 = t.parse().ok()?;
    if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= (u64::MAX as f64) {
        Some(f as u64)
    } else {
        None
    }
}

/// Convert CSV, TSV, or JSONL table text into tinytrack run directories inside `out_dir`.
/// Returns `(logged_y_metrics, optional_x_metric_name)`.
/// When `x_col` is a non-negative integer column, it becomes the run `step` and `x_metric` is `None`.
/// Otherwise row index is used as `step` and `x_col` is logged as a scalar metric returned in `Some(x_col)`.
pub fn convert_table_to_runs(
    input: &str,
    default_run: &str,
    x_col: Option<&str>,
    y_cols: &[String],
    group_col: Option<&str>,
    out_dir: &Path,
) -> io::Result<(Vec<String>, Option<String>)> {
    let first_line = input
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "input table is empty"))?;

    let mut rows: Vec<BTreeMap<String, String>> = Vec::new();
    let mut col_order: Vec<String> = Vec::new();
    let mut push_col = |name: &str| {
        if !col_order.iter().any(|c| c == name) {
            col_order.push(name.to_string());
        }
    };

    if first_line.starts_with('{') {
        for line in input.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(t).map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, format!("invalid JSONL row: {e}"))
            })?;
            let Some(obj) = val.as_object() else {
                continue;
            };
            let mut row = BTreeMap::new();
            for (k, v) in obj {
                let s = match v {
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => s.clone(),
                    Value::Bool(b) => b.to_string(),
                    _ => continue,
                };
                push_col(k);
                row.insert(k.clone(), s);
            }
            if !row.is_empty() {
                rows.push(row);
            }
        }
    } else {
        let is_tsv = first_line.contains('\t');
        let mut lines = input.lines().filter(|l| !l.trim().is_empty());
        let header_line = lines.next().unwrap_or("");
        let headers: Vec<String> = if is_tsv {
            header_line.split('\t').map(|s| s.trim().to_string()).collect()
        } else {
            split_csv_line(header_line)
        };
        for h in &headers {
            if !h.is_empty() {
                push_col(h);
            }
        }
        for line in lines {
            let fields: Vec<String> = if is_tsv {
                line.split('\t').map(|s| s.trim().to_string()).collect()
            } else {
                split_csv_line(line)
            };
            let mut row = BTreeMap::new();
            for (h, f) in headers.iter().zip(fields.iter()) {
                if !h.is_empty() && !f.is_empty() {
                    row.insert(h.clone(), f.clone());
                }
            }
            if !row.is_empty() {
                rows.push(row);
            }
        }
    }

    if rows.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no data rows found in input",
        ));
    }

    let effective_x: Option<&str> = x_col.or_else(|| {
        if col_order.iter().any(|c| c == "step") {
            Some("step")
        } else if col_order.iter().any(|c| c == "_step") {
            Some("_step")
        } else {
            None
        }
    });

    let x_is_int_step = match effective_x {
        Some(xc) => {
            let mut saw_any = false;
            let mut all_int = true;
            for r in &rows {
                if let Some(v) = r.get(xc) {
                    saw_any = true;
                    if parse_nonneg_int_step(v).is_none() {
                        all_int = false;
                        break;
                    }
                }
            }
            saw_any && all_int
        }
        None => false,
    };

    let x_metric: Option<String> = match (x_col, x_is_int_step) {
        (Some(xc), false) => Some(xc.to_string()),
        _ => None,
    };

    let mut grouped: BTreeMap<String, Vec<&BTreeMap<String, String>>> = BTreeMap::new();
    for r in &rows {
        let g = group_col
            .and_then(|gc| r.get(gc))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_run)
            .to_string();
        grouped.entry(g).or_default().push(r);
    }

    let _ = fs::remove_dir_all(out_dir);
    fs::create_dir_all(out_dir)?;

    let mut logged_y: Vec<String> = Vec::new();
    for (group_name, group_rows) in grouped {
        let mut steps: BTreeMap<u64, Vec<(String, f64)>> = BTreeMap::new();
        for (idx, r) in group_rows.iter().enumerate() {
            let step = if x_is_int_step {
                effective_x
                    .and_then(|xc| r.get(xc))
                    .and_then(|v| parse_nonneg_int_step(v))
                    .unwrap_or(idx as u64)
            } else {
                idx as u64
            };
            let entry = steps.entry(step).or_default();
            for col in &col_order {
                if group_col == Some(col.as_str()) {
                    continue;
                }
                if x_is_int_step && effective_x == Some(col.as_str()) {
                    continue;
                }
                let is_x_metric = x_metric.as_deref() == Some(col.as_str());
                if !is_x_metric && !y_cols.is_empty() && !y_cols.iter().any(|y| y == col) {
                    continue;
                }
                if let Some(raw_v) = r.get(col) {
                    if let Ok(v) = raw_v.trim().parse::<f64>() {
                        if v.is_finite() {
                            entry.push((col.clone(), v));
                            if !is_x_metric && !logged_y.iter().any(|m| m == col) {
                                logged_y.push(col.clone());
                            }
                        }
                    }
                }
            }
        }

        let mut cfg = Map::new();
        if let Some(gc) = group_col {
            cfg.insert(gc.to_string(), Value::String(group_name.clone()));
        }
        let clean_id: String = group_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let run_id = if clean_id.is_empty() {
            "view".to_string()
        } else {
            clean_id
        };
        write_imported_run(
            out_dir,
            "view".to_string(),
            run_id,
            Value::Object(cfg),
            Vec::new(),
            Value::Object(Map::new()),
            LifecycleState::Finished,
            steps,
            Vec::new(),
            None,
            None,
        )?;
    }

    if logged_y.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no numeric metric columns found in input",
        ));
    }

    Ok((logged_y, x_metric))
}

/// Parse `entity/project`, `entity/project/run_id`, or full W&B / SwanLab URLs.
pub fn parse_remote_spec(spec: &str) -> Result<RemoteRef, String> {
    let mut s = spec.trim();
    if let Some((before, _)) = s.split_once('#') {
        s = before;
    }
    if let Some((before, _)) = s.split_once('?') {
        s = before;
    }
    if let Some(rest) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) {
        s = match rest.split_once('/') {
            Some((_, path)) => path,
            None => return Err("URL missing entity/project path".to_string()),
        };
    } else if let Some((first, rest)) = s.split_once('/') {
        if first.contains('.') {
            s = rest;
        }
    }

    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return Err("expected entity/project[/run_id] or full W&B/SwanLab URL".to_string());
    }
    let entity = parts[0].trim_start_matches('@').to_string();
    let project = parts[1].to_string();
    if entity.is_empty() || project.is_empty() {
        return Err("entity and project must be non-empty".to_string());
    }

    let run_id = match parts.as_slice() {
        [_, _] => None,
        [_, _, "runs", id, ..] if !id.is_empty() => Some((*id).to_string()),
        [_, _, id] if *id != "runs" => Some((*id).to_string()),
        _ => return Err(format!("could not parse remote spec: {spec}")),
    };

    Ok(RemoteRef {
        entity,
        project,
        run_id,
    })
}

/// Extract password for `host` from a standard `.netrc` file.
pub fn parse_netrc_password(contents: &str, host: &str) -> Option<String> {
    let mut tokens = Vec::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        tokens.extend(trimmed.split_whitespace());
    }
    let mut cur_machine: Option<&str> = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "machine" => {
                cur_machine = tokens.get(i + 1).copied();
                i += 2;
            }
            "password" => {
                if cur_machine == Some(host) {
                    return tokens.get(i + 1).map(|s| (*s).to_string());
                }
                i += 2;
            }
            "login" | "account" => i += 2,
            _ => i += 1,
        }
    }
    None
}

fn read_netrc_key(path: PathBuf, host: &str) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    parse_netrc_password(&raw, host)
}

fn home_dir() -> Option<PathBuf> {
    env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from)
}

fn host_from_url(url: &str) -> &str {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.split('/').next().unwrap_or(rest).split(':').next().unwrap_or(rest)
}

fn escape_curl_val(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], "")
}

/// Execute an HTTP request via `curl`, passing auth/headers via `-K -` stdin (never CLI args).
fn curl_json(
    method: &str,
    url: &str,
    auth_config_lines: &[String],
    json_body: Option<&str>,
) -> io::Result<Value> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "-K", "-", "-X", method]);
    if let Some(body) = json_body {
        cmd.args(["-H", "Content-Type: application/json", "--data-raw", body]);
    }
    cmd.arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("failed to launch curl (is curl installed?): {e}"),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        for line in auth_config_lines {
            writeln!(stdin, "{line}")?;
        }
    }

    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::new(
            io::ErrorKind::Other,
            if err.is_empty() {
                format!("curl failed with {}", out.status)
            } else {
                err
            },
        ));
    }

    serde_json::from_slice(&out.stdout).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid JSON response from {url}: {e}"),
        )
    })
}

fn map_lifecycle(state: &str) -> LifecycleState {
    match state.to_ascii_lowercase().as_str() {
        "finished" | "completed" | "success" => LifecycleState::Finished,
        "crashed" | "failed" | "error" => LifecycleState::Crashed,
        "preempted" | "killed" | "aborted" | "stopped" => LifecycleState::Preempted,
        _ => LifecycleState::Started,
    }
}

fn unwrap_wandb_config(raw: Option<&Value>) -> Value {
    let parsed: Value = match raw {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Object(Map::new())),
        Some(v @ Value::Object(_)) => v.clone(),
        _ => return Value::Object(Map::new()),
    };
    let mut out = Map::new();
    if let Value::Object(map) = parsed {
        for (k, v) in map {
            if k.starts_with('_') {
                continue;
            }
            let unwrapped = match v {
                Value::Object(ref inner) if inner.contains_key("value") => inner["value"].clone(),
                other => other,
            };
            out.insert(k, unwrapped);
        }
    }
    Value::Object(out)
}

fn parse_json_object_field(raw: Option<&Value>) -> Value {
    let parsed = match raw {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v @ Value::Object(_)) => Some(v.clone()),
        _ => None,
    };
    match parsed {
        Some(Value::Object(mut m)) => {
            m.retain(|k, _| !k.starts_with('_'));
            Value::Object(m)
        }
        _ => Value::Object(Map::new()),
    }
}

fn detect_mime(bytes: &[u8], path_hint: Option<&str>) -> String {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png".to_string();
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return "image/jpeg".to_string();
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif".to_string();
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp".to_string();
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return "video/mp4".to_string();
    }
    if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return "video/webm".to_string();
    }
    if let Some(p) = path_hint {
        let lower = p.to_ascii_lowercase();
        if lower.ends_with(".png") {
            return "image/png".to_string();
        } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
            return "image/jpeg".to_string();
        } else if lower.ends_with(".gif") {
            return "image/gif".to_string();
        } else if lower.ends_with(".webp") {
            return "image/webp".to_string();
        } else if lower.ends_with(".mp4") || lower.ends_with(".mov") {
            return "video/mp4".to_string();
        } else if lower.ends_with(".webm") {
            return "video/webm".to_string();
        }
    }
    "application/octet-stream".to_string()
}

fn curl_bytes(url: &str, auth_config_lines: &[String]) -> io::Result<Vec<u8>> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--max-time", "20", "-K", "-", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        for line in auth_config_lines {
            writeln!(stdin, "{line}")?;
        }
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("curl download failed ({})", out.status),
        ));
    }
    Ok(out.stdout)
}

fn extract_wandb_media_paths(val: &Value) -> Vec<String> {
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    let ty = obj.get("_type").and_then(Value::as_str).unwrap_or("");
    if !matches!(ty, "image-file" | "video-file" | "images/separated") {
        return Vec::new();
    }
    let mut paths = Vec::new();
    if let Some(p) = obj.get("path").and_then(Value::as_str) {
        if !p.trim().is_empty() {
            paths.push(p.to_string());
        }
    }
    if let Some(arr) = obj.get("filenames").and_then(Value::as_array) {
        for item in arr {
            if let Some(p) = item.as_str() {
                if !p.trim().is_empty() {
                    paths.push(p.to_string());
                }
            }
        }
    }
    paths
}

/// Parse an ISO-8601 UTC/offset timestamp (`YYYY-MM-DDTHH:MM:SS[.fff][Z|+HH:MM|-HH:MM]`)
/// into Unix epoch milliseconds without external crates.
pub(crate) fn parse_iso8601_ms(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.len() < 19 {
        return None;
    }
    let bytes = t.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year: i64 = t[0..4].parse().ok()?;
    let month: u32 = t[5..7].parse().ok()?;
    let day: u32 = t[8..10].parse().ok()?;
    let hour: i64 = t[11..13].parse().ok()?;
    let min: i64 = t[14..16].parse().ok()?;
    let sec: i64 = t[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut rest = &t[19..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits: String = after_dot.chars().take_while(|c| c.is_ascii_digit()).collect();
        rest = &after_dot[digits.len()..];
        if !digits.is_empty() {
            let mut padded = digits;
            while padded.len() < 3 {
                padded.push('0');
            }
            millis = padded[..3].parse().unwrap_or(0);
        }
    }
    let tz_offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign: i64 = if rest.starts_with('+') { 1 } else { -1 };
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = rest[4..6].parse().ok()?;
        sign * (oh * 3600 + om * 60)
    } else {
        0
    };
    // Howard Hinnant's civil-to-days algorithm (days since 1970-01-01)
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let total_secs = days * 86_400 + hour * 3_600 + min * 60 + sec - tz_offset_secs;
    if total_secs < 0 {
        return None;
    }
    Some((total_secs as u64).saturating_mul(1000).saturating_add(millis as u64))
}

pub(crate) fn parse_timestamp_ms(val: &Value) -> Option<u64> {
    match val {
        Value::String(s) => {
            if let Ok(n) = s.trim().parse::<u64>() {
                Some(if n < 1_000_000_000_000 { n.saturating_mul(1000) } else { n })
            } else {
                parse_iso8601_ms(s)
            }
        }
        Value::Number(n) => {
            let f = n.as_f64()?;
            if !f.is_finite() || f <= 0.0 {
                return None;
            }
            Some(if f < 1e12 { (f * 1000.0) as u64 } else { f as u64 })
        }
        _ => None,
    }
}

fn earliest_path_time_ms(paths: &[PathBuf]) -> Option<u64> {
    let mut best: Option<u64> = None;
    for p in paths {
        if let Ok(meta) = fs::metadata(p) {
            let t = meta.created().ok().or_else(|| meta.modified().ok());
            if let Some(Ok(dur)) = t.map(|st| st.duration_since(std::time::UNIX_EPOCH)) {
                let ms = dur.as_millis() as u64;
                best = Some(best.map_or(ms, |b| b.min(ms)));
            }
        }
    }
    best
}

/// Removes the shards of an imported run, all or all but `keep`.
fn remove_import_shards(run_dir_path: &Path, keep: Option<&Path>) {
    if let Ok(entries) = fs::read_dir(run_dir_path.join("events")) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("r0000_a") && s.ends_with(".bin") && Some(entry.path().as_path()) != keep {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// On first import, seed meta.enc with the run's true creation timestamp (e.g. W&B createdAt
/// or TensorBoard file time). If meta.enc already exists, preserve its original created_ms!
fn seed_run_meta(run_dir_path: &Path, meta: &RunMeta, key: Option<&MasterKey>) -> io::Result<()> {
    let meta_path = run_dir_path.join("meta.enc");
    if meta_path.exists() {
        return Ok(());
    }
    fs::create_dir_all(run_dir_path)?;
    let json = serde_json::to_vec(meta).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&meta_path, seal_blob(key, &json)?)
}

#[allow(clippy::too_many_arguments)]
fn write_imported_run(
    out_dir: &Path,
    project: String,
    run_id: String,
    config: Value,
    tags: Vec<String>,
    summary: Value,
    state: LifecycleState,
    steps: BTreeMap<u64, Vec<(String, f64)>>,
    media: Vec<(u64, String, String, Vec<u8>)>,
    key: Option<MasterKey>,
    created_ms: Option<u64>,
) -> io::Result<String> {
    // Replace existing r0000_a*.bin shards in-place so repeated re-imports/polls
    // never accumulate r0000_a0001.bin, r0000_a0002.bin, ... bloat on disk.
    let expected_dir = expected_run_dir_name(&project, &run_id, key.as_ref());
    let run_dir_path = out_dir.join(&expected_dir);
    remove_import_shards(&run_dir_path, None);
    if let Some(ts) = created_ms {
        let meta = RunMeta {
            project: project.clone(),
            id: run_id.clone(),
            config: config.clone(),
            tags: tags.clone(),
            created_ms: ts,
        };
        seed_run_meta(&run_dir_path, &meta, key.as_ref())?;
    }
    let writer = RunWriter::open(WriterConfig {
        root_dir: out_dir.to_path_buf(),
        project,
        run_id,
        shard: "r0000".to_string(),
        config,
        tags,
        key,
        flush_interval_ms: 500,
        write_meta: true,
    })?;
    let run_dir = writer.run_dir_name().to_string();
    for (step, vals) in steps {
        if !vals.is_empty() {
            writer.log_scalars(step, vals);
        }
    }
    for (step, name, mime, data) in media {
        let _ = writer.log_media(step, name, mime, data);
    }
    if let Value::Object(ref m) = summary {
        if !m.is_empty() {
            writer.set_summary(summary)?;
        }
    }
    writer.finish(state);
    Ok(run_dir)
}

/// Lightweight probe checking whether a remote W&B run or project contains image/video media.
pub fn wandb_has_media(r: &RemoteRef) -> bool {
    let base = env::var("WANDB_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://api.wandb.ai".to_string());
    let base = base.trim_end_matches('/');
    let host = host_from_url(base);

    let api_key = env::var("WANDB_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| home_dir().and_then(|h| read_netrc_key(h.join(".netrc"), host)));
    let mut auth_lines = Vec::new();
    if let Some(ref k) = api_key {
        auth_lines.push(format!("user = \"api:{}\"", escape_curl_val(k)));
    }

    let (query, variables) = if let Some(ref run_name) = r.run_id {
        (
            "query($entity: String!, $project: String!, $run: String!) { \
             project(name: $project, entityName: $entity) { \
             run(name: $run) { summaryMetrics history(samples: 5) } } }",
            serde_json::json!({ "entity": r.entity, "project": r.project, "run": run_name }),
        )
    } else {
        (
            "query($entity: String!, $project: String!) { \
             project(name: $project, entityName: $entity) { \
             runs(first: 10) { edges { node { summaryMetrics history(samples: 3) } } } } }",
            serde_json::json!({ "entity": r.entity, "project": r.project }),
        )
    };

    let req_body = serde_json::json!({ "query": query, "variables": variables }).to_string();
    let url = format!("{base}/graphql");
    let Ok(resp) = curl_json("POST", &url, &auth_lines, Some(&req_body)) else {
        return false;
    };

    let mut nodes: Vec<&Value> = Vec::new();
    if r.run_id.is_some() {
        if let Some(n) = resp.pointer("/data/project/run").filter(|v| !v.is_null()) {
            nodes.push(n);
        }
    } else if let Some(edges) = resp.pointer("/data/project/runs/edges").and_then(Value::as_array) {
        for edge in edges {
            if let Some(n) = edge.get("node").filter(|v| !v.is_null()) {
                nodes.push(n);
            }
        }
    }

    for node in nodes {
        let sum = parse_json_object_field(node.get("summaryMetrics"));
        if let Value::Object(map) = sum {
            if map.values().any(|v| !extract_wandb_media_paths(v).is_empty()) {
                return true;
            }
        }
        if let Some(rows) = node.get("history").and_then(Value::as_array) {
            for row in rows {
                let parsed = match row {
                    Value::String(s) => serde_json::from_str::<Value>(s).ok(),
                    v @ Value::Object(_) => Some(v.clone()),
                    _ => None,
                };
                if let Some(Value::Object(map)) = parsed {
                    if map.values().any(|v| !extract_wandb_media_paths(v).is_empty()) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

const WANDB_RUN_FIELDS: &str = "name displayName state tags createdAt config summaryMetrics history(samples: 2000)";
const WANDB_STAMP_FIELDS: &str = "name displayName state historyLineCount heartbeatAt updatedAt";

fn wandb_run_id(node: &Value) -> String {
    node.get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| node.get("displayName").and_then(Value::as_str))
        .unwrap_or("unnamed")
        .to_string()
}

/// What a W&B run looks like without its history: it changes when the run logs, ends or is edited.
fn wandb_run_stamp(node: &Value) -> String {
    ["state", "historyLineCount", "heartbeatAt", "updatedAt"]
        .iter()
        .map(|k| node.get(*k).map(Value::to_string).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("|")
}

/// The directory of a W&B run already pulled as `stamp` describes it. When media are asked for, a run
/// pulled without them does not count.
fn wandb_run_pulled(
    out_dir: &Path,
    project: &str,
    run_id: &str,
    key: Option<&MasterKey>,
    stamp: &str,
    include_media: bool,
) -> Option<String> {
    check_import_stamp(out_dir, project, run_id, key, &format!("{stamp}:media")).or_else(|| {
        if include_media {
            None
        } else {
            check_import_stamp(out_dir, project, run_id, key, stamp)
        }
    })
}

/// The server answered, and did not accept the query: a field it does not know, among other things.
fn wandb_refused_query(e: &io::Error) -> bool {
    let msg = e.to_string();
    msg.starts_with("wandb API error") || msg.contains("returned error: 400")
}

/// Pull one or more runs from Weights & Biases into `out_dir`.
pub fn pull_wandb(
    r: &RemoteRef,
    out_dir: &Path,
    key: Option<MasterKey>,
) -> io::Result<Vec<String>> {
    pull_wandb_with_opts(r, out_dir, key, true)
}

/// Pull one or more runs from Weights & Biases into `out_dir`, optionally skipping media downloads.
pub fn pull_wandb_with_opts(
    r: &RemoteRef,
    out_dir: &Path,
    key: Option<MasterKey>,
    include_media: bool,
) -> io::Result<Vec<String>> {
    let base = env::var("WANDB_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://api.wandb.ai".to_string());
    let base = base.trim_end_matches('/');
    let host = host_from_url(base);

    let api_key = env::var("WANDB_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| home_dir().and_then(|h| read_netrc_key(h.join(".netrc"), host)));

    let mut auth_lines = Vec::new();
    if let Some(ref k) = api_key {
        auth_lines.push(format!("user = \"api:{}\"", escape_curl_val(k)));
    }

    let url = format!("{base}/graphql");
    let ask = |query: String, variables: Value| -> io::Result<Value> {
        let req_body = serde_json::json!({ "query": query, "variables": variables }).to_string();
        let resp = curl_json("POST", &url, &auth_lines, Some(&req_body)).map_err(|e| {
            if api_key.is_none() {
                io::Error::new(
                    e.kind(),
                    format!("{e} (hint: set WANDB_API_KEY or run `wandb login` for private runs)"),
                )
            } else {
                e
            }
        })?;
        if let Some(errs) = resp.get("errors").and_then(Value::as_array) {
            if !errs.is_empty() {
                let msg = errs[0]
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("GraphQL error");
                return Err(io::Error::new(io::ErrorKind::Other, format!("wandb API error: {msg}")));
            }
        }
        Ok(resp)
    };

    // First the runs without their history: what tells whether one changed since it was pulled.
    let list = |fields: &str| match r.run_id {
        Some(ref run_name) => ask(
            format!(
                "query($entity: String!, $project: String!, $run: String!) {{ \
                 project(name: $project, entityName: $entity) {{ run(name: $run) {{ {fields} }} }} }}"
            ),
            serde_json::json!({ "entity": r.entity, "project": r.project, "run": run_name }),
        ),
        None => ask(
            format!(
                "query($entity: String!, $project: String!) {{ \
                 project(name: $project, entityName: $entity) {{ \
                 runs(first: 20) {{ edges {{ node {{ {fields} }} }} }} }} }}"
            ),
            serde_json::json!({ "entity": r.entity, "project": r.project }),
        ),
    };
    // A server that refuses these fields still lists its runs by name: every run is then pulled, as before.
    let (listed, stamped) = match list(WANDB_STAMP_FIELDS) {
        Ok(listed) => (listed, true),
        Err(e) if wandb_refused_query(&e) => (list("name displayName")?, false),
        Err(e) => return Err(e),
    };

    let project_node = listed.pointer("/data/project").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("wandb project {}/{} not found", r.entity, r.project),
        )
    })?;

    let mut listed_nodes: Vec<&Value> = Vec::new();
    if r.run_id.is_some() {
        if let Some(node) = project_node.get("run").filter(|v| !v.is_null()) {
            listed_nodes.push(node);
        }
    } else if let Some(edges) = project_node.pointer("/runs/edges").and_then(Value::as_array) {
        for edge in edges {
            if let Some(node) = edge.get("node").filter(|v| !v.is_null()) {
                listed_nodes.push(node);
            }
        }
    }

    if listed_nodes.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no matching wandb runs found"));
    }

    // A run pulled as it is now is left alone: its history is not asked for, its shard not written again.
    let project_name = format!("wandb/{}/{}", r.entity, r.project);
    let mut imported = Vec::with_capacity(listed_nodes.len());
    let mut changed: Vec<(String, String)> = Vec::new();
    for node in listed_nodes {
        let run_id = wandb_run_id(node);
        let stamp = wandb_run_stamp(node);
        let pulled = stamped
            .then(|| wandb_run_pulled(out_dir, &project_name, &run_id, key.as_ref(), &stamp, include_media))
            .flatten();
        match pulled {
            Some(dir) => imported.push(dir),
            None => changed.push((run_id, stamp)),
        }
    }
    if changed.is_empty() {
        return Ok(imported);
    }

    // Then the runs that changed, with their history, in one request: run `i` under the alias `r{i}`.
    let mut defs = String::from("$entity: String!, $project: String!");
    let mut fields = String::new();
    let mut variables = serde_json::json!({ "entity": r.entity, "project": r.project });
    for (i, (run_id, _)) in changed.iter().enumerate() {
        defs.push_str(&format!(", $r{i}: String!"));
        fields.push_str(&format!(" r{i}: run(name: $r{i}) {{ {WANDB_RUN_FIELDS} }}"));
        variables[format!("r{i}")] = Value::String(run_id.clone());
    }
    let resp = ask(
        format!("query({defs}) {{ project(name: $project, entityName: $entity) {{{fields} }} }}"),
        variables,
    )?;
    let mut run_nodes: Vec<(&Value, String)> = Vec::new();
    for (i, (_, stamp)) in changed.into_iter().enumerate() {
        if let Some(node) = resp.pointer(&format!("/data/project/r{i}")).filter(|v| !v.is_null()) {
            run_nodes.push((node, stamp));
        }
    }

    let mut cached_media: std::collections::BTreeSet<(String, u64, String)> =
        std::collections::BTreeSet::new();
    let mut cached_media_items: BTreeMap<String, Vec<(u64, String, String, Vec<u8>)>> =
        BTreeMap::new();
    if out_dir.exists() {
        let mut existing = crate::reader::Store::new(out_dir.to_path_buf(), key.clone());
        if existing.refresh().is_ok() {
            for run in existing.list_runs() {
                let media_dir = out_dir.join(&run.run_dir).join("media");
                for m in &run.media {
                    if media_dir.join(&m.rel_path).exists() {
                        cached_media.insert((run.id.clone(), m.step, m.metric.clone()));
                        if let Ok(bytes) = existing.read_media(&run.run_dir, &m.rel_path) {
                            cached_media_items
                                .entry(run.id.clone())
                                .or_default()
                                .push((m.step, m.metric.clone(), m.mime.clone(), bytes));
                        }
                    }
                }
            }
        }
    }

    for (node, stamp) in run_nodes {
        let run_id = wandb_run_id(node);
        let state = map_lifecycle(node.get("state").and_then(Value::as_str).unwrap_or("finished"));
        let tags: Vec<String> = node
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        let config = unwrap_wandb_config(node.get("config"));
        let summary = parse_json_object_field(node.get("summaryMetrics"));

        let mut steps: BTreeMap<u64, Vec<(String, f64)>> = BTreeMap::new();
        let mut media_refs: Vec<(u64, String, String)> = Vec::new();
        if let Some(rows) = node.get("history").and_then(Value::as_array) {
            for (idx, row) in rows.iter().enumerate() {
                let parsed = match row {
                    Value::String(s) => serde_json::from_str::<Value>(s).ok(),
                    v @ Value::Object(_) => Some(v.clone()),
                    _ => None,
                };
                if let Some(Value::Object(map)) = parsed {
                    let step = map
                        .get("_step")
                        .and_then(Value::as_u64)
                        .or_else(|| map.get("_step").and_then(Value::as_f64).map(|f| f.max(0.0) as u64))
                        .unwrap_or(idx as u64);
                    let entry = steps.entry(step).or_default();
                    for (k, v) in map {
                        if k.starts_with('_') {
                            continue;
                        }
                        if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
                            entry.push((k, f));
                        } else {
                            for mp in extract_wandb_media_paths(&v) {
                                media_refs.push((step, k.clone(), mp));
                            }
                        }
                    }
                }
            }
        }

        // Also scan summaryMetrics for video-file / image-file dicts (common in RL/Dreamer W&B runs)
        let last_step = steps.keys().next_back().copied().unwrap_or(0);
        if let Value::Object(ref smap) = summary {
            for (k, v) in smap {
                for mp in extract_wandb_media_paths(v) {
                    if !media_refs.iter().any(|(_, _, existing)| existing == &mp) {
                        media_refs.push((last_step, k.clone(), mp));
                    }
                }
            }
        }

        let mut media_items: Vec<(u64, String, String, Vec<u8>)> =
            cached_media_items.remove(&run_id).unwrap_or_default();
        let (media_had, mut media_wanted) = (media_items.len(), 0);
        if include_media && !media_refs.is_empty() {
            if media_refs.len() > 16 {
                let start = media_refs.len() - 16;
                media_refs.drain(0..start);
            }
            let pending_refs: Vec<(u64, String, String)> = media_refs
                .into_iter()
                .filter(|(step, key_name, _)| {
                    !cached_media.contains(&(run_id.clone(), *step, key_name.clone()))
                })
                .collect();
            if !pending_refs.is_empty() {
                media_wanted = pending_refs.len();
                let names: Vec<String> = pending_refs.iter().map(|(_, _, p)| p.clone()).collect();
                let fquery = "query($entity: String!, $project: String!, $run: String!, $names: [String!]) { \
                    project(name: $project, entityName: $entity) { \
                    run(name: $run) { files(names: $names) { edges { node { name url } } } } } }";
                let fbody = serde_json::json!({
                    "query": fquery,
                    "variables": { "entity": r.entity, "project": r.project, "run": run_id, "names": names }
                })
                .to_string();
                if let Ok(fresp) = curl_json("POST", &url, &auth_lines, Some(&fbody)) {
                    let mut url_map: BTreeMap<String, String> = BTreeMap::new();
                    if let Some(edges) = fresp.pointer("/data/project/run/files/edges").and_then(Value::as_array) {
                        for edge in edges {
                            if let (Some(n), Some(u)) = (
                                edge.pointer("/node/name").and_then(Value::as_str),
                                edge.pointer("/node/url").and_then(Value::as_str),
                            ) {
                                url_map.insert(n.to_string(), u.to_string());
                            }
                        }
                    }
                    for (step, key_name, path) in &pending_refs {
                        if let Some(file_url) = url_map.get(path) {
                            if let Ok(bytes) = curl_bytes(file_url, &auth_lines) {
                                let mime = detect_mime(&bytes, Some(path));
                                media_items.push((*step, key_name.clone(), mime, bytes));
                            }
                        }
                    }
                }
            }
        }

        // A media file that did not come leaves the run to be pulled again when media are asked for.
        let with_media = include_media && media_items.len() - media_had == media_wanted;
        let created_ms = node.get("createdAt").and_then(parse_timestamp_ms);
        let dir_name = write_imported_run(
            out_dir,
            project_name.clone(),
            run_id,
            config,
            tags,
            summary,
            state,
            steps,
            media_items,
            key.clone(),
            created_ms,
        )?;
        write_import_stamp(out_dir, &dir_name, &if with_media { format!("{stamp}:media") } else { stamp });
        imported.push(dir_name);
    }
    Ok(imported)
}

/// Pull one or more experiments from SwanLab into `out_dir`.
pub fn pull_swanlab(
    r: &RemoteRef,
    out_dir: &Path,
    key: Option<MasterKey>,
) -> io::Result<Vec<String>> {
    let base = env::var("SWANLAB_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://api.swanlab.cn".to_string());
    let base = base.trim_end_matches('/');
    let host = host_from_url(base);

    let api_key = env::var("SWANLAB_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            home_dir().and_then(|h| read_netrc_key(h.join(".swanlab").join(".netrc"), host))
        });

    let mut auth_lines = Vec::new();
    if let Some(ref k) = api_key {
        auth_lines.push(format!(
            "header = \"Authorization: Bearer {}\"",
            escape_curl_val(k)
        ));
    }

    let list_url = match &r.run_id {
        Some(id) => format!("{base}/api/v1/project/{}/{}/runs/{id}", r.entity, r.project),
        None => format!("{base}/api/v1/project/{}/{}/runs", r.entity, r.project),
    };

    let resp = curl_json("GET", &list_url, &auth_lines, None).map_err(|e| {
        if api_key.is_none() {
            io::Error::new(
                e.kind(),
                format!("{e} (hint: set SWANLAB_API_KEY or configure ~/.swanlab/.netrc)"),
            )
        } else {
            e
        }
    })?;

    let mut run_nodes: Vec<Value> = Vec::new();
    if let Some(arr) = resp
        .as_array()
        .or_else(|| resp.get("data").and_then(Value::as_array))
        .or_else(|| resp.get("runs").and_then(Value::as_array))
    {
        run_nodes.extend(arr.iter().cloned());
    } else if let Some(obj) = resp.get("data").filter(|v| v.is_object()) {
        run_nodes.push(obj.clone());
    } else if resp.is_object() {
        run_nodes.push(resp);
    }

    if run_nodes.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no matching swanlab runs found"));
    }

    let project_name = format!("swanlab/{}/{}", r.entity, r.project);
    let mut imported = Vec::with_capacity(run_nodes.len());

    for node in run_nodes.into_iter().take(20) {
        let run_id = node
            .get("cuid")
            .or_else(|| node.get("id"))
            .or_else(|| node.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("unnamed")
            .to_string();
        let state = map_lifecycle(
            node.get("state")
                .or_else(|| node.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("finished"),
        );
        let tags: Vec<String> = node
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        let config = parse_json_object_field(node.get("config"));
        let summary = parse_json_object_field(node.get("summary"));

        let mut steps: BTreeMap<u64, Vec<(String, f64)>> = BTreeMap::new();
        let metrics_url = format!(
            "{base}/api/v1/project/{}/{}/runs/{run_id}/metrics",
            r.entity, r.project
        );
        if let Ok(m_resp) = curl_json("GET", &metrics_url, &auth_lines, None) {
            let root = m_resp.get("data").unwrap_or(&m_resp);
            if let Some(obj) = root.as_object() {
                for (metric_name, pts) in obj {
                    if let Some(arr) = pts.as_array() {
                        for (idx, pt) in arr.iter().enumerate() {
                            let step = pt
                                .get("step")
                                .or_else(|| pt.get("index"))
                                .and_then(Value::as_u64)
                                .unwrap_or(idx as u64);
                            let val = pt
                                .get("value")
                                .or_else(|| pt.get("data"))
                                .and_then(Value::as_f64);
                            if let Some(f) = val.filter(|f| f.is_finite()) {
                                steps.entry(step).or_default().push((metric_name.clone(), f));
                            }
                        }
                    }
                }
            }
        }

        let created_ms = node
            .get("createdAt")
            .or_else(|| node.get("createTime"))
            .or_else(|| node.get("created_at"))
            .and_then(parse_timestamp_ms);
        let dir_name = write_imported_run(
            out_dir,
            project_name.clone(),
            run_id,
            config,
            tags,
            summary,
            state,
            steps,
            Vec::new(),
            key.clone(),
            created_ms,
        )?;
        imported.push(dir_name);
    }
    Ok(imported)
}

fn parse_wandb_config_yaml(raw: &str) -> Value {
    let mut out = Map::new();
    let mut cur_key: Option<String> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some((k, rest)) = trimmed.split_once(':') {
                let k = k.trim().trim_matches('"').trim_matches('\'').to_string();
                let rest = rest.trim();
                if k.starts_with('_') || k == "wandb_version" {
                    cur_key = None;
                } else if !rest.is_empty() {
                    let v = serde_json::from_str(rest)
                        .unwrap_or_else(|_| Value::String(rest.trim_matches('"').trim_matches('\'').to_string()));
                    out.insert(k, v);
                    cur_key = None;
                } else {
                    cur_key = Some(k);
                }
            }
        } else if let Some(ref k) = cur_key {
            if let Some(rest) = trimmed.strip_prefix("value:") {
                let val_s = rest.trim();
                let v = serde_json::from_str(val_s)
                    .unwrap_or_else(|_| Value::String(val_s.trim_matches('"').trim_matches('\'').to_string()));
                out.insert(k.clone(), v);
                cur_key = None;
            }
        }
    }
    Value::Object(out)
}

const LEVELDB_BLOCK_SIZE: usize = 32768;
const LEVELDB_REC_HDR: usize = 7;

fn read_pb_str<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let len = read_pb_varint(buf, pos)? as usize;
    if len > buf.len() - *pos {
        return None;
    }
    let s = std::str::from_utf8(&buf[*pos..*pos + len]).ok()?;
    *pos += len;
    Some(s)
}

fn read_pb_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = read_pb_varint(buf, pos)? as usize;
    if len > buf.len() - *pos {
        return None;
    }
    let slice = &buf[*pos..*pos + len];
    *pos += len;
    Some(slice)
}

/// Shared decoder for W&B ConfigItem, HistoryItem, and SummaryItem:
/// field 1 = key (string), field 16 = value_json (string).
fn decode_wandb_kv_item(buf: &[u8]) -> Option<(String, Value)> {
    let mut pos = 0;
    let mut key = String::new();
    let mut val_json: Option<String> = None;
    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        match (field, wire) {
            (1, 2) => key = read_pb_str(buf, &mut pos)?.to_string(),
            (16, 2) => val_json = Some(read_pb_str(buf, &mut pos)?.to_string()),
            _ => skip_pb_field(buf, &mut pos, wire)?,
        }
    }
    if key.is_empty() {
        return None;
    }
    let raw = val_json?;
    let val = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
    Some((key, val))
}

#[derive(Default)]
struct WandbBinaryData {
    run_id: Option<String>,
    display_name: Option<String>,
    project: Option<String>,
    tags: Vec<String>,
    config: Map<String, Value>,
    summary: Map<String, Value>,
    steps: BTreeMap<u64, Vec<(String, f64)>>,
    row_counter: u64,
}

fn decode_wandb_record(buf: &[u8], out: &mut WandbBinaryData) {
    let mut pos = 0;
    while pos < buf.len() {
        let Some(tag) = read_pb_varint(buf, &mut pos) else {
            break;
        };
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        match (field, wire) {
            // field 1: RunRecord
            (1, 2) => {
                let Some(sub) = read_pb_bytes(buf, &mut pos) else {
                    break;
                };
                let mut sp = 0;
                while sp < sub.len() {
                    let Some(st) = read_pb_varint(sub, &mut sp) else {
                        break;
                    };
                    let sf = st >> 3;
                    let sw = (st & 7) as u8;
                    match (sf, sw) {
                        (1, 2) => {
                            if let Some(s) = read_pb_str(sub, &mut sp) {
                                if !s.is_empty() {
                                    out.run_id = Some(s.to_string());
                                }
                            }
                        }
                        (4, 2) => {
                            if let Some(cfg_buf) = read_pb_bytes(sub, &mut sp) {
                                let mut cp = 0;
                                while cp < cfg_buf.len() {
                                    let Some(ct) = read_pb_varint(cfg_buf, &mut cp) else {
                                        break;
                                    };
                                    let cf = ct >> 3;
                                    let cw = (ct & 7) as u8;
                                    if cf == 1 && cw == 2 {
                                        if let Some(item_buf) = read_pb_bytes(cfg_buf, &mut cp) {
                                            if let Some((k, v)) = decode_wandb_kv_item(item_buf) {
                                                if !k.starts_with('_') {
                                                    out.config.insert(k, v);
                                                }
                                            }
                                        }
                                    } else if skip_pb_field(cfg_buf, &mut cp, cw).is_none() {
                                        break;
                                    }
                                }
                            }
                        }
                        (6, 2) => {
                            if let Some(s) = read_pb_str(sub, &mut sp) {
                                if !s.is_empty() {
                                    out.display_name = Some(s.to_string());
                                }
                            }
                        }
                        (8, 2) => {
                            if let Some(s) = read_pb_str(sub, &mut sp) {
                                if !s.is_empty() && !out.tags.iter().any(|t| t == s) {
                                    out.tags.push(s.to_string());
                                }
                            }
                        }
                        (15, 2) => {
                            if let Some(s) = read_pb_str(sub, &mut sp) {
                                if !s.is_empty() {
                                    out.project = Some(s.to_string());
                                }
                            }
                        }
                        _ => {
                            if skip_pb_field(sub, &mut sp, sw).is_none() {
                                break;
                            }
                        }
                    }
                }
            }
            // field 2: HistoryRecord
            (2, 2) => {
                let Some(sub) = read_pb_bytes(buf, &mut pos) else {
                    break;
                };
                let mut sp = 0;
                let mut step: Option<u64> = None;
                let mut pairs: Vec<(String, f64)> = Vec::new();
                while sp < sub.len() {
                    let Some(st) = read_pb_varint(sub, &mut sp) else {
                        break;
                    };
                    let sf = st >> 3;
                    let sw = (st & 7) as u8;
                    match (sf, sw) {
                        (1, 2) => {
                            if let Some(item_buf) = read_pb_bytes(sub, &mut sp) {
                                if let Some((k, v)) = decode_wandb_kv_item(item_buf) {
                                    if k == "_step" {
                                        if let Some(u) = v
                                            .as_u64()
                                            .or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))
                                        {
                                            step = Some(u);
                                        }
                                    } else if !k.starts_with('_') {
                                        if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
                                            pairs.push((k, f));
                                        }
                                    }
                                }
                            }
                        }
                        (2, 2) => {
                            if let Some(step_buf) = read_pb_bytes(sub, &mut sp) {
                                let mut tp = 0;
                                while tp < step_buf.len() {
                                    let Some(tt) = read_pb_varint(step_buf, &mut tp) else {
                                        break;
                                    };
                                    let tf = tt >> 3;
                                    let tw = (tt & 7) as u8;
                                    if tf == 1 && tw == 0 {
                                        if let Some(n) = read_pb_varint(step_buf, &mut tp) {
                                            step = Some((n as i64).max(0) as u64);
                                        }
                                    } else if skip_pb_field(step_buf, &mut tp, tw).is_none() {
                                        break;
                                    }
                                }
                            }
                        }
                        _ => {
                            if skip_pb_field(sub, &mut sp, sw).is_none() {
                                break;
                            }
                        }
                    }
                }
                if !pairs.is_empty() {
                    let s = step.unwrap_or(out.row_counter);
                    out.row_counter = out.row_counter.max(s + 1);
                    out.steps.entry(s).or_default().extend(pairs);
                }
            }
            // field 3: SummaryRecord
            (3, 2) => {
                let Some(sub) = read_pb_bytes(buf, &mut pos) else {
                    break;
                };
                let mut sp = 0;
                while sp < sub.len() {
                    let Some(st) = read_pb_varint(sub, &mut sp) else {
                        break;
                    };
                    let sf = st >> 3;
                    let sw = (st & 7) as u8;
                    if sf == 1 && sw == 2 {
                        if let Some(item_buf) = read_pb_bytes(sub, &mut sp) {
                            if let Some((k, v)) = decode_wandb_kv_item(item_buf) {
                                if !k.starts_with('_') {
                                    out.summary.insert(k, v);
                                }
                            }
                        }
                    } else if skip_pb_field(sub, &mut sp, sw).is_none() {
                        break;
                    }
                }
            }
            _ => {
                if skip_pb_field(buf, &mut pos, wire).is_none() {
                    break;
                }
            }
        }
    }
}

fn parse_wandb_binary_file(path: &Path) -> io::Result<WandbBinaryData> {
    let raw = fs::read(path)?;
    let mut data = WandbBinaryData::default();
    let mut pos = if raw.starts_with(b":W&B") && raw.len() >= 7 {
        7
    } else {
        0
    };
    let mut frag: Vec<u8> = Vec::new();
    let mut in_frag = false;

    while pos < raw.len() {
        let block_rem = LEVELDB_BLOCK_SIZE - (pos % LEVELDB_BLOCK_SIZE);
        if block_rem < LEVELDB_REC_HDR {
            pos = pos.saturating_add(block_rem);
            continue;
        }
        if pos + LEVELDB_REC_HDR > raw.len() {
            break;
        }
        let len = u16::from_le_bytes([raw[pos + 4], raw[pos + 5]]) as usize;
        let rec_type = raw[pos + 6];
        if rec_type == 0 {
            pos = pos.saturating_add(block_rem);
            continue;
        }
        pos += LEVELDB_REC_HDR;
        if pos + len > raw.len() {
            break;
        }
        let chunk = &raw[pos..pos + len];
        pos += len;
        match rec_type {
            1 => {
                in_frag = false;
                frag.clear();
                decode_wandb_record(chunk, &mut data);
            }
            2 => {
                frag.clear();
                frag.extend_from_slice(chunk);
                in_frag = true;
            }
            3 => {
                if in_frag {
                    frag.extend_from_slice(chunk);
                }
            }
            4 => {
                if in_frag {
                    frag.extend_from_slice(chunk);
                    in_frag = false;
                    decode_wandb_record(&frag, &mut data);
                    frag.clear();
                }
            }
            _ => {
                in_frag = false;
                frag.clear();
            }
        }
    }
    Ok(data)
}

fn find_wandb_binary_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("wandb"))
        .collect();
    files.sort();
    files.into_iter().next()
}

fn convert_single_wandb_dir(
    run_path: &Path,
    out_dir: &Path,
    key: Option<MasterKey>,
) -> io::Result<String> {
    let mut bin_data = if run_path.is_file() {
        parse_wandb_binary_file(run_path)?
    } else if let Some(wb_file) = find_wandb_binary_in_dir(run_path) {
        parse_wandb_binary_file(&wb_file).unwrap_or_default()
    } else {
        WandbBinaryData::default()
    };

    let files_dir = if run_path.is_file() {
        run_path.parent().map(|p| p.join("files")).unwrap_or_else(|| PathBuf::from("."))
    } else if run_path.join("files").is_dir() {
        run_path.join("files")
    } else {
        run_path.to_path_buf()
    };

    let fallback_id = run_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wandb-local")
        .to_string();
    let run_id = bin_data
        .display_name
        .or(bin_data.run_id)
        .unwrap_or(fallback_id);
    let project = bin_data
        .project
        .map(|p| format!("wandb/{p}"))
        .unwrap_or_else(|| "wandb/local".to_string());

    let stamp = compute_source_stamp(&[run_path.to_path_buf()]);
    if let Some(existing) = check_import_stamp(out_dir, &project, &run_id, key.as_ref(), &stamp) {
        return Ok(existing);
    }

    if let Ok(raw_cfg) = fs::read_to_string(files_dir.join("config.yaml")) {
        if let Value::Object(map) = parse_wandb_config_yaml(&raw_cfg) {
            for (k, v) in map {
                bin_data.config.entry(k).or_insert(v);
            }
        }
    }

    if let Ok(raw_sum) = fs::read_to_string(files_dir.join("wandb-summary.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw_sum) {
            if let Value::Object(map) = parse_json_object_field(Some(&v)) {
                for (k, v) in map {
                    bin_data.summary.entry(k).or_insert(v);
                }
            }
        }
    }

    let mut media_items: Vec<(u64, String, String, Vec<u8>)> = Vec::new();
    let mut seen_media_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();

    let history_path = files_dir.join("wandb-history.jsonl");
    if let Ok(raw) = fs::read_to_string(&history_path) {
        let fill_scalars = bin_data.steps.is_empty();
        for (idx, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
                let step = map
                    .get("_step")
                    .and_then(Value::as_u64)
                    .or_else(|| map.get("_step").and_then(Value::as_f64).map(|f| f.max(0.0) as u64))
                    .unwrap_or(idx as u64);
                for (k, v) in map {
                    if k.starts_with('_') {
                        continue;
                    }
                    if fill_scalars {
                        if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
                            bin_data.steps.entry(step).or_default().push((k.clone(), f));
                            continue;
                        }
                    }
                    for rel in extract_wandb_media_paths(&v) {
                        let candidate = files_dir.join(&rel);
                        if candidate.is_file() && seen_media_paths.insert(candidate.clone()) {
                            if let Ok(bytes) = fs::read(&candidate) {
                                let mime = detect_mime(&bytes, Some(&rel));
                                media_items.push((step, k.clone(), mime, bytes));
                            }
                        }
                    }
                }
            }
        }
    }

    // Also scan wandb-summary.json for video-file / image-file dicts
    let last_step = bin_data.steps.keys().next_back().copied().unwrap_or(0);
    for (k, v) in &bin_data.summary {
        for rel in extract_wandb_media_paths(v) {
            let candidate = files_dir.join(&rel);
            if candidate.is_file() && seen_media_paths.insert(candidate.clone()) {
                if let Ok(bytes) = fs::read(&candidate) {
                    let mime = detect_mime(&bytes, Some(&rel));
                    media_items.push((last_step, k.clone(), mime, bytes));
                }
            }
        }
    }

    for sub in ["media/images", "media/videos"] {
        let dir = files_dir.join(sub);
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
            paths.sort();
            for (idx, p) in paths.into_iter().take(24).enumerate() {
                if !seen_media_paths.insert(p.clone()) {
                    continue;
                }
                if let Ok(bytes) = fs::read(&p) {
                    let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("media");
                    let mime = detect_mime(&bytes, Some(fname));
                    if mime.starts_with("image/") || mime.starts_with("video/") {
                        let tag = p
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("media")
                            .split('_')
                            .next()
                            .unwrap_or("media");
                        media_items.push((idx as u64, format!("{sub}/{tag}"), mime, bytes));
                    }
                }
            }
        }
    }

    let wb_created_ms = fs::read_to_string(files_dir.join("wandb-metadata.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("startedAt").and_then(parse_timestamp_ms))
        .or_else(|| earliest_path_time_ms(&[run_path.to_path_buf()]));

    let dir_name = write_imported_run(
        out_dir,
        project,
        run_id,
        Value::Object(bin_data.config),
        bin_data.tags,
        Value::Object(bin_data.summary),
        LifecycleState::Finished,
        bin_data.steps,
        media_items,
        key,
        wb_created_ms,
    )?;
    write_import_stamp(out_dir, &dir_name, &stamp);
    Ok(dir_name)
}

/// Convert a local W&B run directory, offline `.wandb` binary file, or parent `wandb/` folder into `out_dir`.
pub fn convert_wandb_dir(
    src_dir: &Path,
    out_dir: &Path,
    key: Option<MasterKey>,
) -> io::Result<Vec<String>> {
    if src_dir.is_file() {
        return Ok(vec![convert_single_wandb_dir(src_dir, out_dir, key)?]);
    }
    let is_single = src_dir.join("files").is_dir()
        || src_dir.join("wandb-history.jsonl").is_file()
        || src_dir.join("wandb-summary.json").is_file()
        || find_wandb_binary_in_dir(src_dir).is_some();
    if is_single {
        return Ok(vec![convert_single_wandb_dir(src_dir, out_dir, key)?]);
    }

    let mut run_dirs: Vec<PathBuf> = fs::read_dir(src_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && (p.join("files").is_dir()
                    || p.join("wandb-history.jsonl").is_file()
                    || p.join("wandb-summary.json").is_file()
                    || find_wandb_binary_in_dir(p).is_some())
        })
        .collect();
    run_dirs.sort();
    if run_dirs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no local W&B runs found in {}", src_dir.display()),
        ));
    }
    let mut imported = Vec::with_capacity(run_dirs.len());
    for rd in run_dirs {
        imported.push(convert_single_wandb_dir(&rd, out_dir, key.clone())?);
    }
    Ok(imported)
}

fn read_pb_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        val |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn skip_pb_field(buf: &[u8], pos: &mut usize, wire_type: u8) -> Option<()> {
    match wire_type {
        0 => {
            read_pb_varint(buf, pos)?;
            Some(())
        }
        1 => {
            if *pos + 8 > buf.len() {
                return None;
            }
            *pos += 8;
            Some(())
        }
        2 => {
            let len = read_pb_varint(buf, pos)? as usize;
            if len > buf.len() - *pos {
                return None;
            }
            *pos += len;
            Some(())
        }
        5 => {
            if *pos + 4 > buf.len() {
                return None;
            }
            *pos += 4;
            Some(())
        }
        _ => None,
    }
}

fn decode_tensor_scalar(buf: &[u8]) -> Option<f64> {
    let mut pos = 0;
    let mut dtype: u64 = 0;
    let mut content: Option<&[u8]> = None;
    let mut float_val: Option<f64> = None;
    let mut double_val: Option<f64> = None;

    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        match (field, wire) {
            (1, 0) => dtype = read_pb_varint(buf, &mut pos)?,
            (4, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if len > buf.len() - pos {
                    return None;
                }
                content = Some(&buf[pos..pos + len]);
                pos += len;
            }
            (5, 5) => {
                if pos + 4 > buf.len() {
                    return None;
                }
                float_val = Some(f32::from_le_bytes(buf[pos..pos + 4].try_into().ok()?) as f64);
                pos += 4;
            }
            (5, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if len > buf.len() - pos {
                    return None;
                }
                if len >= 4 {
                    float_val = Some(f32::from_le_bytes(buf[pos..pos + 4].try_into().ok()?) as f64);
                }
                pos += len;
            }
            (6, 1) => {
                if pos + 8 > buf.len() {
                    return None;
                }
                double_val = Some(f64::from_le_bytes(buf[pos..pos + 8].try_into().ok()?));
                pos += 8;
            }
            (6, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if len > buf.len() - pos {
                    return None;
                }
                if len >= 8 {
                    double_val = Some(f64::from_le_bytes(buf[pos..pos + 8].try_into().ok()?));
                }
                pos += len;
            }
            _ => skip_pb_field(buf, &mut pos, wire)?,
        }
    }

    if let Some(v) = float_val.or(double_val) {
        return Some(v);
    }
    if let Some(bytes) = content {
        return match (dtype, bytes.len()) {
            (1, 4) | (0, 4) => Some(f32::from_le_bytes(bytes.try_into().ok()?) as f64),
            (2, 8) => Some(f64::from_le_bytes(bytes.try_into().ok()?)),
            (3, 4) => Some(i32::from_le_bytes(bytes.try_into().ok()?) as f64),
            (9, 8) => Some(i64::from_le_bytes(bytes.try_into().ok()?) as f64),
            _ => None,
        };
    }
    None
}

enum SummaryPayload {
    Scalar(f64),
    Image(Vec<u8>),
    Text(String),
}

/// The first string of a string tensor, which is how TensorBoard keeps a text summary.
fn decode_tensor_string(buf: &[u8]) -> Option<String> {
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        if field == 8 && wire == 2 {
            let len = read_pb_varint(buf, &mut pos)? as usize;
            if len > buf.len() - pos {
                return None;
            }
            return Some(String::from_utf8_lossy(&buf[pos..pos + len]).into_owned());
        } else {
            skip_pb_field(buf, &mut pos, wire)?;
        }
    }
    None
}

fn decode_summary_image(buf: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        if field == 4 && wire == 2 {
            let len = read_pb_varint(buf, &mut pos)? as usize;
            if len > buf.len() - pos {
                return None;
            }
            return Some(buf[pos..pos + len].to_vec());
        } else {
            skip_pb_field(buf, &mut pos, wire)?;
        }
    }
    None
}

fn decode_summary_value(buf: &[u8]) -> Option<(String, SummaryPayload)> {
    let mut pos = 0;
    let mut tag_name = String::new();
    let mut val: Option<f64> = None;
    let mut img: Option<Vec<u8>> = None;
    let mut text: Option<String> = None;

    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        match (field, wire) {
            (1, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if len > buf.len() - pos {
                    return None;
                }
                tag_name = String::from_utf8_lossy(&buf[pos..pos + len]).into_owned();
                pos += len;
            }
            (2, 5) => {
                if pos + 4 > buf.len() {
                    return None;
                }
                val = Some(f32::from_le_bytes(buf[pos..pos + 4].try_into().ok()?) as f64);
                pos += 4;
            }
            (4, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if len > buf.len() - pos {
                    return None;
                }
                if let Some(bytes) = decode_summary_image(&buf[pos..pos + len]) {
                    if !bytes.is_empty() {
                        img = Some(bytes);
                    }
                }
                pos += len;
            }
            (8, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if len > buf.len() - pos {
                    return None;
                }
                if val.is_none() {
                    val = decode_tensor_scalar(&buf[pos..pos + len]);
                }
                if val.is_none() {
                    text = decode_tensor_string(&buf[pos..pos + len]);
                }
                pos += len;
            }
            _ => skip_pb_field(buf, &mut pos, wire)?,
        }
    }

    if tag_name.is_empty() {
        return None;
    }
    if let Some(bytes) = img {
        return Some((tag_name, SummaryPayload::Image(bytes)));
    }
    if let Some(v) = val.filter(|v| v.is_finite()) {
        return Some((tag_name, SummaryPayload::Scalar(v)));
    }
    text.map(|t| (tag_name, SummaryPayload::Text(t)))
}

struct TbScalar {
    step: u64,
    wall_ms: u64,
    tag: String,
    value: f64,
}

struct TbImage {
    step: u64,
    wall_ms: u64,
    tag: String,
    mime: String,
    data: Vec<u8>,
}

/// What was read of the TensorBoard logs of a run, in the order it was written.
#[derive(Default)]
struct TbEvents {
    scalars: Vec<TbScalar>,
    images: Vec<TbImage>,
    /// The training arguments, when the logs hold them.
    config: Option<Map<String, Value>>,
}

fn decode_tfevent_record(buf: &[u8], out: &mut TbEvents) {
    let mut pos = 0;
    let mut step: u64 = 0;
    let mut wall_ms: u64 = 0;
    let mut summaries: Vec<&[u8]> = Vec::new();

    while pos < buf.len() {
        let Some(tag) = read_pb_varint(buf, &mut pos) else {
            break;
        };
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        match (field, wire) {
            (1, 1) => {
                if pos + 8 > buf.len() {
                    break;
                }
                let secs = f64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                if secs.is_finite() && secs > 0.0 {
                    wall_ms = (secs * 1000.0) as u64;
                }
                pos += 8;
            }
            (2, 0) => {
                let Some(s) = read_pb_varint(buf, &mut pos) else {
                    break;
                };
                step = (s as i64).max(0) as u64;
            }
            (5, 2) => {
                let Some(len) = read_pb_varint(buf, &mut pos) else {
                    break;
                };
                let len = len as usize;
                if len > buf.len() - pos {
                    break;
                }
                summaries.push(&buf[pos..pos + len]);
                pos += len;
            }
            _ => {
                if skip_pb_field(buf, &mut pos, wire).is_none() {
                    break;
                }
            }
        }
    }

    // An event without a time of its own takes the time it is read at.
    if wall_ms == 0 {
        wall_ms = now_ms();
    }
    for sum_buf in summaries {
        let mut spos = 0;
        while spos < sum_buf.len() {
            let Some(tag) = read_pb_varint(sum_buf, &mut spos) else {
                break;
            };
            let field = tag >> 3;
            let wire = (tag & 7) as u8;
            if field == 1 && wire == 2 {
                let Some(len) = read_pb_varint(sum_buf, &mut spos) else {
                    break;
                };
                let len = len as usize;
                if len > sum_buf.len() - spos {
                    break;
                }
                if let Some((metric, payload)) = decode_summary_value(&sum_buf[spos..spos + len]) {
                    match payload {
                        SummaryPayload::Scalar(value) => out.scalars.push(TbScalar { step, wall_ms, tag: metric, value }),
                        SummaryPayload::Image(data) => {
                            let mime = detect_mime(&data, None);
                            out.images.push(TbImage { step, wall_ms, tag: metric, mime, data });
                        }
                        // HuggingFace Trainer writes its training arguments once, as JSON, in the text
                        // summary `args`: they are the config of the run.
                        SummaryPayload::Text(text) => {
                            if metric.strip_suffix("/text_summary").unwrap_or(&metric) == "args" {
                                if let Ok(Value::Object(args)) = serde_json::from_str(&text) {
                                    out.config = Some(args);
                                }
                            }
                        }
                    }
                }
                spos += len;
            } else if skip_pb_field(sum_buf, &mut spos, wire).is_none() {
                break;
            }
        }
    }
}

/// Reads the records of a TensorBoard log from `from` on, and returns where the last whole record ends: a
/// record that is still being written is left for the next read.
fn parse_tfevents_file(path: &Path, from: u64, out: &mut TbEvents) -> io::Result<u64> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)?;
    let mut pos = 0usize;
    while pos + 12 <= raw.len() {
        let len = u64::from_le_bytes(raw[pos..pos + 8].try_into().unwrap()) as usize;
        let Some(end) = (pos + 12).checked_add(len).and_then(|e| e.checked_add(4)) else {
            break;
        };
        if end > raw.len() {
            break;
        }
        decode_tfevent_record(&raw[pos + 12..end - 4], out);
        pos = end;
    }
    Ok(from + pos as u64)
}

/// How far a TensorBoard log was read.
#[derive(Serialize, Deserialize)]
struct TbLog {
    name: String,
    read: u64,
    /// Hash of its first bytes: a log written again under the same name gives another one.
    head: String,
}

/// A metric the shard defines, with the last step written for it.
#[derive(Clone, Serialize, Deserialize)]
struct TbMetric {
    name: String,
    last_step: u64,
}

/// Where the import of a TensorBoard run stopped: how far each log was read, and what the shard holds. With
/// it the next import adds the new points at the end of the shard, without reading the logs or writing the
/// shard again from their start.
#[derive(Serialize, Deserialize)]
struct TbCursor {
    /// The logs, in name order.
    logs: Vec<TbLog>,
    salt: String,
    shard_len: u64,
    seq: u64,
    /// The metrics, in the order of their ids in the shard.
    metrics: Vec<TbMetric>,
}

const TB_CURSOR_FILE: &str = ".import_cursor";
const TB_STAMP_ARGS: &str = "+args";
const TB_HEAD_LEN: u64 = 64;

impl TbCursor {
    fn load(run_dir_path: &Path, key: Option<&MasterKey>) -> Option<Self> {
        let sealed = fs::read(run_dir_path.join(TB_CURSOR_FILE)).ok()?;
        serde_json::from_slice(&open_blob(key, &sealed).ok()?).ok()
    }

    fn save(&self, run_dir_path: &Path, key: Option<&MasterKey>) -> io::Result<()> {
        let json = serde_json::to_vec(self).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        atomic_write(&run_dir_path.join(TB_CURSOR_FILE), &seal_blob(key, &json)?)
    }
}

fn tb_log_head(path: &Path, read: u64) -> Option<String> {
    let mut head = vec![0u8; read.min(TB_HEAD_LEN) as usize];
    if read > 0 {
        fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    }
    Some(hex_encode(&blake3::hash(&head).as_bytes()[..8]))
}

/// Reads the logs from where `known` stopped. `None`: the logs are not the ones `known` was taken on, or one
/// of them cannot be read.
fn read_new_tensorboard_events(files: &[PathBuf], known: &[TbLog]) -> Option<(Vec<TbLog>, TbEvents)> {
    if files.len() < known.len() {
        return None;
    }
    let mut events = TbEvents::default();
    let mut logs = Vec::with_capacity(files.len());
    for (i, file) in files.iter().enumerate() {
        let name = file.file_name()?.to_string_lossy().into_owned();
        let from = match known.get(i) {
            Some(log) => {
                let same = log.name == name
                    && fs::metadata(file).ok()?.len() >= log.read
                    && tb_log_head(file, log.read).as_ref() == Some(&log.head);
                if !same {
                    return None;
                }
                log.read
            }
            None => 0,
        };
        let read = parse_tfevents_file(file, from, &mut events).ok()?;
        logs.push(TbLog { name, read, head: tb_log_head(file, read)? });
    }
    Some((logs, events))
}

/// Reads the logs from their start. A log that cannot be read counts as empty, and the others are imported.
fn read_all_tensorboard_events(files: &[PathBuf]) -> (Vec<TbLog>, TbEvents) {
    let mut events = TbEvents::default();
    let mut logs = Vec::with_capacity(files.len());
    for file in files {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let read = parse_tfevents_file(file, 0, &mut events).unwrap_or(0);
        let log = match tb_log_head(file, read) {
            Some(head) => TbLog { name, read, head },
            None => TbLog { name, read: 0, head: tb_log_head(file, 0).unwrap_or_default() },
        };
        logs.push(log);
    }
    (logs, events)
}

/// A file that says an import is writing this run. A second import of the same run at the same moment
/// leaves the run alone: two of them would write the same record numbers in the same shard.
struct ImportLock(PathBuf);

/// An import that died leaves its lock behind: it is taken over after this long.
const IMPORT_LOCK_STALE: std::time::Duration = std::time::Duration::from_secs(600);

impl ImportLock {
    fn take(run_dir_path: &Path) -> Option<Self> {
        let path = run_dir_path.join(".import_lock");
        let age = fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|age| age > IMPORT_LOCK_STALE) {
            let _ = fs::remove_file(&path);
        }
        fs::OpenOptions::new().write(true).create_new(true).open(&path).ok().map(|_| Self(path))
    }
}

impl Drop for ImportLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Writes scalars and images at the end of a shard, each with the time TensorBoard wrote it at, and keeps
/// `metrics` in step with what the shard defines.
fn write_tensorboard_events(
    fw: &mut FrameWriter,
    run_dir_path: &Path,
    key: Option<&MasterKey>,
    mut events: TbEvents,
    metrics: &mut Vec<TbMetric>,
) -> io::Result<()> {
    let mut intern = |fw: &mut FrameWriter, name: &str, step: Option<u64>| -> io::Result<u32> {
        let id = fw.intern(name)?;
        if id as usize == metrics.len() {
            metrics.push(TbMetric { name: name.to_string(), last_step: 0 });
        }
        if let Some(step) = step {
            metrics[id as usize].last_step = step;
        }
        Ok(id)
    };
    // The points of a step go in one record, and the records in step order: the reader does not sort the
    // points of one shard.
    events.scalars.sort_by_key(|s| s.step);
    let mut scalars = events.scalars.iter().peekable();
    while let Some(first) = scalars.next() {
        let step = Some(first.step);
        let mut values = vec![(intern(fw, &first.tag, step)?, first.value)];
        while values.len() < u16::MAX as usize {
            let Some(next) = scalars.next_if(|s| s.step == first.step) else { break };
            values.push((intern(fw, &next.tag, step)?, next.value));
        }
        fw.write_record(&Record::ScalarBatch { step: first.step, wall_ms: first.wall_ms, values })?;
    }
    for image in events.images {
        let rel_path = store_media(run_dir_path, key, image.step, &image.data)?;
        let metric_id = intern(fw, &image.tag, None)?;
        fw.write_record(&Record::MediaRef { step: image.step, wall_ms: image.wall_ms, metric_id, mime: image.mime, rel_path })?;
    }
    // The cursor is written after this, and must not say more than what the disk holds.
    fw.sync()
}

/// Gives the run the config its logs hold, when `meta.enc` has another one. The reader sees that the file
/// changed and reads it again.
fn set_run_config(run_dir_path: &Path, config: Map<String, Value>, key: Option<&MasterKey>) -> io::Result<()> {
    let meta_path = run_dir_path.join("meta.enc");
    let invalid = |e: serde_json::Error| io::Error::new(io::ErrorKind::InvalidData, e);
    let mut meta: RunMeta = serde_json::from_slice(&open_blob(key, &fs::read(&meta_path)?)?).map_err(invalid)?;
    let config = Value::Object(config);
    if meta.config == config {
        return Ok(());
    }
    meta.config = config;
    atomic_write(&meta_path, &seal_blob(key, &serde_json::to_vec(&meta).map_err(invalid)?)?)
}

/// Adds to the shard what the logs gained since `cursor`. `None`: the logs or the shard are not the ones the
/// cursor was taken on, or a metric went back to an earlier step, and the run is imported from its start.
fn append_tensorboard_run(
    run_dir_path: &Path,
    shard: &Path,
    files: &[PathBuf],
    key: Option<&MasterKey>,
    cursor: TbCursor,
) -> Option<TbCursor> {
    let (logs, mut events) = read_new_tensorboard_events(files, &cursor.logs)?;
    if let Some(config) = events.config.take() {
        set_run_config(run_dir_path, config, key).ok()?;
    }
    let names: Vec<String> = cursor.metrics.iter().map(|m| m.name.clone()).collect();
    let mut fw = FrameWriter::reopen(shard, key, cursor.seq, &names).ok()?;
    if fw.len != cursor.shard_len || hex_encode(&fw.salt) != cursor.salt {
        return None;
    }
    let last_step: HashMap<&str, u64> = cursor.metrics.iter().map(|m| (m.name.as_str(), m.last_step)).collect();
    if events.scalars.iter().any(|s| last_step.get(s.tag.as_str()).is_some_and(|last| s.step < *last)) {
        return None;
    }
    let mut metrics = cursor.metrics.clone();
    write_tensorboard_events(&mut fw, run_dir_path, key, events, &mut metrics).ok()?;
    // Something else wrote to the shard in the meantime: it is written again under a new salt.
    if fs::metadata(shard).ok()?.len() != fw.len {
        return None;
    }
    Some(TbCursor { logs, salt: cursor.salt, shard_len: fw.len, seq: fw.seq, metrics })
}

/// Imports the run from the start of its logs, into a new shard that takes the place of the one before.
fn rewrite_tensorboard_run(
    run_dir_path: &Path,
    shard: &Path,
    run_id: &str,
    files: &[PathBuf],
    key: Option<&MasterKey>,
) -> io::Result<TbCursor> {
    let (logs, mut events) = read_all_tensorboard_events(files);
    let config = events.config.take().unwrap_or_default();
    let created_ms = earliest_path_time_ms(files).unwrap_or_else(now_ms);
    let walls = events.scalars.iter().map(|s| s.wall_ms).chain(events.images.iter().map(|i| i.wall_ms));
    let finished_ms = walls.max().unwrap_or(created_ms);
    let meta = RunMeta {
        project: "tensorboard".to_string(),
        id: run_id.to_string(),
        config: Value::Object(config.clone()),
        tags: Vec::new(),
        created_ms,
    };
    seed_run_meta(run_dir_path, &meta, key)?;
    // A run that was imported before keeps its `meta.enc`, and takes the config its logs hold now. A
    // `meta.enc` that cannot be read is left as it is.
    let _ = set_run_config(run_dir_path, config, key);
    // The new shard is written whole under another name, then takes the place of the old one in one step.
    let whole = shard.with_extension("tmp");
    fs::create_dir_all(run_dir_path.join("events"))?;
    let mut fw = FrameWriter::new(fs::File::create(&whole)?, key)?;
    let mut metrics = Vec::new();
    // TensorBoard does not say when a run ends: it is marked finished at its last point, and the points
    // that come later go after this record.
    fw.write_record(&Record::Lifecycle { wall_ms: created_ms, state: LifecycleState::Started })?;
    fw.write_record(&Record::Lifecycle { wall_ms: finished_ms, state: LifecycleState::Finished })?;
    write_tensorboard_events(&mut fw, run_dir_path, key, events, &mut metrics)?;
    fs::rename(&whole, shard)?;
    remove_import_shards(run_dir_path, Some(shard));
    Ok(TbCursor { logs, salt: hex_encode(&fw.salt), shard_len: fw.len, seq: fw.seq, metrics })
}

/// Imports one TensorBoard run from its logs, in name order. A run whose logs did not change is skipped by
/// its import stamp; one whose logs grew gets the new points at the end of its shard.
fn import_tensorboard_run(out_dir: &Path, run_id: &str, files: &[PathBuf], key: Option<&MasterKey>) -> io::Result<String> {
    // The stamp also says that the import reads the training arguments: a run imported before it did is
    // imported once more from the start of its logs, where they are.
    let stamp = format!("{}{TB_STAMP_ARGS}", compute_source_stamp(files));
    if let Some(existing) = check_import_stamp(out_dir, "tensorboard", run_id, key, &stamp) {
        return Ok(existing);
    }
    let run_dir = expected_run_dir_name("tensorboard", run_id, key);
    let run_dir_path = out_dir.join(&run_dir);
    let shard = run_dir_path.join("events").join("r0000_a0001.bin");
    fs::create_dir_all(&run_dir_path)?;
    let Some(_lock) = ImportLock::take(&run_dir_path) else {
        return Ok(run_dir);
    };
    let read_args = fs::read_to_string(run_dir_path.join(".import_stamp")).is_ok_and(|s| s.trim().ends_with(TB_STAMP_ARGS));
    let appended = TbCursor::load(&run_dir_path, key)
        .filter(|_| read_args)
        .and_then(|c| append_tensorboard_run(&run_dir_path, &shard, files, key, c));
    let cursor = match appended {
        Some(cursor) => cursor,
        None => rewrite_tensorboard_run(&run_dir_path, &shard, run_id, files, key)?,
    };
    cursor.save(&run_dir_path, key)?;
    write_import_stamp(out_dir, &run_dir, &stamp);
    Ok(run_dir)
}

fn collect_tfevents_dirs(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<PathBuf>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_tfevents_dirs(&path, out);
        } else if path.is_file() {
            let is_tf = path
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.contains("tfevents"))
                .unwrap_or(false);
            if is_tf {
                out.entry(dir.to_path_buf()).or_default().push(path);
            }
        }
    }
}

/// Convert a TensorBoard `.tfevents` file or recursive logdir tree into `out_dir`.
pub fn convert_tensorboard_dir(
    src: &Path,
    out_dir: &Path,
    key: Option<MasterKey>,
) -> io::Result<Vec<String>> {
    if src.is_file() {
        let run_id = src
            .parent()
            .and_then(|p| p.file_name())
            .or_else(|| src.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("tb-run")
            .to_string();
        return Ok(vec![import_tensorboard_run(out_dir, &run_id, &[src.to_path_buf()], key.as_ref())?]);
    }

    let mut groups: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    collect_tfevents_dirs(src, &mut groups);
    if groups.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no TensorBoard .tfevents files found in {}", src.display()),
        ));
    }

    let mut imported = Vec::with_capacity(groups.len());
    for (leaf, mut files) in groups {
        files.sort();
        let run_id = leaf
            .strip_prefix(src)
            .ok()
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| rel.to_string_lossy().replace(['/', '\\'], "_"))
            .or_else(|| src.file_name().and_then(|s| s.to_str()).map(String::from))
            .unwrap_or_else(|| "tb-run".to_string());
        imported.push(import_tensorboard_run(out_dir, &run_id, &files, key.as_ref())?);
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_remote_specs() {
        assert_eq!(
            parse_remote_spec("openai/gpt-mini").unwrap(),
            RemoteRef {
                entity: "openai".into(),
                project: "gpt-mini".into(),
                run_id: None,
            }
        );
        assert_eq!(
            parse_remote_spec("openai/gpt-mini/abc123").unwrap(),
            RemoteRef {
                entity: "openai".into(),
                project: "gpt-mini".into(),
                run_id: Some("abc123".into()),
            }
        );
        assert_eq!(
            parse_remote_spec("https://wandb.ai/team/proj/runs/r42?workspace=user").unwrap(),
            RemoteRef {
                entity: "team".into(),
                project: "proj".into(),
                run_id: Some("r42".into()),
            }
        );
        assert_eq!(
            parse_remote_spec("https://swanlab.cn/@alice/rl-proj/runs/exp9").unwrap(),
            RemoteRef {
                entity: "alice".into(),
                project: "rl-proj".into(),
                run_id: Some("exp9".into()),
            }
        );
        assert!(parse_remote_spec("only-one-part").is_err());
        assert!(parse_remote_spec("https://wandb.ai/").is_err());
    }

    #[test]
    fn parse_netrc_entry() {
        let netrc = "\
# comment line
machine github.com
  login alice
  password ghp_ignore
machine api.wandb.ai
  login user
  password wandb_secret_123
";
        assert_eq!(
            parse_netrc_password(netrc, "api.wandb.ai"),
            Some("wandb_secret_123".to_string())
        );
        assert_eq!(parse_netrc_password(netrc, "api.swanlab.cn"), None);
    }

    #[test]
    fn convert_local_wandb_dir() {
        let base = env::temp_dir().join(format!("tinytrack-wandb-conv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let run_dir = base.join("run-20260101-abc123");
        let files = run_dir.join("files");
        fs::create_dir_all(&files).unwrap();
        fs::write(
            files.join("config.yaml"),
            "wandb_version: 1\nlr:\n  desc: null\n  value: 0.0003\nbs:\n  value: 64\n",
        )
        .unwrap();
        fs::write(
            files.join("wandb-summary.json"),
            r#"{"best_loss": 0.42, "_runtime": 12.3}"#,
        )
        .unwrap();
        fs::write(
            files.join("wandb-history.jsonl"),
            "{\"_step\": 0, \"train/loss\": 2.1}\n{\"_step\": 1, \"train/loss\": 1.4}\n",
        )
        .unwrap();

        let out = base.join("out");
        let imported = convert_wandb_dir(&run_dir, &out, None).unwrap();
        assert_eq!(imported.len(), 1);
        let mut store = crate::reader::Store::new(out.clone(), None);
        store.refresh().unwrap();
        let runs = store.list_runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "run-20260101-abc123");
        assert_eq!(runs[0].config["bs"], serde_json::json!(64));
        assert_eq!(runs[0].summary["best_loss"], serde_json::json!(0.42));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn convert_synthetic_tfevents_file() {
        fn pb_varint(mut v: u64, out: &mut Vec<u8>) {
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
        }
        fn pb_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
            pb_varint((field << 3) | 2, out);
            pb_varint(data.len() as u64, out);
            out.extend_from_slice(data);
        }
        fn tfrecord(payload: &[u8], out: &mut Vec<u8>) {
            out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(payload);
            out.extend_from_slice(&0u32.to_le_bytes());
        }

        // Event 1: step 5, TF1 simple_value train/loss = 1.25
        let mut val1 = Vec::new();
        pb_bytes(1, b"train/loss", &mut val1);
        pb_varint((2 << 3) | 5, &mut val1);
        val1.extend_from_slice(&1.25_f32.to_le_bytes());
        let mut sum1 = Vec::new();
        pb_bytes(1, &val1, &mut sum1);
        let mut ev1 = Vec::new();
        pb_varint(2 << 3, &mut ev1);
        pb_varint(5, &mut ev1);
        pb_bytes(5, &sum1, &mut ev1);

        // Event 2: step 10, TF2 TensorProto tensor_content val/acc = 0.875
        let mut tensor = Vec::new();
        pb_varint(1 << 3, &mut tensor);
        pb_varint(1, &mut tensor); // DT_FLOAT
        pb_bytes(4, &0.875_f32.to_le_bytes(), &mut tensor);
        let mut val2 = Vec::new();
        pb_bytes(1, b"val/acc", &mut val2);
        pb_bytes(8, &tensor, &mut val2);
        let mut sum2 = Vec::new();
        pb_bytes(1, &val2, &mut sum2);
        let mut ev2 = Vec::new();
        pb_varint(2 << 3, &mut ev2);
        pb_varint(10, &mut ev2);
        pb_bytes(5, &sum2, &mut ev2);

        let mut tf_bytes = Vec::new();
        tfrecord(&ev1, &mut tf_bytes);
        tfrecord(&ev2, &mut tf_bytes);

        let base = env::temp_dir().join(format!("tinytrack-tb-conv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let run_dir = base.join("tb_logs/exp1");
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(run_dir.join("events.out.tfevents.12345.host"), &tf_bytes).unwrap();

        let out = base.join("out");
        let imported = convert_tensorboard_dir(&base.join("tb_logs"), &out, None).unwrap();
        assert_eq!(imported.len(), 1);

        let mut store = crate::reader::Store::new(out.clone(), None);
        store.refresh().unwrap();
        let runs = store.list_runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "exp1");
        let s_loss = store.query_series(&[runs[0].run_dir.clone()], "train/loss", 0, 0.0, false);
        assert_eq!(s_loss[&runs[0].run_dir][0].step, 5);
        assert!((s_loss[&runs[0].run_dir][0].value - 1.25).abs() < 1e-6);
        let s_acc = store.query_series(&[runs[0].run_dir.clone()], "val/acc", 0, 0.0, false);
        assert_eq!(s_acc[&runs[0].run_dir][0].step, 10);
        assert!((s_acc[&runs[0].run_dir][0].value - 0.875).abs() < 1e-6);
        let _ = fs::remove_dir_all(&base);
    }

    /// One TensorBoard record: a scalar `tag` = `value` at `step`, written at `wall_secs`.
    fn tb_scalar_record(step: u64, wall_secs: f64, tag: &str, value: f32) -> Vec<u8> {
        tb_record(step, wall_secs, tag, Ok(value))
    }

    /// One TensorBoard record: `tag` at `step`, written at `wall_secs`, as a scalar or as an encoded image.
    fn tb_record(step: u64, wall_secs: f64, tag: &str, payload: Result<f32, &[u8]>) -> Vec<u8> {
        fn pb_varint(mut v: u64, out: &mut Vec<u8>) {
            while v >= 0x80 {
                out.push((v as u8 & 0x7f) | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        fn pb_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
            pb_varint((field << 3) | 2, out);
            pb_varint(data.len() as u64, out);
            out.extend_from_slice(data);
        }
        let (mut val, mut sum, mut ev, mut rec) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        pb_bytes(1, tag.as_bytes(), &mut val);
        match payload {
            Ok(value) => {
                pb_varint((2 << 3) | 5, &mut val);
                val.extend_from_slice(&value.to_le_bytes());
            }
            Err(encoded) => {
                let mut image = Vec::new();
                pb_bytes(4, encoded, &mut image);
                pb_bytes(4, &image, &mut val);
            }
        }
        pb_bytes(1, &val, &mut sum);
        pb_varint((1 << 3) | 1, &mut ev);
        ev.extend_from_slice(&wall_secs.to_le_bytes());
        pb_varint(2 << 3, &mut ev);
        pb_varint(step, &mut ev);
        pb_bytes(5, &sum, &mut ev);
        rec.extend_from_slice(&(ev.len() as u64).to_le_bytes());
        rec.extend_from_slice(&0u32.to_le_bytes());
        rec.extend_from_slice(&ev);
        rec.extend_from_slice(&0u32.to_le_bytes());
        rec
    }

    /// One TensorBoard record: the text summary `tag`, as `SummaryWriter.add_text` writes it (a string tensor
    /// under `tag/text_summary`).
    fn tb_text_record(wall_secs: f64, tag: &str, text: &str) -> Vec<u8> {
        fn pb_varint(mut v: u64, out: &mut Vec<u8>) {
            while v >= 0x80 {
                out.push((v as u8 & 0x7f) | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        fn pb_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
            pb_varint((field << 3) | 2, out);
            pb_varint(data.len() as u64, out);
            out.extend_from_slice(data);
        }
        let (mut tensor, mut val, mut sum, mut ev, mut rec) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        pb_varint(1 << 3, &mut tensor);
        pb_varint(7, &mut tensor);
        pb_bytes(8, text.as_bytes(), &mut tensor);
        pb_bytes(1, format!("{tag}/text_summary").as_bytes(), &mut val);
        pb_bytes(8, &tensor, &mut val);
        pb_bytes(1, &val, &mut sum);
        pb_varint((1 << 3) | 1, &mut ev);
        ev.extend_from_slice(&wall_secs.to_le_bytes());
        pb_bytes(5, &sum, &mut ev);
        rec.extend_from_slice(&(ev.len() as u64).to_le_bytes());
        rec.extend_from_slice(&0u32.to_le_bytes());
        rec.extend_from_slice(&ev);
        rec.extend_from_slice(&0u32.to_le_bytes());
        rec
    }

    fn tb_records(steps: std::ops::Range<u64>) -> Vec<u8> {
        steps.flat_map(|s| tb_scalar_record(s, 1000.0 + s as f64, "train/loss", s as f32)).collect()
    }

    fn tb_test_dir(tag: &str) -> PathBuf {
        let base = env::temp_dir().join(format!("tinytrack-tb-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("logs/exp1")).unwrap();
        base
    }

    /// The (step, wall_ms, value) of `train/loss` as a store that is opened now reads them.
    fn tb_loss(out: &Path, key: Option<&MasterKey>) -> Vec<(u64, u64, f64)> {
        let mut store = crate::reader::Store::new(out.to_path_buf(), key.cloned());
        store.refresh().unwrap();
        let run = store.list_runs()[0].run_dir.clone();
        store.query_series(&[run.clone()], "train/loss", 0, 0.0, false)[&run].iter().map(|p| (p.step, p.wall_ms, p.value)).collect()
    }

    #[test]
    fn tensorboard_log_that_grew_gets_its_new_points_at_the_end_of_the_shard() {
        for key in [None, Some(MasterKey::random())] {
            let base = tb_test_dir(if key.is_some() { "grew-enc" } else { "grew" });
            let (log, out) = (base.join("logs/exp1/events.out.tfevents.1.host"), base.join("out"));
            fs::write(&log, tb_records(1..4)).unwrap();
            let run = convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap().remove(0);
            let shard = out.join(&run).join("events/r0000_a0001.bin");
            let first = fs::read(&shard).unwrap();

            // The store stays open, as the one of the TUI: it reads the shard on from where it was.
            let mut store = crate::reader::Store::new(out.clone(), key.clone());
            let steps = |store: &mut crate::reader::Store| -> Vec<u64> {
                store.refresh().unwrap();
                store.query_series(&[run.clone()], "train/loss", 0, 0.0, false)[&run].iter().map(|p| p.step).collect()
            };
            assert_eq!(steps(&mut store), [1, 2, 3]);
            assert_eq!(tb_loss(&out, key.as_ref())[0], (1, 1_001_000, 1.0), "a point keeps the time TensorBoard wrote it at");

            // Two more records, and the first half of a third that is still being written.
            let (whole, half) = (tb_records(4..6), tb_records(6..7));
            let mut grown = fs::read(&log).unwrap();
            grown.extend_from_slice(&whole);
            grown.extend_from_slice(&half[..half.len() / 2]);
            fs::write(&log, &grown).unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            let second = fs::read(&shard).unwrap();
            assert!(second.len() > first.len() && second.starts_with(&first), "the shard is added to, not written again");
            assert_eq!(steps(&mut store), [1, 2, 3, 4, 5]);

            grown.extend_from_slice(&half[half.len() / 2..]);
            fs::write(&log, &grown).unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            assert!(fs::read(&shard).unwrap().starts_with(&second));
            assert_eq!(steps(&mut store), [1, 2, 3, 4, 5, 6]);

            // An image that comes with the new records is kept as media of the run.
            let png = b"\x89PNG\r\n\x1a\nimage";
            grown.extend_from_slice(&tb_record(6, 1006.0, "eval/sample", Err(png)));
            fs::write(&log, &grown).unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            store.refresh().unwrap();
            let media = store.list_runs()[0].media.clone();
            assert_eq!(media.len(), 1);
            assert_eq!((media[0].step, media[0].wall_ms, media[0].metric.as_str(), media[0].mime.as_str()), (6, 1_006_000, "eval/sample", "image/png"));
            assert_eq!(store.read_media(&run, &media[0].rel_path).unwrap(), png);
            assert_eq!(steps(&mut store), [1, 2, 3, 4, 5, 6]);

            // What was added in four imports reads as what one import of the whole log gives.
            let whole_out = base.join("whole");
            convert_tensorboard_dir(&base.join("logs"), &whole_out, key.clone()).unwrap();
            assert_eq!(tb_loss(&out, key.as_ref()), tb_loss(&whole_out, key.as_ref()));
            let _ = fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn tensorboard_args_text_of_a_huggingface_trainer_is_the_config_of_the_run() {
        /// The config of the only run, as a store that is opened now reads it.
        fn config(out: &Path, key: Option<&MasterKey>) -> Value {
            let mut store = crate::reader::Store::new(out.to_path_buf(), key.cloned());
            store.refresh().unwrap();
            store.list_runs()[0].config.clone()
        }
        let args = r#"{"learning_rate": 5e-05, "seed": 42, "report_to": ["tensorboard"]}"#;
        for key in [None, Some(MasterKey::random())] {
            let base = tb_test_dir(if key.is_some() { "args-enc" } else { "args" });
            let (log, out) = (base.join("logs/exp1/events.out.tfevents.1.host"), base.join("out"));

            // A training that just started: its log is there, the arguments are not written to it yet.
            // The store stays open, as the one of the TUI.
            fs::write(&log, b"").unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            let mut store = crate::reader::Store::new(out.clone(), key.clone());
            let live = |store: &mut crate::reader::Store| -> Value {
                store.refresh().unwrap();
                store.list_runs()[0].config.clone()
            };
            assert_eq!(live(&mut store), serde_json::json!({}));

            // As Trainer writes them: the arguments, the config of the model, then the points.
            let mut written = tb_text_record(1000.0, "args", args);
            written.extend_from_slice(&tb_text_record(1000.0, "model_config", r#"{"hidden_size": 8}"#));
            written.extend_from_slice(&tb_records(1..4));
            fs::write(&log, &written).unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            assert_eq!(live(&mut store), serde_json::from_str::<Value>(args).unwrap(), "the open store shows them");
            assert_eq!(config(&out, key.as_ref()), serde_json::from_str::<Value>(args).unwrap());
            assert_eq!(tb_loss(&out, key.as_ref()).len(), 3, "the points are read as before");

            // A log that grows keeps its config, and a text that is not a JSON object leaves it alone.
            written.extend_from_slice(&tb_text_record(1004.0, "args", "not json"));
            written.extend_from_slice(&tb_text_record(1004.0, "args", "[1, 2]"));
            written.extend_from_slice(&tb_records(4..5));
            fs::write(&log, &written).unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            assert_eq!(config(&out, key.as_ref())["seed"], 42);
            assert_eq!(tb_loss(&out, key.as_ref()).len(), 4);

            // Arguments that come later, as when a training is started again with other ones, take their place.
            written.extend_from_slice(&tb_text_record(1005.0, "args", r#"{"seed": 43}"#));
            fs::write(&log, &written).unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            assert_eq!(live(&mut store), serde_json::json!({ "seed": 43 }));

            // A run that was imported before the import read the arguments gets them at the next import.
            let run = fs::read_dir(&out).unwrap().flatten().find(|e| e.path().join("meta.enc").exists()).unwrap().path();
            let stamp = fs::read_to_string(run.join(".import_stamp")).unwrap();
            fs::write(run.join(".import_stamp"), stamp.trim_end_matches(TB_STAMP_ARGS)).unwrap();
            set_run_config(&run, Map::new(), key.as_ref()).unwrap();
            assert_eq!(config(&out, key.as_ref()), serde_json::json!({}));
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            assert_eq!(config(&out, key.as_ref()), serde_json::json!({ "seed": 43 }));
            assert_eq!(tb_loss(&out, key.as_ref()).len(), 4);

            // A log without arguments that takes the place of this one takes the config away with it.
            fs::write(&log, tb_records(1..3)).unwrap();
            convert_tensorboard_dir(&base.join("logs"), &out, key.clone()).unwrap();
            assert_eq!(live(&mut store), serde_json::json!({}));
            assert_eq!(tb_loss(&out, key.as_ref()).len(), 2);
            let _ = fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn tensorboard_run_that_another_import_is_writing_is_left_alone() {
        let base = tb_test_dir("locked");
        let (log, out) = (base.join("logs/exp1/events.out.tfevents.1.host"), base.join("out"));
        fs::write(&log, tb_records(1..4)).unwrap();
        let run = convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap().remove(0);
        let (shard, lock) = (out.join(&run).join("events/r0000_a0001.bin"), out.join(&run).join(".import_lock"));
        let first = fs::read(&shard).unwrap();
        assert!(!lock.exists(), "an import that ended leaves no lock");

        fs::write(&log, tb_records(1..6)).unwrap();
        fs::write(&lock, b"").unwrap();
        assert_eq!(convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap(), [run.clone()]);
        assert_eq!(fs::read(&shard).unwrap(), first);

        fs::remove_file(&lock).unwrap();
        convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap();
        assert_eq!(tb_loss(&out, None).len(), 5);
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn tensorboard_log_that_cannot_be_read_does_not_stop_the_import_of_the_other_runs() {
        use std::os::unix::fs::PermissionsExt;
        let base = tb_test_dir("unreadable");
        let closed = base.join("logs/exp1/events.out.tfevents.1.host");
        fs::create_dir_all(base.join("logs/exp2")).unwrap();
        fs::write(&closed, tb_records(1..4)).unwrap();
        fs::write(base.join("logs/exp2/events.out.tfevents.1.host"), tb_records(1..4)).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();

        let out = base.join("out");
        let runs = convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap();
        assert_eq!(runs.len(), 2);
        let mut store = crate::reader::Store::new(out.clone(), None);
        store.refresh().unwrap();
        let series = store.query_series(&runs, "train/loss", 0, 0.0, false);
        assert_eq!((series[&runs[0]].len(), series[&runs[1]].len()), (0, 3));

        fs::set_permissions(&closed, fs::Permissions::from_mode(0o644)).unwrap();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn tensorboard_log_that_was_replaced_or_went_back_in_steps_is_imported_from_its_start() {
        let base = tb_test_dir("replaced");
        let (log, out) = (base.join("logs/exp1/events.out.tfevents.1.host"), base.join("out"));
        fs::write(&log, tb_records(1..4)).unwrap();
        let run = convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap().remove(0);
        let shard = out.join(&run).join("events/r0000_a0001.bin");
        let first = fs::read(&shard).unwrap();

        // Another log under the same name, longer than what was read of the first.
        fs::write(&log, tb_records(10..16)).unwrap();
        convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap();
        assert!(!fs::read(&shard).unwrap().starts_with(&first));
        assert_eq!(tb_loss(&out, None).iter().map(|p| p.0).collect::<Vec<_>>(), [10, 11, 12, 13, 14, 15]);

        // The training restarts from a checkpoint and logs step 12 again: the points stay in step order.
        let mut grown = fs::read(&log).unwrap();
        grown.extend_from_slice(&tb_records(12..13));
        fs::write(&log, &grown).unwrap();
        convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap();
        assert_eq!(tb_loss(&out, None).iter().map(|p| p.0).collect::<Vec<_>>(), [10, 11, 12, 12, 13, 14, 15]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn tensorboard_record_with_a_length_past_its_end_is_dropped_and_the_others_are_read() {
        fn tfrecord(payload: &[u8], out: &mut Vec<u8>) {
            out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(payload);
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        // step, then a summary with one value: the tag `loss` and a simple_value.
        fn scalar(step: u8, value: f32) -> Vec<u8> {
            let mut val = vec![0x0A, 4, b'l', b'o', b's', b's', 0x15];
            val.extend_from_slice(&value.to_le_bytes());
            let mut ev = vec![0x10, step, 0x2A, val.len() as u8 + 2, 0x0A, val.len() as u8];
            ev.extend_from_slice(&val);
            ev
        }
        // A summary (field 5) of 2^64 - 1 bytes, and an unknown field (3) of 2^64 - 11: added to the position
        // they wrapped around, past the check, into a slice out of range and into the same field read forever.
        let summary_too_long = [0x2A, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];
        let unknown_too_long = [0x1A, 0xF5, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];

        let mut log = Vec::new();
        tfrecord(&scalar(1, 0.5), &mut log);
        tfrecord(&summary_too_long, &mut log);
        tfrecord(&unknown_too_long, &mut log);
        tfrecord(&scalar(2, 0.25), &mut log);

        let base = env::temp_dir().join(format!("tinytrack-tb-malformed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("logs/exp1")).unwrap();
        fs::write(base.join("logs/exp1/events.out.tfevents.1.host"), &log).unwrap();
        let out = base.join("out");
        let run = convert_tensorboard_dir(&base.join("logs"), &out, None).unwrap().remove(0);

        let mut store = crate::reader::Store::new(out.clone(), None);
        store.refresh().unwrap();
        let loss = &store.query_series(std::slice::from_ref(&run), "loss", 0, 0.0, false)[&run];
        assert_eq!(loss.iter().map(|p| (p.step, p.value)).collect::<Vec<_>>(), [(1, 0.5), (2, 0.25)]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn convert_offline_wandb_binary_file() {
        fn pb_varint(mut v: u64, out: &mut Vec<u8>) {
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
        }
        fn pb_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
            pb_varint((field << 3) | 2, out);
            pb_varint(data.len() as u64, out);
            out.extend_from_slice(data);
        }
        fn kv_item(key: &str, val_json: &str) -> Vec<u8> {
            let mut buf = Vec::new();
            pb_bytes(1, key.as_bytes(), &mut buf);
            pb_bytes(16, val_json.as_bytes(), &mut buf);
            buf
        }
        fn ldb_full(payload: &[u8], out: &mut Vec<u8>) {
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
            out.push(1); // FULL
            out.extend_from_slice(payload);
        }

        // 1. RunRecord: run_id, display_name, project, config(lr=0.0003), tag="offline"
        let mut cfg_rec = Vec::new();
        pb_bytes(1, &kv_item("lr", "0.0003"), &mut cfg_rec);
        let mut run_rec = Vec::new();
        pb_bytes(1, b"abc999", &mut run_rec);
        pb_bytes(4, &cfg_rec, &mut run_rec);
        pb_bytes(6, b"llama-offline-1", &mut run_rec);
        pb_bytes(8, b"offline", &mut run_rec);
        pb_bytes(15, b"pretrain", &mut run_rec);
        let mut rec1 = Vec::new();
        pb_bytes(1, &run_rec, &mut rec1);

        // 2. HistoryRecord: step=7, train/loss=1.75
        let mut step_rec = Vec::new();
        pb_varint(1 << 3, &mut step_rec);
        pb_varint(7, &mut step_rec);
        let mut hist_rec = Vec::new();
        pb_bytes(1, &kv_item("train/loss", "1.75"), &mut hist_rec);
        pb_bytes(2, &step_rec, &mut hist_rec);
        let mut rec2 = Vec::new();
        pb_bytes(2, &hist_rec, &mut rec2);

        // 3. SummaryRecord: best_loss=1.75
        let mut sum_rec = Vec::new();
        pb_bytes(1, &kv_item("best_loss", "1.75"), &mut sum_rec);
        let mut rec3 = Vec::new();
        pb_bytes(3, &sum_rec, &mut rec3);

        let mut blob = Vec::new();
        blob.extend_from_slice(b":W&B\x00\x00\x00");
        ldb_full(&rec1, &mut blob);
        ldb_full(&rec2, &mut blob);
        ldb_full(&rec3, &mut blob);

        let base = env::temp_dir().join(format!("tinytrack-wb-bin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let off_dir = base.join("wandb/offline-run-20260101-abc999");
        fs::create_dir_all(&off_dir).unwrap();
        let wb_file = off_dir.join("run-abc999.wandb");
        fs::write(&wb_file, &blob).unwrap();

        let out = base.join("out");
        let imported = convert_wandb_dir(&base.join("wandb"), &out, None).unwrap();
        assert_eq!(imported.len(), 1);

        let mut store = crate::reader::Store::new(out.clone(), None);
        store.refresh().unwrap();
        let runs = store.list_runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].project, "wandb/pretrain");
        assert_eq!(runs[0].id, "llama-offline-1");
        assert_eq!(runs[0].tags, vec!["offline"]);
        assert_eq!(runs[0].config["lr"], serde_json::json!(0.0003));
        assert_eq!(runs[0].summary["best_loss"], serde_json::json!(1.75));
        let s = store.query_series(&[runs[0].run_dir.clone()], "train/loss", 0, 0.0, false);
        assert_eq!(s[&runs[0].run_dir][0].step, 7);
        assert!((s[&runs[0].run_dir][0].value - 1.75).abs() < 1e-6);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn import_media_from_tensorboard_and_local_wandb() {
        fn pb_varint(mut v: u64, out: &mut Vec<u8>) {
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
        }
        fn pb_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
            pb_varint((field << 3) | 2, out);
            pb_varint(data.len() as u64, out);
            out.extend_from_slice(data);
        }
        fn tfrecord(payload: &[u8], out: &mut Vec<u8>) {
            out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(payload);
            out.extend_from_slice(&0u32.to_le_bytes());
        }

        let fake_png = b"\x89PNG\r\n\x1a\nFAKEPNGDATA";

        // 1. TensorBoard Summary.Image (field 4 -> field 4 encoded_image_string)
        let mut img_pb = Vec::new();
        pb_bytes(4, fake_png, &mut img_pb);
        let mut val_pb = Vec::new();
        pb_bytes(1, b"eval/sample", &mut val_pb);
        pb_bytes(4, &img_pb, &mut val_pb);
        let mut sum_pb = Vec::new();
        pb_bytes(1, &val_pb, &mut sum_pb);
        let mut ev_pb = Vec::new();
        pb_varint(2 << 3, &mut ev_pb);
        pb_varint(12, &mut ev_pb);
        pb_bytes(5, &sum_pb, &mut ev_pb);
        let mut tf_bytes = Vec::new();
        tfrecord(&ev_pb, &mut tf_bytes);

        let base = env::temp_dir().join(format!("tinytrack-media-imp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let tb_dir = base.join("tb/exp_img");
        fs::create_dir_all(&tb_dir).unwrap();
        fs::write(tb_dir.join("events.out.tfevents.1"), &tf_bytes).unwrap();
        let tb_out = base.join("tb_out");
        convert_tensorboard_dir(&base.join("tb"), &tb_out, None).unwrap();
        let mut tb_store = crate::reader::Store::new(tb_out, None);
        tb_store.refresh().unwrap();
        let tb_runs = tb_store.list_runs();
        assert_eq!(tb_runs[0].media.len(), 1);
        assert_eq!(tb_runs[0].media[0].metric, "eval/sample");
        assert_eq!(tb_runs[0].media[0].mime, "image/png");
        assert_eq!(
            tb_store
                .read_media(&tb_runs[0].run_dir, &tb_runs[0].media[0].rel_path)
                .unwrap(),
            fake_png
        );

        // 2. Local W&B image-file in wandb-history.jsonl
        let wb_run = base.join("wb/run-img");
        let wb_img_dir = wb_run.join("files/media/images");
        fs::create_dir_all(&wb_img_dir).unwrap();
        fs::write(wb_img_dir.join("sample_5.png"), fake_png).unwrap();
        fs::write(
            wb_run.join("files/wandb-history.jsonl"),
            "{\"_step\": 5, \"eval/img\": {\"_type\": \"image-file\", \"path\": \"media/images/sample_5.png\"}}\n",
        )
        .unwrap();
        let wb_out = base.join("wb_out");
        convert_wandb_dir(&wb_run, &wb_out, None).unwrap();
        let mut wb_store = crate::reader::Store::new(wb_out, None);
        wb_store.refresh().unwrap();
        let wb_runs = wb_store.list_runs();
        assert_eq!(wb_runs[0].media.len(), 1);
        assert_eq!(wb_runs[0].media[0].metric, "eval/img");
        assert_eq!(wb_runs[0].media[0].step, 5);
        assert_eq!(wb_runs[0].media[0].mime, "image/png");
        assert_eq!(
            wb_store
                .read_media(&wb_runs[0].run_dir, &wb_runs[0].media[0].rel_path)
                .unwrap(),
            fake_png
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn import_cache_dir_matches_tui_and_is_deterministic() {
        let a = import_cache_dir("wandb", "alice/proj-a");
        let b = import_cache_dir("wandb", "alice/proj-b");
        let c = import_cache_dir("swanlab", "alice/proj-a");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(a, import_cache_dir("wandb", " alice/proj-a "));
        assert_eq!(a, crate::tui::import_cache_dir("wandb", "alice/proj-a"));
        assert_eq!(c, crate::tui::import_cache_dir("swanlab", "alice/proj-a"));
        let s = a.to_string_lossy();
        assert!(
            s.contains(".cache/tinytrack/imports/") || s.contains("tinytrack-imports/"),
            "unexpected cache path: {s}"
        );
    }

    #[test]
    fn convert_table_csv_tsv_jsonl_with_groups() {
        let base = env::temp_dir().join(format!("tinytrack-table-view-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // 1. CSV with integer step + group column
        let csv = "step,model,reward,kl\n0,grpo,0.1,0.02\n10,grpo,0.5,0.03\n0,ppo,0.2,0.01\n10,ppo,0.4,0.02\n";
        let csv_out = base.join("csv");
        let (y_metrics, x_metric) = convert_table_to_runs(
            csv,
            "results",
            Some("step"),
            &["reward".to_string(), "kl".to_string()],
            Some("model"),
            &csv_out,
        )
        .unwrap();
        assert_eq!(y_metrics, vec!["reward", "kl"]);
        assert_eq!(x_metric, None);
        let mut store = crate::reader::Store::new(csv_out, None);
        store.refresh().unwrap();
        assert_eq!(store.list_runs().len(), 2);

        // 2. TSV with float x column -> logged as scalar x_metric
        let tsv = "lr\tloss\n0.001\t2.4\n0.003\t1.9\n";
        let tsv_out = base.join("tsv");
        let (y_metrics, x_metric) =
            convert_table_to_runs(tsv, "sweep", Some("lr"), &[], None, &tsv_out).unwrap();
        assert_eq!(y_metrics, vec!["loss"]);
        assert_eq!(x_metric, Some("lr".to_string()));
        let mut store = crate::reader::Store::new(tsv_out, None);
        store.refresh().unwrap();
        let runs = store.list_runs();
        assert_eq!(runs.len(), 1);
        assert!(runs[0].metrics.contains(&"lr".to_string()));
        assert!(runs[0].metrics.contains(&"loss".to_string()));

        // 3. JSONL with group column
        let jsonl = "{\"step\":1,\"exp\":\"a\",\"acc\":0.7}\n{\"step\":2,\"exp\":\"a\",\"acc\":0.8}\n{\"step\":1,\"exp\":\"b\",\"acc\":0.6}\n";
        let jsonl_out = base.join("jsonl");
        let (y_metrics, x_metric) = convert_table_to_runs(
            jsonl,
            "eval",
            Some("step"),
            &[],
            Some("exp"),
            &jsonl_out,
        )
        .unwrap();
        assert_eq!(y_metrics, vec!["acc"]);
        assert_eq!(x_metric, None);
        let mut store = crate::reader::Store::new(jsonl_out, None);
        store.refresh().unwrap();
        assert_eq!(store.list_runs().len(), 2);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cache_dir_canonicalization_prevents_duplicates() {
        // W&B: URL, trailing slash, mixed case, whitespace all map to the exact same cache dir
        let wb1 = import_cache_dir("wandb", "alice/proj-a");
        let wb2 = import_cache_dir("wandb", "https://wandb.ai/Alice/Proj-A/");
        let wb3 = import_cache_dir("wandb", "  alice/proj-a/  ");
        assert_eq!(wb1, wb2);
        assert_eq!(wb1, wb3);

        // SwanLab: URL vs entity/project
        let sw1 = import_cache_dir("swanlab", "team/demo");
        let sw2 = import_cache_dir("swanlab", "https://swanlab.cn/@Team/Demo/");
        assert_eq!(sw1, sw2);
        assert_ne!(wb1, sw1);

        // TensorBoard aliases + trailing slashes
        let base = env::temp_dir().join(format!("tinytrack-tb-canon-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let tb1 = import_cache_dir("tensorboard", &base.to_string_lossy());
        let tb2 = import_cache_dir("tb", &format!("{}/", base.display()));
        let tb3 = import_cache_dir("tensor-board", &format!("{}/.", base.display()));
        assert_eq!(tb1, tb2);
        assert_eq!(tb1, tb3);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn wandb_pull_leaves_alone_the_runs_that_did_not_change() {
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};

        // A stand-in for the W&B API with one run of `rows` history rows. It keeps the queries it gets.
        let rows = Arc::new(Mutex::new(2u64));
        let old_server = Arc::new(Mutex::new(false));
        let queries = Arc::new(Mutex::new(Vec::<String>::new()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (rows_bg, queries_bg, old_bg) = (Arc::clone(&rows), Arc::clone(&queries), Arc::clone(&old_server));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let (mut req, mut buf) = (Vec::new(), [0u8; 4096]);
                let body = loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break String::new();
                    }
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req);
                    let Some(head) = text.find("\r\n\r\n") else { continue };
                    let len = text[..head]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
                        .unwrap_or(0usize);
                    if req.len() >= head + 4 + len {
                        break text[head + 4..].to_string();
                    }
                };
                let n = *rows_bg.lock().unwrap();
                let run = if body.contains("history(samples") {
                    let history: Vec<String> =
                        (0..n).map(|i| format!("{{\"_step\": {i}, \"train/loss\": {}}}", 2.0 - i as f64 * 0.5)).collect();
                    serde_json::json!({ "name": "abc", "state": "running", "tags": [], "config": "{}", "summaryMetrics": "{}", "history": history })
                } else {
                    serde_json::json!({ "name": "abc", "state": "running", "historyLineCount": n, "heartbeatAt": "2026-01-01T00:00:00" })
                };
                let project = if body.contains("r0: run") {
                    serde_json::json!({ "r0": run })
                } else {
                    serde_json::json!({ "runs": { "edges": [{ "node": run }] } })
                };
                let refused = *old_bg.lock().unwrap() && body.contains("historyLineCount");
                queries_bg.lock().unwrap().push(body);
                let out = if refused {
                    serde_json::json!({ "errors": [{ "message": "Cannot query field \"historyLineCount\" on type \"Run\"." }] })
                } else {
                    serde_json::json!({ "data": { "project": project } })
                }
                .to_string();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
            }
        });
        env::set_var("WANDB_BASE_URL", format!("http://127.0.0.1:{port}"));

        let out_dir = env::temp_dir().join(format!("tinytrack-wandb-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&out_dir);
        let remote = parse_remote_spec("ent/proj").unwrap();
        let asked = || queries.lock().unwrap().len();
        let points = |run_dir: &String| {
            let mut store = crate::reader::Store::new(out_dir.clone(), None);
            store.refresh().unwrap();
            store.query_series(std::slice::from_ref(run_dir), "train/loss", 100, 0.0, false)[run_dir].len()
        };

        // First pull: the list, then the history of the one run.
        let first = pull_wandb_with_opts(&remote, &out_dir, None, false).unwrap();
        assert_eq!((asked(), points(&first[0])), (2, 2));

        // Nothing changed: the list alone, and the same run directory back.
        assert_eq!(pull_wandb_with_opts(&remote, &out_dir, None, false).unwrap(), first);
        assert_eq!(asked(), 3);

        // One more row: the history is asked for again.
        *rows.lock().unwrap() = 3;
        assert_eq!(pull_wandb_with_opts(&remote, &out_dir, None, false).unwrap(), first);
        assert_eq!((asked(), points(&first[0])), (5, 3));

        // Media asked for: a run pulled without them is pulled once more, then left alone with or without them.
        pull_wandb_with_opts(&remote, &out_dir, None, true).unwrap();
        assert_eq!(asked(), 7);
        pull_wandb_with_opts(&remote, &out_dir, None, true).unwrap();
        pull_wandb_with_opts(&remote, &out_dir, None, false).unwrap();
        assert_eq!(asked(), 9);

        // A server that does not know the fields of the list: the runs are listed by name and pulled each time.
        *old_server.lock().unwrap() = true;
        for asked_after in [12, 15] {
            assert_eq!(pull_wandb_with_opts(&remote, &out_dir, None, false).unwrap(), first);
            assert_eq!((asked(), points(&first[0])), (asked_after, 3));
        }

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn reimport_reuses_single_shard_and_skips_unchanged_local_runs() {
        let base = env::temp_dir().join(format!("tinytrack-reimport-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let wb_run = base.join("wb/run-1");
        let files_dir = wb_run.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        fs::write(
            files_dir.join("wandb-history.jsonl"),
            "{\"_step\": 1, \"train/loss\": 2.0}\n{\"_step\": 2, \"train/loss\": 1.5}\n",
        )
        .unwrap();

        let out_dir = base.join("cache");
        let first = convert_wandb_dir(&wb_run, &out_dir, None).unwrap();
        assert_eq!(first.len(), 1);
        let events_dir = out_dir.join(&first[0]).join("events");
        let shard1 = events_dir.join("r0000_a0001.bin");
        assert!(shard1.exists());
        let mtime1 = fs::metadata(&shard1).unwrap().modified().unwrap();

        // Second import with unchanged source must skip cleanly (same mtime, still 1 shard)
        std::thread::sleep(std::time::Duration::from_millis(20));
        let second = convert_wandb_dir(&wb_run, &out_dir, None).unwrap();
        assert_eq!(second, first);
        let shards: Vec<_> = fs::read_dir(&events_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(shards, vec!["r0000_a0001.bin"]);
        let mtime2 = fs::metadata(&shard1).unwrap().modified().unwrap();
        assert_eq!(mtime1, mtime2, "unchanged local run should be skipped via .import_stamp");

        // Updating source re-imports in-place into a single r0000_a0001.bin (no a0002 bloat!)
        fs::write(
            files_dir.join("wandb-history.jsonl"),
            "{\"_step\": 1, \"train/loss\": 2.0}\n{\"_step\": 2, \"train/loss\": 1.5}\n{\"_step\": 3, \"train/loss\": 1.0}\n",
        )
        .unwrap();
        let third = convert_wandb_dir(&wb_run, &out_dir, None).unwrap();
        assert_eq!(third, first);
        let shards_after: Vec<_> = fs::read_dir(&events_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(shards_after, vec!["r0000_a0001.bin"]);

        let mut store = crate::reader::Store::new(out_dir, None);
        store.refresh().unwrap();
        let pts = store.query_series(&[first[0].clone()], "train/loss", 100, 0.0, false);
        assert_eq!(pts[&first[0]].len(), 3);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn imported_run_preserves_created_ms_and_parses_iso8601() {
        // 1970-01-01T00:00:00Z -> 0
        assert_eq!(parse_iso8601_ms("1970-01-01T00:00:00Z"), Some(0));
        // 2024-03-01T00:00:00Z (leap year) -> 1709251200000
        assert_eq!(parse_iso8601_ms("2024-03-01T00:00:00Z"), Some(1_709_251_200_000));
        // Fractional millis + timezone offset (+02:00)
        assert_eq!(
            parse_iso8601_ms("2024-03-01T02:00:00.500+02:00"),
            Some(1_709_251_200_500)
        );
        // Unix seconds vs milliseconds JSON numbers
        assert_eq!(parse_timestamp_ms(&serde_json::json!(1_709_251_200)), Some(1_709_251_200_000));
        assert_eq!(parse_timestamp_ms(&serde_json::json!(1_709_251_200_123u64)), Some(1_709_251_200_123));

        // First import sets created_ms; re-importing later preserves the original created_ms
        let base = env::temp_dir().join(format!("tinytrack-created-ms-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let mut steps = BTreeMap::new();
        steps.insert(1, vec![("train/loss".to_string(), 2.0)]);
        let orig_ts = 1_700_000_000_000u64;
        write_imported_run(
            &base,
            "wandb/a/p".to_string(),
            "exp-1".to_string(),
            Value::Object(Map::new()),
            Vec::new(),
            Value::Object(Map::new()),
            LifecycleState::Finished,
            steps.clone(),
            Vec::new(),
            None,
            Some(orig_ts),
        )
        .unwrap();

        steps.insert(2, vec![("train/loss".to_string(), 1.5)]);
        write_imported_run(
            &base,
            "wandb/a/p".to_string(),
            "exp-1".to_string(),
            Value::Object(Map::new()),
            Vec::new(),
            Value::Object(Map::new()),
            LifecycleState::Finished,
            steps,
            Vec::new(),
            None,
            Some(orig_ts + 999_999),
        )
        .unwrap();

        let mut store = crate::reader::Store::new(base.clone(), None);
        store.refresh().unwrap();
        let runs = store.list_runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].created_ms, orig_ts);

        let _ = fs::remove_dir_all(&base);
    }
}
