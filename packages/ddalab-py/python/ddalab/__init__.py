"""Delay differential analysis (DDA) of neurophysiological recordings, from Python.

`read` opens a recording; `run` analyzes a file, a `Recording`, an MNE `Raw` or a NumPy array of shape
(channels, samples). Both use the engine, defaults and result document of the `ddalab run` command, which this package
also installs.

    import ddalab
    result = ddalab.run("sub-01_eeg.edf", variants=["ST", "CT"], wl=200, ws=100)
    result.variants["ST"].q          # (channels, windows)
    result.window_centers            # seconds
    result.save("result.json")       # the document `ddalab run -o result.json` writes

`classify` finds the DDA model that separates labeled segments best and trains its classifier; `predict` applies it.
"""

from __future__ import annotations

import json
import os
from dataclasses import dataclass
from functools import cached_property
from typing import TYPE_CHECKING, Any, Optional, Sequence, Tuple, Union

from . import _core

# NumPy is imported where an array is made: the `ddalab` command imports this package and starts without it.
if TYPE_CHECKING:
    import numpy as np

__version__: str = _core.__version__
__all__ = [
    "Recording",
    "Result",
    "VariantResult",
    "classify",
    "classify_arrays",
    "delay_landscape",
    "detect",
    "group",
    "predict",
    "predict_arrays",
    "quality",
    "read",
    "run",
    "__version__",
]

PathLike = Union[str, "os.PathLike[str]"]


@dataclass(frozen=True)
class Recording:
    """A recording as `ddalab` reads it: its analysis channels in SI units (volts for EEG)."""

    path: str
    data: np.ndarray
    """(channels, samples)."""
    sfreq: float
    ch_names: list
    events: list
    """Annotations: dicts with onset_s, duration_s, label and source."""
    info: dict
    """Format, all channels, sample count, duration and the reader's warnings."""
    reference: Optional[str] = None
    """The reference it was read with (`read`), which `run` on it applies again."""
    electrodes: Optional[str] = None


@dataclass(frozen=True)
class VariantResult:
    """One variant's arrays. Rows are channels, channel pairs or directed pairs (`row_labels`); columns are windows."""

    id: str
    label: str
    row_labels: list
    q: np.ndarray
    fit_error: Optional[np.ndarray]
    coefficients: Optional[np.ndarray]
    """(coefficients, rows, windows) when the engine fills them."""

    def to_dataframe(self, window_centers: Any, *, metric: str = "q") -> Any:
        """Returns this variant's matrix as a labeled `pandas.DataFrame` (index=`row_labels`, columns=`time_s`).

        `metric` selects `"q"` (default) or `"fit_error"`. Requires optional `pandas`.
        """
        try:
            import pandas as pd
        except ImportError as exc:
            raise ImportError("pandas is required for to_dataframe(); install it with `pip install pandas`") from exc

        if metric == "q":
            values = self.q
        elif metric == "fit_error":
            if self.fit_error is None:
                raise ValueError(f"variant {self.id!r} has no fit_error array")
            values = self.fit_error
        else:
            raise ValueError(f"unknown metric {metric!r}: expected 'q' or 'fit_error'")
        return pd.DataFrame(
            values,
            index=pd.Index(self.row_labels, name="row"),
            columns=pd.Index(window_centers, name="time_s"),
        )

    def to_xarray(self, window_centers: Any) -> Any:
        """Returns this variant as a labeled `xarray.Dataset` indexed by `('row', 'time_s')`.

        Includes `q`, plus `fit_error` and `coefficients` when present. Requires optional `xarray`.
        """
        try:
            import xarray as xr
        except ImportError as exc:
            raise ImportError("xarray is required for to_xarray(); install it with `pip install xarray`") from exc

        data_vars: dict[str, Any] = {"q": (("row", "time_s"), self.q)}
        coords: dict[str, Any] = {"row": list(self.row_labels), "time_s": window_centers}
        if self.fit_error is not None:
            data_vars["fit_error"] = (("row", "time_s"), self.fit_error)
        if self.coefficients is not None:
            data_vars["coefficients"] = (("coefficient", "row", "time_s"), self.coefficients)
            coords["coefficient"] = list(range(self.coefficients.shape[0]))
        return xr.Dataset(
            data_vars,
            coords=coords,
            attrs={"variant": self.id, "label": self.label},
        )


