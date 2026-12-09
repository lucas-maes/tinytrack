# Terminal TUI & CLI (`tinytrack` / `tt`)

`tinytrack` and its short alias `tt` unify the **interactive terminal harness**, scriptable CLI commands, agent query/export tools, and key generation under a single binary.

## Install

```bash
curl -fsSL https://lucasmaes.me/tinytrack/install.sh | sh
# or with Python bindings:
pip install git+https://github.com/lucas-maes/tinytrack
# or Rust-only:
cargo install --git https://github.com/lucas-maes/tinytrack
```

Every mode reads `TINYTRACK_DIR` (fallback `./runs`) and automatically decrypts runs when `TINYTRACK_KEY_FILE` or `TINYTRACK_KEY` is set. Terminal output respects `NO_COLOR` / `--no-color`.

---

## Interactive Terminal Harness (`tt`)

Run `tt` (or `tt tui`) with no subcommand to open the interactive full-screen terminal harness, or pass declarative deep-link flags to jump straight into a filtered, smoothed, zoomed view:

```bash
tt                                                      # Home screen
tt --dir ./runs
tt --ssh user@cluster --dir /shared/runs --sync-secs 3  # live remote SSH sync

# Declarative deep-link launch (great for scripts & coding agents):
tt --dir ./runs \
  --filter "lr=3e-4" \
  --ema 0.85 \
  --plot "train/loss" \
  --plot "eval/reward:train/tokens" \
  --xrange 1000:50000 --yrange 0:2.5 \
  --zoom 0 --theme midnight --palette viridis
```

Also works with `--wandb <entity/project>`, `--swanlab <user/project>`, or `--tensorboard <logdir>` as the source.

### Navigation

- `↑` / `↓` or `j` / `k` — Navigate runs, metrics, or plot grid (mouse wheel & `PgUp`/`PgDn` scroll lists)
- `←` / `→` or `h` / `l` — Move smoothly between `Home` ↔ `Runs Sidebar` ↔ `Plot Grid` ↔ `Runs & Config Table` (`→` past the rightmost plot opens the full table; `←` from Runs returns to Home Recent Projects)
- `Space` / `Enter` — Toggle a run's selection for multi-run comparison / plots (`a` selects all, `c` clears all, or click `[a] all` `[c] none`)
- `Enter` (on a plot card) — Zoom the focused plot card to fullscreen (with clickable action pills `[e] EMA` `[x] X-axis` `[y] Y-axis` `[n] Rename` `[t] TSV` `[g] PNG` `[c] Copy` `[Esc] Back`)
- `f` — Focus the inline live run search bar (`search... (f)`) in the Runs sidebar
- `z` / `Z` — Fold/unfold the focused plot's metric subsection (`Z` folds/unfolds all sections; section headers show `[z] fold` / `[z] unfold` and are clickable)
- `m` — Toggle mouse capture off/on so you can drag-select and copy any text natively (or hold `Shift`/`Option` while dragging)
- `p` / `d` — Jump to Plot or toggle Diff-only columns in Config Table / Diff view
- `Esc` — Return to previous view or cancel command prompt
- `/` — Focus the bottom slash-command prompt with **inline ghost-text autocomplete** (`Tab` or `→` accepts, live theme preview as you browse `/theme`)

### Slash Commands

