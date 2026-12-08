use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tinytrack::crypto::{plain_run_dir, MasterKey};
use tinytrack::format::LifecycleState;
use tinytrack::reader::Store;
use tinytrack::writer::{RunWriter, WriterConfig};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tinytrack_integ_{label}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_cfg(
    root: &PathBuf,
    project: &str,
    run_id: &str,
    shard: &str,
    key: Option<MasterKey>,
    write_meta: bool,
) -> WriterConfig {
    WriterConfig {
        root_dir: root.clone(),
        project: project.to_string(),
        run_id: run_id.to_string(),
        shard: shard.to_string(),
        config: json!({ "lr": 3e-4, "batch_size": 64 }),
        tags: vec!["integration".to_string()],
        key,
        flush_interval_ms: 25,
        write_meta,
    }
}

fn verify_roundtrip(key: Option<MasterKey>, label: &str) {
    let tmp = TempDir::new(label);
    let writer = RunWriter::open(make_cfg(
        &tmp.0,
        "secret-proj",
        "exp-42",
        "r0000",
        key.clone(),
        true,
    ))
    .expect("open writer");

    let run_dir = writer.run_dir_name().to_string();
    if let Some(ref k) = key {
        assert_eq!(run_dir, k.hash_run_dir("secret-proj", "exp-42"));
        assert!(!run_dir.contains("secret-proj"));
        assert!(!run_dir.contains("exp-42"));
    } else {
        assert_eq!(run_dir, plain_run_dir("secret-proj", "exp-42"));
    }

    for step in 0..10u64 {
        writer.log_scalars(
            step,
            vec![
                ("train/loss".to_string(), 10.0 - step as f64 * 0.5),
                ("train/lr".to_string(), 3e-4),
            ],
        );
    }
    writer.flush();

    // Incremental read while run is still active
    let mut store = Store::new(tmp.0.clone(), key.clone());
    store.refresh().expect("refresh 1");
    let runs = store.list_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].project, "secret-proj");
    assert_eq!(runs[0].id, "exp-42");
    assert_eq!(runs[0].status, "running");
    assert_eq!(runs[0].attempts, 1);
    assert_eq!(runs[0].config["lr"], 3e-4);

    let s1 = store.query_series(std::slice::from_ref(&run_dir), "train/loss", 1000, 0.0, false);
    assert_eq!(s1[&run_dir].len(), 10);

    // Append more points, summary, and finish
    for step in 10..20u64 {
        writer.log_scalars(step, vec![("train/loss".to_string(), 10.0 - step as f64 * 0.5)]);
    }
    writer.set_summary(json!({ "best_loss": 0.5 })).expect("set_summary");
    writer.finish(LifecycleState::Finished);

    store.refresh().expect("refresh 2");
    let runs2 = store.list_runs();
    assert_eq!(runs2[0].status, "finished");
    assert_eq!(runs2[0].summary["best_loss"], 0.5);

    let s2 = store.query_series(std::slice::from_ref(&run_dir), "train/loss", 1000, 0.0, false);
    assert_eq!(s2[&run_dir].len(), 20);
    assert_eq!(s2[&run_dir][0].step, 0);
    assert_eq!(s2[&run_dir][19].step, 19);
    assert!((s2[&run_dir][19].value - 0.5).abs() < 1e-9);

    // Encrypted run must not be readable without the key
    if key.is_some() {
        let mut wrong_store = Store::new(tmp.0.clone(), None);
        wrong_store.refresh().expect("refresh without key");
        assert!(wrong_store.list_runs().is_empty());
    }
}

#[test]
fn encrypted_and_plaintext_roundtrips() {
    verify_roundtrip(Some(MasterKey::random()), "enc_rt");
    verify_roundtrip(None, "plain_rt");
}

fn verify_truncated_trailing_frame(key: Option<MasterKey>, label: &str) {
    let tmp = TempDir::new(label);
    let writer = RunWriter::open(make_cfg(&tmp.0, "proj", "crash", "r0000", key.clone(), true))
        .expect("open writer");
    let run_dir = writer.run_dir_name().to_string();

    for step in 0..15u64 {
        writer.log_scalars(step, vec![("train/loss".to_string(), step as f64)]);
    }
    writer.flush();
    drop(writer);

    // Simulate SIGKILL mid-write by appending a partial/corrupted trailing frame
    let event_file = tmp.0.join(&run_dir).join("events/r0000_a0001.bin");
    {
        let mut f = OpenOptions::new().append(true).open(&event_file).expect("open event file");
        // Claim a 128-byte frame but write only 11 garbage bytes
        f.write_all(&128u32.to_le_bytes()).unwrap();
        f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07])
            .unwrap();
        f.flush().unwrap();
    }

    let mut store = Store::new(tmp.0.clone(), key);
    store.refresh().expect("refresh after torn write");
    let series = store.query_series(std::slice::from_ref(&run_dir), "train/loss", 1000, 0.0, false);
    let pts = &series[&run_dir];
    assert_eq!(pts.len(), 15);
    assert_eq!(pts[0].step, 0);
    assert_eq!(pts[14].step, 14);
}

