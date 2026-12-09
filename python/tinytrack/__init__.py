"""tinytrack: minimalist, encrypted, cluster-native experiment tracker."""

from __future__ import annotations

import atexit
import builtins
import json
import os
import secrets
import time
import weakref
from typing import Any, Mapping, Optional, Sequence

try:
    from tinytrack._native import PyWriter
except ImportError as _err:
    raise ImportError(
        "tinytrack._native extension is not compiled; install with "
        "`pip install .` or `maturin develop --release`"
    ) from _err

__all__ = [
    "Run",
    "Store",
    "SummaryWriter",
    "TinyTrackCallback",
    "VerlLogger",
    "finish",
    "flush",
    "init",
    "log",
    "log_image",
    "log_text",
    "log_video",
    "open",
    "summary",
    "wandb",
]

_ACTIVE_RUNS: "weakref.WeakSet[Run]" = weakref.WeakSet()
_DEFAULT_RUN: Optional["Run"] = None


def _atexit_flush() -> None:
    global _DEFAULT_RUN
    runs = list(_ACTIVE_RUNS)
    if _DEFAULT_RUN is not None and _DEFAULT_RUN not in runs:
        runs.append(_DEFAULT_RUN)
    _DEFAULT_RUN = None
    for run in runs:
        try:
            run.finish("finished")
        except Exception:
            pass


atexit.register(_atexit_flush)


def _env_int(names: Sequence[str], default: int) -> int:
    for name in names:
        val = os.environ.get(name)
        if val is not None and val.strip():
            try:
                return int(val.strip())
            except ValueError:
                pass
    return default


def _to_float(value: Any) -> float:
    if isinstance(value, bool):
        return float(int(value))
    if isinstance(value, (int, float)):
        return float(value)
    item = getattr(value, "item", None)
    if callable(item):
        return float(item())
    return float(value)


def _flatten_metrics(
    metrics: Mapping[str, Any], prefix: str = ""
) -> list[tuple[str, float]]:
    pairs: list[tuple[str, float]] = []
    for k, v in metrics.items():
        if v is None or isinstance(v, (str, bytes, bytearray)):
            continue
        key = f"{prefix}/{k}" if prefix else str(k)
        if isinstance(v, Mapping):
            pairs.extend(_flatten_metrics(v, prefix=key))
            continue
        try:
            pairs.append((key, _to_float(v)))
        except (TypeError, ValueError):
            continue
    return pairs


def _sanitize_shard(worker_id: str) -> str:
    cleaned = "".join(
        c if (c.isalnum() or c in ("-", "_")) else "_" for c in worker_id
    )
    return f"w_{cleaned or 'worker'}"


class Run:
    """Handle to a tinytrack run (or a zero-cost no-op on non-logging ranks)."""

    def __init__(
        self,
        writer: Optional[PyWriter],
        *,
        project: str,
        run_id: str,
        dir: str,
        shard: str,
        rank: int,
        local_rank: int,
        world_size: int,
    ) -> None:
        self._writer = writer
        self._finished = writer is None
        self._next_step = 0
        self.enabled = writer is not None
        self.project = project
        self.id = run_id
        self.dir = dir
        self.shard = shard
        self.rank = rank
        self.local_rank = local_rank
        self.world_size = world_size
        self.run_dir: Optional[str] = writer.run_dir_name() if writer is not None else None
        if writer is not None:
            _ACTIVE_RUNS.add(self)

    def _resolve_step(self, step: Optional[int]) -> int:
        if step is None:
            s = self._next_step
            self._next_step = s + 1
            return s
        s = int(step)
        self._next_step = max(self._next_step, s + 1)
        return s

    def log(self, metrics: Mapping[str, Any], step: Optional[int] = None) -> None:
        if self._writer is None or self._finished:
            return
        pairs = _flatten_metrics(metrics)
        if pairs:
            self._writer.log_scalars(self._resolve_step(step), pairs)

    def log_text(self, name: str, text: str, step: Optional[int] = None) -> None:
        if self._writer is None or self._finished:
            return
        self._writer.log_media(
            self._resolve_step(step), str(name), "text/plain", str(text).encode("utf-8")
        )

    def log_image(
        self,
        name: str,
        data: bytes,
        step: Optional[int] = None,
        mime: str = "image/png",
    ) -> None:
        if self._writer is None or self._finished:
            return
        self._writer.log_media(self._resolve_step(step), str(name), str(mime), bytes(data))

    def log_video(
        self,
        name: str,
        data_or_path: Any,
        step: Optional[int] = None,
        mime: Optional[str] = None,
    ) -> None:
        if self._writer is None or self._finished:
            return
        inferred = mime
        if isinstance(data_or_path, (bytes, bytearray, memoryview)):
            raw = bytes(data_or_path)
            inferred = inferred or "video/mp4"
        elif isinstance(data_or_path, (str, os.PathLike)):
            p = os.fspath(data_or_path)
            if inferred is None:
                lower = str(p).lower()
                if lower.endswith(".gif"):
                    inferred = "image/gif"
                elif lower.endswith(".webm"):
                    inferred = "video/webm"
                else:
                    inferred = "video/mp4"
            with builtins.open(p, "rb") as f:
                raw = f.read()
        else:
            raise TypeError(f"unsupported video data type: {type(data_or_path).__name__}")
        self._writer.log_media(self._resolve_step(step), str(name), str(inferred), raw)

    def summary(self, metrics: Mapping[str, Any]) -> None:
        if self._writer is None or self._finished:
            return
        self._writer.set_summary(json.dumps(dict(metrics), default=str))

    def flush(self) -> None:
        if self._writer is None or self._finished:
            return
        self._writer.flush()

    def finish(self, state: str = "finished") -> None:
        global _DEFAULT_RUN
        if _DEFAULT_RUN is self:
            _DEFAULT_RUN = None
        if self._writer is None or self._finished:
            return
        self._finished = True
        _ACTIVE_RUNS.discard(self)
        self._writer.finish(state)

    def __del__(self) -> None:
        try:
            if not getattr(self, "_finished", True):
                self.finish("finished")
        except Exception:
            pass

    def __enter__(self) -> "Run":
        return self

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> bool:
        if exc_type is None:
            state = "finished"
        elif issubclass(exc_type, KeyboardInterrupt):
            state = "preempted"
        else:
            state = "crashed"
        self.finish(state)
        return False


