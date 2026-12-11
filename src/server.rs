use crate::crypto::{hex_encode, MasterKey};
use crate::reader::Store;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, io, thread};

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

#[derive(Debug, Clone)]
pub struct SourceSnapshot {
    pub mode: String,
    pub ssh: String,
    pub dir: String,
    pub cache_dir: Option<PathBuf>,
    pub sync_secs: u64,
    pub syncing: bool,
    pub last_sync_ms: Option<u64>,
    pub last_error: Option<String>,
}

pub struct SourceManager {
    pub store: Arc<Mutex<Store>>,
    key: Option<MasterKey>,
    pub mode: String,
    pub ssh: String,
    pub dir: String,
    pub cache_dir: Option<PathBuf>,
    pub sync_secs: u64,
    sync_interval_secs: Arc<AtomicU64>,
    sync_now: Arc<AtomicBool>,
    include_media: Arc<AtomicBool>,
    sync_status: Arc<Mutex<SyncStatus>>,
    stop_flag: Option<Arc<AtomicBool>>,
}

impl Drop for SourceManager {
    fn drop(&mut self) {
        self.stop_sync();
    }
}

impl SourceManager {
    pub fn new(key: Option<MasterKey>, sync_secs: u64) -> Self {
        Self {
            store: Arc::new(Mutex::new(Store::new(PathBuf::from("./runs"), key.clone()))),
            key,
            mode: "local".to_string(),
            ssh: String::new(),
            dir: "./runs".to_string(),
            cache_dir: None,
            sync_secs,
            sync_interval_secs: Arc::new(AtomicU64::new(sync_secs)),
            sync_now: Arc::new(AtomicBool::new(false)),
            include_media: Arc::new(AtomicBool::new(true)),
            sync_status: Arc::new(Mutex::new(SyncStatus::default())),
            stop_flag: None,
        }
    }

    pub fn set_sync_secs(&mut self, secs: u64) {
        self.sync_secs = secs;
        self.sync_interval_secs.store(secs, Ordering::Relaxed);
    }

    pub fn set_include_media(&mut self, include: bool) {
        self.include_media.store(include, Ordering::Relaxed);
    }

    pub fn trigger_sync(&self) {
        self.sync_now.store(true, Ordering::Release);
    }

    pub fn new_local(dir: PathBuf, key: Option<MasterKey>, sync_secs: u64) -> Self {
        let mut mgr = Self::new(key, sync_secs);
        let _ = mgr.switch(String::new(), dir.display().to_string(), sync_secs);
        mgr
    }

    pub fn new_ssh(
        ssh: String,
        dir: String,
        key: Option<MasterKey>,
        sync_secs: u64,
    ) -> Result<Self, String> {
        let mut mgr = Self::new(key, sync_secs);
        mgr.switch(ssh, dir, sync_secs)?;
        Ok(mgr)
    }

    pub fn store(&self) -> Arc<Mutex<Store>> {
        Arc::clone(&self.store)
    }

    pub fn switch(&mut self, ssh: String, dir: String, sync_secs: u64) -> Result<serde_json::Value, String> {
        let ssh_trimmed = ssh.trim().to_string();
        let dir_trimmed = dir.trim().to_string();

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
            self.sync_interval_secs = Arc::new(AtomicU64::new(sync_secs));
            self.sync_now = Arc::new(AtomicBool::new(false));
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
        let interval = Arc::new(AtomicU64::new(sync_secs));
        let trigger = Arc::new(AtomicBool::new(false));
        let inc_media = Arc::clone(&self.include_media);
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
        self.sync_interval_secs = Arc::clone(&interval);
        self.sync_now = Arc::clone(&trigger);
        self.sync_status = Arc::clone(&status);
        self.stop_flag = Some(Arc::clone(&stop));

        thread::spawn(move || sync_loop(target, cache_dir, interval, trigger, inc_media, stop, status));
        Ok(self.status_json())
    }