class Result:
    """A finished run: the arrays of each variant and the result document `ddalab run` writes."""

    def __init__(self, analysis: Any) -> None:
        self._analysis = analysis
        self.variants = {
            id_: VariantResult(id_, label, rows, q, fit_error, coefficients)
            for id_, label, rows, q, fit_error, coefficients in analysis.variants()
        }
        self.window_centers: np.ndarray = analysis.window_centers()
        self.warnings: list = analysis.warnings

    @cached_property
    def document(self) -> dict:
        """The result document, as JSON would read it: non-finite values are None."""
        return json.loads(self._analysis.document_json())

    def save(self, path: PathLike, *, compact: bool = False) -> None:
        """Writes the result document as `ddalab run -o path` does."""
        self._analysis.save(os.fspath(path), compact)

    def _resolve_variant(self, variant: Optional[str]) -> VariantResult:
        if variant is not None:
            if variant not in self.variants:
                avail = ", ".join(self.variants)
                raise KeyError(f"variant {variant!r} not in result (available: {avail})")
            return self.variants[variant]
        if len(self.variants) == 1:
            return next(iter(self.variants.values()))
        avail = ", ".join(self.variants)
        raise ValueError(f"result has multiple variants ({avail}); specify variant=...")

    def to_dataframe(self, variant: Optional[str] = None, *, metric: str = "q") -> Any:
        """Returns a labeled `pandas.DataFrame` for `variant` (or the sole variant). Requires `pandas`."""
        return self._resolve_variant(variant).to_dataframe(self.window_centers, metric=metric)

    def to_xarray(self, variant: Optional[str] = None) -> Any:
        """Returns a labeled `xarray.Dataset` for `variant` (or the sole variant). Requires `xarray`."""
        return self._resolve_variant(variant).to_xarray(self.window_centers)

    def to_mne(self, variant: Optional[str] = None, *, metric: str = "q") -> Any:
        """Returns this result's variant time series as an `mne.io.RawArray`.

        Sets channel names from `row_labels`, derives `sfreq` from `window_centers`, and attaches an MNE
        `DigMontage` whenever 3D `channel_coords` are present in the result document. Requires optional `mne`.
        """
        try:
            import mne
        except ImportError as exc:
            raise ImportError("mne is required for to_mne(); install it with `pip install mne`") from exc
        import numpy as np

        var = self._resolve_variant(variant)
        if metric == "q":
            values = np.asarray(var.q, dtype=np.float64)
        elif metric == "fit_error":
            if var.fit_error is None:
                raise ValueError(f"variant {var.id!r} has no fit_error array")
            values = np.asarray(var.fit_error, dtype=np.float64)
        else:
            raise ValueError(f"unknown metric {metric!r}: expected 'q' or 'fit_error'")

        centers = np.asarray(self.window_centers, dtype=np.float64)
        if centers.size >= 2:
            dt = float(np.median(np.diff(centers)))
            sfreq = 1.0 / dt if dt > 0 else 1.0
        else:
            sfreq = 1.0

        ch_names = [str(lbl) for lbl in var.row_labels]
        info = mne.create_info(ch_names=ch_names, sfreq=sfreq, ch_types="misc")
        raw = mne.io.RawArray(values, info, verbose=False)

        coords = self.document.get("channel_coords")
        if isinstance(coords, dict):
            ch_pos = {}
            for name in ch_names:
                xyz = coords.get(name)
                if isinstance(xyz, (list, tuple)) and len(xyz) == 3:
                    ch_pos[name] = np.asarray(xyz, dtype=np.float64)
            if ch_pos:
                montage = mne.channels.make_dig_montage(ch_pos=ch_pos, coord_frame="head")
                raw.set_montage(montage, on_missing="ignore", verbose=False)
        return raw

    def __repr__(self) -> str:
        shapes = ", ".join(f"{k} {v.q.shape}" for k, v in self.variants.items())
        return f"<ddalab.Result {shapes}>"


