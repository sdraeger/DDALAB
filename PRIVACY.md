# DDALAB privacy policy

Effective date: December 13, 2026

DDALAB is open-source software for Delay Differential Analysis (DDA) of EEG, iEEG, and other multichannel time-series recordings, maintained by Simon Dräger. This policy covers the `ddalab` command-line program (including the Windows Package Manager package `sdraeger.DDALAB`), the `ddalab` Python package, the BIDS App container image (`ghcr.io/sdraeger/ddalab`), and the web application at `https://ddalab.org/`.

DDALAB is local-first software. The maintainer operates no backend server that receives your recordings, annotations, analysis results, or usage data.

## Telemetry and analytics

DDALAB collects no telemetry, analytics, usage metrics, or crash reports. Neither the command-line program nor the web application includes third-party analytics or tracking scripts.

## Data processed and stored locally

### Command-line program and Python package

The `ddalab` executable reads recording files (EDF, BDF, BrainVision, EEGLAB, BIDS sidecars, and delimited text), optional montage or electrode position tables, classification label files, and saved result files from paths you provide.

Analysis outputs are written to paths you choose (`--output`, `--bundle`, batch output directories, or standard output). Saved result files (`ddalab.result/2` JSON documents and bundles) contain channel labels, sampling rates, window timings, analysis parameters, re-referencing weights, and numeric DDA outputs. Recording header identity fields (patient name or ID, recording ID, and start date) are excluded from `RecordingInfo` and MCP responses.

There is one automatic local cache: when `ddalab mcp` runs `run_dda` or `classify` without an explicit `output` path, it writes the resulting JSON file (`<id>.json` or `classify-<uuid>.json`) inside your per-user cache directory (`ddalab-mcp` under `%LOCALAPPDATA%` on Windows, `~/Library/Caches` on macOS, or `$XDG_CACHE_HOME` / `~/.cache` on Linux, falling back to the OS temporary directory). On Unix systems this directory is created with owner-only (`0700`) permissions.

### Web application (`https://ddalab.org/`)

The web application runs the DDALAB engine locally in your browser using WebAssembly and Web Workers. Local recordings opened from disk are read in place and stay on your device.

To preserve your workspace across sessions, the web application stores the following data inside your browser profile for the `https://ddalab.org` origin:

- Browser IndexedDB (`ddalab`): recent recording fingerprints, analysis history metadata, batch records, saved file handles, open tab state, and user annotations.
- Browser Origin Private File System (OPFS): cached waveform overview tiles, stored analysis result bundles, and any public OpenNeuro recordings you explicitly choose to keep offline.
- Browser `localStorage`: interface preferences (theme, colormap, filter settings, GPU toggle, panel layout, and window session IDs).
- Service Worker cache: static application files (`index.html`, JavaScript, CSS, and the WebAssembly binary) for offline execution. Recordings and analysis results are never stored in the Service Worker cache.

When you choose Export project, DDALAB writes a `.ddalab` zip archive containing the selected recordings, companion BIDS sidecars, annotations, views, and results directly to disk.

## Network features, purposes, and third-party processors

DDALAB only initiates network communication when you use specific features or load the hosted web application. All processing serves only the signal inspection, analysis, classification, streaming, and export actions you initiate.

### Command-line program (`ddalab`)

The `ddalab` binary contains no HTTP client and makes no outbound internet connections on its own. Two optional subcommands exchange data with other processes or devices:

- Live streams (`ddalab stream`): loads a user-installed `liblsl` library to read from Lab Streaming Layer (LSL) streams on your local network. Passing `--outlet` publishes numeric DDA outputs (and optional class labels) as LSL streams on the local network via LSL multicast. Passing `--serve <port>` starts a local WebSocket server bound to `127.0.0.1:<port>` protected by a random per-run token so the web application on the same machine can display live results.
- AI agent integration (`ddalab mcp`): communicates locally over standard input and standard output (JSON-RPC) with an MCP client you configure (such as Claude Code or Claude Desktop). DDALAB itself does not transmit data over the internet, but your MCP client forwards every tool call argument and tool response to your chosen AI model provider. That provider acts as a third-party data processor under your or your institution's agreement with it.

### Web application (`https://ddalab.org/`)

The web application enforces a Content Security Policy restricting network connections to `'self'`, `https://openneuro.org`, `https://s3.amazonaws.com`, and local loopback WebSockets (`ws://127.0.0.1:*` and `ws://localhost:*`):

