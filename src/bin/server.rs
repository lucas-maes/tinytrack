use serde::Deserialize;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, io, process, thread};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
use tinytrack::crypto::{hex_encode, MasterKey};
use tinytrack::reader::Store;

const EMBEDDED_UI: &str = include_str!("../../ui/index.html");

struct Config {
    dir: PathBuf,
    host: String,
    port: u16,
    dev_ui: Option<PathBuf>,
    ssh: Option<String>,
    sync_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SshTarget {
    ssh_opts: Vec<String>,
    host: String,
    remote_dir: String,
}

#[derive(Default, Clone)]
struct SyncStatus {
    syncing: bool,
    last_sync_ms: Option<u64>,
    last_error: Option<String>,
}

#[derive(Deserialize)]
struct SourceSwitchReq {
    #[serde(default)]
    ssh: String,
    #[serde(default)]
    dir: String,
    sync_secs: Option<u64>,
}

struct SourceManager {
    store: Arc<Mutex<Store>>,
    key: Option<MasterKey>,
    mode: String,
    ssh: String,
    dir: String,
    cache_dir: Option<PathBuf>,
    sync_secs: u64,
    sync_status: Arc<Mutex<SyncStatus>>,
    stop_flag: Option<Arc<AtomicBool>>,
}

impl SourceManager {
    fn new(key: Option<MasterKey>, sync_secs: u64) -> Self {
        Self {
            store: Arc::new(Mutex::new(Store::new(PathBuf::from("./runs"), key.clone()))),
            key,
            mode: "local".to_string(),
            ssh: String::new(),
            dir: "./runs".to_string(),
            cache_dir: None,
            sync_secs: sync_secs.max(1),
            sync_status: Arc::new(Mutex::new(SyncStatus::default())),
            stop_flag: None,
        }
    }

    fn switch(&mut self, ssh: String, dir: String, sync_secs: u64) -> Result<serde_json::Value, String> {
        let ssh_trimmed = ssh.trim().to_string();
        let dir_trimmed = dir.trim().to_string();
        let sync_secs = sync_secs.max(1);

        if ssh_trimmed.is_empty() {
            let local_dir = if dir_trimmed.is_empty() {
                "./runs".to_string()
            } else {
                dir_trimmed
            };
            self.stop_sync();
            let mut new_store = Store::new(PathBuf::from(&local_dir), self.key.clone());
            let _ = new_store.refresh();
            *self.store.lock().unwrap() = new_store;
            self.mode = "local".to_string();
            self.ssh.clear();
            self.dir = local_dir;
            self.cache_dir = None;
            self.sync_secs = sync_secs;
            self.sync_status = Arc::new(Mutex::new(SyncStatus::default()));
            return Ok(self.status_json());
        }

        let target = parse_ssh_spec(&ssh_trimmed, &dir_trimmed)?;
        let cache_dir = make_cache_dir(&target.host, &target.remote_dir)?;
        fs::create_dir_all(&cache_dir)
            .map_err(|e| format!("failed to create cache dir {}: {e}", cache_dir.display()))?;

        self.stop_sync();
        let mut new_store = Store::new(cache_dir.clone(), self.key.clone());
        let _ = new_store.refresh();
        *self.store.lock().unwrap() = new_store;

        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(SyncStatus {
            syncing: true,
            last_sync_ms: None,
            last_error: None,
        }));

        self.mode = "ssh".to_string();
        self.ssh = ssh_trimmed;
        self.dir = target.remote_dir.clone();
        self.cache_dir = Some(cache_dir.clone());
        self.sync_secs = sync_secs;
        self.sync_status = Arc::clone(&status);
        self.stop_flag = Some(Arc::clone(&stop));

        thread::spawn(move || sync_loop(target, cache_dir, sync_secs, stop, status));
        Ok(self.status_json())
    }