def read(
    path: PathLike,
    *,
    sfreq: Optional[float] = None,
    reference: Optional[str] = None,
    electrodes: Optional[PathLike] = None,
) -> Recording:
    """Opens the recording at `path` (EDF, BDF, BrainVision, EEGLAB, FIFF, NWB, CSV or ASCII) with its BIDS sidecars.

    `sfreq` is the sample rate of a text recording without a time column. `reference` re-references the analysis
    channels as `ddalab --reference` does: "average", "bipolar", "laplacian" (positions from `electrodes`, a TSV, or the
    subject's *_electrodes.tsv beside the recording) or the path of a montage TSV.
    """
    path = os.fspath(path)
    electrodes = os.fspath(electrodes) if electrodes is not None else None
    info, data, events = _core.read(path, sfreq, _reference(reference), electrodes)
    info = json.loads(info)
    names = [info["channels"][i]["label"] for i in _analysis_channels(info)]
    return Recording(
        path, data, float(info["sample_rate_hz"]), names, json.loads(events), info, _reference(reference), electrodes
    )


TEXT_FORMATS = ("CSV", "ASCII")

# MNE's data channel types: an MNE Raw is analyzed on these, without the channels info["bads"] marks, as a file is on
# its signal channels without the BIDS bad ones. Stimulus, misc and other channels are left out.
DATA_TYPES = {"eeg", "seeg", "ecog", "dbs", "mag", "grad", "csd", "hbo", "hbr"}


def _raw_data(raw: Any) -> "tuple[np.ndarray, list]":
    """The data channels of an MNE Raw that are not marked bad, and their names."""
    names = list(raw.ch_names)
    types = raw.get_channel_types() if hasattr(raw, "get_channel_types") else ["eeg"] * len(names)
    bads = set(raw.info.get("bads", []) if hasattr(raw.info, "get") else [])
    picks = [i for i, (name, kind) in enumerate(zip(names, types)) if kind in DATA_TYPES and name not in bads]
    if not picks:
        raise ValueError("the Raw has no data channel that is not marked bad")
    return raw.get_data(picks=picks), [names[i] for i in picks]


def _reference(reference: Optional[Any]) -> Optional[str]:
    """`reference` as `--reference` takes it: a keyword or a montage path."""
    return os.fspath(reference) if reference is not None else None


def _analysis_channels(info: dict) -> list:
    rate = info["sample_rate_hz"]
    return [
        i
        for i, c in enumerate(info["channels"])
        if c["kind"] == "Signal" and c["sample_rate_hz"] == rate
    ]


