"""Drop-in integrations for HuggingFace Trainer / TRL, verl / Ray, W&B, and TensorBoard."""

from __future__ import annotations

import io
import os
from typing import Any, Mapping, Optional, Sequence

import tinytrack

try:
    from transformers import TrainerCallback as _TrainerCallbackBase
except Exception:
    _TrainerCallbackBase = object

__all__ = ["SummaryWriter", "TinyTrackCallback", "VerlLogger", "Video", "wandb"]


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


class _AttrDict(dict):
    def __getattr__(self, key: str) -> Any:
        try:
            return self[key]
        except KeyError as err:
            raise AttributeError(key) from err

    def __setattr__(self, key: str, value: Any) -> None:
        self[key] = value


class _SummaryProxy(dict):
    def __init__(self, run: tinytrack.Run) -> None:
        super().__init__()
        self._run = run

    def __setitem__(self, key: str, value: Any) -> None:
        super().__setitem__(key, value)
        self._run.summary(dict(self))

    def update(self, *args: Any, **kwargs: Any) -> None:
        super().update(*args, **kwargs)
        self._run.summary(dict(self))


class _WandbImage:
    """Drop-in replacement for `wandb.Image`."""

    def __init__(self, data: Any, caption: Optional[str] = None, mime: str = "image/png") -> None:
        self.caption = caption
        self.mime = mime
        if isinstance(data, (bytes, bytearray)):
            self.data = bytes(data)
        elif hasattr(data, "save"):
            buf = io.BytesIO()
            data.save(buf, format="PNG")
            self.data = buf.getvalue()
        else:
            raise TypeError(f"unsupported wandb.Image data type: {type(data).__name__}")


class Video:
    """Drop-in replacement for `wandb.Video` (accepts bytes or file path)."""

    def __init__(
        self,
        data_or_path: Any,
        caption: Optional[str] = None,
        format: Optional[str] = None,
        mime: Optional[str] = None,
    ) -> None:
        self.caption = caption
        self.data_or_path = data_or_path
        if mime is not None:
            self.mime: Optional[str] = mime
        elif format is not None:
            fmt = format.lower().lstrip(".")
            self.mime = "image/gif" if fmt == "gif" else f"video/{fmt}"
        else:
            self.mime = None


class _WandbRun:
    """Drop-in run handle returned by `from tinytrack import wandb; wandb.init(...)`."""

    def __init__(
        self,
        run: tinytrack.Run,
        config: Optional[Mapping[str, Any]],
        shim: "_WandbShim",
    ) -> None:
        self._run = run
        self._shim = shim
        self._step = 0
        self.id = run.id
        self.name = run.id
        self.project = run.project
        self.dir = run.dir
        self.config = _AttrDict(dict(config) if config else {})
        self.summary = _SummaryProxy(run)

    def log(self, data: Mapping[str, Any], step: Optional[int] = None, commit: bool = True) -> None:
        if step is None:
            cur_step = self._step
            if commit:
                self._step += 1
        else:
            cur_step = int(step)
            if commit and cur_step >= self._step:
                self._step = cur_step + 1

        scalars: dict[str, Any] = {}
        for k, v in data.items():
            if isinstance(v, _WandbImage):
                self._run.log_image(str(k), v.data, step=cur_step, mime=v.mime)
            elif isinstance(v, Video):
                self._run.log_video(str(k), v.data_or_path, step=cur_step, mime=v.mime)
            else:
                scalars[k] = v
        if scalars:
            self._run.log(scalars, step=cur_step)

    def finish(self, exit_code: int = 0) -> None:
        state = "finished" if exit_code == 0 else "crashed"
        self._run.finish(state)
        if self._shim.run is self:
            self._shim.run = None

    def __enter__(self) -> "_WandbRun":
        return self

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> bool:
        self._run.__exit__(exc_type, exc_val, exc_tb)
        if self._shim.run is self:
            self._shim.run = None
        return False


