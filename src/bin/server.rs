use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::{env, fs, io, process};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
use tinytrack::crypto::MasterKey;
use tinytrack::reader::Store;

const EMBEDDED_UI: &str = include_str!("../../ui/index.html");

struct Config {
    dir: PathBuf,
    host: String,
    port: u16,
    dev_ui: Option<PathBuf>,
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
            "-h" | "--help" => {
                eprintln!(
                    "Usage: tinytrack-server [--dir <path>] [--host <ip>] [--port <u16>] [--dev-ui <path>]\n\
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

fn handle_request(req: Request, store: &mut Store, dev_ui: Option<&Path>) {
    if req.method() != &Method::Get {
        send_text(req, 405, "text/plain; charset=utf-8", "Method Not Allowed".into());
        return;
    }

    let url = req.url().to_string();
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (url.as_str(), None),
    };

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
            match store.read_media(&run_dir, &rel_path) {
                Ok(bytes) => {
                    let mime = guess_mime(store, &run_dir, &rel_path);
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

    let mut store = Store::new(cfg.dir.clone(), key.clone());
    if let Err(e) = store.refresh() {
        eprintln!("warning: initial scan of {} failed: {e}", cfg.dir.display());
    }

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let server = Server::http(&addr).unwrap_or_else(|e| die(&format!("failed to bind {addr}: {e}")));

    eprintln!(
        "tinytrack-server listening on http://{addr} (dir={}, encrypted={}{})",
        cfg.dir.display(),
        key.is_some(),
        cfg.dev_ui
            .as_ref()
            .map(|p| format!(", dev_ui={}", p.display()))
            .unwrap_or_default()
    );

    for req in server.incoming_requests() {
        handle_request(req, &mut store, cfg.dev_ui.as_deref());
    }
}
