# Framework Integrations & Large-Scale Patterns

`tinytrack` integrates cleanly with RL/post-training frameworks and large-scale pretraining loops with zero required third-party dependencies.

Nested dictionaries passed to `run.log()` are flattened automatically (`{"actor": {"kl": 0.02}}` → `"actor/kl": 0.02`), and 0-D PyTorch/NumPy scalars are converted via `.item()`.

---

## 1-Line Drop-In Shims (W&B & TensorBoard)

Migrate existing training scripts with a single import change — zero cloud account, zero SQLite locks, encrypted at rest:

### Weights & Biases Drop-In

```python
from tinytrack import wandb  # replace `import wandb`

wandb.init(project="gpt-tiny", name="exp-42", config={"lr": 3e-4, "bs": 64}, tags=["baseline"])
for step, batch in enumerate(loader):
    loss = train_step(batch)
    wandb.log({"train/loss": loss, "val/loss": val_loss})  # auto-increments step if omitted
wandb.summary["best_val_loss"] = best_val
wandb.finish()
```

Supports `wandb.init(...)`, `wandb.log(data, step=None)`, `wandb.finish()`, `wandb.config`, `wandb.summary`, and `wandb.Image(data)`.

### TensorBoard `SummaryWriter` Drop-In

```python
from tinytrack import SummaryWriter  # replace `from torch.utils.tensorboard import SummaryWriter`

with SummaryWriter(log_dir="./runs") as writer:
    writer.add_hparams({"lr": 3e-4, "bs": 64}, {"hparam/val_loss": 1.80})
    writer.add_scalar("train/loss", 2.41, global_step=1)
    writer.add_scalars("eval/loss", {"a": 1.92, "b": 1.85}, global_step=100)
    writer.add_text("samples/out", "hello world", global_step=100)
```

Supports `add_scalar`, `add_scalars`, `add_hparams`, `add_text`, `flush`, `close`, and context manager exit.

---

## TRL / HuggingFace `Trainer`

Use `TinyTrackCallback` with `Trainer`, `SFTTrainer`, `DPOTrainer`, `GRPOTrainer`, or `PPOTrainer`:

```python
from trl import GRPOTrainer, GRPOConfig
from tinytrack.integrations import TinyTrackCallback

trainer = GRPOTrainer(
    model=model,
    args=GRPOConfig(output_dir="./out", report_to=[]),
    train_dataset=dataset,
    callbacks=[
        TinyTrackCallback(
            project="grpo-math",
            id="grpo-7b-v1",
            config={"beta": 0.04, "group_size": 8},
        )
    ],
)
trainer.train()
```

`TinyTrackCallback` hooks `on_train_begin`, `on_log`, and `on_train_end`, automatically handles distributed ranks (`mode="rank0"` by default), and flushes cleanly on exit.

---

## `verl` / Ray RL Loops

Use `VerlLogger` for multi-worker Ray / `verl` post-training loops, and `run.log_text()` to archive sampled prompts, completions, and reasoning traces as encrypted UTF-8 blobs:

```python
import tinytrack
from tinytrack.integrations import VerlLogger

logger = VerlLogger(
    project="verl-ppo",
    id="ppo-run-12",
    worker_id="trainer",          # Distinct shard per Ray actor (no lock contention)
    config={"kl_coef": 0.02, "clip_ratio": 0.2},
)

for step in range(num_steps):
    # Nested dicts flatten automatically (e.g. "actor/kl", "critic/loss", "reward/mean")
    logger.log({"actor": {"kl": kl, "pg_loss": pg}, "reward": {"mean": r_mean}}, step=step)

    if step % 100 == 0:
        logger.run.log_text("samples/rollout", f"Prompt: {p}\nResponse: {resp}", step=step)

logger.finish()
```

---

## Custom PyTorch Loop

```python
import tinytrack

with tinytrack.init(project="gpt-tiny", id="exp-42", config={"lr": 3e-4, "bs": 64}) as run:
    for step, batch in enumerate(loader):
        loss = train_step(batch)
        run.log({"train/loss": loss, "train/lr": scheduler.get_last_lr()[0]}, step=step)
    run.summary({"best_val_loss": best_val})
```

---

## 1,000+ GPU Pretraining Patterns

`tinytrack` writes one append-only file per shard (`events/<shard>_a<attempt>.bin`), making it safe on shared NFS, Lustre, and GPFS without locks:

