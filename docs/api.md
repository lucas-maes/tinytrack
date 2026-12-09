# API Reference

## Python API

`tinytrack.init(...)` works with or without a `with` block — runs automatically flush and finish on process exit via `atexit` (or explicitly via `run.finish()`):

```python
import tinytrack

run = tinytrack.init(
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
)
run.log({"train/loss": 2.41, "train/lr": 3e-4}, step=1)
run.log_image("eval/sample", png_bytes, step=100, mime="image/png")
run.summary({"best_val_loss": 1.82})
```

Context manager usage (`with tinytrack.init(...) as run:`) is also supported and automatically records `"preempted"` on `KeyboardInterrupt` or `"crashed"` on unhandled exceptions. Top-level helpers (`tinytrack.log(...)`, `tinytrack.summary(...)`, `tinytrack.flush()`, `tinytrack.finish()`) forward to the active run.

### Methods

- `run.log(metrics: dict[str, Any], step: int | None = None)` — Non-blocking enqueue (auto-increments `step` if omitted). Recursively flattens nested dicts (`{"actor": {"kl": 0.02}}` → `"actor/kl"`) and automatically calls `.item()` on 0-D PyTorch/NumPy scalars.
- `run.log_image(name: str, data: bytes, step: int, mime: str = "image/png")` — Writes an immutable blob into `media/` and logs a `MediaRef`.
- `run.log_video(name: str, data_or_path: bytes | str | Path, step: int, mime: str | None = None)` — Logs raw bytes or a file path (auto-infers `video/mp4`, `image/gif`, `video/webm`) into `media/`.
- `run.log_text(name: str, text: str, step: int)` — Writes UTF-8 text (`mime="text/plain"`) into `media/` (great for prompts/completions).
- `run.summary(metrics: dict[str, Any])` — Atomically updates `summary.enc`.
- `run.flush()` — Flushes buffered records to disk.
- `run.finish(state: str = "finished")` — Flushes and writes a `Lifecycle` record (`"finished"`, `"preempted"`, `"crashed"`). Automatically invoked on context exit and `atexit`.

### Python Read / Query API (Agent & Script Friendly)

```python
import tinytrack

store = tinytrack.open("./runs")  # Optional key_file=...; falls back to TINYTRACK_KEY_FILE / TINYTRACK_KEY
store.refresh()

runs = store.runs()                                    # list[dict] of run metadata, config, summary, metrics
series = store.series("train/loss", ema=0.6)           # dict[run_dir, list[{step, wall_ms, value}]]
store.export_tsv("train/loss", "out.tsv", ema=0.6)     # write tab-separated values directly to disk
```

- `tinytrack.open(dir=None, key_file=None) -> Store` — Opens a local (plaintext or encrypted) runs directory.
- `store.refresh()` — Incrementally tails new records from disk.
- `store.runs() -> list[dict]` — Returns all discovered runs (`run_dir`, `project`, `id`, `config`, `tags`, `summary`, `metrics`, `status`, `attempts`, `updated_ms`).
- `store.series(metric, runs=None, ema=0.0, max_points=1000, show_preempted=False) -> dict` — Returns stitched, downsampled (LTTB), and optionally EMA-smoothed series per run.
- `store.export_tsv(metric, path, runs=None, ema=0.0)` — Exports stitched series as TSV (`run\tstep\twall_ms\tvalue`).

## Environment Variables

| Variable | Description |
| --- | --- |
| `TINYTRACK_DIR` | Default root directory for runs (fallback: `./runs`). |
| `TINYTRACK_KEY_FILE` | Path to a file containing a 32-byte hex or raw key (`chmod 600`). |
| `TINYTRACK_KEY` | 64-char hex string key (32 bytes). |
| `RANK`, `LOCAL_RANK`, `WORLD_SIZE` | Standard PyTorch / `torchrun` / DeepSpeed distributed vars. |
| `SLURM_PROCID`, `SLURM_LOCALID`, `SLURM_NTASKS` | Optional SLURM fallbacks. |
| `OMPI_COMM_WORLD_RANK`, `OMPI_COMM_WORLD_LOCAL_RANK`, `OMPI_COMM_WORLD_SIZE` | Optional OpenMPI fallbacks. |

## Agent & Script CLI

For shell scripts and AI agents, `tinytrack` exposes machine-readable JSON query and standalone SVG/PNG export commands (no HTTP server required):

```bash
# Query stitched, downsampled, EMA-smoothed series as JSON
tt query train/loss --runs exp-42,exp-43 --ema 0.6 --points 500 --dir ./runs

# Render a standalone themed SVG or PNG plot to disk
tt export-plot train/loss --out ./plots/loss.png --ema 0.6 --title "Training Loss" --theme midnight --dir ./runs

# Stream raw TSV or JSONL for a single run
tt export exp-42 train/loss --format tsv --dir ./runs
```

See [Terminal TUI & CLI](cli.md) for the full interactive `tt` harness and all CLI subcommands.
