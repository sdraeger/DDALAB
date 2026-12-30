"""The Python library runs the analysis of `ddalab run`: from a file, a NumPy array or an MNE-like object."""

import json
import subprocess
import sys
from pathlib import Path

import numpy as np
import pytest

import ddalab

EDF = Path(__file__).resolve().parents[2] / "dda-rs" / "tests" / "fixtures" / "fixture.edf"


def cli_document(tmp_path, *args):
    """The document `ddalab run` writes for the fixture with `args`."""
    out = tmp_path / "cli.json"
    command = [sys.executable, "-m", "ddalab", "run", "--file", str(EDF), "--quiet", "--compact", "-o", str(out)]
    subprocess.run([*command, *args], check=True)
    return json.loads(out.read_text())


def matrix(rows):
    """A document matrix as an array: JSON writes non-finite values as null."""
    return np.array([[np.nan if v is None else v for v in row] for row in rows], dtype=float)


def assert_same_arrays(a, b):
    assert a.variants.keys() == b.variants.keys()
    for name in a.variants:
        np.testing.assert_array_equal(a.variants[name].q, b.variants[name].q)
    np.testing.assert_array_equal(a.window_centers, b.window_centers)


def test_run_file_equals_cli(tmp_path):
    expected = cli_document(tmp_path)
    result = ddalab.run(EDF)
    assert [v["id"] for v in expected["variants"]] == list(result.variants)
    for variant in expected["variants"]:
        np.testing.assert_array_equal(result.variants[variant["id"]].q, matrix(variant["matrix"]))
        assert result.variants[variant["id"]].row_labels == variant["row_labels"]
    np.testing.assert_array_equal(result.window_centers, expected["window_centers_seconds"])
    assert result.document["reproduction"] == expected["reproduction"]


def test_parameters_reach_the_engine(tmp_path):
    args = ["--variants", "ST", "CT", "--wl", "100", "--ws", "50", "--channels", "0", "1", "--ct-pairs", "0,1"]
    expected = cli_document(tmp_path, *args)
    result = ddalab.run(EDF, variants=["ST", "CT"], wl=100, ws=50, channels=[0, 1], ct_pairs=[(0, 1)])
    assert result.document["reproduction"] == expected["reproduction"]
    assert result.document["reproduction"]["window_length_samples"] == 100
    for variant in expected["variants"]:
        np.testing.assert_array_equal(result.variants[variant["id"]].q, matrix(variant["matrix"]))


def test_read_gives_channels_by_samples():
    recording = ddalab.read(EDF)
    assert recording.data.shape == (len(recording.ch_names), recording.info["sample_count"])
    assert recording.sfreq == recording.info["sample_rate_hz"]
    assert isinstance(recording.events, list)


def test_array_input_equals_file():
    recording = ddalab.read(EDF)
    from_array = ddalab.run(recording.data, sfreq=recording.sfreq, ch_names=recording.ch_names)
    assert_same_arrays(from_array, ddalab.run(EDF))
    assert from_array.variants["ST"].row_labels == ddalab.run(EDF).variants["ST"].row_labels


def test_recording_input_runs_its_file():
    assert_same_arrays(ddalab.run(ddalab.read(EDF)), ddalab.run(EDF))


def test_mne_like_input_equals_file():
    recording = ddalab.read(EDF)

    class Raw:
        info = {"sfreq": recording.sfreq}
        ch_names = recording.ch_names

        def get_data(self, picks=None):
            return recording.data if picks is None else recording.data[picks]

    assert_same_arrays(ddalab.run(Raw()), ddalab.run(EDF))


def test_samples_by_channels_is_refused_by_name():
    recording = ddalab.read(EDF)
    with pytest.raises(ValueError, match=r"\(channels, samples\)"):
        ddalab.run(recording.data.T, sfreq=recording.sfreq)


def test_an_array_needs_its_rate():
    with pytest.raises(ValueError, match="sfreq"):
        ddalab.run(ddalab.read(EDF).data)


def test_float32_and_fortran_order_are_accepted():
    recording = ddalab.read(EDF)
    data = np.asfortranarray(recording.data.astype(np.float32))
    result = ddalab.run(data, sfreq=recording.sfreq)
    assert result.variants["ST"].q.shape == ddalab.run(EDF).variants["ST"].q.shape


def test_a_bad_request_raises_value_error():
    with pytest.raises(ValueError, match="nope"):
        ddalab.run(EDF, variants=["nope"])


def test_save_writes_the_document(tmp_path):
    result = ddalab.run(EDF)
    result.save(tmp_path / "result.json")
    assert json.loads((tmp_path / "result.json").read_text()) == result.document