- **Default (`mode="rank0"`)** — Only global rank 0 writes scalar metrics; all other ranks receive a zero-overhead no-op `Run` object.
  ```python
  run = tinytrack.init(project="pretrain-70b", id="run-01", mode="rank0")
  ```
- **Per-node telemetry (`mode="per_node"`)** — `LOCAL_RANK == 0` on every node logs local system/GPU metrics into its own shard (`sys/<hostname>_a<attempt>.bin`) with zero cross-node contention.
  ```python
  run = tinytrack.init(project="pretrain-70b", id="run-01", mode="per_node")
  ```
- **Pipeline Parallelism (`enabled=...`)** — When the training loss lives on the **last** pipeline stage rather than global rank 0, pass an explicit `enabled` override:
  ```python
  is_last_pp_stage = (pp_rank == pp_world_size - 1) and (dp_rank == 0) and (tp_rank == 0)
  run = tinytrack.init(
      project="pretrain-70b",
      id="run-01",
      enabled=is_last_pp_stage,
      worker_id="pp-last",
  )
  ```

See [Distributed Training](distributed.md) for `torchrun`, SLURM, and OpenMPI environment variable details.

---

## Importing Existing W&B, TensorBoard & SwanLab Runs

Pull or convert existing runs from **Weights & Biases** (online API or offline `.wandb` LevelDB/protobuf + media), **TensorBoard** (`.tfevents` scalars + images), or **SwanLab** into a canonical, incrementally reused local cache (`~/.cache/tinytrack/imports/` by default — override via `--cache-dir <path>`, `TINYTRACK_CACHE_DIR`, `tt cache <path>`, or in-TUI `/cache <path>`, never cluttering `./runs` unless `--dir` is passed):

A TensorBoard log that grew since it was imported is read from where the last import stopped, and its new points are added at the end of the run: the points keep the time TensorBoard wrote them at.

A log written by HuggingFace `Trainer` holds its training arguments (the text summary `args`): they become the config of the run, as for a native or W&B run (`tt diff`, `/filter learning_rate=3e-4`, the Runs & Config table).

```bash
# TensorBoard .tfevents (single file or recursive logdir tree — pure Rust, zero TensorFlow dep)
tt tensorboard ./tb_logs                      # or `tt tb ./tb_logs`
tt convert tensorboard ./tb_logs/events.out.tfevents.1700000000.host --dir ./runs

# Weights & Biases (`tt convert`, `tt import`, and `tt pull` are aliases)
tt wandb my-entity/my-project
tt convert wandb my-entity/my-project/abc123
tt convert wandb https://wandb.ai/my-entity/my-project/runs/abc123
tt convert wandb ./wandb/run-20260101_120000-abc123     # offline .wandb + files/ directory

# SwanLab (uses SWANLAB_API_KEY or ~/.swanlab/.netrc)
tt swanlab my-user/my-project
tt convert swanlab my-user/my-project/exp-01
```

Inside `tt`, W&B runs load in **2 phases** (fast scalars appear first, followed by background media download with an optional confirmation modal & `Never ask again`). A W&B run that did not change since it was pulled is left alone: at each refresh only the list of runs is asked for, and the history of those that changed.

## Ad-Hoc CSV / TSV / JSONL Plotting (`tt view`)

Plot any tabular file or piped script output directly in the interactive terminal plotter:

```bash
tt view results.csv --x step --y reward,kl --group model --ema 0.8
python eval.py --jsonl | tt view - --x tokens --y acc --zoom 0
```

## AI Coding Agent Workflow (`tt skill`)

Print the built-in `SKILL.md` guide for Claude Code, OpenAI Codex, Antigravity, or Cursor:

```bash
tt skill
```

- **Auth**: W&B checks `WANDB_API_KEY` then `~/.netrc` (`api.wandb.ai`); SwanLab checks `SWANLAB_API_KEY` then `~/.swanlab/.netrc`. Optional self-hosted endpoints are supported via `WANDB_BASE_URL` and `SWANLAB_BASE_URL`.
- **Security**: API credentials are streamed via stdin (`curl -K -`) and never appear in `ps aux`. Pulled runs are encrypted at rest when `TINYTRACK_KEY_FILE` / `TINYTRACK_KEY` is configured.
