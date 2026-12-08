# CLI Reference (`tinytrack` / `tt`)

`tinytrack` and its short alias `tt` unify the web UI viewer, terminal visualizations, and key generation under a single command.

## Install

```bash
pip install .          # installs Python SDK + `tinytrack` & `tt` into PATH
# or Rust-only:
cargo install --path . # installs `tinytrack` & `tt` binaries
```

Every subcommand reads `TINYTRACK_DIR` (fallback `./runs`) and automatically decrypts runs when `TINYTRACK_KEY_FILE` or `TINYTRACK_KEY` is set. Terminal output respects `NO_COLOR` / `--no-color`.

## Subcommands

### `tt ui` (aliases: `serve`, `server`)

Launch the local web dashboard (or stream encrypted runs live from a remote cluster over SSH):

```bash
tt ui --dir ./runs --port 8080
tt ui --ssh user@cluster --dir /shared/runs --sync-secs 3
tt ui --ssh "ssh -J bastion user@cluster" --dir /shared/runs
```

See [API Reference](api.md#viewer-server-cli--http-api) for all UI server flags and HTTP endpoints.

### `tt keygen`

Generate a fresh 32-byte XChaCha20-Poly1305 hex key with `0600` permissions (defaults to `~/.tinytrack.key`):

```bash
tt keygen [--out PATH]
```

### `tt ls`

List discovered runs with project, ID, status, attempt count, metric count, summary, and last-updated age:

```bash
tt ls [--dir PATH] [--project PROJECT] [--json] [--no-color]
```

### `tt show`

Inspect a single run's metadata, config, attempts, and every logged metric with `min`, `last`, `max`, and an inline 16-character Unicode sparkline (`▁▂▃▄▅▆▇█`):

```bash
tt show <run_id_or_dir> [--dir PATH] [--json] [--no-color]
```

### `tt plot`

Render a high-resolution **Unicode Braille (`U+2800`–`U+28FF`)** multi-run line chart (2×4 sub-pixels per cell) with Y/X axes, color-coded legend, latest values, EMA smoothing, and optional live `--watch` refresh:

```bash
tt plot <metric> \
  [--dir PATH] \
  [--runs run1,run2] \
  [--ema 0.0] \
  [--width 72] \
  [--height 18] \
  [--show-preempted] \
  [--watch SECS] \
  [--no-color]
```

Examples:

```bash
tt plot train/loss --runs exp-42,exp-43 --ema 0.85 --watch 2
tt plot train/loss --runs exp-42 --show-preempted
```

### `tt diff`

Compare config keys (differing keys only by default; pass `--all` for every key) and latest metric values side by side across two or more runs:

```bash
tt diff <run1> <run2> [run3 ...] [--dir PATH] [--all] [--json] [--no-color]
```

### `tt export`

Stream a run's stitched metric series to stdout as TSV (`step\twall_ms\tvalue`) or JSONL:

```bash
tt export <run> <metric> [--dir PATH] [--format tsv|jsonl] [--show-preempted]
```