    pub fn stop_sync(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn status(&self) -> SourceSnapshot {
        let st = self.sync_status.lock().unwrap().clone();
        SourceSnapshot {
            mode: self.mode.clone(),
            ssh: self.ssh.clone(),
            dir: self.dir.clone(),
            cache_dir: self.cache_dir.clone(),
            sync_secs: self.sync_secs,
            syncing: st.syncing,
            last_sync_ms: st.last_sync_ms,
            last_error: st.last_error,
        }
    }

    pub fn status_json(&self) -> serde_json::Value {
        let st = self.status();
        serde_json::json!({
            "mode": st.mode,
            "ssh": st.ssh,
            "dir": st.dir,
            "cache_dir": st.cache_dir.as_ref().map(|p| p.display().to_string()),
            "sync_secs": st.sync_secs,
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
            Some(_) => {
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
    let remote_dir = if raw_dir.is_empty() {
        ".".to_string()
    } else if raw_dir == "/" {
        "/".to_string()
    } else {
        raw_dir.trim_end_matches('/').to_string()
    };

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

fn normalize_remote_dir(raw_dir: &str) -> String {
    let mut s = raw_dir.trim();
    if s.is_empty() || s == "." || s == "./" {
        return ".".to_string();
    }
    if s == "/" {
        return "/".to_string();
    }
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() {
        ".".to_string()
    } else {
        trimmed.to_string()
    }
}

fn make_cache_dir(host: &str, remote_dir: &str) -> Result<PathBuf, String> {
    let norm_host = host.trim();
    let norm_dir = normalize_remote_dir(remote_dir);
    let hash = blake3::hash(format!("{norm_host}:{norm_dir}").as_bytes());
    let hex = hex_encode(&hash.as_bytes()[..8]);
    Ok(crate::theme::cache_root_dir().join("ssh").join(hex))
}

/// Deterministic canonical cache directory for an SSH source (`~/.cache/tinytrack/ssh/<hash16>/`).
pub fn ssh_cache_dir(ssh_spec: &str, default_dir: &str) -> Result<PathBuf, String> {
    let target = parse_ssh_spec(ssh_spec, default_dir)?;
    make_cache_dir(&target.host, &target.remote_dir)
}

fn ssh_sock_path(target: &SshTarget) -> PathBuf {
    let h = blake3::hash(format!("{}\0{}", target.host, target.ssh_opts.join(" ")).as_bytes());
    PathBuf::from(format!("/tmp/tt-ssh-{}.sock", hex_encode(&h.as_bytes()[..8])))
}

/// Cleanly close and remove any existing SSH ControlMaster socket for `ssh_spec`.
pub fn reset_ssh_master(ssh_spec: &str, default_dir: &str) {
    if let Ok(target) = parse_ssh_spec(ssh_spec, default_dir) {
        let sock = ssh_sock_path(&target);
        let sock_opt = format!("ControlPath={}", sock.display());
        let _ = Command::new("ssh")
            .args(&target.ssh_opts)
            .args(["-O", "exit", "-o", &sock_opt, &target.host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_file(&sock);
    }
}

/// Check quietly whether an authenticated SSH ControlMaster socket is already open.
pub fn ssh_master_alive(ssh_spec: &str, default_dir: &str) -> Result<bool, String> {
    let target = parse_ssh_spec(ssh_spec, default_dir)?;
    let sock = ssh_sock_path(&target);
    if !sock.exists() {
        return Ok(false);
    }
    let sock_opt = format!("ControlPath={}", sock.display());
    let alive = Command::new("ssh")
        .args(&target.ssh_opts)
        .args(["-O", "check", "-o", &sock_opt, &target.host])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !alive {
        let _ = fs::remove_file(&sock);
    }
    Ok(alive)
}

/// Classify a failed non-interactive (`BatchMode=yes`) SSH handshake:
/// - Returns `Ok(false)` when stderr indicates interactive authentication is required
///   (password, OTP, Duo push, keyboard-interactive, passphrase, etc.).
/// - Returns `Err(msg)` for non-auth failures (DNS, refused, timeout, changed host key, etc.).
fn classify_batch_ssh_error(stderr: &str, status_str: &str) -> Result<bool, String> {
    let lc = stderr.to_ascii_lowercase();
    let needs_interactive = [
        "permission denied",
        "keyboard-interactive",
        "password",
        "passcode",
        "verification",
        "duo",
        "authentication",
        "too many authentication failures",
        "publickey",
        "passphrase",
    ]
    .iter()
    .any(|kw| lc.contains(kw))
        && !lc.contains("host key verification failed");
    if needs_interactive {
        Ok(false)
    } else {
        let trimmed = stderr.trim();
        if trimmed.is_empty() {
            Err(format!("ssh failed ({status_str})"))
        } else {
            Err(trimmed.chars().take(4096).collect())
        }
    }
}

/// Attempt to establish an SSH ControlMaster non-interactively (`BatchMode=yes`, key/agent auth).
/// - `Ok(true)`: already alive or key/agent auth succeeded silently (no password/OTP/push modal needed).
/// - `Ok(false)`: interactive auth (password / OTP / Duo push) is required -> caller should use `start_ssh_master_pty`.
/// - `Err(msg)`: hard connection/DNS/host-key error -> caller should display `msg` directly.
pub fn try_ssh_master_noninteractive(ssh_spec: &str, default_dir: &str) -> Result<bool, String> {
    if ssh_master_alive(ssh_spec, default_dir)? {
        return Ok(true);
    }
    let target = parse_ssh_spec(ssh_spec, default_dir)?;
    let sock = ssh_sock_path(&target);
    let sock_opt = format!("ControlPath={}", sock.display());
    let _ = fs::remove_file(&sock);

    // Redirect stderr to a temp file and use `.status()` rather than `.output()` so a forked
    // `ControlPersist=12h` background daemon inheriting fds can never block waiting for pipe EOF.
    let err_path = std::env::temp_dir().join(format!(
        "tt-ssh-batch-{}-{}.err",
        std::process::id(),
        now_ms()
    ));
    let err_stdio = fs::File::create(&err_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let status = Command::new("ssh")
        .args(&target.ssh_opts)
        .args([
            "-n",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "ControlMaster=yes",
            "-o",
            &sock_opt,
            "-o",
            "ControlPersist=12h",
            &target.host,
            "true",
        ])
        .env_remove("SSH_ASKPASS")
        .env_remove("DISPLAY")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err_stdio)
        .status()
        .map_err(|e| {
            let _ = fs::remove_file(&err_path);
            format!("failed to launch ssh: {e}")
        })?;

    let stderr_text = fs::read_to_string(&err_path).unwrap_or_default();
    let _ = fs::remove_file(&err_path);

    if status.success() {
        Ok(true)
    } else {
        let _ = fs::remove_file(&sock);
        classify_batch_ssh_error(&stderr_text, &status.to_string())
    }
}

/// Ensure an authenticated persistent SSH ControlMaster socket is open for `ssh_spec`.
pub fn ensure_ssh_master(ssh_spec: &str, default_dir: &str) -> Result<(), String> {
    if ssh_master_alive(ssh_spec, default_dir)? {
        return Ok(());
    }
    let target = parse_ssh_spec(ssh_spec, default_dir)?;
    let sock = ssh_sock_path(&target);
    let sock_opt = format!("ControlPath={}", sock.display());

    let _ = fs::remove_file(&sock);
    let status = Command::new("ssh")
        .args(&target.ssh_opts)
        .args([
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ControlMaster=yes",
            "-o",
            &sock_opt,
            "-o",
            "ControlPersist=12h",
            &target.host,
            "true",
        ])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("failed to launch ssh: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("ssh authentication failed ({status})"))
    }
}

#[derive(Default)]
struct SshPtyState {
    lines: Vec<String>,
    current_prompt: String,
    pending_cr: bool,
    done: Option<Result<(), String>>,
}

fn strip_ansi_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for nc in chars.by_ref() {
                        if ('@'..='~').contains(&nc) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(nc) = chars.next() {
                        if nc == '\x07' {
                            break;
                        }
                        if nc == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn feed_pty_chunk(state: &mut SshPtyState, bytes: &[u8]) {
    let text = strip_ansi_str(&String::from_utf8_lossy(bytes));
    for c in text.chars() {
        match c {
            '\r' => {
                // Defer clearing until a new printable char arrives without '\n', so both
                // OpenSSH's '\r\r\n' (from '\r\n' + PTY ONLCR) and chunk-split '\r' + '\n'
                // preserve the line intact while progress overwrites ('10%\r20%') still work.
                state.pending_cr = true;
            }
            '\n' => {
                state.pending_cr = false;
                let line = state.current_prompt.trim_end().to_string();
                state.current_prompt.clear();
                if !line.trim().is_empty() {
                    state.lines.push(line);
                    if state.lines.len() > 200 {
                        let excess = state.lines.len() - 200;
                        state.lines.drain(0..excess);
                    }
                }
            }
            '\t' => {
                if state.pending_cr {
                    state.current_prompt.clear();
                    state.pending_cr = false;
                }
                state.current_prompt.push(' ');
            }
            c if c >= ' ' => {
                if state.pending_cr {
                    state.current_prompt.clear();
                    state.pending_cr = false;
                }
                state.current_prompt.push(c);
            }
            _ => {}
        }
    }
}

pub struct SshPtyAuth {
    pub cmd_display: String,
    state: Arc<Mutex<SshPtyState>>,
    #[cfg(unix)]
    master_write: Mutex<Option<fs::File>>,
    #[cfg(unix)]
    child_pid: u32,
    cancelled: AtomicBool,
}

impl SshPtyAuth {
    pub fn snapshot(&self) -> (Vec<String>, String, Option<Result<(), String>>) {
        let st = self.state.lock().unwrap();
        (st.lines.clone(), st.current_prompt.clone(), st.done.clone())
    }

    pub fn send_line(&self, line: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            let mut guard = self.master_write.lock().unwrap();
            let f = guard
                .as_mut()
                .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "ssh pty closed"))?;
            f.write_all(line.as_bytes())?;
            f.write_all(b"\n")?;
            f.flush()
        }
        #[cfg(not(unix))]
        {
            let _ = line;
            Err(io::Error::new(io::ErrorKind::Unsupported, "PTY auth requires Unix"))
        }
    }

    pub fn cancel(&self) {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        #[cfg(unix)]
        {
            extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            let done_already = self.state.lock().unwrap().done.is_some();
            if !done_already && self.child_pid > 0 {
                unsafe {
                    kill(self.child_pid as i32, 15);
                }
            }
            if let Ok(mut g) = self.master_write.lock() {
                g.take();
            }
        }
        if let Ok(mut st) = self.state.lock() {
            if st.done.is_none() {
                st.done = Some(Err("SSH authentication cancelled".to_string()));
            }
        }
    }
}

impl Drop for SshPtyAuth {
    fn drop(&mut self) {
        let running = self.state.lock().map(|s| s.done.is_none()).unwrap_or(false);
        if running {
            self.cancel();
        }
    }
}

#[cfg(unix)]
fn spawn_in_pty(mut cmd: Command, cmd_display: String) -> Result<SshPtyAuth, String> {
    use std::ffi::{CStr, CString};
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;

    const O_RDWR: i32 = 0x0002;
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd"))]
    const O_NOCTTY: i32 = 0x20000;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd")))]
    const O_NOCTTY: i32 = 0x0100;

    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd"))]
    const TIOCSCTTY: std::ffi::c_ulong = 0x2000_7461;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd")))]
    const TIOCSCTTY: std::ffi::c_ulong = 0x540E;

    extern "C" {
        fn posix_openpt(oflag: i32) -> i32;
        fn grantpt(fd: i32) -> i32;
        fn unlockpt(fd: i32) -> i32;
        fn ptsname(fd: i32) -> *const std::ffi::c_char;
        fn setsid() -> i32;
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        fn open(path: *const std::ffi::c_char, oflag: i32, ...) -> i32;
        fn close(fd: i32) -> i32;
        fn dup(fd: i32) -> i32;
        fn dup2(oldfd: i32, newfd: i32) -> i32;
    }

    let master_fd = unsafe { posix_openpt(O_RDWR | O_NOCTTY) };
    if master_fd < 0 {
        return Err(format!("posix_openpt failed: {}", io::Error::last_os_error()));
    }
    if unsafe { grantpt(master_fd) != 0 || unlockpt(master_fd) != 0 } {
        let err = io::Error::last_os_error();
        unsafe { close(master_fd) };
        return Err(format!("grantpt/unlockpt failed: {err}"));
    }
    let slave_name = unsafe {
        let ptr = ptsname(master_fd);
        if ptr.is_null() {
            let err = io::Error::last_os_error();
            close(master_fd);
            return Err(format!("ptsname failed: {err}"));
        }
        CStr::from_ptr(ptr).to_bytes().to_vec()
    };
    let slave_cstr = CString::new(slave_name).map_err(|e| format!("invalid ptsname: {e}"))?;
    let master_write_fd = unsafe { dup(master_fd) };
    if master_write_fd < 0 {
        let err = io::Error::last_os_error();
        unsafe { close(master_fd) };
        return Err(format!("dup master pty failed: {err}"));
    }

    // Open slave inside pre_exec AFTER setsid() without O_NOCTTY so the kernel
    // reliably attaches it as the controlling terminal (/dev/tty) on macOS & Linux.
    let slave_cstr_child = slave_cstr;
    unsafe {
        cmd.pre_exec(move || {
            if setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            let slave_fd = open(slave_cstr_child.as_ptr(), O_RDWR);
            if slave_fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let _ = ioctl(slave_fd, TIOCSCTTY, 0 as std::ffi::c_int);
            if dup2(slave_fd, 0) < 0 || dup2(slave_fd, 1) < 0 || dup2(slave_fd, 2) < 0 {
                return Err(io::Error::last_os_error());
            }
            if slave_fd > 2 {
                close(slave_fd);
            }
            close(master_fd);
            close(master_write_fd);
            Ok(())
        });
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            unsafe {
                close(master_fd);
                close(master_write_fd);
            }
            return Err(format!("failed to spawn child: {e}"));
        }
    };

    let child_pid = child.id();
    let mut master_read = unsafe { fs::File::from_raw_fd(master_fd) };
    let master_write = unsafe { fs::File::from_raw_fd(master_write_fd) };
    let state = Arc::new(Mutex::new(SshPtyState::default()));
    let reader_done = Arc::new(AtomicBool::new(false));

    let state_reader = Arc::clone(&state);
    let reader_done_tx = Arc::clone(&reader_done);
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match master_read.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut st) = state_reader.lock() {
                        feed_pty_chunk(&mut st, &buf[..n]);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        reader_done_tx.store(true, Ordering::Release);
    });

    let state_waiter = Arc::clone(&state);
    let reader_done_rx = Arc::clone(&reader_done);
    thread::spawn(move || {
        let mut child = child;
        let wait_res = child.wait();
        match wait_res {
            Ok(status) if status.success() => {
                // On macOS, `ControlPersist=12h` can fork a background master that keeps the
                // slave PTY fd open; mark `done = Ok(())` immediately on exit 0.
                if let Ok(mut st) = state_waiter.lock() {
                    if st.done.is_none() {
                        st.done = Some(Ok(()));
                    }
                }
            }
            Ok(status) => {
                let mut waited = 0u64;
                while !reader_done_rx.load(Ordering::Acquire) && waited < 500 {
                    thread::sleep(Duration::from_millis(10));
                    waited += 10;
                }
                if let Ok(mut st) = state_waiter.lock() {
                    let trailing = st.current_prompt.trim().to_string();
                    if !trailing.is_empty() {
                        st.lines.push(trailing);
                        st.current_prompt.clear();
                    }
                    if st.done.is_none() {
                        st.done = Some(Err(format_pty_error(&st.lines, &status.to_string())));
                    }
                }
            }
            Err(e) => {
                if let Ok(mut st) = state_waiter.lock() {
                    if st.done.is_none() {
                        st.done = Some(Err(format!("ssh wait error: {e}")));
                    }
                }
            }
        }
    });

    Ok(SshPtyAuth {
        cmd_display,
        state,
        master_write: Mutex::new(Some(master_write)),
        child_pid,
        cancelled: AtomicBool::new(false),
    })
}

/// Start an interactive SSH ControlMaster handshake attached to a pseudo-terminal (PTY)
/// so the TUI can display password / Duo 2FA / push prompts without leaving raw mode.
#[cfg(unix)]
pub fn start_ssh_master_pty(ssh_spec: &str, default_dir: &str) -> Result<SshPtyAuth, String> {
    let target = parse_ssh_spec(ssh_spec, default_dir)?;
    let sock = ssh_sock_path(&target);
    let sock_opt = format!("ControlPath={}", sock.display());
    let _ = fs::remove_file(&sock);

    let mut cmd_args: Vec<String> = target.ssh_opts.clone();
    cmd_args.extend([
        "-o".to_string(),
        "BatchMode=no".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
        "-o".to_string(),
        "ConnectTimeout=15".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=2".to_string(),
        "-o".to_string(),
        "ControlMaster=yes".to_string(),
        "-o".to_string(),
        sock_opt,
        "-o".to_string(),
        "ControlPersist=12h".to_string(),
        target.host.clone(),
        "true".to_string(),
    ]);
    let cmd_display = format!("ssh {}", cmd_args.join(" "));

    let mut cmd = Command::new("ssh");
    cmd.args(&cmd_args)
        .env_remove("SSH_ASKPASS")
        .env_remove("DISPLAY")
        .env("SSH_ASKPASS_REQUIRE", "never");

    spawn_in_pty(cmd, cmd_display)
}

fn format_pty_error(lines: &[String], status_str: &str) -> String {
    let non_empty: Vec<&str> = lines
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        format!("ssh exited with {status_str}")
    } else {
        non_empty.join("\n").chars().take(4096).collect()
    }
}

#[cfg(not(unix))]
pub fn start_ssh_master_pty(_ssh_spec: &str, _default_dir: &str) -> Result<SshPtyAuth, String> {
    Err("in-TUI SSH PTY authentication is only supported on Unix".to_string())
}

fn build_ssh_transport(target: &SshTarget) -> String {
    let sock_path = ssh_sock_path(target);

    let mut parts = vec![
        "ssh".to_string(),
        "-o".to_string(),
        "ControlMaster=auto".to_string(),
        "-o".to_string(),
        format!("ControlPath={}", quote_rsync_arg(&sock_path.display().to_string())),
        "-o".to_string(),
        "ControlPersist=12h".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=10".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=2".to_string(),
    ];
    for opt in &target.ssh_opts {
        parts.push(quote_rsync_arg(opt));
    }
    parts.join(" ")
}

const REMOTE_MEDIA_SENTINEL: &str = "__TT_HAS_MEDIA__";

fn parse_remote_has_media_output(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .any(|l| l.trim() == REMOTE_MEDIA_SENTINEL)
}

/// Lightweight probe over the authenticated ControlMaster checking whether at least one
/// non-empty regular media file exists under the remote SSH directory (ignoring empty
/// `media/` directories and any SSH MOTD/banner noise).
pub fn ssh_remote_has_media(ssh_spec: &str, default_dir: &str) -> bool {
    let Ok(target) = parse_ssh_spec(ssh_spec, default_dir) else {
        return false;
    };
    let sock = ssh_sock_path(&target);
    let sock_opt = format!("ControlPath={}", sock.display());
    let quoted_dir = format!("'{}'", target.remote_dir.replace('\'', "'\\''"));
    let remote_cmd = format!(
        "find {quoted_dir} -maxdepth 4 -type f -size +0c \\( -path '*/media/*' -o -iname '*.png' -o -iname '*.jpg' -o -iname '*.jpeg' -o -iname '*.webp' -o -iname '*.gif' -o -iname '*.mp4' -o -iname '*.webm' -o -iname '*.mov' \\) 2>/dev/null | head -n 1 | grep -q . && printf '{REMOTE_MEDIA_SENTINEL}\\n'"
    );
    Command::new("ssh")
        .args(&target.ssh_opts)
        .args([
            "-n",
            "-o",
            "ControlMaster=auto",
            "-o",
            &sock_opt,
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=10",
            "-o",
            "ServerAliveCountMax=2",
            &target.host,
            &remote_cmd,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| o.status.success() && parse_remote_has_media_output(&o.stdout))
        .unwrap_or(false)
}

fn sync_loop(
    target: SshTarget,
    cache_dir: PathBuf,
    sync_interval_secs: Arc<AtomicU64>,
    sync_now: Arc<AtomicBool>,
    include_media: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<SyncStatus>>,
) {
    let ssh_transport = build_ssh_transport(&target);
    let remote_src = format!("{}:{}/", target.host, target.remote_dir);
    let local_dst = format!("{}/", cache_dir.display());

    while !stop.load(Ordering::Relaxed) {
        if let Ok(mut st) = status.lock() {
            st.syncing = true;
        }

        let mut cmd = Command::new("rsync");
        cmd.args(["-az", "--append", "--partial", "--timeout=25", "-e", &ssh_transport]);
        if !include_media.load(Ordering::Relaxed) {
            cmd.arg("--exclude=media/");
        }
        let res = cmd
            .arg("--")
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
                    let mut combined = Vec::new();
                    for raw in [&out.stderr, &out.stdout] {
                        for line in String::from_utf8_lossy(raw).lines() {
                            let t = line.trim();
                            if !t.is_empty() {
                                combined.push(t.to_string());
                            }
                        }
                    }
                    let err = if combined.is_empty() {
                        format!("rsync exited with {}", out.status)
                    } else {
                        combined.join("\n").chars().take(8192).collect()
                    };
                    st.last_error = Some(err);
                }
                Err(e) => {
                    st.last_error = Some(format!("failed to run rsync: {e}"));
                }
            }
        }

        let mut waited_ticks: u64 = 0;
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if sync_now.swap(false, Ordering::AcqRel) {
                break;
            }
            let secs = sync_interval_secs.load(Ordering::Relaxed);
            if secs > 0 && waited_ticks >= secs.saturating_mul(10) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
            waited_ticks = waited_ticks.saturating_add(1);
        }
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
        assert_eq!(parse_ssh_spec("alice@gpu-01", "").unwrap().remote_dir, ".");
        assert!(parse_ssh_spec("ssh -i 'unterminated", "/runs").is_err());
        assert!(parse_ssh_spec("ssh -J bastion alice@gpu-01 extra_cmd", "/runs").is_err());
    }

