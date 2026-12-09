use crate::crypto::{hex_encode, MasterKey};
use crate::reader::Store;
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, io, thread};

const EMBEDDED_UI: &str = include_str!("../ui/index.html");
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;

struct Config {
    dir: PathBuf,
    host: String,
    port: u16,
    dev_ui: Option<PathBuf>,
    ssh: Option<String>,
    sync_secs: u64,
    help: bool,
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

#[derive(Deserialize)]
struct ThemeSelectReq {
    name: String,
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
            sync_secs: sync_secs.max(1),
            sync_status: Arc::new(Mutex::new(SyncStatus::default())),
            stop_flag: None,
        }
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
            Some(_) => unreachable!(),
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

fn ssh_sock_path(target: &SshTarget) -> PathBuf {
    let h = blake3::hash(format!("{}\0{}", target.host, target.ssh_opts.join(" ")).as_bytes());
    PathBuf::from(format!("/tmp/tt-ssh-{}.sock", hex_encode(&h.as_bytes()[..8])))
}

/// Check quietly whether an authenticated SSH ControlMaster socket is already open.
pub fn ssh_master_alive(ssh_spec: &str, default_dir: &str) -> Result<bool, String> {
    let target = parse_ssh_spec(ssh_spec, default_dir)?;
    let sock = ssh_sock_path(&target);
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
    Ok(alive)
}

/// Ensure an authenticated persistent SSH ControlMaster socket is open for `ssh_spec`.
/// Allows interactive password, key passphrase, or Duo 2FA push approval in the terminal,
/// keeping the master socket alive for 12h so background `rsync` calls run silently.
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
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    state.current_prompt.clear();
                }
            }
            '\n' => {
                let line = state.current_prompt.trim_end().to_string();
                state.current_prompt.clear();
                if !line.trim().is_empty() {
                    state.lines.push(line);
                    if state.lines.len() > 32 {
                        let excess = state.lines.len() - 32;
                        state.lines.drain(0..excess);
                    }
                }
            }
            '\t' => state.current_prompt.push(' '),
            c if c >= ' ' => state.current_prompt.push(c),
            _ => {}
        }
    }
}

pub struct SshPtyAuth {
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

/// Start an interactive SSH ControlMaster handshake attached to a pseudo-terminal (PTY)
/// so the TUI can display password / Duo 2FA / push prompts without leaving raw mode.
#[cfg(unix)]
pub fn start_ssh_master_pty(ssh_spec: &str, default_dir: &str) -> Result<SshPtyAuth, String> {
    use std::ffi::{CStr, CString};
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;

    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd"))]
    const O_RDWR_NOCTTY: i32 = 0x0002 | 0x20000;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd")))]
    const O_RDWR_NOCTTY: i32 = 0x0002 | 0x0100;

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

    let target = parse_ssh_spec(ssh_spec, default_dir)?;
    let sock = ssh_sock_path(&target);
    let sock_opt = format!("ControlPath={}", sock.display());
    let _ = fs::remove_file(&sock);

    let master_fd = unsafe { posix_openpt(O_RDWR_NOCTTY) };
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
    let slave_fd = unsafe { open(slave_cstr.as_ptr(), O_RDWR_NOCTTY) };
    if slave_fd < 0 {
        let err = io::Error::last_os_error();
        unsafe { close(master_fd) };
        return Err(format!("open slave pty failed: {err}"));
    }
    let master_write_fd = unsafe { dup(master_fd) };
    if master_write_fd < 0 {
        let err = io::Error::last_os_error();
        unsafe {
            close(slave_fd);
            close(master_fd);
        }
        return Err(format!("dup master pty failed: {err}"));
    }

    let mut cmd = Command::new("ssh");
    cmd.args(&target.ssh_opts).args([
        "-o",
        "ControlMaster=yes",
        "-o",
        &sock_opt,
        "-o",
        "ControlPersist=12h",
        &target.host,
        "true",
    ]);

    unsafe {
        cmd.pre_exec(move || {
            if setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            let _ = ioctl(slave_fd, TIOCSCTTY, 0);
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
                close(slave_fd);
                close(master_fd);
                close(master_write_fd);
            }
            return Err(format!("failed to spawn ssh: {e}"));
        }
    };
    unsafe { close(slave_fd) };

    let child_pid = child.id();
    let mut master_read = unsafe { fs::File::from_raw_fd(master_fd) };
    let master_write = unsafe { fs::File::from_raw_fd(master_write_fd) };
    let state = Arc::new(Mutex::new(SshPtyState::default()));

    let state_reader = Arc::clone(&state);
    thread::spawn(move || {
        let mut buf = [0u8; 512];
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
    });

    let state_waiter = Arc::clone(&state);
    thread::spawn(move || {
        let mut child = child;
        let wait_res = child.wait();
        thread::sleep(Duration::from_millis(40));
        if let Ok(mut st) = state_waiter.lock() {
            if st.done.is_none() {
                st.done = Some(match wait_res {
                    Ok(status) if status.success() => Ok(()),
                    Ok(status) => {
                        let detail = st
                            .lines
                            .last()
                            .cloned()
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                let p = st.current_prompt.trim();
                                (!p.is_empty()).then(|| p.to_string())
                            })
                            .unwrap_or_else(|| format!("ssh exited with {status}"));
                        Err(detail)
                    }
                    Err(e) => Err(format!("ssh wait error: {e}")),
                });
            }
        }
    });

    Ok(SshPtyAuth {
        state,
        master_write: Mutex::new(Some(master_write)),
        child_pid,
        cancelled: AtomicBool::new(false),
    })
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
    let ssh_transport = build_ssh_transport(&target);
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

