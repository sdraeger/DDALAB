// The DDA settings form as a request. Only what the form itself decides is checked here: its fields, the standard
// mode's fixed model and the run interval in samples. The core checks the request (channel indices, variants) when it
// plans the run, and its message is shown as it is.
import type { DDARequest, RecordingInfo, VariantInfo } from "./types";

/** Optional physical-time specification so batches scale consistently across mixed sampling rates. */
export interface PhysicalTiming {
  wlS?: number;
  wsS?: number;
  delaysMs?: number[];
}

/** What the form holds, as typed. Expert values stay here in standard mode, which does not send them. */
export interface DdaForm {
  expert: boolean;
  /** Abbreviations of the chosen variants. */
  variants: string[];
  windowLength: string;
  windowStep: string;
  delays: string;
  modelTerms: string;
  dm: string;
  order: string;
  nrTau: string;
  /** Optional zero-phase Butterworth highpass cutoff in Hz (empty = off). */
  highpass?: string;
  /** Optional zero-phase Butterworth lowpass cutoff in Hz (empty = off). */
  lowpass?: string;
  /** Optional zero-phase power-line notch frequency in Hz ("" | "50" | "60"). */
  notch?: "" | "50" | "60";
  /** Physical units retained when edited in `s / ms` mode or chosen from a preset. */
  physicalTiming?: PhysicalTiming;
}

export interface DdaDraft extends Omit<DdaForm, "variants"> {
  /** The chosen variants' metadata, from the core (`Engine.version`). */
  variants: VariantInfo[];
  /** Indices into the recording's analysis channels. */
  channels: number[];
  /** The run interval in seconds: the selection, or the whole recording when nothing is selected. */
  startS: number;
  endS: number;
}

/** What standard mode always sends (the CLI's defaults). */
export const STANDARD = { delays: [7, 10], modelTerms: [1, 2, 10], dm: 4, order: 4, nrTau: 2 };

export interface DdaPreset {
  id: string;
  name: string;
  citation: string;
  variants: string[];
  /** Physical window length and step in seconds (scaled by recording rate when known). */
  windowS: number;
  stepS: number;
  /** Reference sampling rate in Hz at which the preset's sample delays were characterized. */
  referenceRateHz: number;
  delays: number[];
  modelTerms: number[];
  dm: number;
  order: number;
  nrTau: number;
  expert: boolean;
}

/** Literature-cited DDA starting configurations across common neurophysiology modalities. */
export const DDA_PRESETS: readonly DdaPreset[] = [
  {
    id: "ieeg_canonical",
    name: "iEEG / Seizure (canonical)",
    citation: "Lainscsek et al., Chaos 2019 — standard ST model [1, 2, 10]",
    variants: ["ST"],
    windowS: 2.0,
    stepS: 1.0,
    referenceRateHz: 500,
    delays: [7, 10],
    modelTerms: [1, 2, 10],
    dm: 4,
    order: 4,
    nrTau: 2,
    expert: false,
  },
  {
    id: "scalp_eeg",
    name: "Scalp EEG (resting / sleep)",
    citation: "Lainscsek & Sejnowski, Neural Comput. 2015 — ST [1, 2, 10]",
    variants: ["ST"],
    windowS: 2.0,
    stepS: 1.0,
    referenceRateHz: 250,
    delays: [7, 10],
    modelTerms: [1, 2, 10],
    dm: 4,
    order: 4,
    nrTau: 2,
    expert: false,
  },
  {
    id: "coupled_cd_de",
    name: "Coupled dynamics (ST + CT + CD + DE)",
    citation: "Lainscsek et al., Chaos 2019 — cross-dynamical coupling [1, 2, 6]",
    variants: ["ST", "CT", "CD", "DE"],
    windowS: 2.0,
    stepS: 1.0,
    referenceRateHz: 500,
    delays: [7, 10],
    modelTerms: [1, 2, 6],
    dm: 4,
    order: 4,
    nrTau: 2,
    expert: true,
  },
  {
    id: "ecg",
    name: "ECG / Cardiac dynamics",
    citation: "Lainscsek & Sejnowski, Chaos 2013 — ST [1, 2, 10], delays 5 & 10",
    variants: ["ST"],
    windowS: 4.0,
    stepS: 1.0,
    referenceRateHz: 250,
    delays: [5, 10],
    modelTerms: [1, 2, 10],
    dm: 4,
    order: 4,
    nrTau: 2,
    expert: true,
  },
];

function scalePositiveDelays(raw: readonly number[], factor: number): number[] {
  const out: number[] = [];
  for (const value of raw) {
    if (value === 0) {
      out.push(0);
      continue;
    }
    let scaled = Math.max(1, Math.round(value * factor));
    const prev = out[out.length - 1];
    if (prev !== undefined && scaled <= prev) scaled = prev + 1;
    out.push(scaled);
  }
  return out;
}