    #[test]
    fn ssh_cache_dir_is_canonical_and_reused() {
        let a = ssh_cache_dir("alice@gpu-01:runs", "").unwrap();
        let b = ssh_cache_dir("alice@gpu-01:./runs/", "").unwrap();
        let c = ssh_cache_dir("alice@gpu-01", "./runs").unwrap();
        assert_eq!(a, b);
        assert_eq!(a, c);
        let d = ssh_cache_dir("alice@gpu-01", "").unwrap();
        let e = ssh_cache_dir("alice@gpu-01:./", "").unwrap();
        assert_eq!(d, e);
        assert_ne!(a, d);
        let s = a.to_string_lossy();
        assert!(
            s.contains(".cache/tinytrack/ssh/") || s.contains("tinytrack-ssh/"),
            "unexpected ssh cache path: {s}"
        );
    }

    #[test]
    fn ssh_sock_path_under_macos_limit() {
        let t = parse_ssh_spec(
            "ssh -J very-long-bastion-hostname.mila.quebec -i ~/.ssh/id_ed25519_mila researcher@login-node-01.server.mila.quebec:/network/scratch/r/researcher/runs",
            "",
        )
        .unwrap();
        let sock = ssh_sock_path(&t);
        let s = sock.to_string_lossy();
        assert!(s.starts_with("/tmp/tt-ssh-") && s.ends_with(".sock"));
        assert!(s.len() < 100, "socket path too long for macOS: {s}");
    }