struct HttpRequest {
    method: String,
    url: String,
    body: String,
}

struct HttpResponse {
    status: u16,
    content_type: String,
    cache_control: Option<&'static str>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8".to_string(),
            cache_control: Some("no-store"),
            body: body.into_bytes(),
        }
    }

    fn text(status: u16, content_type: &str, body: String) -> Self {
        Self {
            status,
            content_type: content_type.to_string(),
            cache_control: None,
            body: body.into_bytes(),
        }
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    }
}

fn read_http_request<R: Read>(reader: &mut R) -> io::Result<Option<HttpRequest>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "headers too large"));
        }
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = std::str::from_utf8(&buf[..header_end - 4])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8 headers"))?;
    let mut lines = head.split("\r\n");
    let req_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty request"))?;
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_string();
    let url = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing url"))?
        .to_string();

    let mut content_len: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v
                    .trim()
                    .parse()
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad content-length"))?;
            }
        }
    }
    if content_len > MAX_BODY_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "body too large"));
    }

    let mut body_bytes = buf[header_end..].to_vec();
    while body_bytes.len() < content_len {
        let need = (content_len - body_bytes.len()).min(chunk.len());
        let n = reader.read(&mut chunk[..need])?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&chunk[..n]);
    }
    body_bytes.truncate(content_len);
    Ok(Some(HttpRequest {
        method,
        url,
        body: String::from_utf8_lossy(&body_bytes).into_owned(),
    }))
}

fn write_http_response<W: Write>(writer: &mut W, resp: HttpResponse) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        reason_phrase(resp.status),
        resp.content_type,
        resp.body.len(),
    );
    if let Some(cc) = resp.cache_control {
        head.push_str(&format!("Cache-Control: {cc}\r\n"));
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes())?;
    writer.write_all(&resp.body)?;
    writer.flush()
}

fn parse_args(args: &[String]) -> io::Result<Config> {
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
        help: false,
    };

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--dir requires a path"))?;
                cfg.dir = PathBuf::from(v);
            }
            "--host" => {
                i += 1;
                cfg.host = args
                    .get(i)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--host requires an IP/host"))?
                    .clone();
            }
            "--port" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--port requires a number"))?;
                cfg.port = v
                    .parse()
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid --port value"))?;
            }
            "--dev-ui" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--dev-ui requires a path"))?;
                cfg.dev_ui = Some(PathBuf::from(v));
            }
            "--ssh" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--ssh requires a host/spec"))?;
                cfg.ssh = Some(v.clone());
            }
            "--sync-secs" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--sync-secs requires a number"))?;
                cfg.sync_secs = v
                    .parse()
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid --sync-secs value"))?;
            }
            "-h" | "--help" => {
                cfg.help = true;
                return Ok(cfg);
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown argument: {other}"),
                ));
            }
        }
        i += 1;
    }
    Ok(cfg)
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

