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
curl -fsSL https://raw.githubusercontent.com/lucas-maes/tinytrack/main/install.sh | sh
```

For Python logging bindings (`import tinytrack`):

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

Log metrics natively, or drop in `wandb` / `SummaryWriter` with a 1-line import change:

```python
import tinytrack

with tinytrack.init(project="llama-8b", id="exp-42", config={"lr": 3e-4, "bs": 64}) as run:
    for step in range(2000):
        run.log({"train/loss": loss, "val/loss": val_loss}, step=step)
    run.summary({"best_val_loss": best_val})
```

```python
# Or 1-line drop-ins for existing scripts:
from tinytrack import wandb          # wandb.init / log / finish / summary / Image
from tinytrack import SummaryWriter  # add_scalar / add_scalars / add_hparams / add_text
```

Open the interactive terminal harness, stream a remote cluster over SSH (supports password & Duo 2FA push), or convert existing runs:

```bash
tt                                          # interactive TUI (local ./runs)
tt ssh user@cluster:/shared/runs            # live remote cluster (keys stay local)
tt convert wandb entity/project/run_id      # pull & convert W&B runs
tt convert tensorboard ./tb_logs            # native pure-Rust .tfevents converter
tt convert swanlab user/project/exp_id      # pull & convert SwanLab runs
tt keygen && export TINYTRACK_KEY_FILE=~/.tinytrack.key
```

### Highlights

- **Encrypted & cluster-safe.** Append-only single-writer files with XChaCha20-Poly1305 + BLAKE3 folder hashing — zero SQLite locks on NFS/Lustre/GPFS, crash-safe on `SIGKILL`, and automatic preemption stitching without sawtooths.
- **Interactive terminal harness (`tt`).** Smooth 2px anti-aliased Kitty Graphics plots on Ghostty/Kitty/WezTerm (crisp Braille fallback), mouse click/scroll, collapsible metric subsections (`[z] fold`), Fullscreen zoom with clickable pills, `/filter` (tag/config/name/regex), `/xrange`/`/yrange`, `/dup`, `/delete`, `/copy` PNG to clipboard, `/table` + Run Detail inspect, live search (`f`), and **22 built-in Grok/Claude/Codex themes** with 48-run dash styles.
- **Live SSH sync & 2FA.** In-TUI password and Duo 2FA push auth over persistent `ControlMaster` (`ControlPersist=12h`) with live `/rate <secs|off>` throttling — nothing to install on the cluster.
- **Framework & agent ready.** `TinyTrackCallback` (HF/TRL), `VerlLogger` (`verl`/Ray), plus programmatic `tt query`, `tt export-plot`, and `tinytrack.open()` Python read API.

### Docs

- [Terminal TUI & CLI](docs/cli.md) — Interactive `tt` harness, collapsible sections, `/filter`, `/table`, and agent CLI
- [Integrations](docs/integrations.md) — 1-line `wandb` & `SummaryWriter` drop-ins, TRL, `verl`, and W&B/TensorBoard/SwanLab converters
- [API Reference](docs/api.md) — Python logging SDK, `tinytrack.open()` read API, and environment variables
- [Distributed Training](docs/distributed.md) — `torchrun`, SLURM, OpenMPI, and multi-rank modes
- [Themes & Options](docs/themes.md) — 22 built-in themes, 48-run dash styles, and 10-line JSON custom themes
- [Architecture](docs/architecture.md) — Storage invariants, preemption stitching, SSH sync, and codebase map