    #[test]
    fn pty_chunk_sanitization_and_prompts() {
        let mut st = SshPtyState::default();
        feed_pty_chunk(
            &mut st,
            b"\x1b[1mDuo two-factor login for lucas\x1b[0m\r\n1. Duo Push\r\n2. Phone call\r\nPasscode or option (1-2): ",
        );
        assert_eq!(
            st.lines,
            vec!["Duo two-factor login for lucas", "1. Duo Push", "2. Phone call"]
        );
        assert_eq!(st.current_prompt, "Passcode or option (1-2): ");
        assert_eq!(
            format_pty_error(
                &[
                    "Warning: Permanently added host".into(),
                    "Permission denied (publickey,keyboard-interactive).".into(),
                ],
                "exit status: 255",
            ),
            "Warning: Permanently added host\nPermission denied (publickey,keyboard-interactive)."
        );
        assert_eq!(format_pty_error(&[], "exit status: 255"), "ssh exited with exit status: 255");

        // OpenSSH writes \r\n which PTY ONLCR turns into \r\r\n; chunks can also split \r and \n.
        let mut st2 = SshPtyState::default();
        feed_pty_chunk(&mut st2, b"LINE1\r\r\nLINE2\r");
        feed_pty_chunk(&mut st2, b"\n10%\r20%\r30%\r\r\n");
        assert_eq!(st2.lines, vec!["LINE1", "LINE2", "30%"]);
    }

