//! `ddalab stream`: DDA on the newest samples of a Lab Streaming Layer stream, a result every `ws` samples from the
//! last window of `wl`, with the stream's channels re-referenced as a recording's are. Results go to stdout as JSON
//! lines, to LSL outlets, and to the web app over a WebSocket on 127.0.0.1 that only a client knowing the printed
//! token may open.

use crate::classify::ClassifierModel;
use crate::cli::args::{parse_pairs, StreamArgs};
use crate::cli::dda_params::{check_request, normalize_variants};
use crate::cli::{input_error, Failure};
use crate::engine::run_request_on_matrix;
use crate::io::{open_matrix, with_reference, FileSet, Reference};
use crate::lsl::{Inlet, Outlet};
use crate::preprocessing::{validate_preprocessing, CausalBiquadCascade, FilterSpec};
use crate::types::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tungstenite::{Message, WebSocket};

/// The rows of `terms` (by source index) the reference makes of each incoming row, and the derived labels.
type Montage = (Vec<String>, Vec<Vec<(usize, f64)>>);

/// The montage `reference` makes of channels `labels`: resolved once, on a one-row recording of them.
fn montage(labels: &[String], reference: Option<&Reference>) -> Result<Montage, String> {
    let Some(reference) = reference else {
        let identity = (0..labels.len()).map(|i| vec![(i, 1.0)]).collect();
        return Ok((labels.to_vec(), identity));
    };
    let probe =
        open_matrix(labels.to_vec(), 1.0, vec![0.0; labels.len()]).map_err(|e| e.to_string())?;
    let empty = FileSet {
        primary: "stream".into(),
        files: BTreeMap::new(),
    };
    let referenced = with_reference(probe, reference, &empty).map_err(|e| e.to_string())?;
    let resolved = referenced
        .info()
        .reference
        .clone()
        .expect("a referenced recording records its reference");
    let index = |label: &str| {
        labels
            .iter()
            .position(|l| l == label)
            .expect("the terms name the stream's channels")
    };
    Ok((
        resolved.channels.iter().map(|c| c.label.clone()).collect(),
        resolved
            .channels
            .iter()
            .map(|c| {
                c.terms
                    .iter()
                    .map(|t| (index(&t.source), t.weight))
                    .collect()
            })
            .collect(),
    ))
}

/// The request of `args` for one window over `rows` rows of `channels` channels.
fn request(args: &StreamArgs, channels: usize, rows: usize) -> Result<DDARequest, String> {
    let pairs = |p: &Option<Vec<String>>| p.as_deref().map(parse_pairs).transpose();
    Ok(DDARequest {
        file_path: String::new(),
        channels: Some((0..channels).collect()),
        time_range: TimeRange {
            start: 0.0,
            end: rows.saturating_sub(1) as f64,
        },
        preprocessing_options: PreprocessingOptions::default(),
        algorithm_selection: AlgorithmSelection {
            enabled_variants: normalize_variants(&args.variants)?,
            select_mask: None,
        },
        window_parameters: WindowParameters {
            window_length: args.wl,
            window_step: args.wl,
            ct_window_length: None,
            ct_window_step: None,
        },
        delay_parameters: DelayParameters {
            delays: args.delays.clone(),
        },
        ct_channel_pairs: pairs(&args.ct_pairs)?,
        cd_channel_pairs: pairs(&args.cd_pairs)?,
        model_parameters: Some(ModelParameters {
            dm: DEFAULT_MODEL_DIMENSION,
            order: DEFAULT_POLYNOMIAL_ORDER,
            nr_tau: args.delays.len() as u32,
        }),
        model_terms: Some(args.model.clone()),
        variant_configs: None,
        sampling_rate: None,
    })
}

