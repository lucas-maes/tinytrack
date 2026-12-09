use crate::crypto::MasterKey;
use crate::format::LifecycleState;
use crate::writer::{RunWriter, WriterConfig};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs, io};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRef {
    pub entity: String,
    pub project: String,
    pub run_id: Option<String>,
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

fn write_imported_run(
    out_dir: &Path,
    project: String,
    run_id: String,
    config: Value,
    tags: Vec<String>,
    summary: Value,
    state: LifecycleState,
    steps: BTreeMap<u64, Vec<(String, f64)>>,
    key: Option<MasterKey>,
) -> io::Result<String> {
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
    if let Value::Object(ref m) = summary {
        if !m.is_empty() {
            writer.set_summary(summary)?;
        }
    }
    writer.finish(state);
    Ok(run_dir)
}

/// Pull one or more runs from Weights & Biases into `out_dir`.
pub fn pull_wandb(
    r: &RemoteRef,
    out_dir: &Path,
    key: Option<MasterKey>,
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

    let (query, variables) = if let Some(ref run_name) = r.run_id {
        (
            "query($entity: String!, $project: String!, $run: String!) { \
             project(name: $project, entityName: $entity) { \
             run(name: $run) { name displayName state tags config summaryMetrics history(samples: 2000) } } }",
            serde_json::json!({ "entity": r.entity, "project": r.project, "run": run_name }),
        )
    } else {
        (
            "query($entity: String!, $project: String!) { \
             project(name: $project, entityName: $entity) { \
             runs(first: 20) { edges { node { name displayName state tags config summaryMetrics history(samples: 2000) } } } } }",
            serde_json::json!({ "entity": r.entity, "project": r.project }),
        )
    };

    let req_body = serde_json::json!({ "query": query, "variables": variables }).to_string();
    let url = format!("{base}/graphql");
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

    let project_node = resp.pointer("/data/project").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("wandb project {}/{} not found", r.entity, r.project),
        )
    })?;

    let mut run_nodes: Vec<&Value> = Vec::new();
    if r.run_id.is_some() {
        if let Some(node) = project_node.get("run").filter(|v| !v.is_null()) {
            run_nodes.push(node);
        }
    } else if let Some(edges) = project_node.pointer("/runs/edges").and_then(Value::as_array) {
        for edge in edges {
            if let Some(node) = edge.get("node").filter(|v| !v.is_null()) {
                run_nodes.push(node);
            }
        }
    }

    if run_nodes.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no matching wandb runs found"));
    }

    let project_name = format!("wandb/{}/{}", r.entity, r.project);
    let mut imported = Vec::with_capacity(run_nodes.len());
    for node in run_nodes {
        let run_id = node
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| node.get("displayName").and_then(Value::as_str))
            .unwrap_or("unnamed")
            .to_string();
        let state = map_lifecycle(node.get("state").and_then(Value::as_str).unwrap_or("finished"));
        let tags: Vec<String> = node
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        let config = unwrap_wandb_config(node.get("config"));
        let summary = parse_json_object_field(node.get("summaryMetrics"));

        let mut steps: BTreeMap<u64, Vec<(String, f64)>> = BTreeMap::new();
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
                        }
                    }
                }
            }
        }

        let dir_name = write_imported_run(
            out_dir,
            project_name.clone(),
            run_id,
            config,
            tags,
            summary,
            state,
            steps,
            key.clone(),
        )?;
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

        let dir_name = write_imported_run(
            out_dir,
            project_name.clone(),
            run_id,
            config,
            tags,
            summary,
            state,
            steps,
            key.clone(),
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

fn convert_single_wandb_dir(
    run_path: &Path,
    out_dir: &Path,
    key: Option<MasterKey>,
) -> io::Result<String> {
    let files_dir = if run_path.join("files").is_dir() {
        run_path.join("files")
    } else {
        run_path.to_path_buf()
    };

    let run_id = run_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("wandb-local")
        .to_string();

    let config = fs::read_to_string(files_dir.join("config.yaml"))
        .map(|s| parse_wandb_config_yaml(&s))
        .unwrap_or_else(|_| Value::Object(Map::new()));

    let summary = fs::read_to_string(files_dir.join("wandb-summary.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .map(|v| parse_json_object_field(Some(&v)))
        .unwrap_or_else(|| Value::Object(Map::new()));

    let mut steps: BTreeMap<u64, Vec<(String, f64)>> = BTreeMap::new();
    let history_path = files_dir.join("wandb-history.jsonl");
    if let Ok(raw) = fs::read_to_string(&history_path) {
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
                let entry = steps.entry(step).or_default();
                for (k, v) in map {
                    if k.starts_with('_') {
                        continue;
                    }
                    if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
                        entry.push((k, f));
                    }
                }
            }
        }
    }

    write_imported_run(
        out_dir,
        "wandb/local".to_string(),
        run_id,
        config,
        Vec::new(),
        summary,
        LifecycleState::Finished,
        steps,
        key,
    )
}

