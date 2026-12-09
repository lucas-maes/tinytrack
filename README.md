<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img alt="tinytrack" src="assets/logo.svg" height="72">
</picture>

<p>A private, encrypted, cluster-native experiment tracker in your terminal.</p>

<img alt="tinytrack interactive terminal harness" src="assets/cli.gif" width="840">

</div>

---

### Install

```bash
pip install git+https://github.com/lucas-maes/tinytrack
```

Or with Cargo:

```bash
cargo install --git https://github.com/lucas-maes/tinytrack
```

Keep up to date anytime:

```bash
tt update
```

### Quickstart

Log metrics from Python (non-blocking, fork-safe, zero-lock on NFS/Lustre/GPFS):

```python
import tinytrack

with tinytrack.init(project="gpt-tiny", id="exp-42", config={"lr": 3e-4, "bs": 64}) as run:
    for step in range(2000):
        run.log({"train/loss": loss, "val/loss": val_loss}, step=step)
    run.summary({"best_val_loss": best_val})
```

Open the interactive terminal harness (`tt`), stream a remote cluster over SSH (supports password & Duo 2FA push), or convert existing W&B / SwanLab runs:

```bash
tt                                          # interactive TUI (local ./runs)
tt ssh user@cluster:/shared/runs            # live remote cluster (keys stay local)
tt convert wandb entity/project/run_id      # pull & convert W&B / SwanLab runs
tt keygen && export TINYTRACK_KEY_FILE=~/.tinytrack.key
```

### Docs

- [Terminal TUI & CLI](docs/cli.md) — Interactive `tt` harness, `/filter`, Kitty Graphics plots, and agent CLI (`tt query`, `tt export-plot`)
- [API Reference](docs/api.md) — Python logging SDK, `tinytrack.open()` read API, and environment variables
- [Distributed Training](docs/distributed.md) — `torchrun`, SLURM, OpenMPI, and multi-rank modes
- [Themes & Options](docs/themes.md) — Built-in themes (`midnight`, `paper`, `nord`, `gruvbox`) and 10-line JSON custom themes
- [Architecture](docs/architecture.md) — Storage invariants, preemption stitching, SSH sync, and codebase map