fn handle_request(req: HttpRequest, source: &Mutex<SourceManager>, dev_ui: Option<&Path>) -> HttpResponse {
    let (path, query) = match req.url.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (req.url.as_str(), None),
    };

    if path == "/api/themes" {
        if req.method != "GET" {
            return HttpResponse::text(405, "text/plain; charset=utf-8", "Method Not Allowed".into());
        }
        let cfg = crate::theme::load_config();
        let themes = crate::theme::load_all_themes();
        let body = serde_json::json!({
            "active": cfg.theme,
            "config": cfg,
            "themes": themes,
        })
        .to_string();
        return HttpResponse::json(200, body);
    }

    if path == "/api/theme" {
        if req.method != "POST" {
            return HttpResponse::text(405, "text/plain; charset=utf-8", "Method Not Allowed".into());
        }
        let payload: ThemeSelectReq = match serde_json::from_str(&req.body) {
            Ok(p) => p,
            Err(e) => {
                return HttpResponse::json(
                    400,
                    serde_json::json!({ "error": format!("invalid JSON: {e}") }).to_string(),
                );
            }
        };
        let theme = crate::theme::get_theme(&payload.name);
        let mut cfg = crate::theme::load_config();
        cfg.theme = theme.name.clone();
        if let Err(e) = crate::theme::save_config(&cfg) {
            return HttpResponse::json(500, serde_json::json!({ "error": e.to_string() }).to_string());
        }
        let body = serde_json::json!({
            "active": theme.name,
            "theme": theme,
        })
        .to_string();
        return HttpResponse::json(200, body);
    }

    if path == "/api/source" {
        if req.method == "GET" {
            let status = source.lock().unwrap().status_json();
            return HttpResponse::json(200, status.to_string());
        }
        if req.method == "POST" {
            let payload: SourceSwitchReq = match serde_json::from_str(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    return HttpResponse::json(
                        400,
                        serde_json::json!({ "error": format!("invalid JSON: {e}") }).to_string(),
                    );
                }
            };
            let mut mgr = source.lock().unwrap();
            let secs = payload.sync_secs.unwrap_or(mgr.sync_secs);
            return match mgr.switch(payload.ssh, payload.dir, secs) {
                Ok(status) => HttpResponse::json(200, status.to_string()),
                Err(err) => HttpResponse::json(400, serde_json::json!({ "error": err }).to_string()),
            };
        }
        return HttpResponse::text(405, "text/plain; charset=utf-8", "Method Not Allowed".into());
    }

    if req.method != "GET" {
        return HttpResponse::text(405, "text/plain; charset=utf-8", "Method Not Allowed".into());
    }

    match path {
        "/" | "/index.html" => match dev_ui {
            Some(p) => match fs::read_to_string(p) {
                Ok(s) => HttpResponse::text(200, "text/html; charset=utf-8", s),
                Err(e) => HttpResponse::text(500, "text/plain; charset=utf-8", format!("dev-ui read error: {e}")),
            },
            None => HttpResponse::text(200, "text/html; charset=utf-8", EMBEDDED_UI.to_string()),
        },
        "/api/runs" => {
            let store_arc = Arc::clone(&source.lock().unwrap().store);
            let mut store = store_arc.lock().unwrap();
            if let Err(e) = store.refresh() {
                return HttpResponse::json(500, serde_json::json!({ "error": e.to_string() }).to_string());
            }
            let runs = store.list_runs();
            match serde_json::to_string(&runs) {
                Ok(body) => HttpResponse::json(200, body),
                Err(e) => HttpResponse::json(500, serde_json::json!({ "error": e.to_string() }).to_string()),
            }
        }
        "/api/series" => {
            let store_arc = Arc::clone(&source.lock().unwrap().store);
            let mut store = store_arc.lock().unwrap();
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
                return HttpResponse::json(
                    400,
                    serde_json::json!({ "error": "missing metric parameter" }).to_string(),
                );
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
                Ok(body) => HttpResponse::json(200, body),
                Err(e) => HttpResponse::json(500, serde_json::json!({ "error": e.to_string() }).to_string()),
            }
        }
        "/api/export" => {
            let store_arc = Arc::clone(&source.lock().unwrap().store);
            let mut store = store_arc.lock().unwrap();
            let _ = store.refresh();
            let params = query.map(parse_query).unwrap_or_default();
            let metric = params.get("metric").map(String::as_str).unwrap_or("");
            if metric.is_empty() {
                return HttpResponse::json(
                    400,
                    serde_json::json!({ "error": "missing metric parameter" }).to_string(),
                );
            }
            let format = params.get("format").map(String::as_str).unwrap_or("tsv");
            let ema: f64 = params
                .get("ema")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0);
            let show_preempted = matches!(
                params.get("show_preempted").map(String::as_str),
                Some("1" | "true" | "yes")
            );
            let max_points: usize = params
                .get("points")
                .and_then(|v| v.parse().ok())
                .unwrap_or(if format == "svg" { 1000 } else { 0 });

            let all_runs = store.list_runs();
            let requested: Vec<String> = params
                .get("runs")
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let selected: Vec<_> = if requested.is_empty() {
                all_runs
                    .iter()
                    .filter(|r| r.metrics.iter().any(|m| m == metric))
                    .collect()
            } else {
                all_runs
                    .iter()
                    .filter(|r| requested.iter().any(|q| q == &r.run_dir || q == &r.id))
                    .collect()
            };
            let run_dirs: Vec<String> = selected.iter().map(|r| r.run_dir.clone()).collect();
            let series_map = store.query_series(&run_dirs, metric, max_points, ema, show_preempted);

            match format {
                "tsv" => {
                    let mut out = String::from("run\tstep\twall_ms\tvalue\n");
                    for r in &selected {
                        if let Some(pts) = series_map.get(&r.run_dir) {
                            for p in pts {
                                out.push_str(&format!("{}\t{}\t{}\t{}\n", r.id, p.step, p.wall_ms, p.value));
                            }
                        }
                    }
                    HttpResponse::text(200, "text/tab-separated-values; charset=utf-8", out)
                }
                "jsonl" => {
                    let mut out = String::new();
                    for r in &selected {
                        if let Some(pts) = series_map.get(&r.run_dir) {
                            for p in pts {
                                out.push_str(
                                    &serde_json::json!({
                                        "run": r.id,
                                        "step": p.step,
                                        "wall_ms": p.wall_ms,
                                        "value": p.value,
                                    })
                                    .to_string(),
                                );
                                out.push('\n');
                            }
                        }
                    }
                    HttpResponse::text(200, "application/x-ndjson; charset=utf-8", out)
                }
                "svg" => {
                    let title = params.get("title").map(String::as_str).unwrap_or("");
                    let tname = params
                        .get("theme")
                        .cloned()
                        .unwrap_or_else(|| crate::theme::load_config().theme);
                    let theme = crate::theme::get_theme(&tname);
                    let pairs: Vec<(String, Vec<crate::reader::Point>)> = selected
                        .iter()
                        .map(|r| (r.id.clone(), series_map.get(&r.run_dir).cloned().unwrap_or_default()))
                        .collect();
                    let svg = crate::cli::render_plot_svg(title, metric, &pairs, &theme, ema);
                    HttpResponse::text(200, "image/svg+xml; charset=utf-8", svg)
                }
                other => HttpResponse::json(
                    400,
                    serde_json::json!({ "error": format!("unsupported format '{other}' (expected tsv, jsonl, or svg)") })
                        .to_string(),
                ),
            }
        }
        _ if path.starts_with("/api/media/") => {
            let rest = &path["/api/media/".len()..];
            let Some((raw_run, raw_rel)) = rest.split_once('/') else {
                return HttpResponse::json(400, serde_json::json!({ "error": "invalid media path" }).to_string());
            };
            let run_dir = pct_decode(raw_run);
            let rel_path = pct_decode(raw_rel);
            let store_arc = Arc::clone(&source.lock().unwrap().store);
            let store = store_arc.lock().unwrap();
            match store.read_media(&run_dir, &rel_path) {
                Ok(bytes) => HttpResponse {
                    status: 200,
                    content_type: guess_mime(&store, &run_dir, &rel_path),
                    cache_control: Some("public, max-age=31536000, immutable"),
                    body: bytes,
                },
                Err(e) => {
                    let status = match e.kind() {
                        io::ErrorKind::NotFound => 404,
                        io::ErrorKind::InvalidInput => 400,
                        io::ErrorKind::PermissionDenied => 403,
                        _ => 500,
                    };
                    HttpResponse::json(status, serde_json::json!({ "error": e.to_string() }).to_string())
                }
            }
        }
        _ => HttpResponse::text(404, "text/plain; charset=utf-8", "Not Found".into()),
    }
}