def headerless_csv(tmp_path):
    """Two channels, 3000 rows, no header and no time column: only a given rate places it in time."""
    rows = np.sin(np.arange(3000)[:, None] * np.array([[0.05, 0.11]]))
    path = tmp_path / "plain.csv"
    np.savetxt(path, rows, delimiter=",")
    return path


def test_the_rate_of_a_text_file_reaches_the_engine(tmp_path):
    path = headerless_csv(tmp_path)
    out = tmp_path / "cli.json"
    command = [sys.executable, "-m", "ddalab", "run", "--file", str(path), "--sr", "500", "--start", "1", "--end", "5"]
    subprocess.run([*command, "--quiet", "--compact", "-o", str(out)], check=True)
    expected = json.loads(out.read_text())
    result = ddalab.run(path, sfreq=500, start=1, end=5)
    np.testing.assert_array_equal(result.window_centers, expected["window_centers_seconds"])
    assert result.document["reproduction"] == expected["reproduction"]
    # A recording read at a rate is run at that rate.
    again = ddalab.run(ddalab.read(path, sfreq=500), start=1, end=5)
    np.testing.assert_array_equal(again.window_centers, result.window_centers)


def test_channel_names_for_a_file_are_refused(tmp_path):
    with pytest.raises(ValueError, match="ch_names"):
        ddalab.run(EDF, ch_names=["a", "b"])


def test_mne_input_leaves_out_bad_and_stimulus_channels():
    recording = ddalab.read(EDF)
    names = [*recording.ch_names, "STI 014"]
    data = np.vstack([recording.data, np.zeros(recording.data.shape[1])])

    class Raw:
        info = {"sfreq": recording.sfreq, "bads": [names[0]]}
        ch_names = names

        def get_channel_types(self):
            return ["eeg"] * len(recording.ch_names) + ["stim"]

        def get_data(self, picks=None):
            return data if picks is None else data[picks]

    result = ddalab.run(Raw())
    assert result.variants["ST"].row_labels == recording.ch_names[1:]


def test_the_command_starts_without_numpy():
    code = "import sys, ddalab._cli; print('numpy' in sys.modules)"
    done = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, check=True)
    assert done.stdout.strip() == "False"


def test_read_and_run_take_a_reference():
    recording = ddalab.read(EDF, reference="average")
    assert recording.ch_names == ["Fp1-avg", "Fp2-avg"]
    # Two channels: each minus their mean is half their difference.
    plain = ddalab.read(EDF)
    np.testing.assert_allclose(recording.data[0], (plain.data[0] - plain.data[1]) / 2, atol=1e-12)
    result = ddalab.run(EDF, reference="bipolar", wl=256, ws=256)
    assert result.document["reproduction"]["reference"]["reference"] == {"kind": "bipolar"}


def test_an_array_takes_a_reference():
    rng = np.random.default_rng(0)
    data = rng.standard_normal((3, 2000))
    result = ddalab.run(data, sfreq=256.0, ch_names=["A", "B", "C"], reference="average", wl=256, ws=256)
    assert result.variants["ST"].row_labels == ["A-avg", "B-avg", "C-avg"]


def test_classify_then_predict(tmp_path):
    rng = np.random.default_rng(1)
    t = np.arange(256 * 20) / 256

    def write(path, hz):
        s = np.sin(2 * np.pi * hz * t)
        data = np.column_stack([t, s + 0.3 * rng.standard_normal(t.size), 0.5 * s + 0.3 * rng.standard_normal(t.size)])
        np.savetxt(path, data, delimiter=",", header="time,A,B", comments="")

    rows = ["file\tlabel"]
    for subject in (1, 2, 3):
        for label, hz in (("slow", 4.0), ("fast", 18.0)):
            path = tmp_path / f"sub-{subject}_{label}.csv"
            write(path, hz)
            rows.append(f"{path}\t{label}")
    (tmp_path / "samples.tsv").write_text("\n".join(rows) + "\n")
    small = dict(segment=2, wl=128, ws=64, order=2, terms=2, delay_range=(1, 4), folds=3)
    report = ddalab.classify(samples=tmp_path / "samples.tsv", **small)
    assert report["classes"] == ["fast", "slow"]
    assert report["nested_score"] > 0.9
    write(tmp_path / "new.csv", 18.0)
    predictions = ddalab.predict(report, [tmp_path / "new.csv"], segment=2)
    assert predictions["files"][0]["class"] == "fast"


def test_a_recording_runs_with_the_reference_it_was_read_with():
    recording = ddalab.read(EDF, reference="average")
    result = ddalab.run(recording, wl=256, ws=256)
    assert result.variants["ST"].row_labels == ["Fp1-avg", "Fp2-avg"]