function sameNumbers(a: readonly number[], b: readonly number[]): boolean {
  return a.length === b.length && a.every((v, i) => v === b[i]);
}

/** Converts `preset` into a `DdaForm` patch scaled to the recording's sampling rate `rateHz` (when known). */
export function presetToForm(preset: DdaPreset, rateHz: number): DdaForm {
  const rate = rateHz > 0 ? rateHz : preset.referenceRateHz;
  const wl = Math.max(16, Math.round(preset.windowS * rate));
  const ws = Math.max(1, Math.min(wl, Math.round(preset.stepS * rate)));
  const scaledDelays = scalePositiveDelays(preset.delays, rate / preset.referenceRateHz);
  const delaysMs = preset.delays.map((d) => Number(((d * 1000) / preset.referenceRateHz).toFixed(4)));
  const needsExpert = preset.expert || !sameNumbers(scaledDelays, STANDARD.delays);
  return {
    expert: needsExpert,
    variants: [...preset.variants],
    windowLength: String(wl),
    windowStep: String(ws),
    delays: scaledDelays.join(", "),
    modelTerms: preset.modelTerms.join(" "),
    dm: String(preset.dm),
    order: String(preset.order),
    nrTau: String(preset.nrTau),
    physicalTiming: {
      wlS: preset.windowS,
      wsS: preset.stepS,
      delaysMs,
    },
  };
}

/** Resolves any stored `physicalTiming` fields in `form` into sample counts for `rateHz`. */
export function resolveFormForRate(form: DdaForm, rateHz: number): DdaForm {
  const timing = form.physicalTiming;
  if (!timing || !(rateHz > 0)) return form;
  let next = form;
  if (timing.wlS !== undefined && timing.wlS > 0) {
    const wl = Math.max(1, Math.round(timing.wlS * rateHz));
    next = { ...next, windowLength: String(wl) };
  }
  if (timing.wsS !== undefined && timing.wsS > 0) {
    const wl = Number(next.windowLength) || 1;
    const ws = Math.max(1, Math.min(wl, Math.round(timing.wsS * rateHz)));
    next = { ...next, windowStep: String(ws) };
  }
  if (timing.delaysMs && timing.delaysMs.length > 0) {
    const scaled = scalePositiveDelays(timing.delaysMs, rateHz / 1000);
    const needsExpert = next.expert || !sameNumbers(scaled, STANDARD.delays);
    next = { ...next, expert: needsExpert, delays: scaled.join(", ") };
  }
  return next;
}

/** The window defaults are the CLI's; ST is its default variant. */
export const DEFAULT_FORM: DdaForm = {
  expert: false,
  variants: ["ST"],
  windowLength: "200",
  windowStep: "100",
  delays: STANDARD.delays.join(", "),
  modelTerms: STANDARD.modelTerms.join(" "),
  dm: String(STANDARD.dm),
  order: String(STANDARD.order),
  nrTau: String(STANDARD.nrTau),
  highpass: "",
  lowpass: "",
  notch: "",
};

/** Positions in the "ST CT CD RESERVED DE SY" mask (`SELECT_MASK_SIZE` in dda-rs `variants.rs`). */
const SELECT_MASK_SIZE = 6;

/** Whole numbers from at least `min`, separated by commas or spaces; `undefined` when one is not. */
function wholeNumbers(text: string, min: number): number[] | undefined {
  const parts = text.split(/[\s,]+/).filter(Boolean);
  const ok = parts.length > 0 && parts.every((p) => /^\d+$/.test(p) && Number(p) >= min);
  return ok ? parts.map(Number) : undefined;
}

/**
 * The settings of `form` with `variants` chosen, as numbers, and why the ones that are not valid are not: the window,
 * the step, the variants and, in expert mode, the model. What a run adds (channels, interval) `validateRequest` checks.
 */
