// ddalab._core: the dda-rs engine and the `ddalab` command line for the Python package in `python/ddalab`.
use clap::Parser;
use dda_rs::cli::args::{Cli, Command, ReferenceArgs};
use dda_rs::cli::commands::open;
use dda_rs::cli::commands::run::{analyze, analyze_open, Job};
use dda_rs::cli::{exit_codes, output, Failure};
use dda_rs::document::ResultDocument;
use dda_rs::io::{open_matrix, with_reference, FileSet};
use numpy::{PyArray1, PyArray2, PyArray3, PyArrayMethods, PyReadonlyArray2};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use std::collections::BTreeMap;

/// A refusal of the request or its input is a ValueError; a failed run a RuntimeError.
fn error_of((code, message): Failure) -> PyErr {
    if code == exit_codes::INPUT_ERROR {
        PyValueError::new_err(message)
    } else {
        PyRuntimeError::new_err(message)
    }
}

/// Runs `ddalab` with `argv` (the program name first) in this process and returns its exit code.
#[pyfunction]
fn cli(py: Python<'_>, argv: Vec<String>) -> i32 {
    py.detach(|| dda_rs::cli::main_with_args(argv))
}

/// The recording at `path`, with the reference `reference` and `electrodes` name as `ddalab --reference` does: its info
/// as JSON, its analysis channels as `(channels, samples)` in SI units, and its annotations as JSON.
#[pyfunction]
#[pyo3(signature = (path, sample_rate_hz=None, reference=None, electrodes=None))]
fn read<'py>(
    py: Python<'py>,
    path: &str,
    sample_rate_hz: Option<f64>,
    reference: Option<String>,
    electrodes: Option<String>,
) -> PyResult<(String, Bound<'py, PyArray2<f64>>, String)> {
    let reference = ReferenceArgs {
        reference,
        electrodes,
    }
    .parse()
    .map_err(PyValueError::new_err)?;
    let opened = py.detach(|| {
        let (_, reader) = open(path, sample_rate_hz, reference.as_ref())?;
        let info = reader.info();
        let channels = info.analysis_channels();
        let failed = |e: dda_rs::DDAError| format!("{path}: {e}");
        let cols = reader
            .read_columns(&channels, 0, info.sample_count as usize)
            .map_err(failed)?;
        let (annotations, _) = reader.scan_annotations().map_err(failed)?;
        let samples = cols.first().map_or(0, Vec::len);
        let mut by_channel = Vec::with_capacity(channels.len() * samples);
        for col in cols {
            by_channel.extend_from_slice(&col);
        }
        Ok::<_, String>((
            info.clone(),
            channels.len(),
            samples,
            by_channel,
            annotations,
        ))
    });
    let (info, width, samples, by_channel, annotations) =
        opened.map_err(PyValueError::new_err)?;
    let data = PyArray1::from_vec(py, by_channel).reshape([width, samples])?;
    let info = serde_json::to_string(&info).expect("recording info serializes");
    let annotations = serde_json::to_string(&annotations).expect("annotations serialize");
    Ok((info, data, annotations))
}

/// One finished run: the result document `ddalab run` writes.
#[pyclass(module = "ddalab._core", frozen)]
struct Analysis {
    document: ResultDocument,
    warnings: Vec<String>,
}

type VariantArrays<'py> = (
    String,
    String,
    Vec<String>,
    Bound<'py, PyArray2<f64>>,
    Option<Bound<'py, PyArray2<f64>>>,
    Option<Bound<'py, PyArray3<f64>>>,
);

#[pymethods]
impl Analysis {
    fn document_json(&self) -> String {
        serde_json::to_string(&self.document).expect("result documents serialize")
    }

    /// Writes the document as `ddalab run -o path` does.
    fn save(&self, path: &str, compact: bool) -> PyResult<()> {
        output::write_json(&self.document, compact, Some(path))
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    fn window_centers<'py>(&self, py: Python<'py>) -> Bound<'py, PyArray1<f64>> {
        PyArray1::from_slice(py, &self.document.window_centers_seconds)
    }

    /// Per variant: id, label, row labels, Q `[row][window]`, fit error `[row][window]` and coefficients
    /// `[coefficient][row][window]` when the engine filled them.
    fn variants<'py>(&self, py: Python<'py>) -> PyResult<Vec<VariantArrays<'py>>> {
        let ragged = |e: numpy::FromVecError| PyRuntimeError::new_err(e.to_string());
        let matrix = |m: &Vec<Vec<f64>>| -> PyResult<Bound<'py, PyArray2<f64>>> {
            if m.is_empty() {
                return Ok(PyArray2::zeros(py, [0, 0], false));
            }
            PyArray2::from_vec2(py, m).map_err(ragged)
        };
        self.document
            .variants
            .iter()
            .map(|v| {
                Ok((
                    v.id.clone(),
                    v.label.clone(),
                    v.row_labels.clone(),
                    matrix(&v.matrix)?,
                    v.fit_error_matrix.as_ref().map(matrix).transpose()?,
                    v.coefficient_matrices
                        .as_ref()
                        .filter(|c| !c.is_empty())
                        .map(|c| PyArray3::from_vec3(py, c).map_err(ragged))
                        .transpose()?,
                ))
            })
            .collect()
    }

    #[getter]
    fn warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }
}