def test_physical_time_parameters_reach_engine():
    recording = ddalab.read(EDF)
    # 0.5 s window and 14/20 ms delays converted against fixture.edf's sampling rate
    expected_wl = round(0.5 * recording.sfreq)
    expected_delays = [max(1, round(ms * 1e-3 * recording.sfreq)) for ms in (14.0, 20.0)]
    result = ddalab.run(EDF, wl_s=0.5, delays_ms=[14.0, 20.0])
    repro = result.document["reproduction"]
    assert repro["window_length_samples"] == expected_wl
    assert repro["delays"] == expected_delays


def test_to_dataframe_and_to_xarray_when_installed():
    result = ddalab.run(EDF, variants=["ST", "CT"], wl=100, ws=50, channels=[0, 1], ct_pairs=[(0, 1)])
    with pytest.raises(ValueError, match="multiple variants"):
        result.to_dataframe()
    try:
        import pandas as pd  # noqa: F401
    except ImportError:
        with pytest.raises(ImportError, match="pandas"):
            result.to_dataframe("ST")
    else:
        df = result.to_dataframe("ST")
        assert list(df.index) == result.variants["ST"].row_labels
        assert df.shape == result.variants["ST"].q.shape
    try:
        import xarray as xr  # noqa: F401
    except ImportError:
        with pytest.raises(ImportError, match="xarray"):
            result.to_xarray("ST")
    else:
        ds = result.to_xarray("ST")
        assert ds["q"].shape == result.variants["ST"].q.shape
        assert list(ds.coords["row"].values) == result.variants["ST"].row_labels


def test_quality_flags_line_noise_and_flatline_windows():
    sfreq = 250.0
    n = int(sfreq * 8)
    t = np.arange(n) / sfreq
    clean = np.sin(2 * np.pi * 10.0 * t) + 0.5 * np.sin(2 * np.pi * 4.0 * t)
    noisy = 3.0 * np.sin(2 * np.pi * 60.0 * t) + 0.1 * np.sin(2 * np.pi * 8.0 * t)
    flat_mid = clean.copy()
    flat_mid[500:1000] = 0.0
    data = np.vstack([clean, noisy, flat_mid])

    report = ddalab.quality(
        data,
        sfreq=sfreq,
        channels=["clean", "noisy60", "flat_mid"],
        window_length=200,
        window_step=100,
    )
    assert report["sample_rate_hz"] == sfreq
    assert report["total_windows"] > 0
    assert 1 in report["excluded_channels"]
    assert 0 not in report["excluded_channels"]
    assert report["channels"][1]["excluded_line_noise"] is True
    assert report["channels"][2]["flatline_window_count"] > 0

    file_report = ddalab.quality(EDF, window_length=200, window_step=100)
    assert len(file_report["channels"]) == len(ddalab.read(EDF).ch_names)
    assert file_report["total_windows"] > 0


def test_delay_landscape_sweeps_upper_triangle_and_finds_best_pair():
    recording = ddalab.read(EDF)
    res = ddalab.delay_landscape(
        recording,
        delay_min=1,
        delay_max=8,
        wl=128,
        ws=64,
        channels=[0],
    )
    assert res["delays"] == list(range(1, 9))
    assert len(res["mean_fit_error"]) == 8
    assert res["mean_fit_error"][0][0] is None
    assert res["mean_fit_error"][0][1] is not None
    t1, t2 = res["best_pair"]
    assert 1 <= t1 < t2 <= 8
    assert res["min_fit_error"] > 0.0
    assert res["windows"] > 0


def test_classify_arrays_separates_synthetic_classes():
    rng = np.random.default_rng(7)
    sfreq = 256.0
    t = np.arange(int(sfreq * 2)) / sfreq
    segments = []
    labels = []
    groups = []
    for subj in range(3):
        for label, hz in (("slow", 4.0), ("fast", 18.0)):
            s = np.sin(2 * np.pi * hz * t)
            seg = np.vstack([
                s + 0.25 * rng.standard_normal(t.size),
                0.5 * s + 0.25 * rng.standard_normal(t.size),
            ])
            segments.append(seg)
            labels.append(label)
            groups.append(f"s{subj}")

    report = ddalab.classify_arrays(
        segments,
        labels,
        groups=groups,
        ch_names=["A", "B"],
        wl=128,
        ws=64,
        order=2,
        n_terms=2,
        delay_range=(1, 4),
        folds=3,
    )
    assert report["classes"] == ["fast", "slow"]
    assert report["nested_score"] > 0.85
    assert "model" in report


def test_run_with_preprocessing_bandpass_and_notch():
    raw = ddalab.run(EDF, wl=100, ws=50, channels=[0])
    filtered = ddalab.run(EDF, wl=100, ws=50, channels=[0], highpass=1.0, lowpass=40.0, notch=60.0)
    assert filtered.variants["ST"].q.shape == raw.variants["ST"].q.shape
    assert np.all(np.isfinite(filtered.variants["ST"].q))
    pre = filtered.document["reproduction"]["request"]["preprocessing_options"]
    assert pre["highpass"] == 1.0
    assert pre["lowpass"] == 40.0
    assert pre["notch"] == 60.0


