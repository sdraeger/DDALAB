import { expect, test } from "vitest";
import { type DdaDraft, DEFAULT_FORM, readSettings, validateRequest } from "./ddaForm";
import type { RecordingInfo, VariantInfo } from "./types";

const variant = (abbreviation: string, position: number, channel_format: VariantInfo["channel_format"]) =>
  ({ abbreviation, position, channel_format }) as VariantInfo;
const ST = variant("ST", 0, "individual");
const CT = variant("CT", 1, "pairs");
const CD = variant("CD", 2, "directed_pairs");

const info = {
  sample_rate_hz: 500,
  sample_count: 3000,
  input_files: ["fixture.vhdr", "fixture.eeg", "fixture.vmrk"],
} as RecordingInfo;

const draft = (change: Partial<DdaDraft> = {}): DdaDraft => ({
  ...DEFAULT_FORM,
  variants: [ST],
  channels: [0, 1],
  startS: 0,
  endS: 6,
  ...change,
});

test("negative_delay_rejected", () => {
  const { request, errors } = validateRequest(draft({ expert: true, delays: "7, -1" }), info);
  expect(request).toBeUndefined();
  expect(errors.delays).toMatch(/non-negative whole numbers/);
});

test("too_few_delays_rejected", () => {
  const { request, errors } = validateRequest(draft({ expert: true, delays: "7 10", nrTau: "3" }), info);
  expect(request).toBeUndefined();
  expect(errors.delays).toMatch(/at least 3/);
});

test("standard_mode_sends_canonical_defaults", () => {
  const expertValues = { delays: "1, 2, -3", modelTerms: "1 2", dm: "9", order: "x", nrTau: "5" };
  const kept = draft({ expert: false, ...expertValues });
  const { request, errors } = validateRequest(kept, info);
  expect(errors).toEqual({});
  expect(request?.delay_parameters.delays).toEqual([7, 10]);
  expect(request?.model_terms).toEqual([1, 2, 10]);
  expect(request?.model_parameters).toEqual({ dm: 4, order: 4, nr_tau: 2 });
  // The expert values stay in the draft for when expert mode is turned on again.
  expect(kept).toMatchObject(expertValues);
});

test("selection_maps_to_samples", () => {
  // 0.58 * 500 is 289.99999999999994 in f64: the 1e-6 makes it sample 290, as the CLI's `--start` does.
  const { request } = validateRequest(draft({ startS: 0.58, endS: 2 }), info);
  expect(request?.time_range).toEqual({ start: 290, end: 1000 });
  // The end is inclusive and stops at the last sample.
  expect(validateRequest(draft({ startS: 1, endS: 6 }), info).request?.time_range).toEqual({
    start: 500,
    end: 2999,
  });
  expect(validateRequest(draft({ startS: 2, endS: 2 }), info).errors.range).toBeDefined();
});

test("interval_shorter_than_the_model_needs_rejected", () => {
  // Standard mode needs 200 + 2 * 4 + 10 - 1 = 217 samples: samples 0 to 216.
  expect(validateRequest(draft({ startS: 0, endS: 0.432 }), info).errors).toEqual({});
  const { request, errors } = validateRequest(draft({ startS: 0, endS: 0.43 }), info);
  expect(request).toBeUndefined();
  expect(errors.range).toBe("The interval has 216 samples and these settings need at least 217");
  const expert = draft({ expert: true, windowLength: "100", delays: "3, 20", dm: "2", startS: 0, endS: 0.2 });
  expect(validateRequest(expert, info).errors.range).toBe(
    "The interval has 101 samples and these settings need at least 123",
  );
});

test("pairs_follow_the_variant_metadata", () => {
  const { request } = validateRequest(draft({ variants: [ST, CT, CD], channels: [0, 2, 3] }), info);
  expect(request?.algorithm_selection).toEqual({
    enabled_variants: ["ST", "CT", "CD"],
    select_mask: "1 1 1 0 0 0",
  });
  expect(request?.ct_channel_pairs).toEqual([
    [0, 2],
    [0, 3],
    [2, 3],
  ]);
  expect(request?.cd_channel_pairs).toEqual([
    [0, 2],
    [0, 3],
    [2, 0],
    [2, 3],
    [3, 0],
    [3, 2],
  ]);
  expect(validateRequest(draft({ variants: [CT], channels: [1] }), info).errors.channels).toBeDefined();
});

test("pair_variants_name_their_need_in_agreement", () => {
  const one = (variants: VariantInfo[]) =>
    validateRequest(draft({ variants, channels: [1] }), info).errors.channels;
  expect(one([CT])).toBe("CT needs at least two channels");
  expect(one([CT, CD])).toBe("CT and CD need at least two channels");
});

// The batch panel checks the settings before any recording is open: only the form's own fields count.
test("settings_are_checked_without_a_recording", () => {
  expect(readSettings(DEFAULT_FORM, [ST]).errors).toEqual({});
  expect(readSettings({ ...DEFAULT_FORM, windowStep: "0" }, [ST]).errors).toEqual({
    windowStep: "The step must be a whole number above 0",
  });
  expect(readSettings(DEFAULT_FORM, []).errors.variants).toBe("Choose at least one variant");
});

test("presets_scale_window_duration_to_sampling_rate", async () => {
  const { DDA_PRESETS, presetToForm, resolveFormForRate } = await import("./ddaForm");
  const coupled = DDA_PRESETS.find((p) => p.id === "coupled_cd_de");
  if (!coupled) throw new Error("coupled_cd_de preset missing");
  const form = presetToForm(coupled, 500);
  expect(form.variants).toEqual(["ST", "CT", "CD", "DE"]);
  expect(form.windowLength).toBe("1000");
  expect(form.windowStep).toBe("500");
  expect(form.delays).toBe("7, 10");
  expect(form.expert).toBe(true);
  expect(form.modelTerms).toBe("1 2 6");

  // Applying the 250 Hz scalp preset to a 1000 Hz recording scales delays 4x and enables expert mode.
  const scalp = DDA_PRESETS.find((p) => p.id === "scalp_eeg");
  if (!scalp) throw new Error("scalp_eeg preset missing");
  const scalp1k = presetToForm(scalp, 1000);
  expect(scalp1k.windowLength).toBe("2000");
  expect(scalp1k.windowStep).toBe("1000");
  expect(scalp1k.delays).toBe("28, 40");
  expect(scalp1k.expert).toBe(true);
  expect(
    validateRequest(draft({ ...scalp1k, variants: [ST] }), {
      ...info,
      sample_rate_hz: 1000,
      sample_count: 6000,
    }).request?.delay_parameters.delays,
  ).toEqual([28, 40]);

  // Mixed-rate batch resolution preserves physical window/step/delays across rates.
  const at250 = resolveFormForRate(scalp1k, 250);
  expect(at250.windowLength).toBe("500");
  expect(at250.windowStep).toBe("250");
  expect(at250.delays).toBe("7, 10");
});

test("preprocessing_filters_validate_cutoffs_and_attach_sampling_rate", () => {
  const { request, errors } = validateRequest(draft({ highpass: "1", lowpass: "40", notch: "60" }), info);
  expect(errors).toEqual({});
  expect(request?.preprocessing_options).toEqual({ highpass: 1, lowpass: 40, notch: 60 });
  expect(request?.sampling_rate).toBe(500);

  expect(validateRequest(draft({ highpass: "40", lowpass: "10" }), info).errors.lowpass).toContain("above");
  expect(validateRequest(draft({ lowpass: "250" }), info).errors.lowpass).toContain("Nyquist");
});