def run(
    source: Any,
    *,
    variants: Optional[Sequence[str]] = None,
    wl: Optional[int] = None,
    wl_s: Optional[float] = None,
    ws: Optional[int] = None,
    ws_s: Optional[float] = None,
    delays: Optional[Sequence[int]] = None,
    delays_ms: Optional[Sequence[float]] = None,
    model: Optional[Sequence[int]] = None,
    dm: Optional[int] = None,
    order: Optional[int] = None,
    nr_tau: Optional[int] = None,
    channels: Optional[Sequence[int]] = None,
    start: Optional[float] = None,
    end: Optional[float] = None,
    ct_pairs: Optional[Sequence[Tuple[int, int]]] = None,
    cd_pairs: Optional[Sequence[Tuple[int, int]]] = None,
    sfreq: Optional[float] = None,
    ch_names: Optional[Sequence[str]] = None,
    device: Optional[str] = None,
    reference: Optional[str] = None,
    electrodes: Optional[PathLike] = None,
    highpass: Optional[float] = None,
    lowpass: Optional[float] = None,
    notch: Optional[float] = None,
) -> Result:
    """Runs DDA on `source` as `ddalab run` does; a parameter left None takes the command's default.

    `source` is a path, a `Recording` (its file is read again), an MNE `Raw` (anything with `get_data()`, `info["sfreq"]`
    and `ch_names`) or an array of shape (channels, samples) with `sfreq` and optional `ch_names`. `channels` index the
    analysis channels; `start` and `end` are seconds; pairs index `channels`. `reference` and `electrodes` re-reference
    the channels first, as in `read`, and `channels` then count the derived ones. Raises ValueError for a request or
    input the command refuses.
    """
    import numpy as np

    data = None
    if isinstance(source, (str, os.PathLike)):
        file = os.fspath(source)
    elif isinstance(source, Recording):
        file = source.path
        if reference is None:
            reference, electrodes = source.reference, source.electrodes
        # A text recording's rate is the one `read` was given (or found); other formats carry their own.
        if sfreq is None and source.info["format"] in TEXT_FORMATS:
            sfreq = source.sfreq
    elif hasattr(source, "get_data") and hasattr(source, "info"):
        data, ch_names = _raw_data(source)
        sfreq = float(source.info["sfreq"])
        file = "raw"
    else:
        data = source
        file = "array"
    if data is None and ch_names is not None:
        raise ValueError("ch_names names the rows of an array; a file names its own channels")
    if data is not None:
        data = np.ascontiguousarray(data, dtype=np.float64)
        if data.ndim != 2:
            raise ValueError(f"data has shape {data.shape}: pass a 2-D array of shape (channels, samples)")
        if data.shape[0] > data.shape[1]:
            raise ValueError(
                f"data has shape {data.shape}, more channels than samples: pass it as (channels, samples)"
            )
        if sfreq is None:
            raise ValueError("an array needs its sample rate: pass sfreq=")
        if ch_names is not None and len(ch_names) != data.shape[0]:
            raise ValueError(f"{len(ch_names)} ch_names for {data.shape[0]} channels")

    argv = ["ddalab", "run", "--file", file, "--quiet"]

    def flag(name: str, value: Any) -> None:
        if value is None:
            return
        values = value if isinstance(value, (list, tuple)) else [value]
        argv.extend([f"--{name}", *map(str, values)])

    if data is None:
        # The rate of a text file without a time column; other formats ignore it, as `ddalab run --sr` does.
        flag("sr", sfreq)
    flag("variants", list(variants) if variants is not None else None)
    flag("wl", wl)
    flag("wl-s", wl_s)
    flag("ws", ws)
    flag("ws-s", ws_s)
    flag("highpass", highpass)
    flag("lowpass", lowpass)
    flag("notch", notch)
    flag("delays", list(delays) if delays is not None else None)
    flag("delays-ms", list(delays_ms) if delays_ms is not None else None)
    flag("model", list(model) if model is not None else None)
    flag("dm", dm)
    flag("order", order)
    flag("nr-tau", nr_tau)
    flag("channels", list(channels) if channels is not None else None)
    flag("start", start)
    flag("end", end)
    flag("ct-pairs", [f"{i},{j}" for i, j in ct_pairs] if ct_pairs is not None else None)
    flag("cd-pairs", [f"{i},{j}" for i, j in cd_pairs] if cd_pairs is not None else None)
    flag("device", device)
    flag("reference", _reference(reference))
    flag("electrodes", os.fspath(electrodes) if electrodes is not None else None)
    names = list(ch_names) if ch_names is not None else None
    return Result(_core.run(argv, data, sfreq, names))


def _command(argv: "list[str]") -> dict:
    """Runs `ddalab <argv> -o <file>` in this process and returns the JSON it wrote; a failure, whose message the
    command prints to stderr, raises ValueError."""
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        out = os.path.join(tmp, "out.json")
        code = _core.cli(["ddalab", *argv, "-o", out])
        if code != 0:
            raise ValueError(f"ddalab {argv[0]} failed (exit {code}); see its message on stderr")
        with open(out, encoding="utf-8") as f:
            return json.load(f)


