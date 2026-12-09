# Architecture

`tinytrack` is a private, encrypted, terminal-first experiment tracker combining **TensorBoard's filesystem-first simplicity** with **W&B's experiment comparison UX**.

## Design Philosophy

- **Single Cargo crate**: library + unified `tinytrack` / `tt` binary built on 4 core storage/crypto crates (`blake3`, `chacha20poly1305` with `OsRng`, `serde`, `serde_json`) plus `ratatui` + `crossterm` for the interactive TUI, and optional `python` (`PyO3`) and `gpu` (`nvml-wrapper`) features.
- **Terminal-first**: no web server, no browser build pipeline, no JavaScript. High-DPI plots render directly in the terminal via Kitty Graphics (Ghostty/Kitty/WezTerm) with crisp Braille/half-block fallback, or export cleanly to SVG/PNG/TSV/JSONL.
- **Zero database on shared storage**: no SQLite or locks on NFS/Lustre/GPFS. Every logging process writes to its own exclusive append-only binary shard.
- **Zero async runtime**: plain `std::thread` and `std::sync::mpsc` for fast compile times and easy debugging.

## Data Flow

```text
Training Process (Python)
  │  run.log({"train/loss": 2.41}, step=100)
  ▼  (microseconds, bounded channel, fork-safe)
Rust Background Thread (writer.rs)
  │  batches records, encrypts with XChaCha20-Poly1305, flushes every ~2s
  ▼  (single writer per file, append-only)
Filesystem (/shared/runs or ./runs)
  │  events/r0000_a0001.bin, sys/node01_a0001.bin, meta.enc, media/*.enc
  ▲  (local tailing or incremental rsync over persistent SSH ControlMaster)
Rust Reader & Terminal Harness (reader.rs + tui.rs + cli.rs)
  │  decrypts locally, stitches preempted attempts, LTTB downsamples, EMA smooths
  ▼  (interactive Kitty/Braille TUI, JSON/TSV/SVG/PNG exports, Python Store API)
Terminal / Agent / Scripts
```

## Codebase Map

- `src/crypto.rs` — XChaCha20-Poly1305 AEAD, BLAKE3 per-file subkeys & opaque run directory hashing, CRC32C for plaintext mode.
- `src/format.rs` — Manual little-endian encoding/decoding for the 5 record types.
- `src/writer.rs` — Non-blocking background writer thread, fork-guard (`pid` check), periodic flushing, optional NVML/CPU telemetry.
- `src/reader.rs` — Directory scanner, incremental tailer, last-attempt-wins preemption stitcher, LTTB downsampler, EMA smoother.
- `src/server.rs` — SSH `SourceManager` (`rsync` over `ControlMaster=auto`, `ControlPersist=12h`) and POSIX PTY auth helper (`SshPtyAuth`) for password & Duo 2FA push clusters.
- `src/tui.rs` — Interactive split-pane terminal harness (`ratatui` + `crossterm`), Kitty Graphics / Braille plots, `/` slash commands, and inline ghost-text autocomplete.
- `src/cli.rs` — Unified `tinytrack` / `tt` CLI, scriptable subcommands (`ls`, `show`, `plot`, `diff`, `query`, `export`, `export-plot`, `convert`, `keygen`, `update`), and SVG plot renderer.
- `src/theme.rs` — Built-in themes (`midnight`, `paper`, `terminal`, `nord`, `gruvbox`), custom JSON theme discovery, and persisted `UserConfig`.
- `src/import.rs` — W&B and SwanLab run converter (remote API + local W&B run directories).
- `src/lib.rs` — Crate exports + optional `PyO3` Python module (`PyWriter`, `PyStore`, `run_cli`).
- `python/tinytrack/__init__.py` — Thin Python logging & read/query wrapper (`.item()`, nested dict flattening, distributed env auto-detection, `atexit` flush).