/// The fewest rows that hold one DDA window of `args`: the window plus what the delays and derivatives reach back.
fn rows_needed(args: &StreamArgs, channels: usize) -> Result<usize, String> {
    let reach = 2 * args.delays.iter().copied().max().unwrap_or(0).max(0) as usize + 16;
    for rows in args.wl as usize..=args.wl as usize + reach {
        let zeros = vec![vec![0.0; channels]; rows];
        if run_request_on_matrix(&request(args, channels, rows)?, &zeros, None)
            .is_ok_and(|r| !r.q_matrix.first().is_none_or(Vec::is_empty))
        {
            return Ok(rows);
        }
    }
    Err(format!(
        "no window of {} samples fits {} rows; check --wl and --delays",
        args.wl,
        args.wl as usize + reach
    ))
}

/// How long a connection has to complete its WebSocket handshake.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long one message may wait on a client before the client is dropped (`Clients::send`).
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// Messages a client may fall behind before it is dropped.
const CLIENT_BACKLOG: usize = 64;
/// Handshakes in progress at once; further connections are closed until one finishes.
const MAX_HANDSHAKES: usize = 16;

/// The web app's connections, which every message goes to. Each client has a writer thread fed by a bounded
/// channel, so a slow client never holds up the stream or the others: one that falls `CLIENT_BACKLOG` messages
/// behind, or whose socket fails, is dropped.
#[derive(Clone, Default)]
struct Clients(Arc<Mutex<Vec<std::sync::mpsc::SyncSender<Message>>>>);

impl Clients {
    fn send(&self, message: Message) {
        self.0
            .lock()
            .unwrap()
            .retain(|client| client.try_send(message.clone()).is_ok());
    }

    /// Starts the writer of `socket` and adds it.
    fn add(&self, mut socket: WebSocket<TcpStream>) {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Message>(CLIENT_BACKLOG);
        std::thread::spawn(move || {
            for message in receiver {
                if socket.send(message).is_err() {
                    break;
                }
            }
        });
        self.0.lock().unwrap().push(sender);
    }

    /// Accepts on 127.0.0.1:`port` the clients whose address carries `token`, each greeted with `header`.
    // The handshake callback's error type is tungstenite's HTTP response.
    #[allow(clippy::result_large_err)]
    fn serve(&self, port: u16, token: String, header: Value) -> Result<(), String> {
        let listener =
            TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("127.0.0.1:{port}: {e}"))?;
        let clients = self.clone();
        let handshakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                // Each handshake on a thread of its own, with deadlines: a connection that never completes one, or a
                // client that stops reading, is dropped without stalling the others or the stream.
                use std::sync::atomic::Ordering::Relaxed;
                if handshakes.fetch_add(1, Relaxed) >= MAX_HANDSHAKES {
                    handshakes.fetch_sub(1, Relaxed);
                    continue;
                }
                let (clients, token, header) = (clients.clone(), token.clone(), header.clone());
                let handshakes = handshakes.clone();
                std::thread::spawn(move || {
                    let _done = Finished(&handshakes);
                    let timeouts = stream
                        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
                        .and(stream.set_write_timeout(Some(SEND_TIMEOUT)));
                    if timeouts.is_err() {
                        return;
                    }
                    let expected = format!("token={token}");
                    let checked = |request: &tungstenite::handshake::server::Request, response| {
                        if request
                            .uri()
                            .query()
                            .is_some_and(|q| q.split('&').any(|p| p == expected))
                        {
                            Ok(response)
                        } else {
                            let mut refused = tungstenite::handshake::server::ErrorResponse::new(
                                Some("token required".into()),
                            );
                            *refused.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
                            Err(refused)
                        }
                    };
                    if let Ok(mut socket) = tungstenite::accept_hdr(stream, checked) {
                        if socket.send(Message::text(header.to_string())).is_ok() {
                            clients.add(socket);
                        }
                    }
                });
            }
        });
        Ok(())
    }
}

/// Counts a handshake as finished when dropped, on every path out of its thread.
struct Finished<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for Finished<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn execute(args: StreamArgs) -> Result<(), Failure> {
    stream(&args).map_err(input_error)
}

