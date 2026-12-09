<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img alt="tinytrack" src="assets/logo.svg" height="72">
</picture>

<p>fast open-source deep learning experiment tracker CLI</p>

<img alt="tinytrack terminal UI" src="assets/cli.gif" width="840">

</div>

### Install

```bash
curl -fsSL https://lucasmaes.me/tinytrack/install.sh | sh
```

For Python logging bindings:

```bash
pip install git+https://github.com/lucas-maes/tinytrack
```

### CLI (`tt`)

`tt` unifies runs across providers (W&B, TensorBoard, SwanLab, and native tinytrack) into one fast terminal workspace. Visualize local or remote SSH clusters (including password and 2FA push auth) with zero remote install and local-only decryption:

```bash
tt                                  # interactive terminal UI (./runs)
tt ssh user@cluster:/shared/runs    # stream a remote cluster over SSH
tt wandb entity/project             # pull & inspect W&B runs
tt tensorboard ./tb_logs            # convert & inspect TensorBoard logs
tt view results.csv                 # plot any CSV / TSV / JSONL file
```

### Native Rust logger

Or log directly in our fast, encrypted, zero-DB Rust format:

```python
import tinytrack

run = tinytrack.init(project="llama-8b", id="exp-42", config={"lr": 3e-4, "bs": 64})
for step in range(2000):
    run.log({"train/loss": loss, "val/loss": val_loss}, step=step)
run.summary({"best_val_loss": best_val})
```

(`with tinytrack.init(...) as run:` also works; runs auto-flush and finish on exit.)

### Docs

[Website](https://lucasmaes.me/tinytrack) · [CLI](docs/cli.md) · [Integrations](docs/integrations.md) · [API](docs/api.md) · [Distributed](docs/distributed.md) · [Themes](docs/themes.md) · [Architecture](docs/architecture.md)
