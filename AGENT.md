# AGENT.md — tinytrack Philosophy & Engineering Rules

`tinytrack` is a private, encrypted, cluster-native experiment tracker (a mix of W&B's UX and TensorBoard's filesystem simplicity) built in Rust with Python bindings (`PyO3`).

It follows the **tinygrad philosophy**: radically minimalist, flat, fast, reliable, and small enough that one person can read and hack the entire codebase in a single sitting.

---

## 1. Non-Negotiable Principles

1. **Minimalism first.** Every file, dependency, and abstraction must earn its keep. Core storage/crypto uses only **4 crates** (`blake3`, `chacha20poly1305`, `serde`, `serde_json`), plus `ratatui` + `crossterm` for the interactive terminal UI.
2. **Flat over nested.** One Cargo crate (`lib` + unified `tinytrack` / `tt` binaries + optional `python` and `gpu` features). No multi-crate workspace sprawl, no trait hierarchies, no enterprise patterns.
3. **Zero async/tokio bloat.** Use plain `std::thread`, `std::sync::mpsc`, `chacha20poly1305::aead::OsRng`, and `ratatui` + `crossterm` for the interactive terminal UI. Fast compile times (~seconds), zero async runtime complexity.
4. **Terminal-first.** Zero web server, zero browser bundle, zero `node_modules`. Everything runs directly in the terminal (`tt`) with Kitty Graphics anti-aliased plots + Braille fallback, in-TUI POSIX PTY SSH auth, and programmatic CLI/Python APIs.
5. **Works everywhere.** Must run identically on a laptop, single workstation, `torchrun`, OpenMPI, Ray, or SLURM. Never assume SLURM or NVIDIA GPUs are present.

---

## 2. Storage & Reliability Invariants

These invariants make `tinytrack` safe on NFS, Lustre, GPFS, and local SSDs:

1. **Single writer per file.** Two processes MUST NEVER write to the same file. No SQLite or file locks on shared filesystems.
   - Scalars/media events: `events/<shard>_a<attempt:04>.bin`
   - Per-node system metrics: `sys/<hostname>_a<attempt:04>.bin`
   - Run metadata & summary: `meta.enc` / `summary.enc` (written atomically via `tmp` + `rename`).
   - Media blobs: `media/<step>_<hash>.enc` (immutable).
2. **Append-only framed records.** Every `.bin` file starts with a fixed header (`TRK1` magic, flags, 24-byte random salt) followed by length-prefixed records.
3. **Authenticated encryption at rest.**
   - When a 32-byte key is provided (`TINYTRACK_KEY_FILE` or `TINYTRACK_KEY`), every record is encrypted with **XChaCha20-Poly1305** using a per-file BLAKE3-derived subkey and deterministic per-record nonce (`salt[..16] || seq`).
   - The Poly1305 tag doubles as crash/torn-write detection: if a job is `SIGKILL`'d mid-write, the reader stops cleanly at the last valid frame.
   - Plaintext mode (`flags = 0`, CRC32C framing) is supported transparently for local scratch runs when no key is configured.
   - Run folder names are keyed BLAKE3 hashes of `{project}/{run_id}` when encrypted, so `ls` on shared storage leaks no project or experiment names while keeping deterministic resume.
   - **Never accept raw keys via CLI arguments** (leaks in `ps aux`).
4. **Preemption & resume without sawtooths.**
   - Resuming a run (`id="exp-42"`) NEVER mutates or truncates old attempt files. It opens `a(N+1)`.
   - On read, the server stitches attempts in order with **last-attempt-wins** masking: points from attempt `k` with `step >= first_step(attempt k+1)` are masked by default (with an optional UI toggle to inspect discarded tails).
5. **Fork safety.**
   - The Rust writer stores its creator `pid`. If a forked child process (e.g., PyTorch `DataLoader`) calls `log()`, it silently no-ops instead of deadlocking.
6. **Non-blocking training loop.**
   - `run.log()` must push to a bounded channel and return in microseconds. Disk I/O, encryption, and NVML polling happen strictly on a background Rust thread.

---

## 3. Codebase Layout

```text
tinytrack/
  AGENT.md                # This file
  Cargo.toml              # Single crate (lib + server bin + python/gpu features)
  pyproject.toml          # Maturin config
  python/
    tinytrack/__init__.py # Thin Python wrapper (.item(), env detection, atexit)
  src/
    lib.rs                # Re-exports + PyO3 bindings (#[cfg(feature = "python")])
    crypto.rs             # XChaCha20-Poly1305 + BLAKE3 key & dir hashing + CRC32
    format.rs             # Manual little-endian binary record encode/decode
    writer.rs             # Background writer thread, channel, fork-guard, telemetry
    reader.rs             # Dir scanner, incremental tailer, attempt stitcher, LTTB
    server.rs             # Local/SSH SourceManager + POSIX PTY SSH auth
    theme.rs              # Built-in & custom JSON themes + UserConfig persistence
    import.rs             # W&B & SwanLab remote/local run converter
    cli.rs                # Unified `tinytrack` / `tt` subcommands + SVG plot export
    tui.rs                # Interactive `ratatui` + `crossterm` terminal harness
    bin/
      tinytrack.rs        # `tinytrack` CLI entrypoint
      tt.rs               # Short `tt` CLI entrypoint
```

---

## 4. Rules for Contributors & Agents

- **Before adding a dependency**, ask: *can this be written cleanly in 30 lines of std Rust?* (e.g., manual binary encoding instead of protobuf, manual LTTB downsampling, manual EMA smoothing).
- **Keep `src/` modules focused and short.** If a file exceeds ~300 lines, simplify the design rather than splitting into layers of indirection.
- **Test the hard invariants:** every change to `crypto.rs`, `format.rs`, `writer.rs`, or `reader.rs` must keep unit tests passing for:
  - Encrypted & plaintext round-trips
  - Truncated/corrupted trailing frame recovery (simulated `SIGKILL`)
  - Preemption rewind stitching (no sawtooths)
  - Multi-rank / multi-shard merging
- **Never break local macOS/CPU builds:** GPU telemetry (`nvml-wrapper`) must remain behind an optional feature or gracefully no-op when NVML is absent.
- **Branch & PR workflow (never push directly to `main`):** Create a dedicated branch for each new feature or fix (`feat/<short-name>`, `fix/<short-name>`, `docs/<short-name>`) and open **one focused Pull Request per feature** instead of pushing directly to `main`.
- **Visual proof on every PR:** Every PR must include a GIF or screenshot illustrating the change for easy visual review.
