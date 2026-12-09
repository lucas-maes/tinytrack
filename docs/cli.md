# Terminal TUI & CLI (`tinytrack` / `tt`)

`tinytrack` and its short alias `tt` unify the **interactive terminal harness**, the web UI viewer, scriptable CLI commands, and key generation under a single zero-extra-crate binary.

## Install

```bash
pip install .          # installs Python SDK + `tinytrack` & `tt` into PATH
# or Rust-only:
cargo install --path . # installs `tinytrack` & `tt` binaries
```

Every mode reads `TINYTRACK_DIR` (fallback `./runs`) and automatically decrypts runs when `TINYTRACK_KEY_FILE` or `TINYTRACK_KEY` is set. Terminal output respects `NO_COLOR` / `--no-color`.

---

## Interactive Terminal Harness (`tt`)

Run `tt` (or `tt tui`) with no subcommand to open the interactive full-screen terminal harness:

```bash
tt                                                      # local ./runs
tt --dir ./runs
tt --ssh user@cluster --dir /shared/runs --sync-secs 3  # live remote SSH sync
```

### Navigation

- `↑` / `↓` or `j` / `k` — Navigate runs or metrics
- `Space` — Toggle run selection for multi-run comparison / plots
- `Enter` — Focus run (config, summary, and inline sparklines) or open a metric's Braille plot
- `p` / `d` — Jump to Braille Plot or Config Diff view
- `Esc` — Return to previous view or cancel command prompt
- `/` — Focus the bottom slash-command prompt (`Tab` autocompletes commands, runs, and metrics)

### Slash Commands

| Command | Description |
| --- | --- |
| `/ls` (or `/runs`) | Switch to the navigable Runs list |
| `/show <run>` | Inspect a single run's config, summary, and metric sparklines |
| `/plot <metric>` | Open high-res 2×4 Unicode Braille multi-run chart (autocompletes metrics) |
| `/diff` | Side-by-side config & latest metric diff for selected runs |
| `/ema <0.0..0.99>` | Adjust EMA smoothing factor live (hotkey: `e`) |
| `/xaxis <step\|time\|metric>` | Switch X-axis on the focused plot (supports metric-vs-metric joined by step; hotkey: `x`) |
| `/yaxis <metric>` | Switch Y-axis metric on the focused plot (hotkey: `y`) |
| `/rename <title>` | Visually rename the focused plot pane (hotkey: `n`) |
| `/preempted` | Toggle discarded preemption tails |
| `/ssh <spec>` | Switch to live remote SSH sync (keys stay local) |
| `/wandb <entity/project[/run] \| url>` | Pull W&B runs into the active directory and refresh live |
| `/swanlab <user/project[/exp] \| url>` | Pull SwanLab runs into the active directory and refresh live |
| `/theme [name]` | List or switch themes live (`Tab` autocompletes theme names) |
| `/config` | View persisted options and custom themes directory |
| `/set <key> <val>` | Persist `theme`, `ema`, `sync_secs`, or `show_preempted` |
| `/dir <path>` | Switch local runs directory |
| `/export <tsv\|png\|svg\|jsonl> [path]` | Export focused plot to a file (supports `~/` expansion and auto-creates parent directories; hotkeys: `t` TSV, `g` PNG/SVG) |
| `/ui [port]` | Launch the local web dashboard on a background thread |
| `/refresh` | Trigger an immediate refresh / SSH sync |
| `/help` | Toggle keybindings and slash-command help overlay |
| `/quit` (or `/exit`) | Exit cleanly (always restores terminal state) |

---

## Scriptable Subcommands

All non-interactive subcommands work cleanly in pipes, scripts, and CI:

- **`tt ui`** (aliases `serve`, `server`) — Launch the web dashboard (`--dir`, `--port`, `--ssh`, `--sync-secs`, `--dev-ui`). See [API Reference](api.md#viewer-server-cli--http-api).
- **`tt keygen [--out PATH]`** — Generate a 32-byte XChaCha20-Poly1305 hex key with `0600` permissions (defaults to `~/.tinytrack.key`).
- **`tt ls [--dir PATH] [--project P] [--json]`** — List runs with status, attempts, metrics, summary, and updated age.
- **`tt show <run> [--dir PATH] [--json]`** — Show run metadata, config, attempts, and metrics with `min`/`last`/`max` + 16-char Unicode sparklines.
- **`tt plot <metric> [--runs r1,r2] [--ema 0.0] [--width 72] [--height 18] [--show-preempted] [--watch SECS]`** — Render a Unicode Braille multi-run plot (with optional live `--watch`).
- **`tt diff <run1> <run2> ... [--all] [--json]`** — Side-by-side config diff and latest metric values.
- **`tt export <run> <metric> [--format tsv|jsonl] [--show-preempted]`** — Stream stitched metric series to stdout.
- **`tt query <metric> [--runs r1,r2] [--ema 0.0] [--points 500] [--show-preempted] [--dir PATH]`** — Agent-friendly JSON query outputting `{ "metric": ..., "runs": { "<id>": [{ "step", "wall_ms", "value" }] } }` to stdout.
- **`tt export-plot <metric> --out <path.svg|path.png> [--runs r1,r2] [--ema 0.0] [--title "..."] [--theme midnight] [--show-preempted] [--dir PATH]`** — Render a standalone themed SVG or PNG plot to disk (auto-creates parent dirs) and print JSON `{ "path": ..., "runs": ... }`.
- **`tt pull <wandb|swanlab> <entity/project[/run_id] | url | local_wandb_dir> [--dir PATH]`** (aliases: `tt convert`, `tt import`) — Pull and convert remote W&B/SwanLab runs (or a local W&B run directory containing `files/wandb-history.jsonl`) into local `tinytrack` storage (also accepts `--entity`, `--project`, `--run`). Uses `WANDB_API_KEY` (fallback `~/.netrc`) or `SWANLAB_API_KEY` (fallback `~/.swanlab/.netrc`); credentials are passed via stdin and never exposed in CLI arguments.
