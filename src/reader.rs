use crate::crypto::{crc32, decrypt_frame, open_blob, MasterKey, FLAG_ENCRYPTED, HEADER_LEN, MAGIC};
use crate::format::{LifecycleState, Record, RunMeta};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize)]
pub struct MediaItem {
    pub step: u64,
    pub wall_ms: u64,
    pub metric: String,
    pub mime: String,
    pub rel_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunInfo {
    pub run_dir: String,
    pub project: String,
    pub id: String,
    pub config: Value,
    pub tags: Vec<String>,
    pub summary: Value,
    pub metrics: Vec<String>,
    pub media: Vec<MediaItem>,
    pub status: String,
    pub attempts: u32,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Point {
    pub step: u64,
    pub wall_ms: u64,
    pub value: f64,
}

#[derive(Default)]
struct FileTail {
    is_sys: bool,
    shard: String,
    attempt: u32,
    offset: u64,
    seq: u64,
    header_read: bool,
    encrypted: bool,
    salt: [u8; 24],
    file_key: Option<[u8; 32]>,
    metric_names: HashMap<u32, String>,
    series: HashMap<String, Vec<Point>>,
    media: Vec<MediaItem>,
    first_step: Option<u64>,
    latest_lifecycle: Option<(u64, LifecycleState)>,
    max_wall_ms: u64,
}

struct RunState {
    meta: RunMeta,
    /// The time and the size of `meta.enc` when it was read.
    meta_stamp: Option<(SystemTime, u64)>,
    summary: Value,
    summary_mtime: Option<SystemTime>,
    files: HashMap<String, FileTail>,
}

pub struct Store {
    root_dir: PathBuf,
    key: Option<MasterKey>,
    runs: HashMap<String, RunState>,
}

impl Store {
    pub fn new(root_dir: PathBuf, key: Option<MasterKey>) -> Self {
        Self { root_dir, key, runs: HashMap::new() }
    }

    pub fn refresh(&mut self) -> io::Result<()> {
        let entries = match fs::read_dir(&self.root_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries.flatten() {
            let run_path = entry.path();
            let meta_path = run_path.join("meta.enc");
            let Some(meta_file) = fs::metadata(&meta_path).ok().filter(|m| m.is_file()) else { continue };
            if !run_path.is_dir() { continue; }
            let run_dir = entry.file_name().to_string_lossy().into_owned();
            let meta_stamp = meta_file.modified().ok().map(|time| (time, meta_file.len()));
            if !self.runs.contains_key(&run_dir) {
                let Some(meta) = read_json_blob::<RunMeta>(&meta_path, self.key.as_ref()) else { continue };
                self.runs.insert(run_dir.clone(), RunState {
                    meta,
                    meta_stamp,
                    summary: Value::Object(Default::default()),
                    summary_mtime: None,
                    files: HashMap::new(),
                });
            }
            let run = self.runs.get_mut(&run_dir).unwrap();
            // An import can give a run its config after the run was first read: `meta.enc` is read again
            // when its time or its size changes.
            if meta_stamp != run.meta_stamp {
                if let Some(meta) = read_json_blob::<RunMeta>(&meta_path, self.key.as_ref()) {
                    run.meta = meta;
                    run.meta_stamp = meta_stamp;
                }
            }
            let sum_path = run_path.join("summary.enc");
            if let Ok(m) = fs::metadata(&sum_path) {
                let mtime = m.modified().ok();
                if mtime.is_none() || mtime != run.summary_mtime {
                    if let Some(val) = read_json_blob::<Value>(&sum_path, self.key.as_ref()) {
                        run.summary = val;
                        run.summary_mtime = mtime;
                    }
                }
            }
            scan_subdir(&run_path, "events", false, self.key.as_ref(), run);
            scan_subdir(&run_path, "sys", true, self.key.as_ref(), run);
        }
        Ok(())
    }

    pub fn list_runs(&self) -> Vec<RunInfo> {
        let mut out: Vec<RunInfo> = self.runs.iter().map(|(run_dir, run)| {
            let (mut metrics, mut media) = (BTreeSet::new(), Vec::new());
            let (mut attempts, mut updated_ms) = (0u32, run.meta.created_ms);
            let mut best_lc: Option<(u32, u64, LifecycleState)> = None;
            for t in run.files.values() {
                attempts = attempts.max(t.attempt);
                updated_ms = updated_ms.max(t.max_wall_ms);
                metrics.extend(t.series.keys().cloned());
                media.extend(t.media.iter().cloned());
                if let Some((w, s)) = t.latest_lifecycle {
                    if best_lc.map_or(true, |b| (t.attempt, w) >= (b.0, b.1)) {
                        best_lc = Some((t.attempt, w, s));
                    }
                }
            }
            media.sort_by_key(|m| (m.step, m.wall_ms));
            let status = match best_lc.map(|b| b.2) {
                Some(LifecycleState::Preempted) => "preempted",
                Some(LifecycleState::Finished) => "finished",
                Some(LifecycleState::Crashed) => "crashed",
                _ => "running",
            };
            RunInfo {
                run_dir: run_dir.clone(), project: run.meta.project.clone(), id: run.meta.id.clone(),
                config: run.meta.config.clone(), tags: run.meta.tags.clone(), summary: run.summary.clone(),
                metrics: metrics.into_iter().collect(), media, status: status.to_string(),
                attempts, created_ms: run.meta.created_ms, updated_ms,
            }
        }).collect();
        out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.run_dir.cmp(&b.run_dir)));
        out
    }

    pub fn query_series(
        &self, run_dirs: &[String], metric: &str, max_points: usize, ema: f64, show_preempted: bool,
    ) -> HashMap<String, Vec<Point>> {
        let mut result = HashMap::new();
        for run_dir in run_dirs {
            let Some(run) = self.runs.get(run_dir) else { continue };
            let mut groups: HashMap<(bool, &str), Vec<&FileTail>> = HashMap::new();
            for t in run.files.values() {
                groups.entry((t.is_sys, t.shard.as_str())).or_default().push(t);
            }
            let (mut points, mut shards) = (Vec::new(), 0usize);
            for mut atts in groups.into_values() {
                atts.sort_by_key(|t| t.attempt);
                let mut cutoffs = vec![None; atts.len()];
                if !show_preempted {
                    let mut next_min: Option<u64> = None;
                    for i in (0..atts.len()).rev() {
                        cutoffs[i] = next_min;
                        if let Some(fs) = atts[i].first_step {
                            next_min = Some(next_min.map_or(fs, |m| m.min(fs)));
                        }
                    }
                }
                let before = points.len();
                for (t, cutoff) in atts.iter().zip(cutoffs) {
                    if let Some(pts) = t.series.get(metric) {
                        for p in pts {
                            if show_preempted || cutoff.map_or(true, |c| p.step < c) {
                                points.push(p.clone());
                            }
                        }
                    }
                }
                if points.len() > before { shards += 1; }
            }
            if shards > 1 { points.sort_by_key(|p| (p.step, p.wall_ms)); }
            if ema > 0.0 && ema < 1.0 && !points.is_empty() { apply_ema(&mut points, ema); }
            if max_points >= 3 && points.len() > max_points { points = lttb(&points, max_points); }
            result.insert(run_dir.clone(), points);
        }
        result
    }

    pub fn read_media(&self, run_dir: &str, rel_path: &str) -> io::Result<Vec<u8>> {
        if !is_safe_path(run_dir, true) || !is_safe_path(rel_path, false) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "invalid media path"));
        }
        let run_root = self.root_dir.join(run_dir);
        let media_root = run_root.join("media");
        let rel = Path::new(rel_path);
        let candidate = match rel.components().next() {
            Some(Component::Normal(c)) if c == "media" => run_root.join(rel),
            _ => media_root.join(rel),
        };
        let (canon_media, canon_file) = (fs::canonicalize(&media_root)?, fs::canonicalize(&candidate)?);
        if !canon_file.starts_with(&canon_media) || !canon_file.is_file() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "path escapes media dir"));
        }
        open_blob(self.key.as_ref(), &fs::read(&canon_file)?)
    }
}

