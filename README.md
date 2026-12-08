<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img alt="tinytrack" src="assets/logo.svg" height="58">
</picture>

<p>A private, encrypted, cluster-native experiment tracker in ~2,000 lines of Rust + Python.</p>

<img alt="tinytrack dashboard demo" src="assets/demo.gif" width="840">

</div>

---

### Quickstart

```python
import tinytrack

with tinytrack.init(project="gpt-tiny", id="exp-42", config={"lr": 3e-4, "bs": 64}) as run:
    for step in range(2000):
        run.log({"train/loss": loss, "val/loss": val_loss}, step=step)
    run.summary({"best_val_loss": best_val})
```

Launch the local viewer (single binary, zero JS build step):

```bash
# Local directory
cargo run --release --bin tinytrack-server -- --dir ./runs --port 8080

# Live remote cluster over SSH (nothing to install remotely; keys stay local)
cargo run --release --bin tinytrack-server -- --ssh user@cluster --dir /shared/runs
cargo run --release --bin tinytrack-server -- --ssh "ssh -J bastion user@cluster" --dir /shared/runs --sync-secs 3
```

Or inspect runs directly in the terminal (sparklines + live Braille plots):

```bash
cargo run --release --bin tinytrack -- ls --dir ./runs
cargo run --release --bin tinytrack -- plot train/loss --ema 0.85 --watch 2
cargo run --release --bin tinytrack -- diff exp-42 exp-43
```

Enable XChaCha20-Poly1305 encryption at rest (same env var for trainer and viewer):

```bash
openssl rand -hex 32 > ~/.tinytrack.key && chmod 600 ~/.tinytrack.key
export TINYTRACK_KEY_FILE=~/.tinytrack.key
```

### Why tinytrack

- **Filesystem-simple, cluster-safe.** Append-only single-writer files — zero SQLite locks, safe on NFS, Lustre, GPFS, and local SSDs.
- **Encrypted at rest.** Per-file XChaCha20-Poly1305 + keyed BLAKE3 folder hashing; torn writes from `SIGKILL` recover cleanly.
- **No preemption sawtooths.** Resuming `id="exp-42"` appends a new attempt and stitches curves automatically (last-attempt-wins).
- **Non-blocking & fork-safe.** `run.log()` returns in microseconds via a background Rust thread; forked `DataLoader` workers safely no-op.
- **Live SSH viewing.** Stream encrypted runs from any remote cluster via `--ssh` (or switch live in the UI) — zero remote install, keys never leave your laptop.
- **Hackable.** One Cargo crate, zero async/tokio, single embedded `ui/index.html` (`--dev-ui` for live reload).

### Docs

- [API Reference](docs/api.md) — Python SDK, environment variables, and HTTP server API
- [Terminal CLI](docs/cli.md) — `ls`, `show` sparklines, live Braille `plot --watch`, `diff`, and `export`
- [Integrations](docs/integrations.md) — TRL / HuggingFace `Trainer`, `verl` / Ray RL, and 1,000+ GPU pretraining
- [Architecture](docs/architecture.md) — Threading model, stitching, LTTB downsampling, and UI
- [Storage Format](docs/storage-format.md) — Binary framing, XChaCha20-Poly1305 crypto, and crash recovery
- [Distributed Training](docs/distributed.md) — `torchrun`, SLURM, OpenMPI, and multi-rank modes
- [AGENT.md](AGENT.md) — Design philosophy and engineering invariants