def classify(
    *,
    samples: Optional[PathLike] = None,
    files: Optional[Sequence[PathLike]] = None,
    classes: Optional[Sequence[str]] = None,
    rest: Optional[str] = None,
    participants: Optional[PathLike] = None,
    column: Optional[str] = None,
    segment: Optional[float] = None,
    max_segments: Optional[int] = None,
    channels: Optional[Sequence[str]] = None,
    reference: Optional[str] = None,
    electrodes: Optional[PathLike] = None,
    wl: Optional[int] = None,
    ws: Optional[int] = None,
    order: Optional[int] = None,
    terms: Optional[int] = None,
    delays: Optional[Tuple[int, int]] = None,
    delay_range: Optional[Tuple[int, int]] = None,
    folds: Optional[int] = None,
    shrinkage: Optional[float] = None,
    nested: bool = True,
    sfreq: Optional[float] = None,
) -> dict:
    """Searches DDA structures for the one that separates labeled segments best, as `ddalab classify` does, and
    returns its report: the ranking, the search and nested balanced accuracies, the confusion matrix and the trained
    `model`, which `predict` takes.

    The labels come from `samples` (a TSV of file, label and optional start, end and group), from the annotations of
    `files` matched by `classes` (with `rest` for the unannotated stretches), or from the `column` of a BIDS
    `participants` table for `files`. A parameter left None takes the command's default.
    """
    argv = ["classify", "--quiet"]

    def flag(name: str, value: Any) -> None:
        if value is None:
            return
        values = value if isinstance(value, (list, tuple)) else [value]
        argv.extend([f"--{name}", *(os.fspath(v) if isinstance(v, os.PathLike) else str(v) for v in values)])

    flag("samples", samples)
    flag("files", list(files) if files is not None else None)
    flag("classes", list(classes) if classes is not None else None)
    flag("rest", rest)
    flag("participants", participants)
    flag("column", column)
    flag("segment", segment)
    flag("max-segments", max_segments)
    flag("channels", list(channels) if channels is not None else None)
    flag("reference", _reference(reference))
    flag("electrodes", electrodes)
    flag("wl", wl)
    flag("ws", ws)
    flag("order", order)
    flag("terms", terms)
    flag("delays", list(delays) if delays is not None else None)
    flag("delay-range", list(delay_range) if delay_range is not None else None)
    flag("folds", folds)
    flag("shrinkage", shrinkage)
    flag("sr", sfreq)
    if not nested:
        argv.append("--no-nested")
    return _command(argv)


def _extract_epochs_data(source: Any) -> "tuple[list[np.ndarray], list[str], Optional[list[str]]]":
    """Extracts `(segments, ch_names, labels)` from an MNE `Epochs` object."""
    import numpy as np

    arr = np.asarray(source.get_data(), dtype=np.float64)
    if arr.ndim != 3:
        raise ValueError(f"expected 3D Epochs data (n_epochs, n_channels, n_times), got shape {arr.shape}")
    ch_names = list(getattr(source, "ch_names", [f"ch{i}" for i in range(arr.shape[1])]))
    labels: Optional[list[str]] = None
    events = getattr(source, "events", None)
    event_id = getattr(source, "event_id", None)
    if events is not None and isinstance(event_id, dict):
        code_to_name = {int(code): str(name) for name, code in event_id.items()}
        labels = [code_to_name.get(int(row[2]), str(int(row[2]))) for row in events]
    return [np.ascontiguousarray(arr[i], dtype=np.float64) for i in range(arr.shape[0])], ch_names, labels


def predict_arrays(
    model: Union[dict, PathLike],
    segments: Any,
) -> list:
    """Classifies in-memory `(channels, samples)` arrays or an MNE `Epochs` object directly in-process via PyO3.

    `segments` may be an MNE `Epochs`, a 3D array `(n_segments, n_channels, n_samples)`, a single 2D array
    `(n_channels, n_samples)`, or a sequence of 2D arrays.
    """
    import numpy as np

    if isinstance(model, (str, os.PathLike)):
        with open(os.fspath(model), "r", encoding="utf-8") as f:
            model_json = f.read()
    else:
        model_json = json.dumps(model)

    if hasattr(segments, "get_data") and hasattr(segments, "events"):
        arrays, _, _ = _extract_epochs_data(segments)
    elif isinstance(segments, np.ndarray):
        if segments.ndim == 2:
            arrays = [np.ascontiguousarray(segments, dtype=np.float64)]
        elif segments.ndim == 3:
            arrays = [np.ascontiguousarray(segments[i], dtype=np.float64) for i in range(segments.shape[0])]
        else:
            raise ValueError(f"expected 2D or 3D NumPy array, got ndim={segments.ndim}")
    else:
        arrays = [np.ascontiguousarray(s, dtype=np.float64) for s in segments]

    if not arrays:
        return []
    return json.loads(_core.predict_arrays(model_json, arrays))


