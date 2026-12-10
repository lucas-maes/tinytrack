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

Every mode reads `TINYTRACK_DIR` (fallback `./runs`), automatically decrypts runs when `TINYTRACK_KEY_FILE` or `TINYTRACK_KEY` is set, and stores SSH/import/view caches under `~/.cache/tinytrack/` (override via `--cache-dir <path>`, `TINYTRACK_CACHE_DIR`, `tt cache <path>`, or `/cache <path>`). Terminal output respects `NO_COLOR` / `--no-color`.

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

### Navigation & Interaction

- **Home screen**: Recent projects show `[local]` / `[ssh]` / `[wandb]` / `[swanlab]` / `[tb]` badges with instant warm-session resume; typing anywhere on Home starts a `/` command automatically.
- `↑` / `↓` (or `h`/`j`/`k`/`l` when `/vim on` is enabled) — Navigate runs, metrics, or plot grid (mouse wheel & `PgUp`/`PgDn` scroll lists)
- `←` / `→` — Move smoothly between `Home` ↔ `Runs Sidebar` ↔ `Plot Grid` ↔ `Runs & Config Table` (`→` past the rightmost plot opens the full table; `←` from Runs returns to Home)
- `Space` / `Enter` — Toggle a run's selection (`a` selects all, `c` clears all, or click `[a] all` `[c] none`)
- `Enter` (on a plot or media card) — Zoom the focused plot to fullscreen (with clickable action pills `[e] EMA` `[x] X-axis` `[y] Y-axis` `[n] Rename` `[t] TSV` `[g] PNG` `[c] Copy` `[Esc] Back`) or open the live looping image/video media viewer
- **Fullscreen zoom**: click-and-drag across any region of the plot to zoom into an X/Y box; press `-` / `+` / `0` to step through or reset the zoom stack
- `f` — Focus the inline live run search bar (`search... (f)`)
- `z` / `Z` — Fold/unfold the focused metric subsection (`Z` folds/unfolds all; headers show `click / [z] fold`)
- `m` — Toggle mouse capture off/on to drag-select and copy text natively (or hold `Shift`/`Option` while dragging)
- `/` — Focus the bottom slash-command prompt with **inline ghost-text autocomplete** (`Tab` or `→` accepts; live preview for `/theme` and `/palette`)
- `↑` / `↓` (or `Ctrl+P` / `Ctrl+N`) in the command bar — Recall previous / next commands like a shell. History persists across sessions in `config.json` (last 200, deduplicated) and is prefix-filtered: type `/th` then `↑` to cycle only through past `/theme …` commands. While the autocomplete list has a lower entry selected, `↑` keeps moving the selection first.

### Slash Commands

