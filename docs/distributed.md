# Distributed Training & Preemption

`tinytrack` has zero dependency on SLURM, NCCL, or a central database. It works identically on a laptop, a single multi-GPU node, or a multi-node cluster.

## Environment Auto-Detection

`tinytrack.init()` resolves distributed coordinates in this order:

1. `RANK` → `SLURM_PROCID` → `OMPI_COMM_WORLD_RANK` → `0`
2. `LOCAL_RANK` → `SLURM_LOCALID` → `OMPI_COMM_WORLD_LOCAL_RANK` → `0`
3. `WORLD_SIZE` → `SLURM_NTASKS` → `OMPI_COMM_WORLD_SIZE` → `1`

## Logging Modes

- **`mode="rank0"` (default):** Only global `rank == 0` writes `events/r0000_a*.bin`. All other ranks get a zero-cost no-op handle.
- **`mode="per_node"`:** Global `rank == 0` logs scalars; `local_rank == 0` on every node logs hardware telemetry to `sys/<hostname>_a*.bin` so you can spot straggler nodes or thermal throttling across the whole cluster.
- **`mode="all_ranks"`:** Every rank writes its own `events/r{rank:04}_a*.bin`. Zero file contention.
- **Custom (`enabled=...`, `worker_id=...`):**
  - **Pipeline Parallelism:** Pass `enabled=(dp_rank == 0 and tp_rank == 0 and is_last_pp_stage)`.
  - **Async RL / Ray / Actors:** Pass `worker_id="actor-12"` so each worker writes `events/w_actor-12_a*.bin`.

## Fork Safety (`DataLoader` Workers)

Background threads do not survive `os.fork()`. The Rust `Writer` records the `pid` that created it; if a forked child process calls `log()`, it immediately returns without touching the channel or file descriptor.

## Preemption & Resume

1. Pass a deterministic `id` (e.g., `id="llama8b-lr3e4"`).
2. On start, `tinytrack` scans `events/` for the highest attempt index for this shard and opens `a(N+1)` (e.g., `r0000_a0002.bin`). Previous attempt files are never mutated.
3. If the resumed job restarts from an earlier checkpoint (e.g., Attempt 1 reached step `10,500`, Attempt 2 resumes at step `10,000`), `tinytrack`'s reader stitches attempts using **last-attempt-wins**:
   - Points in attempt `k` with `step >= first_step(attempt k+1)` are masked by default.
   - Curves stay continuous with zero sawtooth artifacts.
   - Pass `--show-preempted` (or `/preempted` in `tt`) to inspect the discarded pre-crash tail.
