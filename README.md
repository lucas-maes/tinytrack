<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img alt="tinytrack" src="assets/logo.svg" height="42">
</picture>

<p>A private, encrypted, cluster-native experiment tracker in ~2,000 lines of Rust + Python.</p>

<img alt="tinytrack interactive terminal harness" src="assets/cli.gif" width="840">

</div>

---

### Quickstart

Install (`pip install .` or `cargo install --path .`) to get both `tinytrack` and `tt`:

```python
import tinytrack

with tinytrack.init(project="gpt-tiny", id="exp-42", config={"lr": 3e-4, "bs": 64}) as run:
    for step in range(2000):
        run.log({"train/loss": loss, "val/loss": val_loss}, step=step)
    run.summary({"best_val_loss": best_val})
```

Launch the interactive terminal harness (`/` slash commands with inline ghost-text autocomplete, smooth Kitty Graphics / Braille plots, `/filter` filtering, themes, and W&B/SwanLab converters):

```bash
tt                                                    # interactive TUI (local ./runs)
tt ssh user@cluster:/shared/runs                      # live remote cluster (password & 2FA push supported)
tt convert wandb entity/project/run_id                # pull & convert W&B / SwanLab runs
tt update                                             # self-update tinytrack / tt
```

Enable XChaCha20-Poly1305 encryption at rest (same env var for trainer, TUI, and Web UI):

```bash
tt keygen && export TINYTRACK_KEY_FILE=~/.tinytrack.key
```

### Web UI (Optional)

Need a browser dashboard? Launch the embedded zero-build web viewer (or type `/ui` inside `tt`):

```bash
tt ui --dir ./runs --port 8080
tt ui --ssh user@cluster --dir /shared/runs
```

<div align="center">
  <img alt="tinytrack web dashboard" src="assets/demo.gif" width="840">
</div>

### Why tinytrack

- **Terminal-first.** Interactive `tt` harness with smooth 2px anti-aliased Kitty Graphics plots (auto-enabled on Ghostty/Kitty/WezTerm, Braille fallback), inline `/` ghost-text autocomplete, `/filter` config/tag/regex filtering, and customizable JSON themes.
- **Filesystem-simple, cluster-safe.** Append-only single-writer files — zero SQLite locks, safe on NFS, Lustre, GPFS, and local SSDs.
- **Encrypted at rest.** Per-file XChaCha20-Poly1305 + keyed BLAKE3 folder hashing; torn writes from `SIGKILL` recover cleanly.
- **No preemption sawtooths.** Resuming `id="exp-42"` appends a new attempt and stitches curves automatically (last-attempt-wins).
- **Live SSH viewing.** Stream encrypted runs from any remote cluster via `tt ssh` (`ControlPersist=12h` supports password & Duo 2FA push clusters) — zero remote install, keys never leave your laptop.
- **Agent-ready & hackable.** `tt query`, `tt export-plot`, `GET /api/export`, and `tinytrack.open()` Python read API; minimal Rust core, single embedded `ui/index.html`.

### Docs

- [Terminal TUI & CLI](docs/cli.md) — Interactive `tt` harness (`/` slash commands) + scriptable `ls`, `show`, `plot`, `diff`, `export`, `convert`
- [Themes & Options](docs/themes.md) — Built-in themes (`paper`, `midnight`, `nord`, `gruvbox`) and 10-line JSON custom themes
- [API Reference](docs/api.md) — Python SDK, environment variables, and HTTP server API
- [Integrations](docs/integrations.md) — TRL / HuggingFace `Trainer`, `verl` / Ray RL, W&B/SwanLab converter, and 1,000+ GPU pretraining
- [Architecture](docs/architecture.md) — Threading model, stitching, LTTB downsampling, and UI
- [Storage Format](docs/storage-format.md) — Binary framing, XChaCha20-Poly1305 crypto, and crash recovery
- [Distributed Training](docs/distributed.md) — `torchrun`, SLURM, OpenMPI, and multi-rank modes
- [AGENT.md](AGENT.md) — Design philosophy and engineering invariants