| Command | Description |
| --- | --- |
| `/ls` (or `/runs`) | Switch to the navigable Runs list |
| `/filter <expr>` | Multi-select runs by `all`, `none`, `name:...`, `tag:...`, `project:...`, `status:...`, config comparisons (`lr=3e-4`, `batch_size>=512`), glob/regex, `+expr`/`-expr` deltas, or `reset` (`/unfilter`) |
| `/table` | Open the expandable full-width Runs, Config & Stats table (`[Enter] Inspect` opens Run Detail, `[Space] Toggle`, `d` diff-only, `/filter` in-place) |
| `/media` | Open the interactive Image & Video media viewer (live looping video playback + Kitty Graphics PNG previews; also via `− media (N)` cards) |
| `/show <run>` | Inspect a single run's config, summary, and metric sparklines |
| `/plot <metric>` | Open high-res multi-run chart (autocompletes metrics) |
| `/render <auto\|kitty\|braille\|halfblock>` | Choose plot renderer (Retina 2x anti-aliased Kitty Graphics with `o=z` compression & per-plot cache auto-enabled on Ghostty/Kitty/WezTerm; automatic Braille fallback on `Apple_Terminal`/`dumb`) |
| `/diff` | Side-by-side config & latest metric diff for selected runs |
| `/ema <0.0..0.99>` | Adjust EMA smoothing factor live (hotkey: `e`) |
| `/xaxis <step\|time\|metric>` | Switch X-axis on the focused plot (metric-vs-metric joined by step; hotkey: `x`) |
| `/yaxis <metric>` | Switch Y-axis metric on the focused plot (hotkey: `y`) |
| `/xrange <min> <max\|auto>` | Slice X-axis bounds (alias `/xlim`; `auto`/`reset` clears) |
| `/yrange <min> <max\|auto>` | Slice Y-axis bounds (alias `/ylim`; `auto`/`reset` clears) |
| `/rename <title>` | Visually rename the focused plot pane (hotkey: `n`) |
| `/preempted` | Toggle discarded preemption tails |
| `/ssh <spec>` | Live remote SSH sync with in-TUI password / OTP / Duo 2FA push (`ControlPersist=12h`; `/ssh host` defaults to `.`; keys stay local) |
| `/rate <secs\|off>` | Adjust live sync/refresh interval (alias `/sync`; e.g. `10`, `30s`, `2m`, or `off`) |
| `/fold` / `/unfold [section\|all]` | Fold or unfold metric subsections in the Plot Grid (hotkey: `z` / `Z`) |
| `/wandb <entity/project[/run] \| url>` | 2-phase W&B import (fast scalars first, background media with confirmation modal / `Never ask again`) |
| `/swanlab <user/project[/exp] \| url>` | Pull SwanLab runs into isolated cache and refresh live |
| `/tensorboard <logdir\|file>` | Convert TensorBoard `.tfevents` scalars & images (alias `/tb`) |
| `/theme [name]` | Scrollable live-preview Theme Picker (36 built-in + custom `.toml`/`.json` themes) |
| `/palette [name]` | Live-preview plot line palette override (9 presets or any theme name) |
| `/linewidth [val\|reset]` | Scale plot line thickness live (`0.4`–`3.0`, default `1.0`; alias `/lw`) |
| `/keys [init\|reload]` | Create or reload custom `~/.config/tinytrack/keybindings.toml` |
| `/vim [on\|off]` | Toggle optional Vim keybindings (`h`/`j`/`k`/`l`, `G`, `Ctrl+d`/`Ctrl+u`, `:`) |
| `/mouse [on\|off]` | Toggle mouse capture for native drag-select & copy (hotkey: `m`) |
| `/config` / `/set <key> <val>` | View or persist `theme`, `palette`, `ema`, `line_width`, `sync_secs`, `show_preempted`, `vim_keys`, `cache_dir` |
| `/cache [path\|reset]` | View, set, or reset the custom cache directory for imports, SSH sync, and views |
| `/dir <path>` | Switch local runs directory |
| `/export <tsv\|png\|svg\|jsonl> [path]` | Export focused plot (supports `~/` and auto-mkdir; hotkeys: `t` TSV, `g` PNG/SVG) |
| `/copy` | Copy focused plot as a crisp PNG to system clipboard (hotkey: `c`) |
| `/dup` / `/delete` | Duplicate focused plot card or remove custom/duplicated card |
| `/error` | Open full untruncated SSH / sync error details modal |
| `/refresh` | Trigger an immediate refresh / SSH sync |
| `/update` | Silent in-TUI self-update from prebuilt GitHub Releases + seamless `exec()` auto-restart |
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
- **`tt theme [name | new <name> [--toml|--json]]` / `tt palette [name]` / `tt keys [init]` / `tt vim [on|off]` / `tt cache [path|reset]` / `tt config` / `tt set <key> <val>`** — Manage themes, plot palettes, custom keybindings, cache directory (`--cache-dir <path>` or `TINYTRACK_CACHE_DIR`), plot line width (`--line-width <val>` or `tt set line_width <0.4..3.0|reset>`), and user options from the shell.
- **`tt view <file.csv|tsv|jsonl|-> [--x COL] [--y C1,C2] [--group COL] [--ema ...] [--xrange min:max] [--yrange min:max] [--zoom [idx]] [--theme ...] [--palette ...]`** — Instantly visualize any CSV, TSV, JSONL file, or piped stdin (`-`) in the interactive `tt` terminal plotter (e.g. `python eval.py --jsonl | tt view - --x tokens --y acc`).
- **`tt skill`** — Print the built-in `SKILL.md` agent guide for Claude Code, Codex, Antigravity, and Cursor.
- **`tt update [--main] [--verbose]`** — Download and install the latest prebuilt GitHub Release binary (no Rust toolchain required; `--main` builds from `main`).
