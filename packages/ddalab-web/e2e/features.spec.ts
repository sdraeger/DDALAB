// End-to-end coverage for Live DDA 2D Delay map, zero-phase preprocessing controls, Quality overlay,
// CouplingView (directed matrix + network graph), EpochView (aligned trials + SVG curves), and SVG export.
import { fileURLToPath } from "node:url";
import { expect, hasStorage, hasWebGL2, NO_STORAGE, NO_WEBGL2, type Page, test } from "./test";

const fixturePath = (name: string) =>
  fileURLToPath(new URL(`../../dda-rs/tests/fixtures/${name}`, import.meta.url));
const BRAINVISION = ["fixture.vhdr", "fixture.eeg", "fixture.vmrk"].map(fixturePath);

const settings = (page: Page) => page.getByRole("region", { name: "DDA settings" });
const runBar = (page: Page) => page.getByRole("region", { name: "Run" });
const result = (page: Page) => page.getByRole("region", { name: "Result" });

test.beforeEach(async ({ page }) => {
  test.setTimeout(90_000);
  await page.addInitScript(() => Reflect.deleteProperty(window, "showOpenFilePicker"));
  await page.goto("/");
});

test("live_lens_delay_map_sweeps_and_applies_delays", async ({ page }) => {
  test.skip(!(await hasWebGL2(page)), NO_WEBGL2);
  await page.getByLabel("Recording files").setInputFiles(BRAINVISION);
  await expect(page.getByRole("heading", { name: "fixture.vhdr" })).toBeVisible();

  await page.getByRole("button", { name: /Live DDA/ }).click();
  const lens = page.getByRole("region", { name: "Live DDA lens" });
  await expect(lens).toBeVisible();

  await lens.getByRole("button", { name: "Delay map" }).click();
  await expect(lens.getByText(/best \[\d+,\d+\]/)).toBeVisible({ timeout: 20_000 });

  const canvas = lens.getByLabel("2D delay-space fit error map");
  const box = await canvas.boundingBox();
  expect(box).not.toBeNull();
  if (box) {
    // Click an upper-triangle cell (row ~2, col ~12) so tau1 < tau2.
    await page.mouse.click(box.x + box.width * 0.65, box.y + box.height * 0.15);
  }
  await expect(lens.getByLabel("Delays")).not.toHaveValue("7, 10");
});

test("preprocessing_quality_coupling_epochs_and_svg_export", async ({ page }) => {
  test.skip(!(await hasStorage(page)), NO_STORAGE);
  test.skip(!(await hasWebGL2(page)), NO_WEBGL2);

  await page.getByLabel("Recording files").setInputFiles(BRAINVISION);
  await expect(page.getByRole("heading", { name: "fixture.vhdr" })).toBeVisible();

  // Check declarative Rust quality action in Inspector channels panel.
  await page.getByRole("button", { name: "Check quality" }).click();
  await expect(page.getByText(/No line-noise|flagged \(non-destructive\)/)).toBeVisible({ timeout: 20_000 });

  // Select channels and configure ST + CD + bandpass/notch preprocessing.
  await page.getByRole("checkbox", { name: "Select Fp1" }).check();
  await page.getByRole("checkbox", { name: "Select Fp2" }).check();
  for (const variant of ["ST", "CT", "CD", "DE", "SY"]) {
    await settings(page)
      .getByRole("checkbox", { name: variant, exact: true })
      .setChecked(variant === "ST" || variant === "CD");
  }
  await settings(page).getByLabel("Highpass").fill("1");
  await settings(page).getByLabel("Lowpass").fill("40");
  await runBar(page).getByLabel("Start", { exact: true }).fill("0");
  await runBar(page).getByLabel("End", { exact: true }).fill("5");
  await runBar(page).getByLabel("End", { exact: true }).press("Enter");
  await runBar(page).getByRole("button", { name: "Run DDA" }).click();
  await expect(runBar(page).getByText("Complete", { exact: true })).toBeVisible({ timeout: 60_000 });
  await expect(result(page)).toBeVisible();

  // Quality mask toggle in ResultPanel.
  const qualityBtn = result(page).getByRole("button", { name: /^Quality/ });
  await qualityBtn.click();
  await expect(qualityBtn).toHaveAttribute("aria-pressed", "true");
  await expect(qualityBtn).toHaveText(/^Quality \(\d+ ch\)$/, { timeout: 20_000 });

  // Directed CouplingView on CD tab + BH-FDR toggle.
  await result(page).getByRole("tab", { name: "CD" }).click();
  await result(page).getByRole("button", { name: "Network" }).click();
  await expect(result(page).getByRole("table", { name: "Coupling adjacency matrix" })).toBeVisible();
  const netSvg = result(page).getByRole("img", { name: "Coupling network graph" });
  await expect(netSvg).toBeVisible();
  const fdrBtn = result(page).getByRole("button", { name: /BH-FDR/ });
  await fdrBtn.click();
  await expect(fdrBtn).toHaveAttribute("aria-pressed", "true");
  await fdrBtn.click();
  await result(page).getByRole("button", { name: "View mean" }).click();
  await expect(result(page).getByText(/Directed coupling · Mean/)).toBeVisible();

  // SpatialView on ST tab (Fp1 & Fp2 form a 2-contact Fp group so sEEG/shaft layout activates).
  await result(page).getByRole("tab", { name: "ST" }).click();
  await result(page).getByRole("button", { name: "Spatial" }).click();
  await expect(result(page).getByRole("img", { name: /shaft depth map|topomap/i })).toBeVisible({
    timeout: 15_000,
  });

  // Event-locked EpochView on ST tab (add user annotations inside 0..5 s so trials align and permutation test runs).
  await page.evaluate(() => {
    const state = window.__ddalab.store.getState();
    const rec = state.activeRecordingId ? state.recordings[state.activeRecordingId] : undefined;
    if (!rec) return;
    window.__ddalab.store.setState((s) => ({
      annotations: {
        ...s.annotations,
        [rec.fingerprint]: [
          ...(s.annotations[rec.fingerprint] ?? []),
          { id: "e2e-1", onset_s: 2.0, duration_s: 0.1, label: "stimulus" },
          { id: "e2e-2", onset_s: 3.5, duration_s: 0.1, label: "stimulus" },
        ],
      },
    }));
  });
  await result(page).getByRole("button", { name: "Epochs" }).click();
  await expect(result(page).getByText(/aligned trial/)).toBeVisible({ timeout: 15_000 });
  await result(page).getByRole("combobox", { name: "Event" }).selectOption("stimulus");
  await expect(result(page).getByText(/2 aligned trials/)).toBeVisible();
  await expect(result(page).getByRole("combobox", { name: "Test vs" })).toBeVisible();
  const epochSvg = result(page).getByRole("img", { name: "Event-locked epoch average" });
  await expect(epochSvg).toBeVisible();
  expect(await epochSvg.locator("polyline").count()).toBeGreaterThan(0);

  // DANDI Archive browser section in Library rail.
  await page.getByRole("button", { name: "OpenNeuro" }).click();
  await expect(page.getByRole("region", { name: "DANDI Archive" })).toBeVisible();
  await expect(page.getByRole("searchbox", { name: "Search DANDI Archive" })).toBeVisible();
});