fn read_json_blob<T: serde::de::DeserializeOwned>(path: &Path, key: Option<&MasterKey>) -> Option<T> {
    let plain = open_blob(key, &fs::read(path).ok()?).ok()?;
    serde_json::from_slice(&plain).ok()
}

fn scan_subdir(run_path: &Path, sub: &str, is_sys: bool, key: Option<&MasterKey>, run: &mut RunState) {
    // A shard that is gone takes its points with it.
    run.files.retain(|rel, t| t.is_sys != is_sys || run_path.join(rel).is_file());
    let Ok(entries) = fs::read_dir(run_path.join(sub)) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() { continue; }
        let fname = entry.file_name().to_string_lossy().into_owned();
        let Some((shard, attempt)) = parse_shard_attempt(&fname) else { continue };
        let tail = run.files.entry(format!("{sub}/{fname}")).or_insert_with(|| FileTail {
            is_sys, shard, attempt, ..Default::default()
        });
        let _ = tail_file(&path, tail, key);
    }
}

fn parse_shard_attempt(filename: &str) -> Option<(String, u32)> {
    let (shard, att) = filename.strip_suffix(".bin")?.rsplit_once("_a")?;
    if shard.is_empty() || att.is_empty() || !att.bytes().all(|b| b.is_ascii_digit()) { return None; }
    Some((shard.to_string(), att.parse().ok()?))
}

