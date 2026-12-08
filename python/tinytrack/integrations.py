"""Drop-in integrations for HuggingFace Trainer / TRL and verl / Ray RL loops."""

from __future__ import annotations

from typing import Any, Mapping, Optional, Sequence

import tinytrack

try:
    from transformers import TrainerCallback as _TrainerCallbackBase
except Exception:
    _TrainerCallbackBase = object

__all__ = ["TinyTrackCallback", "VerlLogger"]


class TinyTrackCallback(_TrainerCallbackBase):
    """Drop-in callback for HuggingFace Trainer and TRL (SFT/DPO/GRPO/PPO)."""

    def __init__(
        self,
        *,
        run: Optional[tinytrack.Run] = None,
        **init_kwargs: Any,
    ) -> None:
        self.run: Optional[tinytrack.Run] = run
        self._owns_run = run is None
        self._init_kwargs = dict(init_kwargs)

    def on_train_begin(self, args: Any, state: Any, control: Any, **kwargs: Any) -> Any:
        if self.run is None:
            kw = dict(self._init_kwargs)
            if "config" not in kw and hasattr(args, "to_dict"):
                try:
                    kw["config"] = args.to_dict()
                except Exception:
                    pass
            self.run = tinytrack.init(**kw)
        return control

    def on_log(
        self,
        args: Any,
        state: Any,
        control: Any,
        logs: Optional[Mapping[str, Any]] = None,
        **kwargs: Any,
    ) -> Any:
        if self.run is not None and logs:
            step = int(getattr(state, "global_step", 0))
            self.run.log(logs, step=step)
        return control

    def on_train_end(self, args: Any, state: Any, control: Any, **kwargs: Any) -> Any:
        if self._owns_run and self.run is not None:
            self.run.finish("finished")
        return control


class VerlLogger:
    """Thin logger adapter for verl and Ray RL training loops."""

    def __init__(
        self,
        *,
        run: Optional[tinytrack.Run] = None,
        project: str = "verl",
        id: Optional[str] = None,
        config: Optional[Mapping[str, Any]] = None,
        tags: Optional[Sequence[str]] = None,
        worker_id: Optional[str] = None,
        **init_kwargs: Any,
    ) -> None:
        self._owns_run = run is None
        self.run: tinytrack.Run = (
            run
            if run is not None
            else tinytrack.init(
                project=project,
                id=id,
                config=config,
                tags=tags,
                worker_id=worker_id,
                **init_kwargs,
            )
        )

    def log(self, data: Mapping[str, Any], step: int) -> None:
        self.run.log(data, step=step)

    def log_text(self, name: str, text: str, step: int) -> None:
        self.run.log_text(name, text, step=step)

    def summary(self, metrics: Mapping[str, Any]) -> None:
        self.run.summary(metrics)

    def flush(self) -> None:
        self.run.flush()

    def finish(self, state: str = "finished") -> None:
        if self._owns_run:
            self.run.finish(state)

    def __enter__(self) -> "VerlLogger":
        return self

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> bool:
        if self._owns_run:
            return self.run.__exit__(exc_type, exc_val, exc_tb)
        return False