export function readSettings(form: Omit<DdaForm, "variants">, variants: VariantInfo[]) {
  const errors: Record<string, string> = {};
  const positive = (field: "windowLength" | "windowStep" | "dm" | "order" | "nrTau", name: string) => {
    const text = form[field].trim();
    if (/^\d+$/.test(text) && Number(text) >= 1) return Number(text);
    errors[field] = `${name} must be a whole number above 0`;
    return 0;
  };

  if (variants.length === 0) errors.variants = "Choose at least one variant";
  const windowLength = positive("windowLength", "The window");
  const windowStep = positive("windowStep", "The step");

  let model = STANDARD;
  if (form.expert) {
    const nrTau = positive("nrTau", "The delays used");
    const delays = wholeNumbers(form.delays, 0);
    if (!delays) errors.delays = "Delays must be non-negative whole numbers";
    else if (delays.length < nrTau)
      errors.delays = `Give at least ${nrTau} delays, as many as the delays used`;
    const modelTerms = wholeNumbers(form.modelTerms, 1);
    if (!modelTerms) errors.modelTerms = "Terms must be whole numbers above 0";
    model = {
      delays: delays ?? [],
      modelTerms: modelTerms ?? [],
      dm: positive("dm", "The dimension"),
      order: positive("order", "The order"),
      nrTau,
    };
  }
  const parseOptionalHz = (raw: string | undefined, key: "highpass" | "lowpass", label: string) => {
    const text = (raw ?? "").trim();
    if (text === "") return null;
    const value = Number(text);
    if (Number.isFinite(value) && value > 0) return value;
    errors[key] = `${label} must be a positive frequency in Hz`;
    return null;
  };
  const highpass = parseOptionalHz(form.highpass, "highpass", "Highpass");
  const lowpass = parseOptionalHz(form.lowpass, "lowpass", "Lowpass");
  if (highpass !== null && lowpass !== null && highpass >= lowpass) {
    errors.lowpass = "Lowpass must be above highpass";
  }
  const notchRaw = (form.notch ?? "").trim();
  const notch = notchRaw === "50" || notchRaw === "60" ? Number(notchRaw) : null;

  return { errors, windowLength, windowStep, model, preprocessing: { highpass, lowpass, notch } };
}

export function validateRequest(
  draft: DdaDraft,
  info: RecordingInfo,
): { request?: DDARequest; errors: Record<string, string> } {
  const { errors, windowLength, windowStep, model, preprocessing } = readSettings(draft, draft.variants);
  const nyquist = info.sample_rate_hz / 2;
  if (preprocessing.highpass !== null && preprocessing.highpass >= nyquist) {
    errors.highpass = `Highpass must be below Nyquist (${nyquist} Hz)`;
  }
  if (preprocessing.lowpass !== null && preprocessing.lowpass >= nyquist) {
    errors.lowpass = `Lowpass must be below Nyquist (${nyquist} Hz)`;
  }
  if (preprocessing.notch !== null && preprocessing.notch >= nyquist) {
    errors.notch = `Notch (${preprocessing.notch} Hz) must be below Nyquist (${nyquist} Hz)`;
  }
  const { channels } = draft;
  const pairwise = draft.variants.filter((v) => v.channel_format !== "individual");
  if (channels.length === 0) errors.channels = "Choose at least one channel";
  else if (pairwise.length > 0 && channels.length < 2) {
    errors.channels = `${pairwise.map((v) => v.abbreviation).join(" and ")} ${pairwise.length === 1 ? "needs" : "need"} at least two channels`;
  }

  // Seconds become samples as the CLI's `--start` and `--end` do; the end is inclusive.
  const sample = (s: number) => Math.max(0, Math.floor(s * info.sample_rate_hz + 1e-6));
  const start = sample(draft.startS);
  const end = Math.min(sample(draft.endS), info.sample_count - 1);
  if (!(end > start)) errors.range = "The interval must end after it starts, within the recording";
  // The core's shortest interval (`analysis_window_count` in dda-rs engine.rs): WL + 2 dm + max(delays) - 1 samples.
  const needed = windowLength + 2 * model.dm + Math.max(...model.delays) - 1;
  if (end > start && end - start + 1 < needed) {
    const has = (end - start + 1).toLocaleString("en");
    errors.range = `The interval has ${has} samples and these settings need at least ${needed.toLocaleString("en")}`;
  }

  if (Object.keys(errors).length > 0) return { errors };
  const mask = Array.from({ length: SELECT_MASK_SIZE }, (_, i) =>
    draft.variants.some((v) => v.position === i) ? 1 : 0,
  );
  const formats = new Set(pairwise.map((v) => v.channel_format));
  const pairs = (directed: boolean) =>
    channels.flatMap((i) =>
      channels.filter((j) => (directed ? j !== i : j > i)).map((j): [number, number] => [i, j]),
    );
  const hasFilter =
    preprocessing.highpass !== null || preprocessing.lowpass !== null || preprocessing.notch !== null;
  return {
    errors,
    request: {
      file_path: info.input_files[0],
      channels,
      time_range: { start, end },
      preprocessing_options: {
        highpass: preprocessing.highpass,
        lowpass: preprocessing.lowpass,
        ...(preprocessing.notch !== null && { notch: preprocessing.notch }),
      },
      algorithm_selection: {
        enabled_variants: draft.variants.map((v) => v.abbreviation),
        select_mask: mask.join(" "),
      },
      window_parameters: { window_length: windowLength, window_step: windowStep },
      delay_parameters: { delays: model.delays },
      ...(formats.has("pairs") && { ct_channel_pairs: pairs(false) }),
      ...(formats.has("directed_pairs") && { cd_channel_pairs: pairs(true) }),
      model_parameters: { dm: model.dm, order: model.order, nr_tau: model.nrTau },
      model_terms: model.modelTerms,
      ...(hasFilter && { sampling_rate: info.sample_rate_hz }),
    },
  };
}
