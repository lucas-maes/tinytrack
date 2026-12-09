# Architecture

`tinytrack` is a private, encrypted, local-and-cluster experiment tracker combining **TensorBoard's filesystem-first simplicity** with **W&B's experiment comparison UX**.

## Design Philosophy

- **Single Cargo crate**: library + unified `tinytrack` / `tt` binary built on 4 core storage/crypto crates (`blake3`, `chacha20poly1305` with `OsRng`, `serde`, `serde_json`) plus `ratatui` + `crossterm` for the interactive TUI, and optional `python` (`PyO3`) and `gpu` (`nvml-wrapper`) features.
- **Zero database on shared storage**: no SQLite or locks on NFS/Lustre/GPFS. Every logging process writes to its own exclusive append-only binary shard.
- **Zero async runtime**: plain `std::thread`, `std::sync::mpsc`, and a synchronous `std::net::TcpListener` HTTP/1.1 server for fast compile times and easy debugging.
- **Zero JS build pipeline**: a single self-contained `ui/index.html` embedded into the server binary via `include_str!` (with `--dev-ui` for live editing).

## Data Flow

```text
Training Process (Python)
  │  run.log({"train/loss": 2.41}, step=100)
  ▼  (microseconds, lock-free channel, fork-safe)
Rust Background Thread (writer.rs)
  │  batches records, encrypts with XChaCha20-Poly1305, flushes every ~2s
  ▼  (single writer per file, append-only)
Filesystem (/shared/runs or ./runs)
  │  events/r0000_a0001.bin, sys/node01_a0001.bin, meta.enc, media/*.enc
  ▲  (incremental byte-offset tailing, polling-based for NFS compatibility)
Rust Viewer Server (reader.rs + bin/server.rs)
  │  decrypts, stitches preempted attempts, LTTB downsamples, EMA smooths
  ▼  (HTTP JSON + embedded UI)
Browser (ui/index.html)
```

## Codebase Map

- `src/crypto.rs` — XChaCha20-Poly1305 AEAD, BLAKE3 per-file subkeys & opaque run directory hashing, CRC32C for plaintext mode.
- `src/format.rs` — Manual little-endian encoding/decoding for the 5 record types.
- `src/writer.rs` — Non-blocking background writer thread, fork-guard (`pid` check), periodic flushing, optional NVML/CPU telemetry.
- `src/reader.rs` — Directory scanner, incremental tailer, last-attempt-wins preemption stitcher, LTTB downsampler, EMA smoother.
- `src/lib.rs` — Crate exports + optional `PyO3` Python module.
- `src/bin/server.rs` — Synchronous HTTP server + embedded UI.
- `python/tinytrack/__init__.py` — Thin Python wrapper (`.item()` conversion, distributed env auto-detection, `atexit` flush).
- `ui/index.html` — Single-file dashboard (no build step).