#[test]
fn truncated_and_corrupted_trailing_frame_recovery() {
    verify_truncated_trailing_frame(Some(MasterKey::random()), "trunc_enc");
    verify_truncated_trailing_frame(None, "trunc_plain");
}

#[test]
fn preemption_rewind_stitching() {
    let tmp = TempDir::new("preempt");
    let key = Some(MasterKey::random());

    // Attempt 1: reaches step 100, then preempted
    let w1 = RunWriter::open(make_cfg(&tmp.0, "llm", "run-7b", "r0000", key.clone(), true))
        .expect("open attempt 1");
    let run_dir = w1.run_dir_name().to_string();
    for step in 0..=100u64 {
        w1.log_scalars(step, vec![("train/loss".to_string(), 1000.0 + step as f64)]);
    }
    w1.finish(LifecycleState::Preempted);

    // Attempt 2: resumes from checkpoint at step 80 and runs to step 150
    let w2 = RunWriter::open(make_cfg(&tmp.0, "llm", "run-7b", "r0000", key.clone(), true))
        .expect("open attempt 2");
    assert_eq!(w2.run_dir_name(), run_dir);
    for step in 80..=150u64 {
        w2.log_scalars(step, vec![("train/loss".to_string(), 2000.0 + step as f64)]);
    }
    w2.finish(LifecycleState::Finished);

    let mut store = Store::new(tmp.0.clone(), key);
    store.refresh().expect("refresh");
    let runs = store.list_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].attempts, 2);
    assert_eq!(runs[0].status, "finished");

    // Clean curve (show_preempted = false): 0..=79 from attempt 1, 80..=150 from attempt 2
    let clean = store.query_series(std::slice::from_ref(&run_dir), "train/loss", 1000, 0.0, false);
    let pts = &clean[&run_dir];
    assert_eq!(pts.len(), 151);
    for (i, p) in pts.iter().enumerate() {
        assert_eq!(p.step, i as u64);
        let expected = if i < 80 { 1000.0 + i as f64 } else { 2000.0 + i as f64 };
        assert!((p.value - expected).abs() < 1e-9);
    }

    // Full tail (show_preempted = true): all 101 points from attempt 1 + 71 from attempt 2
    let full = store.query_series(std::slice::from_ref(&run_dir), "train/loss", 1000, 0.0, true);
    assert_eq!(full[&run_dir].len(), 101 + 71);
}

#[test]
fn multi_shard_distributed_logging() {
    let tmp = TempDir::new("shards");
    let key = Some(MasterKey::random());

    let w_r0 = RunWriter::open(make_cfg(&tmp.0, "rl", "ppo-1", "r0000", key.clone(), true)).unwrap();
    let w_r1 = RunWriter::open(make_cfg(&tmp.0, "rl", "ppo-1", "r0001", key.clone(), false)).unwrap();
    let w_act = RunWriter::open(make_cfg(&tmp.0, "rl", "ppo-1", "w_actor0", key.clone(), false)).unwrap();
    let run_dir = w_r0.run_dir_name().to_string();
    assert_eq!(w_r1.run_dir_name(), run_dir);
    assert_eq!(w_act.run_dir_name(), run_dir);

    w_r0.log_scalars(1, vec![("train/loss".to_string(), 2.0)]);
    w_r0.log_scalars(3, vec![("train/loss".to_string(), 1.5)]);
    w_r1.log_scalars(2, vec![("train/loss".to_string(), 1.8)]);
    w_act.log_scalars(1, vec![("env/reward".to_string(), 10.0)]);
    w_act.log_scalars(2, vec![("env/reward".to_string(), 12.5)]);

    w_r0.finish(LifecycleState::Finished);
    w_r1.finish(LifecycleState::Finished);
    w_act.finish(LifecycleState::Finished);

    let mut store = Store::new(tmp.0.clone(), key);
    store.refresh().unwrap();
    let runs = store.list_runs();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].metrics.contains(&"train/loss".to_string()));
    assert!(runs[0].metrics.contains(&"env/reward".to_string()));

    let loss = store.query_series(std::slice::from_ref(&run_dir), "train/loss", 1000, 0.0, false);
    let loss_steps: Vec<u64> = loss[&run_dir].iter().map(|p| p.step).collect();
    assert_eq!(loss_steps, vec![1, 2, 3]);

    let rew = store.query_series(std::slice::from_ref(&run_dir), "env/reward", 1000, 0.0, false);
    assert_eq!(rew[&run_dir].len(), 2);
}