def predict(
    model: Union[dict, PathLike],
    files: Any,
    *,
    segment: Optional[float] = None,
    sfreq: Optional[float] = None,
) -> Any:
    """Classifies recording paths, in-memory NumPy arrays, or MNE `Epochs` with `model`.

    When `files` is an MNE `Epochs`, a NumPy array, or a sequence of arrays, runs zero-disk in-process
    prediction via `predict_arrays()`. For file paths, runs `ddalab predict` segment by segment.
    """
    if hasattr(files, "get_data") and hasattr(files, "events"):
        return predict_arrays(model, files)
    if not isinstance(files, (str, os.PathLike)):
        try:
            import numpy as np

            if isinstance(files, np.ndarray):
                return predict_arrays(model, files)
            if isinstance(files, (list, tuple)) and files and not isinstance(files[0], (str, os.PathLike)):
                return predict_arrays(model, files)
        except ImportError:
            pass

    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        if isinstance(model, dict):
            path = os.path.join(tmp, "model.json")
            with open(path, "w", encoding="utf-8") as f:
                json.dump(model, f)
        else:
            path = os.fspath(model)
        argv = ["predict", "--model", path, "--files", *map(os.fspath, files)]
        if segment is not None:
            argv += ["--segment", str(segment)]
        if sfreq is not None:
            argv += ["--sr", str(sfreq)]
        return _command(argv)


def group(
    *,
    manifest: Optional[PathLike] = None,
    results: Optional[Sequence[PathLike]] = None,
    participants: Optional[PathLike] = None,
    group_col: Optional[str] = None,
    roi_map: Optional[PathLike] = None,
    variant: str = "ST",
    metric: str = "q",
    event: Optional[str] = None,
    event_pre_s: float = 0.0,
    event_post_s: float = 2.0,
    permutations: int = 1000,
    seed: int = 0xDD41AB01,
    csv: Optional[PathLike] = None,
) -> dict:
    """Computes multi-subject group statistics joining DDALAB results, participants.tsv, and optional ROI maps."""
    argv = [
        "group",
        "--variant",
        variant,
        "--metric",
        metric,
        "--event-pre-s",
        str(event_pre_s),
        "--event-post-s",
        str(event_post_s),
        "--permutations",
        str(permutations),
        "--seed",
        str(seed),
    ]
    if manifest is not None:
        argv += ["--manifest", os.fspath(manifest)]
    if results is not None:
        argv += ["--results", *map(os.fspath, results)]
    if participants is not None:
        argv += ["--participants", os.fspath(participants)]
    if group_col is not None:
        argv += ["--group-col", group_col]
    if roi_map is not None:
        argv += ["--roi-map", os.fspath(roi_map)]
    if event is not None:
        argv += ["--event", event]
    if csv is not None:
        argv += ["--csv", os.fspath(csv)]
    return _command(argv)


def detect(
    file: PathLike,
    *,
    channels: Optional[Sequence[int]] = None,
    wl: Optional[int] = None,
    wl_s: Optional[float] = None,
    ws: Optional[int] = None,
    ws_s: Optional[float] = None,
    baseline_s: float = 30.0,
    z_threshold: float = 4.0,
    highpass: Optional[float] = None,
    lowpass: Optional[float] = None,
    notch: Optional[float] = None,
    reference: Optional[str] = None,
    sfreq: Optional[float] = None,
) -> dict:
    """Runs the strictly causal ST transition detector (`ddalab detect`) on `file`."""
    argv = ["detect", "--file", os.fspath(file), "--baseline-s", str(baseline_s), "--z-threshold", str(z_threshold)]
    if channels is not None:
        argv += ["--channels", *map(str, channels)]
    if wl is not None:
        argv += ["--wl", str(wl)]
    if wl_s is not None:
        argv += ["--wl-s", str(wl_s)]
    if ws is not None:
        argv += ["--ws", str(ws)]
    if ws_s is not None:
        argv += ["--ws-s", str(ws_s)]
    if highpass is not None:
        argv += ["--highpass", str(highpass)]
    if lowpass is not None:
        argv += ["--lowpass", str(lowpass)]
    if notch is not None:
        argv += ["--notch", str(notch)]
    if reference is not None:
        argv += ["--reference", _reference(reference) or ""]
    if sfreq is not None:
        argv += ["--sr", str(sfreq)]
    return _command(argv)