/// Convert a local W&B run directory (or a parent `wandb/` folder of runs) into `out_dir`.
pub fn convert_wandb_dir(
    src_dir: &Path,
    out_dir: &Path,
    key: Option<MasterKey>,
) -> io::Result<Vec<String>> {
    let is_single = src_dir.join("files").is_dir()
        || src_dir.join("wandb-history.jsonl").is_file()
        || src_dir.join("wandb-summary.json").is_file();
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
                    || p.join("wandb-summary.json").is_file())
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
            if *pos + len > buf.len() {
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
                if pos + len > buf.len() {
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
                if pos + len > buf.len() {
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
                if pos + len > buf.len() {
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

fn decode_summary_value(buf: &[u8]) -> Option<(String, f64)> {
    let mut pos = 0;
    let mut tag_name = String::new();
    let mut val: Option<f64> = None;

    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        match (field, wire) {
            (1, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if pos + len > buf.len() {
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
            (8, 2) => {
                let len = read_pb_varint(buf, &mut pos)? as usize;
                if pos + len > buf.len() {
                    return None;
                }
                if val.is_none() {
                    val = decode_tensor_scalar(&buf[pos..pos + len]);
                }
                pos += len;
            }
            _ => skip_pb_field(buf, &mut pos, wire)?,
        }
    }

    if tag_name.is_empty() {
        return None;
    }
    val.filter(|v| v.is_finite()).map(|v| (tag_name, v))
}

fn decode_tfevent_record(buf: &[u8], steps: &mut BTreeMap<u64, Vec<(String, f64)>>) {
    let mut pos = 0;
    let mut step: u64 = 0;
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
                pos += 8; // wall_time f64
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
                if pos + len > buf.len() {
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
                if spos + len > sum_buf.len() {
                    break;
                }
                if let Some((metric, v)) = decode_summary_value(&sum_buf[spos..spos + len]) {
                    steps.entry(step).or_default().push((metric, v));
                }
                spos += len;
            } else if skip_pb_field(sum_buf, &mut spos, wire).is_none() {
                break;
            }
        }
    }
}

fn parse_tfevents_file(path: &Path, steps: &mut BTreeMap<u64, Vec<(String, f64)>>) -> io::Result<()> {
    let raw = fs::read(path)?;
    let mut pos = 0usize;
    while pos + 12 <= raw.len() {
        let len = u64::from_le_bytes(raw[pos..pos + 8].try_into().unwrap()) as usize;
        pos += 12; // length (8) + masked_crc32c (4)
        if pos.saturating_add(len).saturating_add(4) > raw.len() {
            break; // truncated trailing TFRecord
        }
        decode_tfevent_record(&raw[pos..pos + len], steps);
        pos += len + 4; // payload + trailing crc
    }
    Ok(())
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
        let mut steps = BTreeMap::new();
        parse_tfevents_file(src, &mut steps)?;
        let run_id = src
            .parent()
            .and_then(|p| p.file_name())
            .or_else(|| src.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("tb-run")
            .to_string();
        let dir_name = write_imported_run(
            out_dir,
            "tensorboard".to_string(),
            run_id,
            Value::Object(Map::new()),
            Vec::new(),
            Value::Object(Map::new()),
            LifecycleState::Finished,
            steps,
            key,
        )?;
        return Ok(vec![dir_name]);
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
        let mut steps = BTreeMap::new();
        for f in &files {
            let _ = parse_tfevents_file(f, &mut steps);
        }
        let run_id = leaf
            .strip_prefix(src)
            .ok()
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| rel.to_string_lossy().replace(['/', '\\'], "_"))
            .or_else(|| src.file_name().and_then(|s| s.to_str()).map(String::from))
            .unwrap_or_else(|| "tb-run".to_string());

        let dir_name = write_imported_run(
            out_dir,
            "tensorboard".to_string(),
            run_id,
            Value::Object(Map::new()),
            Vec::new(),
            Value::Object(Map::new()),
            LifecycleState::Finished,
            steps,
            key.clone(),
        )?;
        imported.push(dir_name);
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
}