fn tail_file(path: &Path, tail: &mut FileTail, key: Option<&MasterKey>) -> io::Result<()> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    // A re-import writes the shard again under the same name, with another salt: what was read of the old one
    // is dropped, and the new one is read from its start.
    if tail.header_read {
        let mut head = [0u8; HEADER_LEN];
        if len < tail.offset || file.read_exact(&mut head).is_err() || head[5..] != tail.salt {
            let shard = std::mem::take(&mut tail.shard);
            *tail = FileTail { is_sys: tail.is_sys, shard, attempt: tail.attempt, ..Default::default() };
        }
    }
    if len <= tail.offset { return Ok(()); }
    file.seek(SeekFrom::Start(tail.offset))?;
    let mut buf = Vec::with_capacity((len - tail.offset) as usize);
    file.read_to_end(&mut buf)?;

    let mut pos = 0usize;
    if !tail.header_read {
        if buf.len() < HEADER_LEN || buf[..4] != MAGIC { return Ok(()); }
        tail.encrypted = (buf[4] & FLAG_ENCRYPTED) != 0;
        tail.salt.copy_from_slice(&buf[5..HEADER_LEN]);
        if tail.encrypted {
            let Some(k) = key else { return Ok(()) };
            tail.file_key = Some(k.derive_file_key(&tail.salt));
        }
        tail.header_read = true;
        pos += HEADER_LEN;
        tail.offset += HEADER_LEN as u64;
    }

    while pos < buf.len() {
        let (payload, frame_len) = if tail.encrypted {
            if buf.len() - pos < 4 { break; }
            let ct_len = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
            let Some(flen) = 4usize.checked_add(ct_len) else { break };
            if buf.len() - pos < flen { break; }
            let Ok(pt) = decrypt_frame(tail.file_key.as_ref().unwrap(), &tail.salt, tail.seq, &buf[pos + 4..pos + flen]) else { break };
            (pt, flen)
        } else {
            if buf.len() - pos < 8 { break; }
            let plen = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
            let expected = u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap());
            let Some(flen) = 8usize.checked_add(plen) else { break };
            if buf.len() - pos < flen { break; }
            let slice = &buf[pos + 8..pos + flen];
            if crc32(slice) != expected { break; }
            (slice.to_vec(), flen)
        };
        let Ok(rec) = Record::decode(&payload) else { break };
        pos += frame_len;
        tail.offset += frame_len as u64;
        tail.seq += 1;
        apply_record(tail, rec);
    }
    Ok(())
}