#[test]
fn media_encryption_and_path_traversal_rejection() {
    let tmp = TempDir::new("media");
    let key = Some(MasterKey::random());
    let payload = b"\x89PNG\r\n\x1a\nSECRET_IMAGE_BYTES_1234567890".to_vec();

    let writer = RunWriter::open(make_cfg(&tmp.0, "vis", "img-1", "r0000", key.clone(), true))
        .expect("open writer");
    let run_dir = writer.run_dir_name().to_string();
    writer
        .log_media(42, "eval/sample".to_string(), "image/png".to_string(), payload.clone())
        .expect("log_media");
    writer.finish(LifecycleState::Finished);

    let mut store = Store::new(tmp.0.clone(), key);
    store.refresh().unwrap();
    let runs = store.list_runs();
    assert_eq!(runs[0].media.len(), 1);
    let item = &runs[0].media[0];
    assert_eq!(item.step, 42);
    assert_eq!(item.metric, "eval/sample");
    assert_eq!(item.mime, "image/png");

    // Verify raw file on disk is encrypted (does not contain plaintext marker)
    let raw_disk = fs::read(tmp.0.join(&run_dir).join("media").join(&item.rel_path)).unwrap();
    assert!(!raw_disk.windows(12).any(|w| w == b"SECRET_IMAGE"));

    // Decrypted read succeeds via both bare rel_path and media/<rel_path>
    let decoded = store.read_media(&run_dir, &item.rel_path).expect("read_media");
    assert_eq!(decoded, payload);
    let decoded_prefixed = store
        .read_media(&run_dir, &format!("media/{}", item.rel_path))
        .expect("read_media prefixed");
    assert_eq!(decoded_prefixed, payload);

    // Path traversal attempts must be rejected with PermissionDenied
    for bad_rel in [
        "../meta.enc",
        "../../etc/passwd",
        "/etc/passwd",
        "..\\meta.enc",
        "sub/../../meta.enc",
        "",
        "bad\0name.enc",
    ] {
        let err = store.read_media(&run_dir, bad_rel).expect_err(bad_rel);
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "rel={bad_rel}");
    }
    for bad_run in ["../other", "a/b", "", "/tmp"] {
        let err = store.read_media(bad_run, &item.rel_path).expect_err(bad_run);
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "run={bad_run}");
    }
}

#[test]
fn lttb_downsampling_and_ema_smoothing() {
    let tmp = TempDir::new("lttb_ema");
    let writer = RunWriter::open(make_cfg(&tmp.0, "math", "smooth", "r0000", None, true)).unwrap();
    let run_dir = writer.run_dir_name().to_string();

    for step in 0..2000u64 {
        let val = if step % 2 == 0 { 10.0 } else { 0.0 };
        writer.log_scalars(step, vec![("train/osc".to_string(), val)]);
    }
    writer.finish(LifecycleState::Finished);

    let mut store = Store::new(tmp.0.clone(), None);
    store.refresh().unwrap();

    // LTTB downsampling to 100 points preserves endpoints and exact count
    let ds = store.query_series(std::slice::from_ref(&run_dir), "train/osc", 100, 0.0, false);
    let pts = &ds[&run_dir];
    assert_eq!(pts.len(), 100);
    assert_eq!(pts.first().unwrap().step, 0);
    assert_eq!(pts.last().unwrap().step, 1999);

    // EMA smoothing dampens alternating 10 / 0 oscillation toward ~5.0
    let sm = store.query_series(std::slice::from_ref(&run_dir), "train/osc", 5000, 0.9, false);
    let sm_pts = &sm[&run_dir];
    assert_eq!(sm_pts.len(), 2000);
    let tail_val = sm_pts.last().unwrap().value;
    assert!((tail_val - 5.0).abs() < 1.0, "expected EMA near 5.0, got {tail_val}");
}