/// Runs `ddalab run` as `argv` asks, on its `--file` or, with `data` `(channels, samples)`, on that array at
/// `sample_rate_hz` with channel `labels`. Returns the analysis instead of writing it.
#[pyfunction]
#[pyo3(signature = (argv, data=None, sample_rate_hz=None, labels=None))]
fn run(
    py: Python<'_>,
    argv: Vec<String>,
    data: Option<PyReadonlyArray2<'_, f64>>,
    sample_rate_hz: Option<f64>,
    labels: Option<Vec<String>>,
) -> PyResult<Analysis> {
    let cli = Cli::try_parse_from(argv).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let Command::Run(args) = cli.command else {
        return Err(PyValueError::new_err(
            "run takes the arguments of `ddalab run`",
        ));
    };
    let job = Job::of(&args).map_err(PyValueError::new_err)?;
    // An array has no input files to hash.
    let no_files = FileSet {
        primary: args.file.clone(),
        files: BTreeMap::new(),
    };
    // Row-major samples, as a recording reads them.
    let matrix = match data {
        Some(data) => {
            let array = data.as_array();
            let (channels, samples) = array.dim();
            let labels =
                labels.unwrap_or_else(|| (1..=channels).map(|c| format!("Channel {c}")).collect());
            let rate = sample_rate_hz
                .ok_or_else(|| PyValueError::new_err("an array needs its sample rate"))?;
            // Row-major, one pass over the transposed view and one allocation, with the GIL released.
            let values: Vec<f64> = py.detach(|| array.t().iter().copied().collect());
            debug_assert_eq!(values.len(), channels * samples);
            let reader = open_matrix(labels, rate, values).and_then(|reader| match &job.reference {
                Some(reference) => with_reference(reader, reference, &no_files),
                None => Ok(reader),
            });
            Some(reader.map_err(|e| PyValueError::new_err(e.to_string()))?)
        }
        None => None,
    };
    let analysis = py.detach(|| match &matrix {
        Some(reader) => analyze_open(job, &no_files, reader.as_ref()),
        None => analyze(job),
    });
    let analysis = analysis.map_err(error_of)?;
    Ok(Analysis {
        document: analysis.document,
        warnings: analysis.warnings,
    })
}

