//! The metadata every recording format reports and the trait every format reader implements.

use crate::error::{DDAError, Result};
use serde::{Deserialize, Serialize};

/// How the file stores its samples.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawType {
    I16,
    I24,
    I32,
    F32,
    F64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelKind {
    Signal,
    Annotation,
    Status,
    Other,
}

/// Physical value = `raw * gain + offset`, in SI units (volts for voltage).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ChannelInfo {
    pub label: String,
    pub unit: String,
    pub sample_rate_hz: f64,
    pub gain: f64,
    pub offset: f64,
    pub kind: ChannelKind,
    pub bids_status: Option<String>,
    pub bids_type: Option<String>,
    /// Optional 3D sensor/electrode coordinates `[x, y, z]` (from BIDS `*_electrodes.tsv` or FIFF `FIFF_CH_INFO`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coords: Option<[f64; 3]>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Annotation {
    pub onset_s: f64,
    pub duration_s: f64,
    pub label: String,
    pub source: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RecordingInfo {
    pub format: String,
    pub channels: Vec<ChannelInfo>,
    /// The rate shared by the most signal channels (ties: the higher rate).
    pub sample_rate_hz: f64,
    /// Samples per channel at `sample_rate_hz`.
    pub sample_count: u64,
    pub duration_s: f64,
    pub raw_type: RawType,
    pub annotations: Vec<Annotation>,
    pub warnings: Vec<String>,
    pub input_files: Vec<String>,
    /// The reference the analysis channels were derived with; `None` for the recording's own channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<super::ResolvedReference>,
}

impl ChannelInfo {
    /// BIDS channels.tsv marks it bad: analyses leave it out by default.
    pub fn is_bad(&self) -> bool {
        self.bids_status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("bad"))
    }
}

impl RecordingInfo {
    /// Indices into `channels` of the signal channels at `sample_rate_hz`, in recording order.
    /// `DDARequest` channel indices count in this list.
    pub fn analysis_channels(&self) -> Vec<usize> {
        (0..self.channels.len())
            .filter(|&i| {
                let channel = &self.channels[i];
                channel.kind == ChannelKind::Signal && channel.sample_rate_hz == self.sample_rate_hz
            })
            .collect()
    }

    /// Refuses an empty or out-of-range channel list and rows outside the recording.
    pub(crate) fn check_read(&self, channels: &[usize], row0: u64, rows: usize) -> Result<()> {
        if channels.is_empty() {
            return Err(DDAError::InvalidParameter(
                "no channels requested".to_string(),
            ));
        }
        if let Some(c) = channels.iter().find(|&&c| c >= self.channels.len()) {
            return Err(DDAError::InvalidParameter(format!(
                "channel {c} is out of range for {} channels",
                self.channels.len()
            )));
        }
        let total = self.sample_count;
        if row0.checked_add(rows as u64).is_none_or(|end| end > total) {
            return Err(DDAError::InvalidParameter(format!(
                "rows {row0}..{row0}+{rows} pass the {total} rows of the recording"
            )));
        }
        Ok(())
    }
}

/// Channel arguments index `RecordingInfo::channels`.
pub trait Reader: Send + Sync {
    fn info(&self) -> &RecordingInfo;

    /// All annotations and the warnings raised finding them. `RecordingInfo::annotations` holds only
    /// what opening the file finds cheaply. A format whose annotations cost a pass over the file overrides this.
    fn scan_annotations(&self) -> Result<(Vec<Annotation>, Vec<String>)> {
        Ok((self.info().annotations.clone(), Vec::new()))
    }

    /// `rows` rows from `row0` as `[row][channel]`, physical SI values.
    fn read_rows(&self, channels: &[usize], row0: u64, rows: usize) -> Result<Vec<Vec<f64>>>;

    /// `rows` samples from `row0` as `[channel][row]` (channel-major contiguous), physical SI values.
    /// Format readers whose on-disk layout decodes directly per sample override this to avoid
    /// row-major allocation and transposition.
    fn read_columns(&self, channels: &[usize], row0: u64, rows: usize) -> Result<Vec<Vec<f64>>> {
        let row_major = self.read_rows(channels, row0, rows)?;
        let mut cols = vec![vec![0.0_f64; row_major.len()]; channels.len()];
        for (r, row) in row_major.iter().enumerate() {
            for (c, &v) in row.iter().enumerate() {
                cols[c][r] = v;
            }
        }
        Ok(cols)
    }

    /// The stored samples, uncalibrated, row-major into `out` (`rows * channels.len()` values).
    fn read_raw_f32(
        &self,
        channels: &[usize],
        row0: u64,
        rows: usize,
        out: &mut [f32],
    ) -> Result<()>;
}
