# Terminal CLI

`tinytrack` ships with a fast, zero-extra-crate terminal viewer (`src/bin/cli.rs`) for inspecting runs over SSH, inside `tmux`, or in CI — no browser required.

It reads `TINYTRACK_DIR` (fallback `./runs`) and automatically decrypts runs when `TINYTRACK_KEY_FILE` or `TINYTRACK_KEY` is set. Colors follow the editorial palette and respect `NO_COLOR` / `--no-color`.

## Build / Run

```bash
cargo run --release --bin tinytrack -- ls --dir ./runs
```

## Subcommands

### `tinytrack ls`

List discovered runs with project, ID, status, attempt count, metric count, summary, and last-updated age.

```bash
tinytrack ls [--dir PATH] [--project PROJECT] [--json] [--no-color]
```

### `tinytrack show`

Inspect a single run's metadata, config, attempts, and every logged metric with `min`, `last`, `max`, and an inline 16-character Unicode sparkline (`▁▂▃▄▅▆▇█`).

```bash
tinytrack show <run_id_or_dir> [--dir PATH] [--json] [--no-color]
```

### `tinytrack plot`

Render a high-resolution **Unicode Braille (`U+2800`–`U+28FF`)** multi-run line chart (2×4 sub-pixels per character cell) with Y/X axes, color-coded legend, latest values, EMA smoothing, and optional live `--watch` refresh.

```bash
tinytrack plot <metric> \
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
# Watch live training loss across two runs with EMA smoothing
tinytrack plot train/loss --runs exp-42,exp-43 --ema 0.85 --watch 2

# Inspect discarded preemption tails
tinytrack plot train/loss --runs exp-42 --show-preempted
```

### `tinytrack diff`

Compare config keys (differing keys only by default; pass `--all` for every key) and latest metric values side by side across two or more runs.

```bash
tinytrack diff <run1> <run2> [run3 ...] [--dir PATH] [--all] [--json] [--no-color]
```

### `tinytrack export`

Stream a run's stitched metric series to stdout as TSV (`step\twall_ms\tvalue`) or JSONL for downstream notebooks and scripts.

```bash
tinytrack export <run> <metric> [--dir PATH] [--format tsv|jsonl] [--show-preempted]
```