fn stream(args: &StreamArgs) -> Result<(), String> {
    // The checks `run` makes, before waiting for a stream.
    check_request(&request(args, 1, args.wl as usize)?)?;
    if args.ws > args.wl {
        return Err(format!(
            "Window step ({}) must not exceed window length ({})",
            args.ws, args.wl
        ));
    }
    let reference = args.reference.parse()?;
    let model = args
        .classify
        .as_deref()
        .map(|path| -> Result<ClassifierModel, String> {
            let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
            let value: Value = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
            serde_json::from_value(value.get("model").cloned().unwrap_or(value))
                .map_err(|e| format!("{path}: {e}"))
        })
        .transpose()?;
    let mut inlet =
        Inlet::resolve(&args.by, &args.stream, args.timeout).map_err(|e| e.to_string())?;
    let info = inlet.info.clone();
    let rate = info.sample_rate_hz;
    if rate <= 0.0 {
        return Err(format!(
            "{} has an irregular rate: DDA needs a fixed one",
            info.name
        ));
    }
    let pre_opts = PreprocessingOptions {
        highpass: args.highpass,
        lowpass: args.lowpass,
        notch: args.notch,
    };
    validate_preprocessing(&pre_opts, Some(rate)).map_err(|e| e.to_string())?;
    let filter_spec = FilterSpec::from_options(&pre_opts);
    let (labels, terms) = montage(&info.channels, reference.as_ref())?;
    let mut online_filter = CausalBiquadCascade::new(labels.len(), filter_spec, rate);
    let need = rows_needed(args, labels.len())?;
    // The classifier reads its own channels, by label, from the derived ones.
    let classify = model
        .map(|m| -> Result<(ClassifierModel, Vec<usize>), String> {
            let columns = m
                .channels
                .iter()
                .map(|c| {
                    labels
                        .iter()
                        .position(|l| l == c)
                        .ok_or_else(|| format!("the stream has no channel {c} the model reads"))
                })
                .collect::<Result<_, _>>()?;
            Ok((m, columns))
        })
        .transpose()?;
    let segment_rows = (args.segment * rate).round() as usize;
    let keep = need.max(if classify.is_some() { segment_rows } else { 0 });
    eprintln!(
        "Streaming {} ({} channels at {rate} Hz): a result every {} samples",
        info.name,
        labels.len(),
        args.ws
    );

    let first = run_request_on_matrix(
        &request(args, labels.len(), need)?,
        &vec![vec![0.0; labels.len()]; need],
        Some(&labels),
    )
    .map_err(|e| e.to_string())?;
    let rows_of: BTreeMap<String, Vec<String>> = first
        .variant_results
        .iter()
        .flatten()
        .map(|v| {
            // One outlet channel per row: rows without labels are numbered, so the outlet stays numeric.
            let rows = v
                .channel_labels
                .clone()
                .filter(|labels| labels.len() == v.q_matrix.len())
                .unwrap_or_else(|| (1..=v.q_matrix.len()).map(|r| format!("row {r}")).collect());
            (v.variant_id.clone(), rows)
        })
        .collect();
    let outlets: BTreeMap<String, Outlet> = if args.outlet {
        rows_of
            .iter()
            .map(|(id, rows)| {
                Ok((
                    id.clone(),
                    Outlet::new(
                        &format!("{}-{id}", info.name),
                        "DDA",
                        rows,
                        rate / args.ws as f64,
                    )?,
                ))
            })
            .collect::<crate::error::Result<_>>()
            .map_err(|e| e.to_string())?
    } else {
        BTreeMap::new()
    };
    let class_outlet = match (&classify, args.outlet) {
        (Some(_), true) => Some(
            Outlet::new(&format!("{}-class", info.name), "Markers", &[], 0.0)
                .map_err(|e| e.to_string())?,
        ),
        _ => None,
    };
    let clients = Clients::default();
    if let Some(port) = args.serve {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let header = json!({
            "type": "header",
            "name": info.name,
            "kind": info.kind,
            "channels": labels,
            "sample_rate_hz": rate,
            "variants": rows_of,
            "classes": classify.as_ref().map(|(m, _)| m.lda.classes.clone()),
        });
        clients.serve(port, token.clone(), header)?;
        eprintln!("Serving the web app at ws://127.0.0.1:{port}/?token={token}");
    }

    let mut sample_writer = if let Some(dir) = &args.record {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create record dir '{dir}': {e}"))?;
        let meta = json!({
            "name": info.name,
            "kind": info.kind,
            "channels": labels,
            "sample_rate_hz": rate,
            "variants": rows_of,
            "filter": {
                "highpass": args.highpass,
                "lowpass": args.lowpass,
                "notch": args.notch,
            },
        });
        std::fs::write(
            Path::new(dir).join("stream_meta.json"),
            serde_json::to_string_pretty(&meta).unwrap_or_default(),
        )
        .map_err(|e| format!("failed to write stream_meta.json: {e}"))?;
        let file = std::fs::File::create(Path::new(dir).join("samples.csv"))
            .map_err(|e| format!("failed to create samples.csv: {e}"))?;
        let mut w = BufWriter::new(file);
        let mut header_line = String::from("t_s");
        for lbl in &labels {
            header_line.push(',');
            header_line.push_str(&lbl.replace(',', "_"));
        }
        header_line.push('\n');
        w.write_all(header_line.as_bytes())
            .map_err(|e| format!("failed to write samples.csv header: {e}"))?;
        Some(w)
    } else {
        None
    };

    let result_log_path = args
        .record
        .as_ref()
        .map(|dir| Path::new(dir).join("results.jsonl"));

    enum ComputeJob {
        Dda { t: f64, window: Vec<Vec<f64>> },
        Classify { t: f64, segment: Vec<Vec<f64>> },
    }

    // Decouple LSL ingestion from DDA/LDA computation via a bounded queue so high-rate
    // streams never stall `inlet.pull` while a heavy window is computing.
    let dda_req = request(args, labels.len(), need)?;
    let quiet = args.quiet;
    let worker_labels = labels.clone();
    let worker_clients = clients.clone();
    let (job_tx, job_rx) = std::sync::mpsc::sync_channel::<ComputeJob>(8);
    let worker = std::thread::spawn(move || -> Result<(), String> {
        let mut res_writer = match result_log_path {
            Some(path) => Some(BufWriter::new(
                std::fs::File::create(&path)
                    .map_err(|e| format!("failed to create '{}': {e}", path.display()))?,
            )),
            None => None,
        };
        for job in job_rx {
            match job {
                ComputeJob::Dda { t, window } => {
                    let result = run_request_on_matrix(&dda_req, &window, Some(&worker_labels))
                        .map_err(|e| e.to_string())?;
                    let mut variants = BTreeMap::new();
                    for v in result.variant_results.iter().flatten() {
                        let values: Vec<f64> = v
                            .q_matrix
                            .iter()
                            .map(|r| r.last().copied().unwrap_or(f64::NAN))
                            .collect();
                        if let Some(outlet) = outlets.get(&v.variant_id) {
                            outlet.push(&values).map_err(|e| e.to_string())?;
                        }
                        variants.insert(v.variant_id.clone(), values);
                    }
                    let message = json!({ "type": "dda", "t": t, "variants": variants });
                    let serialized = message.to_string();
                    if !quiet {
                        println!("{serialized}");
                    }
                    if let Some(w) = &mut res_writer {
                        let _ = writeln!(w, "{serialized}");
                        let _ = w.flush();
                    }
                    worker_clients.send(Message::text(serialized));
                }
                ComputeJob::Classify { t, segment } => {
                    if let Some((model, _)) = &classify {
                        let (class, scores) =
                            model.classify(&segment).map_err(|e| e.to_string())?;
                        if let Some(outlet) = &class_outlet {
                            outlet.push_text(&class).map_err(|e| e.to_string())?;
                        }
                        let message =
                            json!({ "type": "class", "t": t, "class": class, "scores": scores });
                        let serialized = message.to_string();
                        if !quiet {
                            println!("{serialized}");
                        }
                        if let Some(w) = &mut res_writer {
                            let _ = writeln!(w, "{serialized}");
                            let _ = w.flush();
                        }
                        worker_clients.send(Message::text(serialized));
                    }
                }
            }
        }
        Ok(())
    });

    let classify_columns: Option<Vec<usize>> = args
        .classify
        .as_deref()
        .map(|path| -> Result<Vec<usize>, String> {
            let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
            let value: Value = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
            let m: ClassifierModel =
                serde_json::from_value(value.get("model").cloned().unwrap_or(value))
                    .map_err(|e| format!("{path}: {e}"))?;
            m.channels
                .iter()
                .map(|c| {
                    labels
                        .iter()
                        .position(|l| l == c)
                        .ok_or_else(|| format!("the stream has no channel {c} the model reads"))
                })
                .collect()
        })
        .transpose()?;

    let width = info.channels.len().max(1);
    let mut chunk = vec![0.0; width * 1024];
    let mut buffer: VecDeque<Vec<f64>> = VecDeque::with_capacity(keep + 1024);
    let (mut seen, mut since_dda, mut since_class) = (0usize, 0usize, 0usize);
    let mut dropped_jobs = 0usize;
    let every_rows = ((args.every * rate).round() as usize).max(1);
    let loop_result: Result<(), String> = loop {
        let rows = match inlet.pull(&mut chunk, 1.0) {
            Ok(n) => n,
            Err(e) => break Err(e.to_string()),
        };
        let mut fresh = Vec::with_capacity(rows * labels.len());
        for row in chunk[..rows * width].chunks(width) {
            let mut derived: Vec<f64> = terms
                .iter()
                .map(|t| t.iter().map(|&(i, w)| w * row[i]).sum())
                .collect();
            if online_filter.is_active() {
                online_filter.process_row(&mut derived);
            }
            fresh.extend(derived.iter().map(|&v| v as f32));
            seen += 1;
            let t = seen as f64 / rate;
            if let Some(w) = &mut sample_writer {
                let _ = write!(w, "{t:.6}");
                for &v in &derived {
                    let _ = write!(w, ",{v:.6e}");
                }
                let _ = writeln!(w);
            }
            buffer.push_back(derived);
            if buffer.len() > keep {
                buffer.pop_front();
            }
            since_dda += 1;
            since_class += 1;
            if since_dda >= args.ws as usize && buffer.len() >= need {
                since_dda = 0;
                let window: Vec<Vec<f64>> =
                    buffer.iter().skip(buffer.len() - need).cloned().collect();
                if job_tx.try_send(ComputeJob::Dda { t, window }).is_err() {
                    dropped_jobs += 1;
                    if dropped_jobs == 1 || dropped_jobs.is_multiple_of(50) {
                        eprintln!(
                            "Warning: live DDA compute fell behind ({dropped_jobs} window(s) skipped to preserve stream ingestion)"
                        );
                    }
                }
            }
            if let Some(columns) = &classify_columns {
                if since_class >= every_rows && buffer.len() >= segment_rows {
                    since_class = 0;
                    let segment: Vec<Vec<f64>> = buffer
                        .iter()
                        .skip(buffer.len() - segment_rows)
                        .map(|r| columns.iter().map(|&c| r[c]).collect())
                        .collect();
                    let _ = job_tx.try_send(ComputeJob::Classify { t, segment });
                }
            }
        }
        // The samples as the viewer draws them: f32, row-major over the derived channels.
        if !fresh.is_empty() {
            clients.send(Message::binary(
                fresh
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect::<Vec<u8>>(),
            ));
        }
        if args.duration.is_some_and(|d| seen as f64 / rate >= d) {
            break Ok(());
        }
    };
    if let Some(mut w) = sample_writer {
        let _ = w.flush();
    }
    drop(job_tx);
    let worker_result = worker
        .join()
        .map_err(|_| "live stream compute thread panicked".to_string())?;
    loop_result.and(worker_result)
}