- Static hosting and updates: loading `https://ddalab.org/` and checking for application updates requests static files from GitHub Pages (GitHub, Inc.), which logs standard HTTP request metadata (such as IP address and user agent) under GitHub's privacy statement. Self-hosted deployments (`ddalab-web-<version>.zip` or `ghcr.io/sdraeger/ddalab-web`) contact only your own web server.
- Public dataset streaming (OpenNeuro): when you search or open a dataset in the OpenNeuro library, your browser sends search queries to `https://openneuro.org/crn/graphql` and reads public dataset byte ranges from `https://openneuro.org` and `https://s3.amazonaws.com/openneuro.org/...` (Amazon Web Services). Local files are never transmitted to OpenNeuro or AWS.
- Local live streams: when you paste a local `ddalab stream --serve` URL, the browser connects to `127.0.0.1` or `localhost` on your machine.

## HIPAA mode in `ddalab mcp` and its limits

`ddalab mcp` starts in HIPAA mode by default.

What HIPAA mode does:

- Exposes `ddalab_info`, `inspect_recording`, `run_dda`, `read_result`, `classify`, `predict`, and `delay_landscape`.
- Withholds annotation text from `inspect_recording`, returning only onset and duration timestamps (`annotation_text_withheld: true`).
- Disables the `read_samples` tool so raw signal samples are withheld from the model.
- Refuses `classify` requests that match against annotation text (`classes`), requiring external label tables or BIDS `participants.tsv` columns instead.
- Omits recording header identity fields (patient, recording, and start date) in both HIPAA mode and `--no-hipaa` mode.

What HIPAA mode does not cover:

- Tool arguments and tool responses still travel through your MCP client to the external AI model provider. That includes local file paths and filenames, channel labels, sampling rates, recording durations, annotation timestamps, parser warnings, and numeric DDA or classification outputs.
- HIPAA mode does not by itself achieve legal HIPAA compliance and does not establish a Business Associate Agreement (BAA) with any AI provider. Institutions handling Protected Health Information (PHI) must confirm that a BAA and institutional approval cover the model provider before using MCP with clinical data.
- HIPAA mode does not restrict any other tools available to the AI agent (such as shell execution or direct file-reading tools). Users working near clinical recordings should deny agent file and shell access to patient directories and use copies with cleared headers and non-identifying filenames.
- HIPAA mode does not encrypt files at rest or secure the host operating system.
- Passing `ddalab mcp --no-hipaa` disables these safeguards, exposing annotation text and enabling `read_samples` (up to 10,000 samples per call). Use `--no-hipaa` only on recordings without patient data.

## Retention and deletion

The maintainer stores no user data and holds nothing to retain or delete.

- Command-line program: files written to paths you specify persist until you delete them. Cached MCP outputs in `<cache_dir>/ddalab-mcp` persist until you delete that folder (for example `%LOCALAPPDATA%\ddalab-mcp` on Windows, `~/Library/Caches/ddalab-mcp` on macOS, or `~/.cache/ddalab-mcp` on Linux).
- Web application: browser storage persists on your device until you remove individual results or offline copies inside DDALAB, or clear site data for `https://ddalab.org` in your browser settings. Uninstalling the installed web app leaves browser site data in place until you clear it.

## User controls

- Offline operation: the command-line program works entirely offline. The installed web application works offline after first load, and institutions that block external websites can self-host `ddalab-web-<version>.zip` or `ghcr.io/sdraeger/ddalab-web` on an internal HTTPS server.
- Network opt-in: no OpenNeuro requests occur unless you use the OpenNeuro browser; no LSL multicast or local WebSocket opens unless you run `ddalab stream`; no AI integration runs unless you configure `ddalab mcp`.
- Output paths: pass `--output` or `--bundle` to control every file written by the CLI, including MCP `run_dda` and `classify` calls.
- De-identification: clear recording header fields with DDALAB's metadata editor and use non-identifying file and folder names before sharing `.ddalab` archives or connecting an MCP client.

## Contact and updates

Changes to this policy are tracked in version control at <https://github.com/sdraeger/DDALAB/blob/main/PRIVACY.md>. Privacy questions or reports can be opened at <https://github.com/sdraeger/DDALAB/issues>.