def init(
    dir: Optional[str] = None,
    project: str = "default",
    id: Optional[str] = None,
    config: Optional[Mapping[str, Any]] = None,
    tags: Optional[Sequence[str]] = None,
    mode: str = "rank0",
    enabled: Optional[bool] = None,
    worker_id: Optional[str] = None,
    key_file: Optional[str] = None,
    encrypt: Optional[bool] = None,
    flush_secs: float = 2.0,
) -> Run:
    """Initialize a tinytrack run (returns a no-op Run on non-logging ranks)."""
    if mode not in ("rank0", "per_node", "all_ranks"):
        raise ValueError(f"invalid mode {mode!r}; expected 'rank0', 'per_node', or 'all_ranks'")

    rank = _env_int(("RANK", "SLURM_PROCID", "OMPI_COMM_WORLD_RANK"), 0)
    local_rank = _env_int(("LOCAL_RANK", "SLURM_LOCALID", "OMPI_COMM_WORLD_LOCAL_RANK"), 0)
    world_size = _env_int(("WORLD_SIZE", "SLURM_NTASKS", "OMPI_COMM_WORLD_SIZE"), 1)

    if enabled is not None:
        is_enabled = bool(enabled)
    elif mode == "rank0":
        is_enabled = rank == 0
    elif mode == "per_node":
        is_enabled = rank == 0 or local_rank == 0
    else:  # "all_ranks"
        is_enabled = True

    root_dir = str(dir or os.environ.get("TINYTRACK_DIR") or "./runs")
    run_id = id if id is not None else f"{time.strftime('%Y%m%d-%H%M%S')}-{secrets.token_hex(4)}"
    shard = _sanitize_shard(worker_id) if worker_id is not None else f"r{rank:04d}"

    if not is_enabled:
        run = Run(
            None,
            project=project,
            run_id=run_id,
            dir=root_dir,
            shard=shard,
            rank=rank,
            local_rank=local_rank,
            world_size=world_size,
        )
        _set_default_run(run)
        return run

    config_json = json.dumps(dict(config) if config is not None else {}, default=str)
    tag_list = [str(t) for t in (tags or ())]
    flush_ms = max(1, int(flush_secs * 1000))
    write_meta = (rank == 0) or (enabled is True) or (worker_id is not None)

    writer = PyWriter.open(
        root_dir=root_dir,
        project=project,
        run_id=run_id,
        shard=shard,
        config_json=config_json,
        tags=tag_list,
        key_file=str(key_file) if key_file is not None else None,
        encrypt=encrypt,
        flush_interval_ms=flush_ms,
        write_meta=write_meta,
    )
    run = Run(
        writer,
        project=project,
        run_id=run_id,
        dir=root_dir,
        shard=shard,
        rank=rank,
        local_rank=local_rank,
        world_size=world_size,
    )
    _set_default_run(run)
    return run