    #[cfg(unix)]
    #[test]
    fn pty_multiline_crlf_hostkey_error_captures_all_lines() {
        let expected = [
            "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
            "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
            "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@",
            "IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!",
            "The fingerprint for the ED25519 key sent by the remote host is",
            "SHA256:abcdef1234567890TESTKEYFINGERPRINT.",
            "Offending ED25519 key in /Users/test/.ssh/known_hosts:42",
            "Host key verification failed.",
        ];
        let script = expected
            .iter()
            .map(|l| format!("printf '%s\\r\\n' '{l}' > /dev/tty;"))
            .collect::<Vec<_>>()
            .join(" ")
            + " exit 255";
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &script]);
        let pty = spawn_in_pty(cmd, "sh hostkey test".to_string()).unwrap();

        let mut final_lines = Vec::new();
        let mut final_done = None;
        for _ in 0..80 {
            let (lines, _, done) = pty.snapshot();
            if done.is_some() {
                final_lines = lines;
                final_done = done;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let err_msg = match final_done {
            Some(Err(msg)) => msg,
            other => panic!("expected Err(...), got {other:?}"),
        };
        for line in &expected {
            assert!(
                final_lines.iter().any(|l| l == line),
                "missing line in snapshot: {line:?}\ngot: {final_lines:?}"
            );
            assert!(
                err_msg.contains(line),
                "missing line in Err message: {line:?}\ngot: {err_msg}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn pty_dev_tty_interactive_prompt_roundtrip() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "printf 'Password: ' > /dev/tty; read line < /dev/tty; printf 'GOT:%s\\n' \"$line\" > /dev/tty",
        ]);
        let pty = spawn_in_pty(cmd, "sh pty test".to_string()).unwrap();

        let mut saw_prompt = false;
        for _ in 0..80 {
            let (lines, prompt, done) = pty.snapshot();
            if prompt.contains("Password:") || lines.iter().any(|l| l.contains("Password:")) {
                saw_prompt = true;
                break;
            }
            if done.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(saw_prompt, "child did not write Password prompt to /dev/tty");

        pty.send_line("secret42").unwrap();

        let mut final_lines = Vec::new();
        let mut final_done = None;
        for _ in 0..80 {
            let (lines, _, done) = pty.snapshot();
            if done.is_some() {
                final_lines = lines;
                final_done = done;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(final_done, Some(Ok(())));
        assert!(
            final_lines.iter().any(|l| l.contains("GOT:secret42")),
            "expected GOT:secret42 in {final_lines:?}"
        );
    }

    #[test]
    fn parse_remote_has_media_output_ignores_motd_and_empty() {
        assert!(!parse_remote_has_media_output(b""));
        assert!(!parse_remote_has_media_output(b"Welcome to cluster login-01!\nLast login: Mon\n"));
        assert!(!parse_remote_has_media_output(b"./runs/exp1/media\n"));
        assert!(parse_remote_has_media_output(b"__TT_HAS_MEDIA__\n"));
        assert!(parse_remote_has_media_output(
            b"Welcome to cluster!\n__TT_HAS_MEDIA__\n"
        ));
    }

    #[test]
    fn classify_batch_ssh_error_distinguishes_auth_vs_network_errors() {
        assert_eq!(
            classify_batch_ssh_error(
                "alice@cluster: Permission denied (publickey,keyboard-interactive).",
                "exit status: 255",
            ),
            Ok(false)
        );
        assert_eq!(
            classify_batch_ssh_error(
                "Duo two-factor login required",
                "exit status: 255",
            ),
            Ok(false)
        );
        let dns = classify_batch_ssh_error(
            "ssh: Could not resolve hostname bad-host: nodename nor servname provided",
            "exit status: 255",
        );
        assert!(dns.is_err());
        assert!(dns.unwrap_err().contains("Could not resolve hostname"));

        let refused = classify_batch_ssh_error(
            "ssh: connect to host 10.0.0.1 port 22: Connection refused",
            "exit status: 255",
        );
        assert!(refused.is_err());

        // Host key verification failure must NOT be treated as an interactive auth prompt
        let hostkey = classify_batch_ssh_error(
            "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed.",
            "exit status: 255",
        );
        assert!(hostkey.is_err());
    }
}