def quality(
    source: Union[PathLike, Recording, Any],
    *,
    channels: Optional[Sequence[str]] = None,
    reference: Optional[str] = None,
    electrodes: Optional[PathLike] = None,
    sfreq: Optional[float] = None,
    line_freq_hz: float = 60.0,
    line_band_half_width_hz: float = 2.0,
    broadband_low_hz: float = 0.5,
    broadband_high_hz: float = 200.0,
    max_line_power_ratio: float = 0.10,
    min_window_std_ratio: float = 0.01,
    window_length: int = 200,
    window_step: int = 100,
    start_sample: int = 0,
    end_sample: Optional[int] = None,
) -> dict:
    """Computes channel line-noise power ratio and per-window saturation/flatline artifact masks.

    Accepts a recording path, a `Recording`, an MNE `Raw`, or a `(channels, samples)` NumPy array.
    """
    import numpy as np

    if isinstance(source, (str, os.PathLike)):
        rec = read(source, reference=reference, electrodes=electrodes, sfreq=sfreq)
        data = rec.data
        rate = sfreq if sfreq is not None else rec.sfreq
        ch_names = list(rec.ch_names)
    elif isinstance(source, Recording):
        data = source.data
        rate = sfreq if sfreq is not None else source.sfreq
        ch_names = list(source.ch_names)
    elif hasattr(source, "get_data") and hasattr(source, "info"):
        data = source.get_data()
        rate = sfreq if sfreq is not None else float(source.info["sfreq"])
        ch_names = list(source.ch_names)
    else:
        data = np.asarray(source, dtype=np.float64)
        rate = float(sfreq) if sfreq is not None else 1.0
        ch_names = list(channels) if channels is not None else [f"ch{i}" for i in range(data.shape[0])]

    arr = np.ascontiguousarray(data, dtype=np.float64)
    ch_indices: Optional[list[int]] = None
    if channels is not None and isinstance(source, (str, os.PathLike, Recording)) or (
        channels is not None and hasattr(source, "ch_names")
    ):
        name_to_idx = {name: i for i, name in enumerate(ch_names)}
        ch_indices = [name_to_idx[c] for c in channels if c in name_to_idx]

    config: dict[str, Any] = {
        "line_freq_hz": float(line_freq_hz),
        "line_band_half_width_hz": float(line_band_half_width_hz),
        "broadband_low_hz": float(broadband_low_hz),
        "broadband_high_hz": float(broadband_high_hz),
        "max_line_power_ratio": float(max_line_power_ratio),
        "min_window_std_ratio": float(min_window_std_ratio),
        "window_length": int(window_length),
        "window_step": int(window_step),
        "start_sample": int(start_sample),
    }
    if end_sample is not None:
        config["end_sample"] = int(end_sample)
    if ch_indices is not None:
        config["channels"] = ch_indices
    return json.loads(_core.quality(arr, float(rate), json.dumps(config), ch_names))