    fn stop_sync(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn status_json(&self) -> serde_json::Value {
        let st = self.sync_status.lock().unwrap().clone();
        serde_json::json!({
            "mode": self.mode,
            "ssh": self.ssh,
            "dir": self.dir,
            "cache_dir": self.cache_dir.as_ref().map(|p| p.display().to_string()),
            "sync_secs": self.sync_secs,
            "syncing": st.syncing,
            "last_sync_ms": st.last_sync_ms,
            "last_error": st.last_error,
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn split_shell_words(input: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    if let Some(&next) = chars.peek() {
                        if next == '"' || next == '\\' {
                            cur.push(chars.next().unwrap());
                        } else {
                            cur.push(c);
                        }
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_word = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                        in_word = true;
                    }
                }
                c if c.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                _ => {
                    cur.push(c);
                    in_word = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in ssh spec".to_string());
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

fn ssh_opt_takes_arg(flag: &str) -> bool {
    let b = flag.as_bytes();
    b.len() == 2
        && b[0] == b'-'
        && matches!(
            b[1],
            b'b' | b'c'
                | b'D'
                | b'E'
                | b'e'
                | b'F'
                | b'I'
                | b'i'
                | b'J'
                | b'L'
                | b'l'
                | b'm'
                | b'O'
                | b'o'
                | b'p'
                | b'Q'
                | b'R'
                | b'S'
                | b'W'
                | b'w'
        )
}

fn parse_ssh_spec(spec: &str, fallback_dir: &str) -> Result<SshTarget, String> {
    let tokens = split_shell_words(spec)?;
    if tokens.is_empty() {
        return Err("empty ssh spec".to_string());
    }
    let start = usize::from(tokens[0] == "ssh");
    let mut ssh_opts = Vec::new();
    let mut dest: Option<String> = None;
    let mut i = start;

    while i < tokens.len() {
        let tok = &tokens[i];
        if tok.starts_with('-') && tok.len() >= 2 {
            ssh_opts.push(tok.clone());
            if ssh_opt_takes_arg(tok) {
                i += 1;
                if i >= tokens.len() {
                    return Err(format!("ssh option {tok} requires an argument"));
                }
                ssh_opts.push(tokens[i].clone());
            }
        } else if dest.is_none() {
            dest = Some(tok.clone());
        } else {
            return Err(format!("unexpected extra ssh argument: {tok}"));
        }
        i += 1;
    }

    let dest = dest.ok_or_else(|| "missing ssh host".to_string())?;
    let (host, raw_dir) = match dest.split_once(':') {
        Some((h, d)) => (h.to_string(), d.to_string()),
        None => (dest, fallback_dir.trim().to_string()),
    };

    if host.is_empty() || host.starts_with('-') {
        return Err("invalid ssh host".to_string());
    }
    let remote_dir = if raw_dir == "/" {
        "/".to_string()
    } else {
        raw_dir.trim_end_matches('/').to_string()
    };
    if remote_dir.is_empty() {
        return Err("missing remote directory (pass --dir or user@host:/path)".to_string());
    }

    Ok(SshTarget {
        ssh_opts,
        host,
        remote_dir,
    })
}

fn quote_rsync_arg(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b'=' | b':' | b'@' | b'~'))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn make_cache_dir(host: &str, remote_dir: &str) -> Result<PathBuf, String> {
    let hash = blake3::hash(format!("{host}:{remote_dir}").as_bytes());
    let hex = hex_encode(&hash.as_bytes()[..8]);
    let base = env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".cache").join("tinytrack"))
        .unwrap_or_else(|| PathBuf::from("/tmp/tinytrack-sync"));
    Ok(base.join(hex))
}

fn build_ssh_transport(target: &SshTarget, cache_dir: &Path) -> String {
    let sock_candidate = cache_dir.join(".ssh.sock");
    let sock_path = if sock_candidate.to_string_lossy().len() <= 90 {
        sock_candidate
    } else {
        let h = blake3::hash(cache_dir.to_string_lossy().as_bytes());
        PathBuf::from(format!("/tmp/tt-{}.sock", hex_encode(&h.as_bytes()[..8])))
    };

    let mut parts = vec![
        "ssh".to_string(),
        "-o".to_string(),
        "ControlMaster=auto".to_string(),
        "-o".to_string(),
        format!("ControlPath={}", quote_rsync_arg(&sock_path.display().to_string())),
        "-o".to_string(),
        "ControlPersist=60".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
    ];
    for opt in &target.ssh_opts {
        parts.push(quote_rsync_arg(opt));
    }
    parts.join(" ")
}

fn sync_loop(
    target: SshTarget,
    cache_dir: PathBuf,
    sync_secs: u64,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<SyncStatus>>,
) {
    let ssh_transport = build_ssh_transport(&target, &cache_dir);
    let remote_src = format!("{}:{}/", target.host, target.remote_dir);
    let local_dst = format!("{}/", cache_dir.display());

    while !stop.load(Ordering::Relaxed) {
        if let Ok(mut st) = status.lock() {
            st.syncing = true;
        }

        let res = Command::new("rsync")
            .args(["-az", "--append", "--partial", "-e", &ssh_transport, "--"])
            .arg(&remote_src)
            .arg(&local_dst)
            .output();

        if let Ok(mut st) = status.lock() {
            st.syncing = false;
            match res {
                Ok(out) if out.status.success() => {
                    st.last_sync_ms = Some(now_ms());
                    st.last_error = None;
                }
                Ok(out) => {
                    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let err = if msg.is_empty() {
                        format!("rsync exited with {}", out.status)
                    } else {
                        msg.chars().take(240).collect()
                    };
                    st.last_error = Some(err);
                }
                Err(e) => {
                    st.last_error = Some(format!("failed to run rsync: {e}"));
                }
            }
        }

        let total_ticks = sync_secs.saturating_mul(10).max(1);
        for _ in 0..total_ticks {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn parse_args() -> Config {
    let default_dir = env::var("TINYTRACK_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "./runs".to_string());

    let mut cfg = Config {
        dir: PathBuf::from(default_dir),
        host: "127.0.0.1".to_string(),
        port: 8080,
        dev_ui: None,
        ssh: None,
        sync_secs: 3,
    };

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => {
                let v = args.next().unwrap_or_else(|| die("--dir requires a path"));
                cfg.dir = PathBuf::from(v);
            }
            "--host" => {
                cfg.host = args.next().unwrap_or_else(|| die("--host requires an IP/host"));
            }
            "--port" => {
                let v = args.next().unwrap_or_else(|| die("--port requires a number"));
                cfg.port = v.parse().unwrap_or_else(|_| die("invalid --port value"));
            }
            "--dev-ui" => {
                let v = args.next().unwrap_or_else(|| die("--dev-ui requires a path"));
                cfg.dev_ui = Some(PathBuf::from(v));
            }
            "--ssh" => {
                let v = args.next().unwrap_or_else(|| die("--ssh requires a host/spec"));
                cfg.ssh = Some(v);
            }
            "--sync-secs" => {
                let v = args.next().unwrap_or_else(|| die("--sync-secs requires a number"));
                cfg.sync_secs = v.parse().unwrap_or_else(|_| die("invalid --sync-secs value"));
            }
            "-h" | "--help" => {
                eprintln!(
                    "Usage: tinytrack-server [--dir <path>] [--host <ip>] [--port <u16>] [--dev-ui <path>] [--ssh <spec>] [--sync-secs <u64>]\n\
                     \n\
                     Encryption key is loaded ONLY from TINYTRACK_KEY_FILE or TINYTRACK_KEY."
                );
                process::exit(0);
            }
            other => die(&format!("unknown argument: {other}")),
        }
    }
    cfg
}

fn die(msg: &str) -> ! {
    eprintln!("error: {msg}");
    process::exit(1);
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid HTTP header")
}

fn send_json(req: Request, status: u16, body: String) {
    let resp = Response::from_string(body)
        .with_status_code(StatusCode(status))
        .with_header(header("Content-Type", "application/json; charset=utf-8"))
        .with_header(header("Cache-Control", "no-store"));
    let _ = req.respond(resp);
}

fn send_text(req: Request, status: u16, content_type: &str, body: String) {
    let resp = Response::from_string(body)
        .with_status_code(StatusCode(status))
        .with_header(header("Content-Type", content_type));
    let _ = req.respond(resp);
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (pct_decode(k), pct_decode(v)),
            None => (pct_decode(pair), String::new()),
        };
        map.insert(k, v);
    }
    map
}

fn guess_mime(store: &Store, run_dir: &str, rel_path: &str) -> String {
    for run in store.list_runs() {
        if run.run_dir == run_dir {
            for item in &run.media {
                if item.rel_path == rel_path
                    || item.rel_path.trim_start_matches("media/") == rel_path.trim_start_matches("media/")
                {
                    return item.mime.clone();
                }
            }
        }
    }
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else {
        "application/octet-stream"
    }
    .to_string()
}

fn handle_request(mut req: Request, source: &mut SourceManager, dev_ui: Option<&Path>) {
    let url = req.url().to_string();
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (url.as_str(), None),
    };

    if path == "/api/source" {
        if req.method() == &Method::Get {
            send_json(req, 200, source.status_json().to_string());
            return;
        }
        if req.method() == &Method::Post {
            let mut body = String::new();
            if let Err(e) = req.as_reader().read_to_string(&mut body) {
                send_json(req, 400, serde_json::json!({ "error": e.to_string() }).to_string());
                return;
            }
            let payload: SourceSwitchReq = match serde_json::from_str(&body) {
                Ok(p) => p,
                Err(e) => {
                    send_json(req, 400, serde_json::json!({ "error": format!("invalid JSON: {e}") }).to_string());
                    return;
                }
            };
            let secs = payload.sync_secs.unwrap_or(source.sync_secs);
            match source.switch(payload.ssh, payload.dir, secs) {
                Ok(status) => send_json(req, 200, status.to_string()),
                Err(err) => send_json(req, 400, serde_json::json!({ "error": err }).to_string()),
            }
            return;
        }
        send_text(req, 405, "text/plain; charset=utf-8", "Method Not Allowed".into());
        return;
    }

    if req.method() != &Method::Get {
        send_text(req, 405, "text/plain; charset=utf-8", "Method Not Allowed".into());
        return;
    }

    match path {
        "/" | "/index.html" => {
            let html = match dev_ui {
                Some(p) => match fs::read_to_string(p) {
                    Ok(s) => s,
                    Err(e) => {
                        send_text(req, 500, "text/plain; charset=utf-8", format!("dev-ui read error: {e}"));
                        return;
                    }
                },
                None => EMBEDDED_UI.to_string(),
            };
            send_text(req, 200, "text/html; charset=utf-8", html);
        }
        "/api/runs" => {
            let mut store = source.store.lock().unwrap();
            if let Err(e) = store.refresh() {
                send_json(req, 500, serde_json::json!({ "error": e.to_string() }).to_string());
                return;
            }
            let runs = store.list_runs();
            match serde_json::to_string(&runs) {
                Ok(body) => send_json(req, 200, body),
                Err(e) => send_json(req, 500, serde_json::json!({ "error": e.to_string() }).to_string()),
            }
        }
        "/api/series" => {
            let mut store = source.store.lock().unwrap();
            let _ = store.refresh();
            let params = query.map(parse_query).unwrap_or_default();
            let runs: Vec<String> = params
                .get("runs")
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let metric = params.get("metric").map(String::as_str).unwrap_or("");
            if metric.is_empty() {
                send_json(req, 400, serde_json::json!({ "error": "missing metric parameter" }).to_string());
                return;
            }
            let max_points: usize = params
                .get("points")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1000);
            let ema: f64 = params
                .get("ema")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0);
            let show_preempted = matches!(
                params.get("show_preempted").map(String::as_str),
                Some("1" | "true" | "yes")
            );

            let series = store.query_series(&runs, metric, max_points, ema, show_preempted);
            match serde_json::to_string(&series) {
                Ok(body) => send_json(req, 200, body),
                Err(e) => send_json(req, 500, serde_json::json!({ "error": e.to_string() }).to_string()),
            }
        }
        _ if path.starts_with("/api/media/") => {
            let rest = &path["/api/media/".len()..];
            let Some((raw_run, raw_rel)) = rest.split_once('/') else {
                send_json(req, 400, serde_json::json!({ "error": "invalid media path" }).to_string());
                return;
            };
            let run_dir = pct_decode(raw_run);
            let rel_path = pct_decode(raw_rel);
            let store = source.store.lock().unwrap();
            match store.read_media(&run_dir, &rel_path) {
                Ok(bytes) => {
                    let mime = guess_mime(&store, &run_dir, &rel_path);
                    let resp = Response::from_data(bytes)
                        .with_status_code(StatusCode(200))
                        .with_header(header("Content-Type", &mime))
                        .with_header(header("Cache-Control", "public, max-age=31536000, immutable"));
                    let _ = req.respond(resp);
                }
                Err(e) => {
                    let status = match e.kind() {
                        io::ErrorKind::NotFound => 404,
                        io::ErrorKind::InvalidInput => 400,
                        io::ErrorKind::PermissionDenied => 403,
                        _ => 500,
                    };
                    send_json(req, status, serde_json::json!({ "error": e.to_string() }).to_string());
                }
            }
        }
        _ => send_text(req, 404, "text/plain; charset=utf-8", "Not Found".into()),
    }
}

