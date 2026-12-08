use crate::crypto::{
    crc32, encrypt_frame, hex_encode, plain_run_dir, random_salt, seal_blob, MasterKey,
    FLAG_ENCRYPTED, MAGIC,
};
use crate::format::{LifecycleState, Record, RunMeta};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CHANNEL_CAP: usize = 4096;
const FLUSH_BATCH_FRAMES: usize = 64;

pub struct WriterConfig {
    pub root_dir: PathBuf,
    pub project: String,
    pub run_id: String,
    pub shard: String,
    pub config: Value,
    pub tags: Vec<String>,
    pub key: Option<MasterKey>,
    pub flush_interval_ms: u64,
    pub write_meta: bool,
}

enum Cmd {
    Scalars { step: u64, wall_ms: u64, values: Vec<(String, f64)> },
    MediaRef { step: u64, wall_ms: u64, name: String, mime: String, rel_path: String },
    Flush(SyncSender<()>),
    Finish(LifecycleState, SyncSender<()>),
    Shutdown(SyncSender<()>),
}

pub struct RunWriter {
    run_dir: PathBuf,
    run_dir_name: String,
    key: Option<MasterKey>,
    pid: u32,
    tx: Mutex<SyncSender<Cmd>>,
    finished: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl RunWriter {
    pub fn open(cfg: WriterConfig) -> io::Result<Self> {
        let run_dir_name = match &cfg.key {
            Some(k) => k.hash_run_dir(&cfg.project, &cfg.run_id),
            None => plain_run_dir(&cfg.project, &cfg.run_id),
        };
        let run_dir = cfg.root_dir.join(&run_dir_name);
        let events_dir = run_dir.join("events");
        fs::create_dir_all(&events_dir)?;
        fs::create_dir_all(run_dir.join("sys"))?;
        fs::create_dir_all(run_dir.join("media"))?;

        let meta_path = run_dir.join("meta.enc");
        if cfg.write_meta && !meta_path.exists() {
            let meta = RunMeta {
                project: cfg.project,
                id: cfg.run_id,
                config: cfg.config,
                tags: cfg.tags,
                created_ms: now_ms(),
            };
            let json = serde_json::to_vec(&meta)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            atomic_write(&meta_path, &seal_blob(cfg.key.as_ref(), &json)?)?;
        }

        let file = create_next_attempt(&events_dir, &cfg.shard)?;
        let mut fw = FrameWriter::new(file, cfg.key.as_ref())?;
        fw.write_record(&Record::Lifecycle { wall_ms: now_ms(), state: LifecycleState::Started })?;
        fw.flush()?;

        let flush_ms = if cfg.flush_interval_ms == 0 { 2000 } else { cfg.flush_interval_ms };
        let flush_interval = Duration::from_millis(flush_ms);
        let (tx, rx) = sync_channel::<Cmd>(CHANNEL_CAP);
        let handle = thread::Builder::new()
            .name(format!("tinytrack-{}", cfg.shard))
            .spawn(move || writer_loop(fw, rx, flush_interval))?;

        Ok(Self {
            run_dir,
            run_dir_name,
            key: cfg.key,
            pid: std::process::id(),
            tx: Mutex::new(tx),
            finished: AtomicBool::new(false),
            thread: Mutex::new(Some(handle)),
        })
    }

    pub fn run_dir_name(&self) -> &str {
        &self.run_dir_name
    }

    pub fn log_scalars(&self, step: u64, values: Vec<(String, f64)>) {
        if !self.is_owner() || values.is_empty() {
            return;
        }
        self.send(Cmd::Scalars { step, wall_ms: now_ms(), values });
    }

    pub fn log_media(&self, step: u64, name: String, mime: String, data: Vec<u8>) -> io::Result<()> {
        if !self.is_owner() {
            return Ok(());
        }
        let hash = blake3::hash(&data);
        let rel_path = format!("{step:07}_{}.enc", hex_encode(&hash.as_bytes()[..4]));
        let media_path = self.run_dir.join("media").join(&rel_path);
        if !media_path.exists() {
            atomic_write(&media_path, &seal_blob(self.key.as_ref(), &data)?)?;
        }
        self.send(Cmd::MediaRef { step, wall_ms: now_ms(), name, mime, rel_path });
        Ok(())
    }

    pub fn set_summary(&self, summary: Value) -> io::Result<()> {
        if !self.is_owner() {
            return Ok(());
        }
        let json = serde_json::to_vec(&summary)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        atomic_write(&self.run_dir.join("summary.enc"), &seal_blob(self.key.as_ref(), &json)?)
    }

    pub fn flush(&self) {
        if !self.is_owner() || self.finished.load(Ordering::SeqCst) {
            return;
        }
        let (ack_tx, ack_rx) = sync_channel(1);
        if self.send(Cmd::Flush(ack_tx)) {
            let _ = ack_rx.recv();
        }
    }

    pub fn finish(&self, state: LifecycleState) {
        if !self.is_owner() || self.finished.swap(true, Ordering::SeqCst) {
            return;
        }
        let (ack_tx, ack_rx) = sync_channel(1);
        if self.send(Cmd::Finish(state, ack_tx)) {
            let _ = ack_rx.recv();
        }
        self.join_thread();
    }

    #[inline]
    fn is_owner(&self) -> bool {
        std::process::id() == self.pid
    }

    fn send(&self, cmd: Cmd) -> bool {
        self.tx.lock().map(|tx| tx.send(cmd).is_ok()).unwrap_or(false)
    }

    fn join_thread(&self) {
        if let Ok(mut guard) = self.thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for RunWriter {
    fn drop(&mut self) {
        if !self.is_owner() {
            return;
        }
        if !self.finished.swap(true, Ordering::SeqCst) {
            let (ack_tx, ack_rx) = sync_channel(1);
            if self.send(Cmd::Shutdown(ack_tx)) {
                let _ = ack_rx.recv();
            }
        }
        self.join_thread();
    }
}

struct FrameWriter {
    out: BufWriter<File>,
    salt: [u8; 24],
    file_key: Option<[u8; 32]>,
    seq: u64,
    metrics: HashMap<String, u32>,
    next_metric_id: u32,
}

impl FrameWriter {
    fn new(file: File, key: Option<&MasterKey>) -> io::Result<Self> {
        let salt = random_salt();
        let (flags, file_key) = match key {
            Some(k) => (FLAG_ENCRYPTED, Some(k.derive_file_key(&salt))),
            None => (0u8, None),
        };
        let mut out = BufWriter::with_capacity(64 * 1024, file);
        out.write_all(&MAGIC)?;
        out.write_all(&[flags])?;
        out.write_all(&salt)?;
        Ok(Self { out, salt, file_key, seq: 0, metrics: HashMap::new(), next_metric_id: 0 })
    }

    fn intern(&mut self, name: &str) -> io::Result<u32> {
        if let Some(&id) = self.metrics.get(name) {
            return Ok(id);
        }
        let id = self.next_metric_id;
        self.next_metric_id += 1;
        self.metrics.insert(name.to_string(), id);
        self.write_record(&Record::DefineMetric { id, name: name.to_string() })?;
        Ok(id)
    }

    fn write_record(&mut self, rec: &Record) -> io::Result<()> {
        let payload = rec.encode();
        match &self.file_key {
            Some(fk) => self.out.write_all(&encrypt_frame(fk, &self.salt, self.seq, &payload)?)?,
            None => {
                self.out.write_all(&(payload.len() as u32).to_le_bytes())?;
                self.out.write_all(&crc32(&payload).to_le_bytes())?;
                self.out.write_all(&payload)?;
            }
        }
        self.seq += 1;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn writer_loop(mut fw: FrameWriter, rx: Receiver<Cmd>, flush_interval: Duration) {
    let mut pending = 0usize;
    let mut last_flush = Instant::now();

    loop {
        let cmd = if pending == 0 {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        } else {
            let wait = flush_interval.saturating_sub(last_flush.elapsed());
            match rx.recv_timeout(wait) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => {
                    let _ = fw.flush();
                    pending = 0;
                    last_flush = Instant::now();
                    None
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };

        let Some(cmd) = cmd else { continue };
        match cmd {
            Cmd::Scalars { step, wall_ms, values } => {
                let mut ids_vals = Vec::with_capacity(values.len());
                for (name, val) in values {
                    if let Ok(id) = fw.intern(&name) {
                        ids_vals.push((id, val));
                    }
                }
                if !ids_vals.is_empty()
                    && fw.write_record(&Record::ScalarBatch { step, wall_ms, values: ids_vals }).is_ok()
                {
                    pending += 1;
                }
            }
            Cmd::MediaRef { step, wall_ms, name, mime, rel_path } => {
                if let Ok(metric_id) = fw.intern(&name) {
                    if fw.write_record(&Record::MediaRef { step, wall_ms, metric_id, mime, rel_path }).is_ok() {
                        pending += 1;
                    }
                }
            }
            Cmd::Flush(ack) => {
                let _ = fw.flush();
                pending = 0;
                last_flush = Instant::now();
                let _ = ack.send(());
            }
            Cmd::Finish(state, ack) => {
                let _ = fw.write_record(&Record::Lifecycle { wall_ms: now_ms(), state });
                let _ = fw.flush();
                let _ = ack.send(());
                return;
            }
            Cmd::Shutdown(ack) => {
                let _ = fw.flush();
                let _ = ack.send(());
                return;
            }
        }

        if pending >= FLUSH_BATCH_FRAMES || last_flush.elapsed() >= flush_interval {
            let _ = fw.flush();
            pending = 0;
            last_flush = Instant::now();
        }
    }

    let _ = fw.flush();
}

fn create_next_attempt(events_dir: &Path, shard: &str) -> io::Result<File> {
    let prefix = format!("{shard}_a");
    let mut max_attempt: u32 = 0;
    if let Ok(entries) = fs::read_dir(events_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if let Some(rest) = name.strip_prefix(&prefix).and_then(|s| s.strip_suffix(".bin")) {
                    if let Ok(n) = rest.parse::<u32>() {
                        max_attempt = max_attempt.max(n);
                    }
                }
            }
        }
    }

    for offset in 1..=128u32 {
        let attempt = max_attempt + offset;
        let path = events_dir.join(format!("{shard}_a{attempt:04}.bin"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok(f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate unique attempt file"))
}

fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
    let tmp = parent.join(format!(".{fname}.{}.{}.tmp", std::process::id(), hex_encode(&random_salt()[..4])));
    let mut f = File::create(&tmp)?;
    if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{decrypt_frame, open_blob, HEADER_LEN};

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinytrack_writer_{tag}_{}_{}",
            std::process::id(),
            hex_encode(&random_salt()[..4])
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read_all_records(path: &Path, key: Option<&MasterKey>) -> Vec<Record> {
        let raw = fs::read(path).unwrap();
        assert!(raw.len() >= HEADER_LEN && raw[..4] == MAGIC);
        let mut salt = [0u8; 24];
        salt.copy_from_slice(&raw[5..HEADER_LEN]);
        let fk = (raw[4] & FLAG_ENCRYPTED != 0).then(|| key.unwrap().derive_file_key(&salt));
        let (mut pos, mut seq, mut recs) = (HEADER_LEN, 0u64, Vec::new());
        while pos < raw.len() {
            let payload = if let Some(fk) = &fk {
                let len = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                let p = decrypt_frame(fk, &salt, seq, &raw[pos..pos + len]).unwrap();
                pos += len;
                p
            } else {
                let len = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
                let crc = u32::from_le_bytes(raw[pos + 4..pos + 8].try_into().unwrap());
                pos += 8;
                let p = &raw[pos..pos + len];
                pos += len;
                assert_eq!(crc32(p), crc);
                p.to_vec()
            };
            recs.push(Record::decode(&payload).unwrap());
            seq += 1;
        }
        recs
    }

    fn run_roundtrip(key: Option<MasterKey>, tag: &str) {
        let root = temp_root(tag);
        let w = RunWriter::open(WriterConfig {
            root_dir: root.clone(), project: "proj".into(), run_id: "exp-1".into(),
            shard: "r0000".into(), config: serde_json::json!({"lr": 1e-3}),
            tags: vec!["base".into()], key: key.clone(), flush_interval_ms: 50, write_meta: true,
        }).unwrap();
        let run_dir = root.join(w.run_dir_name());
        w.log_scalars(1, vec![("train/loss".into(), 2.5), ("train/lr".into(), 1e-3)]);
        w.log_scalars(2, vec![("train/loss".into(), 1.9)]);
        w.log_media(2, "eval/img".into(), "image/png".into(), b"PNGDATA".to_vec()).unwrap();
        w.set_summary(serde_json::json!({"best": 1.9})).unwrap();
        w.flush();
        w.finish(LifecycleState::Finished);

        let meta: RunMeta = serde_json::from_slice(&open_blob(key.as_ref(), &fs::read(run_dir.join("meta.enc")).unwrap()).unwrap()).unwrap();
        assert_eq!((meta.project.as_str(), meta.id.as_str()), ("proj", "exp-1"));
        let sum: Value = serde_json::from_slice(&open_blob(key.as_ref(), &fs::read(run_dir.join("summary.enc")).unwrap()).unwrap()).unwrap();
        assert_eq!(sum["best"], 1.9);

        let recs = read_all_records(&run_dir.join("events/r0000_a0001.bin"), key.as_ref());
        assert_eq!(recs.iter().filter(|r| matches!(r, Record::DefineMetric { .. })).count(), 3);
        assert!(matches!(recs.first(), Some(Record::Lifecycle { state: LifecycleState::Started, .. })));
        assert!(matches!(recs.last(), Some(Record::Lifecycle { state: LifecycleState::Finished, .. })));
        let media_rel = recs.iter().find_map(|r| match r { Record::MediaRef { rel_path, .. } => Some(rel_path.clone()), _ => None }).unwrap();
        assert_eq!(open_blob(key.as_ref(), &fs::read(run_dir.join("media").join(media_rel)).unwrap()).unwrap(), b"PNGDATA");

        let w2 = RunWriter::open(WriterConfig {
            root_dir: root.clone(), project: "proj".into(), run_id: "exp-1".into(),
            shard: "r0000".into(), config: Value::Null, tags: vec![],
            key: key.clone(), flush_interval_ms: 50, write_meta: true,
        }).unwrap();
        assert_eq!(w2.run_dir_name(), w.run_dir_name());
        w2.log_scalars(3, vec![("train/loss".into(), 1.5)]);
        drop(w2);
        let recs2 = read_all_records(&run_dir.join("events/r0000_a0002.bin"), key.as_ref());
        assert!(recs2.iter().any(|r| matches!(r, Record::ScalarBatch { step: 3, .. })));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn encrypted_and_plaintext_roundtrip() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RunWriter>();
        run_roundtrip(Some(MasterKey::random()), "enc");
        run_roundtrip(None, "plain");
    }

    #[test]
    fn fork_guard_noops_on_pid_mismatch() {
        let root = temp_root("fork");
        let mut w = RunWriter::open(WriterConfig {
            root_dir: root.clone(), project: "p".into(), run_id: "r".into(),
            shard: "r0000".into(), config: Value::Null, tags: vec![],
            key: None, flush_interval_ms: 50, write_meta: true,
        }).unwrap();
        let real_pid = w.pid;
        w.pid = real_pid.wrapping_add(1);
        w.log_scalars(10, vec![("a".into(), 1.0)]);
        w.set_summary(serde_json::json!({"x": 1})).unwrap();
        w.flush();
        w.finish(LifecycleState::Crashed);
        assert!(!root.join(w.run_dir_name()).join("summary.enc").exists());
        w.pid = real_pid;
        drop(w);
        let _ = fs::remove_dir_all(&root);
    }
}