fn apply_record(tail: &mut FileTail, rec: Record) {
    match rec {
        Record::DefineMetric { id, name } => { tail.metric_names.insert(id, name); }
        Record::ScalarBatch { step, wall_ms, values } => {
            tail.first_step = Some(tail.first_step.map_or(step, |s| s.min(step)));
            tail.max_wall_ms = tail.max_wall_ms.max(wall_ms);
            for (mid, value) in values {
                if let Some(name) = tail.metric_names.get(&mid) {
                    tail.series.entry(name.clone()).or_default().push(Point { step, wall_ms, value });
                }
            }
        }
        Record::MediaRef { step, wall_ms, metric_id, mime, rel_path } => {
            tail.max_wall_ms = tail.max_wall_ms.max(wall_ms);
            let metric = tail.metric_names.get(&metric_id).cloned().unwrap_or_else(|| format!("metric_{metric_id}"));
            tail.media.push(MediaItem { step, wall_ms, metric, mime, rel_path });
        }
        Record::SystemSample { wall_ms, cpu_pct, ram_mb, gpus } => {
            tail.max_wall_ms = tail.max_wall_ms.max(wall_ms);
            let mut push = |k: String, v: f64| tail.series.entry(k).or_default().push(Point { step: wall_ms, wall_ms, value: v });
            push("sys/cpu_pct".into(), cpu_pct as f64);
            push("sys/ram_mb".into(), ram_mb as f64);
            for g in gpus {
                push(format!("sys/gpu{}_util", g.idx), g.util as f64);
                push(format!("sys/gpu{}_mem_mb", g.idx), g.mem_used_mb as f64);
                push(format!("sys/gpu{}_temp_c", g.idx), g.temp_c as f64);
                push(format!("sys/gpu{}_power_w", g.idx), g.power_w as f64);
            }
        }
        Record::Lifecycle { wall_ms, state } => {
            tail.max_wall_ms = tail.max_wall_ms.max(wall_ms);
            tail.latest_lifecycle = Some((wall_ms, state));
        }
    }
}

fn apply_ema(points: &mut [Point], alpha: f64) {
    let mut s = points[0].value;
    for p in points.iter_mut() {
        if p.value.is_finite() {
            s = if s.is_finite() { alpha * s + (1.0 - alpha) * p.value } else { p.value };
            p.value = s;
        }
    }
}

fn lttb(points: &[Point], threshold: usize) -> Vec<Point> {
    let n = points.len();
    if threshold >= n || threshold < 3 { return points.to_vec(); }
    let mut out = Vec::with_capacity(threshold);
    out.push(points[0].clone());
    let bucket_size = (n - 2) as f64 / (threshold - 2) as f64;
    let mut a = 0usize;
    for i in 0..(threshold - 2) {
        let avg_start = (((i + 1) as f64) * bucket_size).floor() as usize + 1;
        let avg_end = ((((i + 2) as f64) * bucket_size).floor() as usize + 1).min(n);
        let (avg_x, avg_y) = if avg_start < avg_end {
            let (sx, sy) = points[avg_start..avg_end].iter().fold((0.0, 0.0), |(x, y), p| (x + p.step as f64, y + p.value));
            let c = (avg_end - avg_start) as f64;
            (sx / c, sy / c)
        } else {
            (points[n - 1].step as f64, points[n - 1].value)
        };
        let range_start = ((i as f64) * bucket_size).floor() as usize + 1;
        let range_end = ((((i + 1) as f64) * bucket_size).floor() as usize + 1).min(n - 1);
        let (ax, ay) = (points[a].step as f64, points[a].value);
        let (mut best_idx, mut best_area) = (range_start, -1.0f64);
        for j in range_start..range_end {
            let area = ((ax - avg_x) * (points[j].value - ay) - (ax - points[j].step as f64) * (avg_y - ay)).abs();
            if area > best_area { best_area = area; best_idx = j; }
        }
        out.push(points[best_idx].clone());
        a = best_idx;
    }
    out.push(points[n - 1].clone());
    out
}

fn is_safe_path(s: &str, single: bool) -> bool {
    if s.is_empty() || s.contains('\0') || s.contains('\\') { return false; }
    let mut n = 0usize;
    for c in Path::new(s).components() {
        if !matches!(c, Component::Normal(_)) { return false; }
        n += 1;
    }
    if single { n == 1 } else { n > 0 }
}