class _WandbShim:
    """1-line W&B drop-in: replace `import wandb` with `from tinytrack import wandb`."""

    Image = _WandbImage
    Video = Video

    def __init__(self) -> None:
        self.run: Optional[_WandbRun] = None
        self.config: _AttrDict = _AttrDict()
        self.summary: dict[str, Any] = {}

    def init(
        self,
        project: str = "default",
        name: Optional[str] = None,
        id: Optional[str] = None,
        config: Optional[Mapping[str, Any]] = None,
        tags: Optional[Sequence[str]] = None,
        dir: Optional[str] = None,
        resume: Any = None,
        mode: str = "rank0",
        **kwargs: Any,
    ) -> _WandbRun:
        run_id = id or name
        enabled = False if mode == "disabled" else kwargs.pop("enabled", None)
        tt_mode = mode if mode in ("rank0", "per_node", "all_ranks") else "rank0"
        run = tinytrack.init(
            dir=dir,
            project=project,
            id=run_id,
            config=config,
            tags=tags,
            mode=tt_mode,
            enabled=enabled,
            **{
                k: v
                for k, v in kwargs.items()
                if k in ("worker_id", "key_file", "encrypt", "flush_secs")
            },
        )
        wrapped = _WandbRun(run, config=config, shim=self)
        self.run = wrapped
        self.config = wrapped.config
        self.summary = wrapped.summary
        return wrapped

    def log(self, data: Mapping[str, Any], step: Optional[int] = None, commit: bool = True) -> None:
        if self.run is None:
            self.init()
        assert self.run is not None
        self.run.log(data, step=step, commit=commit)

    def finish(self, exit_code: int = 0) -> None:
        if self.run is not None:
            self.run.finish(exit_code=exit_code)


wandb = _WandbShim()


class SummaryWriter:
    """Drop-in replacement for `torch.utils.tensorboard.SummaryWriter`."""

    def __init__(
        self,
        log_dir: Optional[str] = None,
        comment: str = "",
        project: str = "tensorboard",
        id: Optional[str] = None,
        dir: Optional[str] = None,
        **kwargs: Any,
    ) -> None:
        self.log_dir = log_dir
        root_dir = dir
        run_id = id
        if log_dir:
            norm = os.path.normpath(os.path.expanduser(log_dir))
            if root_dir is None:
                root_dir = os.path.dirname(norm) or "./runs"
            if run_id is None:
                base = os.path.basename(norm)
                run_id = f"{base}{comment}" if comment else base
        elif comment and run_id is None:
            run_id = comment.lstrip("_")

        self._steps: dict[str, int] = {}
        self.run = tinytrack.init(
            dir=root_dir,
            project=project,
            id=run_id,
            **{
                k: v
                for k, v in kwargs.items()
                if k in ("config", "tags", "mode", "enabled", "worker_id", "key_file", "encrypt", "flush_secs")
            },
        )

    def _next_step(self, tag: str, global_step: Optional[int]) -> int:
        if global_step is not None:
            step = int(global_step)
            self._steps[tag] = step + 1
            return step
        step = self._steps.get(tag, 0)
        self._steps[tag] = step + 1
        return step

    def add_scalar(
        self,
        tag: str,
        scalar_value: Any,
        global_step: Optional[int] = None,
        walltime: Optional[float] = None,
    ) -> None:
        step = self._next_step(tag, global_step)
        self.run.log({tag: scalar_value}, step=step)

    def add_scalars(
        self,
        main_tag: str,
        tag_scalar_dict: Mapping[str, Any],
        global_step: Optional[int] = None,
        walltime: Optional[float] = None,
    ) -> None:
        step = self._next_step(main_tag, global_step)
        self.run.log({f"{main_tag}/{k}": v for k, v in tag_scalar_dict.items()}, step=step)

    def add_hparams(
        self,
        hparam_dict: Mapping[str, Any],
        metric_dict: Mapping[str, Any],
        **kwargs: Any,
    ) -> None:
        merged = dict(hparam_dict)
        merged.update(metric_dict)
        self.run.summary(merged)
        if metric_dict:
            self.run.log(metric_dict, step=0)

    def add_text(
        self,
        tag: str,
        text_string: str,
        global_step: Optional[int] = None,
        walltime: Optional[float] = None,
    ) -> None:
        step = self._next_step(tag, global_step)
        self.run.log_text(tag, text_string, step=step)

    def flush(self) -> None:
        self.run.flush()

    def close(self) -> None:
        self.run.finish("finished")

    def __enter__(self) -> "SummaryWriter":
        return self

    def __exit__(self, exc_type: Any, exc_val: Any, exc_tb: Any) -> bool:
        return self.run.__exit__(exc_type, exc_val, exc_tb)