def delay_landscape(
    source: Union[PathLike, Recording, Any],
    *,
    delay_min: int = 1,
    delay_max: int = 20,
    wl: int = 200,
    ws: int = 100,
    start_sample: int = 0,
    end_sample: Optional[int] = None,
    channels: Optional[Sequence[Union[int, str]]] = None,
    reference: Optional[str] = None,
    electrodes: Optional[PathLike] = None,
    sfreq: Optional[float] = None,
    model_terms: Optional[Sequence[int]] = None,
    dm: int = 4,
    order: int = 4,
) -> dict:
    """Sweeps `(tau1, tau2)` pairs over `[delay_min, delay_max]` and returns the 2D mean ST fit-error surface."""
    import numpy as np

    ch_names: Optional[list[str]] = None
    if isinstance(source, (str, os.PathLike)):
        rec = read(source, reference=reference, electrodes=electrodes, sfreq=sfreq)
        data = rec.data
        ch_names = list(rec.ch_names)
    elif isinstance(source, Recording):
        data = source.data
        ch_names = list(source.ch_names)
    elif hasattr(source, "get_data") and hasattr(source, "info"):
        data = source.get_data()
        ch_names = list(source.ch_names)
    else:
        data = np.asarray(source, dtype=np.float64)

    arr = np.ascontiguousarray(data, dtype=np.float64)
    n_ch, n_samples = arr.shape
    if channels is None:
        ch_indices = list(range(n_ch))
    elif all(isinstance(c, int) for c in channels):
        ch_indices = [int(c) for c in channels]
    elif ch_names is not None:
        name_to_idx = {name: i for i, name in enumerate(ch_names)}
        ch_indices = [name_to_idx[str(c)] for c in channels if str(c) in name_to_idx]
    else:
        raise ValueError("channel names require a Recording, file path, or MNE Raw")

    req: dict[str, Any] = {
        "channels": ch_indices,
        "start_sample": int(start_sample),
        "end_sample": int(end_sample) if end_sample is not None else int(n_samples),
        "window_length": int(wl),
        "window_step": int(ws),
        "dm": int(dm),
        "order": int(order),
        "delay_min": int(delay_min),
        "delay_max": int(delay_max),
    }
    if model_terms is not None:
        req["model_terms"] = [int(t) for t in model_terms]
    return json.loads(_core.delay_landscape(arr, json.dumps(req)))


def classify_arrays(
    segments: Any,
    labels: Optional[Sequence[str]] = None,
    *,
    groups: Optional[Sequence[str]] = None,
    ch_names: Optional[Sequence[str]] = None,
    wl: int = 200,
    ws: int = 100,
    dm: int = 4,
    order: int = 2,
    n_terms: int = 3,
    delays: Sequence[int] = (7, 10),
    delay_range: Tuple[int, int] = (1, 15),
    folds: int = 5,
    shrinkage: float = 0.05,
    nested: bool = True,
    top: int = 8,
    highpass: Optional[float] = None,
    lowpass: Optional[float] = None,
    notch: Optional[float] = None,
    sfreq: Optional[float] = None,
) -> dict:
    """Runs DDA structure selection and LDA classification on in-memory `(channels, samples)` arrays or MNE `Epochs`."""
    import numpy as np

    if hasattr(segments, "get_data") and hasattr(segments, "events"):
        arrays, ep_ch_names, ep_labels = _extract_epochs_data(segments)
        if ch_names is None:
            ch_names = ep_ch_names
        if labels is None:
            labels = ep_labels
        if sfreq is None and hasattr(segments, "info") and "sfreq" in segments.info:
            sfreq = float(segments.info["sfreq"])
    else:
        arrays = [np.ascontiguousarray(s, dtype=np.float64) for s in segments]

    if not arrays:
        raise ValueError("segments must be non-empty")
    if labels is None:
        raise ValueError("labels must be provided when segments is not a labeled MNE Epochs object")
    n_ch = arrays[0].shape[0]
    names = list(ch_names) if ch_names is not None else [f"ch{i}" for i in range(n_ch)]
    grp = list(groups) if groups is not None else [f"g{i}" for i in range(len(arrays))]
    config: dict[str, Any] = {
        "wl": int(wl),
        "ws": int(ws),
        "dm": int(dm),
        "order": int(order),
        "n_terms": int(n_terms),
        "delays": [int(d) for d in delays],
        "delay_range": [int(delay_range[0]), int(delay_range[1])],
        "folds": int(folds),
        "shrinkage": float(shrinkage),
        "nested": bool(nested),
    }
    if highpass is not None or lowpass is not None or notch is not None:
        config["preprocessing_options"] = {
            "highpass": highpass,
            "lowpass": lowpass,
            "notch": notch,
        }
        if sfreq is not None:
            config["sampling_rate"] = float(sfreq)
    return json.loads(
        _core.classify_arrays(
            arrays,
            [str(x) for x in labels],
            [str(x) for x in grp],
            names,
            json.dumps(config),
            int(top),
        )
    )
