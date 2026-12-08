# API Reference

## Python API

```python
import tinytrack

with tinytrack.init(
    dir="./runs",                   # Defaults to TINYTRACK_DIR or "./runs"
    project="default",
    id=None,                        # Explicit ID enables deterministic preemption resume
    config={"lr": 3e-4, "bs": 64},
    tags=["baseline"],
    mode="rank0",                   # "rank0" | "per_node" | "all_ranks"
    enabled=None,                   # Optional explicit bool override (e.g., last PP stage)
    worker_id=None,                 # Optional custom shard name (e.g., "actor-3")
    key_file=None,                  # Defaults to TINYTRACK_KEY_FILE / TINYTRACK_KEY
    encrypt=None,                   # None = auto (encrypt if key available), True/False to force
    flush_secs=2.0,
) as run:
    run.log({"train/loss": 2.41, "train/lr": 3e-4}, step=1)
    run.log_image("eval/sample", png_bytes, step=100, mime="image/png")
    run.summary({"best_val_loss": 1.82})
```

### Methods

- `run.log(metrics: dict[str, float | int | Tensor], step: int)` — Non-blocking enqueue. Automatically calls `.item()` on 0-D PyTorch/NumPy scalars.
- `run.log_image(name: str, data: bytes, step: int, mime: str = "image/png")` — Writes an immutable blob into `media/` and logs a `MediaRef`.
- `run.summary(metrics: dict[str, Any])` — Atomically updates `summary.enc`.
- `run.flush()` — Flushes buffered records to disk.
- `run.finish(state: str = "finished")` — Flushes and writes a `Lifecycle` record (`"finished"`, `"preempted"`, `"crashed"`). Automatically invoked on context exit and `atexit`.

## Environment Variables

| Variable | Description |
| --- | --- |
| `TINYTRACK_DIR` | Default root directory for runs (fallback: `./runs`). |
| `TINYTRACK_KEY_FILE` | Path to a file containing a 32-byte hex or raw key (`chmod 600`). |
| `TINYTRACK_KEY` | 64-char hex string key (32 bytes). |
| `RANK`, `LOCAL_RANK`, `WORLD_SIZE` | Standard PyTorch / `torchrun` / DeepSpeed distributed vars. |
| `SLURM_PROCID`, `SLURM_LOCALID`, `SLURM_NTASKS` | Optional SLURM fallbacks. |
| `OMPI_COMM_WORLD_RANK`, `OMPI_COMM_WORLD_LOCAL_RANK`, `OMPI_COMM_WORLD_SIZE` | Optional OpenMPI fallbacks. |

## Viewer Server CLI & HTTP API

```bash
# Local directory
cargo run --release --bin tinytrack-server -- --dir ./runs --port 8080

# Live remote SSH viewing (syncs ciphertext via rsync over ControlMaster; keys stay local)
cargo run --release --bin tinytrack-server -- --ssh user@cluster --dir /shared/runs --sync-secs 3
cargo run --release --bin tinytrack-server -- --ssh "ssh -J bastion user@cluster" --dir /shared/runs

# Optional: --dev-ui ui/index.html to reload UI without recompiling
```

CLI flags:
- `--dir <path>` — Local runs directory or remote path when `--ssh` is set (default: `TINYTRACK_DIR` or `./runs`).
- `--host <addr>` / `--port <u16>` — Bind address and port (default: `127.0.0.1:8080`).
- `--ssh <spec>` — Optional remote SSH spec (`user@host:/remote/path`, `user@host` with `--dir`, or a full ssh command such as `"ssh -J bastion -i ~/.ssh/id user@host"`). Nothing needs to be installed on the remote cluster; encrypted files are incrementally synced to a local cache and decrypted strictly on your local machine.
- `--sync-secs <u64>` — Background SSH sync interval in seconds (default: `3`).
- `--dev-ui <path>` — Serve an HTML file from disk on every request instead of the embedded UI.

### Endpoints

- `GET /` — Serves the embedded `ui/index.html`.
- `GET /api/runs` — Returns all discovered runs (`run_dir`, `project`, `id`, `config`, `tags`, `summary`, `metrics`, `status`, `attempts`, `updated_ms`).
- `GET /api/series?runs=dir1,dir2&metric=train/loss&points=1000&ema=0.0&show_preempted=0` — Returns downsampled (LTTB) and optionally EMA-smoothed `{step, wall_ms, value}` arrays per run.
- `GET /api/media/<run_dir>/<filename>` — Decrypts and streams a media blob.
- `GET /api/source` — Returns the active data source and SSH sync status (`mode`, `ssh`, `dir`, `cache_dir`, `sync_secs`, `syncing`, `last_sync_ms`, `last_error`).
- `POST /api/source` — Live-switches the viewer's data source from the browser UI. Accepts JSON `{ "ssh": "", "dir": "/path/to/runs", "sync_secs": 3 }` (empty `ssh` switches to local mode; non-empty `ssh` starts background rsync) and returns the updated source object.
