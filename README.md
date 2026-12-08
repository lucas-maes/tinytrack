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

Install (`pip install .` or `cargo install --path .`) to get both `tinytrack` and the short alias `tt`:

```python
import tinytrack

with tinytrack.init(project="gpt-tiny", id="exp-42", config={"lr": 3e-4, "bs": 64}) as run:
    for step in range(2000):
        run.log({"train/loss": loss, "val/loss": val_loss}, step=step)
    run.summary({"best_val_loss": best_val})
```

Launch the web UI (single binary, zero JS build step):

```bash
tt ui --dir ./runs --port 8080
tt ui --ssh user@cluster --dir /shared/runs          # live remote cluster (keys stay local)
tt ui --ssh "ssh -J bastion user@cluster" --dir /shared/runs --sync-secs 3
```

Or inspect runs directly in the terminal (sparklines + live Braille plots):

```bash
tt ls --dir ./runs
tt show exp-42
tt plot train/loss --ema 0.85 --watch 2
```

<div align="center">
  <img alt="tinytrack terminal CLI demo" src="assets/cli.gif" width="840">
</div>

Enable XChaCha20-Poly1305 encryption at rest (same env var for trainer, CLI, and UI):

```bash
tt keygen && export TINYTRACK_KEY_FILE=~/.tinytrack.key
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