fn main() {
    let cfg = parse_args();
    let key = MasterKey::from_env_or_file(None).unwrap_or_else(|e| {
        die(&format!("failed to load encryption key from environment: {e}"));
    });

    let mut source = SourceManager::new(key.clone(), cfg.sync_secs);
    let initial_ssh = cfg.ssh.clone().unwrap_or_default();
    if let Err(e) = source.switch(initial_ssh, cfg.dir.display().to_string(), cfg.sync_secs) {
        die(&format!("failed to initialize source: {e}"));
    }

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let server = Server::http(&addr).unwrap_or_else(|e| die(&format!("failed to bind {addr}: {e}")));

    eprintln!(
        "tinytrack-server listening on http://{addr} (mode={}, dir={}, encrypted={}{})",
        source.mode,
        source.dir,
        key.is_some(),
        cfg.dev_ui
            .as_ref()
            .map(|p| format!(", dev_ui={}", p.display()))
            .unwrap_or_default()
    );

    for req in server.incoming_requests() {
        handle_request(req, &mut source, cfg.dev_ui.as_deref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_host_colon_path() {
        let t = parse_ssh_spec("alice@gpu-01:/shared/runs/", "./runs").unwrap();
        assert_eq!(t.host, "alice@gpu-01");
        assert_eq!(t.remote_dir, "/shared/runs");
        assert!(t.ssh_opts.is_empty());
    }

    #[test]
    fn parse_host_with_fallback_dir() {
        let t = parse_ssh_spec("alice@gpu-01", "/data/exp").unwrap();
        assert_eq!(t.host, "alice@gpu-01");
        assert_eq!(t.remote_dir, "/data/exp");
        assert!(t.ssh_opts.is_empty());
    }

    #[test]
    fn parse_full_ssh_command() {
        let t = parse_ssh_spec("ssh -J bastion -i ~/.ssh/id_ed25519 -p 2222 alice@gpu-01", "/shared/runs").unwrap();
        assert_eq!(t.host, "alice@gpu-01");
        assert_eq!(t.remote_dir, "/shared/runs");
        assert_eq!(t.ssh_opts, vec!["-J", "bastion", "-i", "~/.ssh/id_ed25519", "-p", "2222"]);
    }

    #[test]
    fn parse_quoted_ssh_option_and_colon_dir() {
        let t = parse_ssh_spec("ssh -o 'StrictHostKeyChecking=no' alice@gpu-01:/mnt/runs", "").unwrap();
        assert_eq!(t.host, "alice@gpu-01");
        assert_eq!(t.remote_dir, "/mnt/runs");
        assert_eq!(t.ssh_opts, vec!["-o", "StrictHostKeyChecking=no"]);
    }

    #[test]
    fn reject_invalid_specs() {
        assert!(parse_ssh_spec("", "/runs").is_err());
        assert!(parse_ssh_spec("ssh -J bastion", "/runs").is_err());
        assert!(parse_ssh_spec("alice@gpu-01", "").is_err());
        assert!(parse_ssh_spec("ssh -i 'unterminated", "/runs").is_err());
        assert!(parse_ssh_spec("ssh -J bastion alice@gpu-01 extra_cmd", "/runs").is_err());
    }
}