fn handle_connection(mut stream: TcpStream, source: &Mutex<SourceManager>, dev_ui: Option<&Path>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let resp = match read_http_request(&mut stream) {
        Ok(Some(req)) => handle_request(req, source, dev_ui),
        Ok(None) => return,
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            HttpResponse::json(413, serde_json::json!({ "error": e.to_string() }).to_string())
        }
        Err(e) => HttpResponse::json(400, serde_json::json!({ "error": e.to_string() }).to_string()),
    };
    let _ = write_http_response(&mut stream, resp);
}

pub fn run_args(args: &[String]) -> io::Result<()> {
    let cfg = parse_args(args)?;
    if cfg.help {
        eprintln!(
            "Usage: tinytrack ui [--dir <path>] [--host <ip>] [--port <u16>] [--dev-ui <path>] [--ssh <spec>] [--sync-secs <u64>]\n\
             \n\
             Encryption key is loaded ONLY from TINYTRACK_KEY_FILE or TINYTRACK_KEY."
        );
        return Ok(());
    }

    let key = MasterKey::from_env_or_file(None)?;
    let mut source = SourceManager::new(key.clone(), cfg.sync_secs);
    let initial_ssh = cfg.ssh.clone().unwrap_or_default();
    let dir_str = cfg.dir.display().to_string();
    if !initial_ssh.trim().is_empty() {
        eprintln!("Connecting to {initial_ssh} (enter password or approve 2FA push if prompted)...");
        ensure_ssh_master(&initial_ssh, &dir_str)
            .map_err(|e| io::Error::new(io::ErrorKind::PermissionDenied, e))?;
    }
    source
        .switch(initial_ssh, dir_str, cfg.sync_secs)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = TcpListener::bind(&addr)?;

    eprintln!(
        "tinytrack ui listening on http://{addr} (mode={}, dir={}, encrypted={}{})",
        source.mode,
        source.dir,
        key.is_some(),
        cfg.dev_ui
            .as_ref()
            .map(|p| format!(", dev_ui={}", p.display()))
            .unwrap_or_default()
    );

    let source = Arc::new(Mutex::new(source));
    let dev_ui = Arc::new(cfg.dev_ui);
    for stream in listener.incoming().flatten() {
        let source = Arc::clone(&source);
        let dev_ui = Arc::clone(&dev_ui);
        thread::spawn(move || handle_connection(stream, &source, dev_ui.as_deref()));
    }
    Ok(())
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

    #[test]
    fn parse_http_post_request() {
        let raw = b"POST /api/source HTTP/1.1\r\nHost: localhost\r\nContent-Length: 20\r\n\r\n{\"dir\":\"/tmp/runs\"}!";
        let mut cursor = io::Cursor::new(&raw[..]);
        let req = read_http_request(&mut cursor).unwrap().unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.url, "/api/source");
        assert_eq!(req.body, "{\"dir\":\"/tmp/runs\"}!");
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
    }
}