| Command | Description |
| --- | --- |
| `/ls` (or `/runs`) | Switch to the navigable Runs list |
| `/filter <expr>` | Multi-select runs by `all`, `none`, `tag:...`, `project:...`, `status:...`, config comparisons (`lr=3e-4`, `batch_size>=512`), glob/regex, `+expr`/`-expr` deltas, or `reset` (`/unfilter`) to clear |
| `/table` | Open the expandable full-width Runs, Config & Stats table (also via `→` past the Plot Grid; `[Enter] Inspect` opens full Run Detail, `[Space] Toggle`, `d` toggles diff-only columns, `/filter` works in-place) |
| `/show <run>` | Inspect a single run's config, summary, and metric sparklines |
| `/plot <metric>` | Open high-res multi-run chart (autocompletes metrics) |
| `/render <auto\|kitty\|braille\|halfblock>` | Choose plot renderer (smooth 2px anti-aliased Kitty Graphics auto-enabled on Ghostty/Kitty/WezTerm; Braille fallback) |
| `/diff` | Side-by-side config & latest metric diff for selected runs |
| `/ema <0.0..0.99>` | Adjust EMA smoothing factor live (hotkey: `e`) |
| `/xaxis <step\|time\|metric>` | Switch X-axis on the focused plot (supports metric-vs-metric joined by step; hotkey: `x`) |
| `/yaxis <metric>` | Switch Y-axis metric on the focused plot (hotkey: `y`) |
| `/xrange <min> <max\|auto>` | Slice X-axis bounds (alias `/xlim`; pass `auto` or `reset` to clear) |
| `/yrange <min> <max\|auto>` | Slice Y-axis bounds (alias `/ylim`; pass `auto` or `reset` to clear) |
| `/mouse [on\|off]` | Toggle terminal mouse capture for native drag-select & copy (hotkey: `m`, or `Shift`+drag) |
| `/rename <title>` | Visually rename the focused plot pane (hotkey: `n`) |
| `/preempted` | Toggle discarded preemption tails |
| `/ssh <spec>` | Switch to live remote SSH sync (interactive `ControlMaster` with `ControlPersist=12h` supports password & Duo 2FA push clusters such as Mila; `/ssh host` defaults to remote `.`; keys stay local) |
| `/rate <secs\|off>` | Adjust live sync/refresh interval (alias `/sync`; e.g. `10`, `30s`, `2m`, or `off` for manual-only) |
| `/fold [section\|all]` | Fold a metric subsection (or `all`) in the Plot Grid (hotkey: `z` / `Z`) |
| `/unfold [section\|all]` | Unfold a metric subsection (or `all`) in the Plot Grid |
| `/tensorboard <logdir\|file>` | Convert TensorBoard `.tfevents` file or logdir tree into the active directory (alias `/tb`) |
| `/wandb <entity/project[/run] \| url>` | Pull W&B runs into the active directory and refresh live |
| `/swanlab <user/project[/exp] \| url>` | Pull SwanLab runs into the active directory and refresh live |
| `/theme [name]` | List or switch themes live with real-time preview (`Tab`/`→` autocompletes) |
| `/config` | View persisted options and custom themes directory |
| `/set <key> <val>` | Persist `theme`, `ema`, `sync_secs`, or `show_preempted` |
| `/dir <path>` | Switch local runs directory |
| `/export <tsv\|png\|svg\|jsonl> [path]` | Export focused plot to a file (supports `~/` expansion and auto-creates parent directories; hotkeys: `t` TSV, `g` PNG/SVG) |
| `/copy` | Copy the focused plot as a crisp PNG directly to the system clipboard (hotkey: `c`) |
| `/dup` | Duplicate the focused plot card in the Plot Grid (for comparing two X-axes or EMA settings side by side) |
| `/delete` | Remove the focused custom/duplicated plot card (with red-border confirmation) |
| `/error` | Open full untruncated SSH / sync error details modal (also via clickable `[sync error]` chip) |
| `/refresh` | Trigger an immediate refresh / SSH sync |
| `/update` | Self-update `tinytrack` / `tt` to the latest stable GitHub release (`--main` for `main`) |
| `/help` | Toggle keybindings and slash-command help overlay |
| `/quit` (or `/exit`) | Exit cleanly (always restores terminal state) |

---

## Scriptable Subcommands (1:1 Parity with TUI)

All non-interactive subcommands work cleanly in pipes, scripts, and CI:

- **`tt keygen [--out PATH]`** — Generate a 32-byte XChaCha20-Poly1305 hex key with `0600` permissions (defaults to `~/.tinytrack.key`).
- **`tt ls` / `tt runs [--dir PATH] [--project P] [--json]`** — List runs with status, attempts, metrics, summary, and updated age.
- **`tt show <run> [--dir PATH] [--json]`** — Show run metadata, config, attempts, and metrics with `min`/`last`/`max` + 16-char Unicode sparklines.
- **`tt plot <metric> [--runs r1,r2] [--ema 0.0] [--width 72] [--height 18] [--show-preempted] [--watch SECS]`** — Render a Unicode Braille multi-run plot (with optional live `--watch`).
- **`tt diff <run1> <run2> ... [--all] [--json]`** — Side-by-side config diff and latest metric values.
- **`tt export <run> <metric> [--format tsv|jsonl] [--show-preempted]`** — Stream stitched metric series to stdout.
- **`tt query <metric> [--runs r1,r2] [--ema 0.0] [--points 500] [--show-preempted] [--dir PATH]`** — Agent-friendly JSON query outputting `{ "metric": ..., "runs": { "<id>": [{ "step", "wall_ms", "value" }] } }` to stdout.
- **`tt export-plot <metric> --out <path.svg|path.png> [--runs r1,r2] [--ema 0.0] [--title "..."] [--theme midnight] [--show-preempted] [--dir PATH]`** — Render a standalone themed SVG or PNG plot to disk (auto-creates parent dirs) and print JSON `{ "path": ..., "runs": ... }`.
- **`tt pull` / `tt convert` / `tt import` `<wandb|tensorboard|swanlab> <spec|url|path> [--dir PATH]`** — Pull and convert remote W&B/SwanLab runs, local W&B run directories, or TensorBoard `.tfevents` files/logdirs into local `tinytrack` storage. Shorthand aliases `tt wandb <spec>`, `tt tensorboard <path>` (`tt tb <path>`), and `tt swanlab <spec>` also work directly.
- **`tt rate <secs|off>`** — Persist auto-sync interval (`10`, `30s`, `2m`, `1h`, or `off` for manual-only).
- **`tt ssh <spec>` / `tt dir <path>`** — Launch the interactive TUI directly on a remote SSH cluster or local runs directory.
- **`tt theme [name]` / `tt config` / `tt set <key> <val>`** — Inspect or persist themes and user options from the shell.
- **`tt view <file.csv|tsv|jsonl|-> [--x COL] [--y C1,C2] [--group COL] [--ema ...] [--xrange min:max] [--yrange min:max] [--zoom [idx]] [--theme ...] [--palette ...]`** — Instantly visualize any CSV, TSV, JSONL file, or piped stdin (`-`) in the interactive `tt` terminal plotter (e.g. `python eval.py --jsonl | tt view - --x tokens --y acc`).
- **`tt skill`** — Print the built-in `SKILL.md` agent guide for Claude Code, Codex, Antigravity, and Cursor.
- **`tt update [--main]`** — Fetch and install the latest stable GitHub release (or `--main` for bleeding-edge `main`).