def test_predict_arrays_and_epochs_input():
    rng = np.random.default_rng(11)
    sfreq = 256.0
    t = np.arange(int(sfreq * 2)) / sfreq
    segments = []
    labels = []
    groups = []
    for subj in range(3):
        for label, hz in (("slow", 4.0), ("fast", 18.0)):
            s = np.sin(2 * np.pi * hz * t)
            seg = np.vstack([
                s + 0.2 * rng.standard_normal(t.size),
                0.5 * s + 0.2 * rng.standard_normal(t.size),
            ])
            segments.append(seg)
            labels.append(label)
            groups.append(f"s{subj}")

    class MockEpochs:
        def __init__(self, arr, ch_names, events, event_id, sfreq):
            self._arr = arr
            self.ch_names = ch_names
            self.events = events
            self.event_id = event_id
            self.info = {"sfreq": sfreq}

        def get_data(self):
            return self._arr

    ep_arr = np.stack(segments, axis=0)
    event_id = {"slow": 1, "fast": 2}
    events = np.array([[i * 100, 0, event_id[lbl]] for i, lbl in enumerate(labels)])
    epochs = MockEpochs(ep_arr, ["A", "B"], events, event_id, sfreq)

    report = ddalab.classify_arrays(
        epochs,
        groups=groups,
        wl=128,
        ws=64,
        order=2,
        n_terms=2,
        delay_range=(1, 4),
        folds=3,
    )
    assert report["nested_score"] > 0.85

    preds_arr = ddalab.predict_arrays(report, ep_arr)
    assert len(preds_arr) == len(labels)
    correct = sum(p["label"] == y for p, y in zip(preds_arr, labels))
    assert correct >= len(labels) - 1

    preds_ep = ddalab.predict(report, epochs)
    assert [p["label"] for p in preds_ep] == [p["label"] for p in preds_arr]


def test_group_joins_results_participants_and_roi_map(tmp_path):
    rng = np.random.default_rng(42)
    sfreq = 200.0
    t = np.arange(800) / sfreq
    result_paths = []
    part_lines = ["participant_id\tgroup"]
    roi_lines = ["subject\tchannel\troi"]

    for i in range(1, 11):
        sub = f"sub-{i:02d}"
        grp = "control" if i <= 5 else "patient"
        part_lines.append(f"{sub}\t{grp}")
        hz = 5.0 if grp == "control" else 28.0
        ch_a = f"LA{i}"
        ch_b = f"LC{i}"
        roi_lines.append(f"{sub}\t{ch_a}\thippocampus")
        roi_lines.append(f"{sub}\t{ch_b}\tcortex")
        sig_a = np.sin(2 * np.pi * hz * t) + 0.05 * rng.standard_normal(t.size)
        sig_b = np.sin(2 * np.pi * 10.0 * t) + 0.05 * rng.standard_normal(t.size)
        res = ddalab.run(np.vstack([sig_a, sig_b]), sfreq=sfreq, ch_names=[ch_a, ch_b], wl=200, ws=100)
        out = tmp_path / f"{sub}_task-rest_dda.json"
        res.save(out)
        result_paths.append(out)

    participants = tmp_path / "participants.tsv"
    participants.write_text("\n".join(part_lines) + "\n")
    roi_map = tmp_path / "roi_map.tsv"
    roi_map.write_text("\n".join(roi_lines) + "\n")
    csv_out = tmp_path / "group_rows.csv"

    report = ddalab.group(
        results=result_paths,
        participants=participants,
        group_col="group",
        roi_map=roi_map,
        permutations=500,
        csv=csv_out,
    )
    assert report["subjects_total"] == 10
    assert sorted(report["groups"]) == ["control", "patient"]
    by_feat = {f["feature"]: f for f in report["features"]}
    assert "hippocampus" in by_feat and "cortex" in by_feat
    assert by_feat["hippocampus"]["q_value"] < 0.05
    assert csv_out.is_file()
    assert len(csv_out.read_text().strip().splitlines()) == 21


def test_to_mne_when_installed():
    result = ddalab.run(EDF, variants=["ST"], wl=100, ws=50, channels=[0, 1])
    try:
        import mne  # noqa: F401
    except ImportError:
        with pytest.raises(ImportError, match="mne"):
            result.to_mne("ST")
    else:
        raw = result.to_mne("ST")
        assert list(raw.ch_names) == result.variants["ST"].row_labels
        assert raw.get_data().shape == result.variants["ST"].q.shape