def _set_default_run(run: Run) -> None:
    global _DEFAULT_RUN
    _DEFAULT_RUN = run


def _require_active_run() -> Run:
    if _DEFAULT_RUN is None:
        raise RuntimeError("no active tinytrack run; call tinytrack.init() first")
    return _DEFAULT_RUN


def log(metrics: Mapping[str, Any], step: Optional[int] = None) -> None:
    """Log scalar metrics to the active run (created via `tinytrack.init`)."""
    _require_active_run().log(metrics, step=step)


def log_text(name: str, text: str, step: Optional[int] = None) -> None:
    """Log UTF-8 text media to the active run."""
    _require_active_run().log_text(name, text, step=step)


def log_image(
    name: str,
    data: bytes,
    step: Optional[int] = None,
    mime: str = "image/png",
) -> None:
    """Log image bytes to the active run."""
    _require_active_run().log_image(name, data, step=step, mime=mime)


def log_video(
    name: str,
    data_or_path: Any,
    step: Optional[int] = None,
    mime: Optional[str] = None,
) -> None:
    """Log video bytes or file path to the active run."""
    _require_active_run().log_video(name, data_or_path, step=step, mime=mime)


def summary(metrics: Mapping[str, Any]) -> None:
    """Update summary metrics on the active run."""
    _require_active_run().summary(metrics)


def flush() -> None:
    """Flush buffered records on the active run (no-op if no run is active)."""
    if _DEFAULT_RUN is not None:
        _DEFAULT_RUN.flush()


def finish(state: str = "finished") -> None:
    """Finish and close the active run (idempotent no-op if no run is active)."""
    if _DEFAULT_RUN is not None:
        _DEFAULT_RUN.finish(state)


class Store:
    """Read/query handle over a tinytrack runs directory (encrypted or plaintext)."""

    def __init__(self, native_store: Any, dir: str) -> None:
        self._store = native_store
        self.dir = dir

    def refresh(self) -> None:
        self._store.refresh()

    def runs(self) -> list[dict[str, Any]]:
        return json.loads(self._store.list_runs_json())

    def series(
        self,
        metric: str,
        runs: Optional[Sequence[str]] = None,
        ema: float = 0.0,
        max_points: int = 1000,
        show_preempted: bool = False,
    ) -> dict[str, list[dict[str, Any]]]:
        all_runs = self.runs()
        if runs is None:
            run_dirs = [r["run_dir"] for r in all_runs if metric in r.get("metrics", ())]
        else:
            by_id = {r["id"]: r["run_dir"] for r in all_runs}
            run_dirs = [by_id.get(q, q) for q in runs]
        raw = self._store.query_series_json(
            run_dirs,
            str(metric),
            int(max_points),
            float(ema),
            bool(show_preempted),
        )
        return json.loads(raw)

    def export_tsv(
        self,
        metric: str,
        path: str,
        runs: Optional[Sequence[str]] = None,
        ema: float = 0.0,
        show_preempted: bool = False,
    ) -> str:
        data = self.series(
            metric,
            runs=runs,
            ema=ema,
            max_points=0,
            show_preempted=show_preempted,
        )
        out_path = os.path.expanduser(str(path))
        parent = os.path.dirname(out_path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        with builtins.open(out_path, "w", encoding="utf-8") as f:
            f.write("run\tstep\twall_ms\tvalue\n")
            for run_dir, pts in data.items():
                for p in pts:
                    f.write(f"{run_dir}\t{p['step']}\t{p['wall_ms']}\t{p['value']}\n")
        return out_path


def open(dir: Optional[str] = None, key_file: Optional[str] = None) -> Store:
    """Open a tinytrack runs directory for programmatic reading, querying, and exporting."""
    from tinytrack._native import PyStore

    root_dir = str(dir or os.environ.get("TINYTRACK_DIR") or "./runs")
    native = PyStore.open(
        root_dir=root_dir,
        key_file=str(key_file) if key_file is not None else None,
    )
    return Store(native, dir=root_dir)


def __getattr__(name: str) -> Any:
    if name in ("SummaryWriter", "TinyTrackCallback", "VerlLogger", "wandb"):
        from tinytrack import integrations

        return getattr(integrations, name)
    raise AttributeError(f"module 'tinytrack' has no attribute {name!r}")


def _cli_main() -> None:
    import sys
    from tinytrack._native import run_cli

    sys.exit(int(run_cli(list(sys.argv))))