/// Evaluates declarative signal quality rules on a `(channels, samples)` NumPy array; returns JSON `QualityReport`.
#[pyfunction]
#[pyo3(signature = (data, sample_rate_hz, config_json, labels=None))]
fn quality(
    py: Python<'_>,
    data: PyReadonlyArray2<'_, f64>,
    sample_rate_hz: f64,
    config_json: &str,
    labels: Option<Vec<String>>,
) -> PyResult<String> {
    let cfg: dda_rs::quality::QualityConfig = serde_json::from_str(config_json)
        .map_err(|e| PyValueError::new_err(format!("invalid quality config: {e}")))?;
    let array = data.as_array();
    let (channels, samples) = array.dim();
    let labels =
        labels.unwrap_or_else(|| (1..=channels).map(|c| format!("Channel {c}")).collect());
    let columns: Vec<Vec<f64>> = py.detach(|| {
        (0..channels)
            .map(|c| {
                let mut col = Vec::with_capacity(samples);
                for s in 0..samples {
                    col.push(array[[c, s]]);
                }
                col
            })
            .collect()
    });
    let indices: Vec<usize> = (0..channels).collect();
    let report = py
        .detach(|| {
            dda_rs::quality::evaluate_columns_quality(&columns, &labels, &indices, sample_rate_hz, &cfg)
        })
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    serde_json::to_string(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

/// Computes a 2D delay-space fit-error landscape on a `(channels, samples)` NumPy array; returns JSON `DelayLandscapeResult`.
#[pyfunction]
#[pyo3(signature = (data, request_json))]
fn delay_landscape(
    py: Python<'_>,
    data: PyReadonlyArray2<'_, f64>,
    request_json: &str,
) -> PyResult<String> {
    let req: dda_rs::landscape::DelayLandscapeRequest = serde_json::from_str(request_json)
        .map_err(|e| PyValueError::new_err(format!("invalid delay landscape request: {e}")))?;
    let array = data.as_array();
    let (channels, samples) = array.dim();
    let columns: Vec<Vec<f64>> = py.detach(|| {
        (0..channels)
            .map(|c| {
                let mut col = Vec::with_capacity(samples);
                for s in 0..samples {
                    col.push(array[[c, s]]);
                }
                col
            })
            .collect()
    });
    let result = py
        .detach(|| dda_rs::landscape::compute_columns_delay_landscape(&columns, &req))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    serde_json::to_string(&result).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

/// Runs in-memory DDA structure selection & LDA classification directly on a list of `(channels, samples)` NumPy arrays.
#[pyfunction]
#[pyo3(signature = (segments, labels, groups, ch_names, config_json, top=8))]
fn classify_arrays(
    py: Python<'_>,
    segments: Vec<PyReadonlyArray2<'_, f64>>,
    labels: Vec<String>,
    groups: Vec<String>,
    ch_names: Vec<String>,
    config_json: &str,
    top: usize,
) -> PyResult<String> {
    if segments.len() != labels.len() || segments.len() != groups.len() {
        return Err(PyValueError::new_err(
            "segments, labels, and groups must have the same length",
        ));
    }
    let config: dda_rs::classify::SearchConfig = serde_json::from_str(config_json)
        .map_err(|e| PyValueError::new_err(format!("invalid search config: {e}")))?;
    let mut rust_segments = Vec::with_capacity(segments.len());
    for (idx, ((seg, label), group)) in segments
        .into_iter()
        .zip(labels)
        .zip(groups)
        .enumerate()
    {
        let arr = seg.as_array();
        let (channels, samples) = arr.dim();
        let rows: Vec<Vec<f64>> = py.detach(|| {
            (0..samples)
                .map(|s| (0..channels).map(|c| arr[[c, s]]).collect())
                .collect()
        });
        rust_segments.push(dda_rs::classify::Segment {
            label,
            group,
            source: format!("segment_{idx}"),
            samples: rows,
        });
    }
    let report = py
        .detach(|| dda_rs::classify::select(&rust_segments, ch_names, config, top.max(1)))
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    serde_json::to_string(&report).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

/// Classifies a list of `(channels, samples)` NumPy arrays in-process using a trained `ClassifierModel` JSON
/// (or full `ClassifyReport` JSON containing `"model"`), with zero temporary files.
#[pyfunction]
#[pyo3(signature = (model_json, segments))]
fn predict_arrays(
    py: Python<'_>,
    model_json: &str,
    segments: Vec<PyReadonlyArray2<'_, f64>>,
) -> PyResult<String> {
    let val: serde_json::Value = serde_json::from_str(model_json)
        .map_err(|e| PyValueError::new_err(format!("invalid model JSON: {e}")))?;
    let model_val = val.get("model").unwrap_or(&val);
    let model: dda_rs::classify::ClassifierModel = serde_json::from_value(model_val.clone())
        .map_err(|e| PyValueError::new_err(format!("invalid ClassifierModel JSON: {e}")))?;
    let mut segment_rows = Vec::with_capacity(segments.len());
    for seg in segments {
        let arr = seg.as_array();
        let (channels, samples) = arr.dim();
        let rows: Vec<Vec<f64>> = py.detach(|| {
            (0..samples)
                .map(|s| (0..channels).map(|c| arr[[c, s]]).collect())
                .collect()
        });
        segment_rows.push(rows);
    }
    let preds: Vec<serde_json::Value> = py
        .detach(|| {
            segment_rows
                .iter()
                .map(|rows| {
                    let (label, scores) = model.classify(rows)?;
                    Ok::<_, dda_rs::DDAError>(serde_json::json!({
                        "label": label,
                        "scores": scores,
                    }))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    serde_json::to_string(&preds).map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

#[pymodule]
fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_function(wrap_pyfunction!(cli, m)?)?;
    m.add_function(wrap_pyfunction!(read, m)?)?;
    m.add_function(wrap_pyfunction!(run, m)?)?;
    m.add_function(wrap_pyfunction!(quality, m)?)?;
    m.add_function(wrap_pyfunction!(delay_landscape, m)?)?;
    m.add_function(wrap_pyfunction!(classify_arrays, m)?)?;
    m.add_function(wrap_pyfunction!(predict_arrays, m)?)?;
    m.add_class::<Analysis>()?;
    Ok(())
}
