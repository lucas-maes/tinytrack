---
name: tinytrack
description: Inspect ML runs and generate interactive terminal plots using tinytrack (`tt`). Use when the user asks to plot training curves, compare runs, filter experiments, or visualize CSV/TSV/JSONL data in the terminal.
---

# tinytrack (`tt`)

`tt` is a fast, encrypted, terminal-first experiment tracker and plotter. When helping a user analyze ML runs or tabular results, follow this 3-step workflow.

## 1. Inspect Runs & Metrics First (JSON)

Always query runs and available metric names programmatically before choosing what to plot:

```bash
tt ls --dir ./runs --json
tt show <run_id> --dir ./runs --json
tt query <metric> --dir ./runs --ema 0.6 --points 500
```

## 2. Hand the User a 1-Line Interactive `tt` Command

Build a declarative deep-link command that opens directly to the exact filtered, smoothed, and zoomed view:

- **Training runs** (local, SSH, W&B, SwanLab, or TensorBoard):
  ```bash
  tt --dir ./runs \
    --filter "lr=3e-4" \
    --ema 0.85 \
    --plot "train/loss" \
    --plot "eval/reward:train/tokens" \
    --xrange 1000:50000 \
    --yrange 0:2.5 \
    --zoom 0
  ```
  Swap `--dir ./runs` for `--ssh user@cluster:/path`, `--wandb entity/project`, `--swanlab user/project`, or `--tensorboard ./tb_logs`. Optional `--theme <name>` and `--palette <name>` apply for that session only.

- **Ad-hoc CSV / TSV / JSONL files or piped script output**:
  ```bash
  tt view results.csv --x step --y reward,kl --group model --ema 0.8
  python eval.py --jsonl | tt view - --x tokens --y acc --zoom 0
  ```

## 3. Export a Figure or Table When You Need to Inspect / Attach It

```bash
tt export-plot train/loss --out plot.png --ema 0.85 --dir ./runs
tt export <run_id> train/loss --format tsv --dir ./runs
```

Use `tt export-plot` (`.png` or `.svg`) whenever you want to visually verify a curve yourself or embed a static figure in a PR/report.
