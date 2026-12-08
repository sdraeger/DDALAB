// Unified Cmd/Ctrl+K Command Palette: jump between tabs, presets, display filters, Live DDA Lens, State Separation,
// workspace focus/docking, files, and the OpenNeuro sample recording. Loaded lazily when first opened.
import Search from "lucide-react/dist/esm/icons/search.mjs";
import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from "react";
import { openInput } from "../../app/recordings";
import { toggle } from "../../app/Shell";
import { inTransition } from "../../app/viewTransition";
import { DDA_PRESETS, presetToForm } from "../../core/ddaForm";
import { NO_FILTER } from "../../core/filter";
import {
  activeRecording,
  setCommandPaletteOpen,
  setDdaForm,
  setFilter,
  setInspectorSection,
  setLibrarySection,
  setLiveLens,
  setResultDock,
  setTheme,
  toggleFocusCanvas,
  togglePanel,
  useStore,
} from "../../store/store";
import { selectTab } from "../../store/tabs";
import { EXPORT_TRIGGER, exportPanel, railActions } from "../library/LibraryRail";
import styles from "./CommandPalette.module.css";

interface PaletteItem {
  id: string;
  group: string;
  label: string;
  meta?: string;
  keywords?: string;
  run(): void | Promise<void>;
}

export async function loadSampleRecording(): Promise<void> {
  const { DEMO, linkedInput, parseDeepLink } = await import("../openneuro/deepLink");
  const link = parseDeepLink(DEMO);
  if (!link) throw new Error("Sample link is unavailable");
  const input = await linkedInput(link);
  await openInput(input);
}

export default function CommandPalette() {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);

  const tabs = useStore((s) => s.tabs);
  const activeTab = useStore((s) => s.activeTab);
  const recording = useStore(activeRecording);
  const liveLens = useStore((s) => s.liveLens);
  const panels = useStore((s) => s.panels);
  const resultDock = useStore((s) => s.resultDock);
  const theme = useStore((s) => s.theme);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    inputRef.current?.focus();
    const onCancel = (event: Event) => {
      event.preventDefault();
      setCommandPaletteOpen(false);
    };
    dialog.addEventListener("cancel", onCancel);
    return () => {
      dialog.removeEventListener("cancel", onCancel);
      if (dialog.open) dialog.close();
    };
  }, []);

  const items = useMemo<PaletteItem[]>(() => {
    const out: PaletteItem[] = [];
    const rate = recording?.info.sample_rate_hz ?? 0;

    for (const tab of tabs) {
      if (tab.fingerprint === activeTab) continue;
      out.push({
        id: `tab:${tab.fingerprint}`,
        group: "Tabs",
        label: `Switch to ${tab.name}`,
        meta: "Open recording tab",
        keywords: `tab recording switch ${tab.name}`,
        run: () => selectTab(tab.fingerprint),
      });
    }

    if (recording) {
      out.push({
        id: "lens:toggle",
        group: "Analysis",
        label: liveLens ? "Hide Live DDA Lens" : "Open Live DDA Lens",
        meta: "Interactive in-memory viewport DDA track below the waveform",
        keywords: "live dda lens preview scrub",
        run: () => setLiveLens(!liveLens),
      });
      out.push({
        id: "discover:open",
        group: "Analysis",
        label: "State separation (Inverse DDA)",
        meta: "Search ST model terms and delays separating two states",
        keywords: "discover inverse classify lda state separation",
        run: () => {
          if (!useStore.getState().panels.inspector) togglePanel("inspector");
          setInspectorSection("discover");
        },
      });
    }

    for (const preset of DDA_PRESETS) {
      out.push({
        id: `preset:${preset.id}`,
        group: "Presets",
        label: `Apply preset: ${preset.name}`,
        meta: preset.citation,
        keywords: `preset dda ${preset.variants.join(" ")} ${preset.name}`,
        run: () => {
          setDdaForm(presetToForm(preset, rate));
          if (!useStore.getState().panels.inspector) togglePanel("inspector");
          setInspectorSection("dda");
        },
      });
    }

    out.push(
      {
        id: "filter:off",
        group: "Filter",
        label: "Display filter: Off",
        meta: "Raw unfiltered waveform",
        keywords: "filter raw off reset",
        run: () => setFilter(NO_FILTER),
      },
      {
        id: "filter:bp-0.5-40",
        group: "Filter",
        label: "Display filter: 0.5–40 Hz band-pass",
        meta: "Standard scalp EEG viewing band",
        keywords: "filter bandpass eeg 0.5 40",
        run: () => setFilter({ highpassHz: 0.5, lowpassHz: 40 }),
      },
      {
        id: "filter:bp-1-70",
        group: "Filter",
        label: "Display filter: 1–70 Hz band-pass",
        meta: "Clinical EEG / iEEG viewing band",
        keywords: "filter bandpass ieeg 1 70",
        run: () => setFilter({ highpassHz: 1, lowpassHz: 70 }),
      },
      {
        id: "filter:notch-60",
        group: "Filter",
        label: "Display filter: 60 Hz notch",
        meta: "Suppress 60 Hz mains line noise and harmonics",
        keywords: "filter notch 60 line noise",
        run: () => setFilter({ notchHz: 60 }),
      },
      {
        id: "filter:notch-50",
        group: "Filter",
        label: "Display filter: 50 Hz notch",
        meta: "Suppress 50 Hz mains line noise and harmonics",
        keywords: "filter notch 50 line noise",
        run: () => setFilter({ notchHz: 50 }),
      },
    );

    out.push(
      {
        id: "layout:focus",
        group: "Workspace",
        label: panels.library || panels.inspector ? "Focus canvas (hide sidebars)" : "Show sidebars",
        meta: "Maximize waveform and DDA canvas space",
        keywords: "focus canvas zen hide show sidebars",
        run: () => inTransition(() => toggleFocusCanvas()),
      },
      {
        id: "layout:library",
        group: "Workspace",
        label: panels.library ? "Hide Library sidebar" : "Show Library sidebar",
        keywords: "panel library rail",
        run: () => toggle("library"),
      },
      {
        id: "layout:inspector",
        group: "Workspace",
        label: panels.inspector ? "Hide Inspector sidebar" : "Show Inspector sidebar",
        keywords: "panel inspector channels settings",
        run: () => toggle("inspector"),
      },
      {
        id: "library:history",
        group: "Workspace",
        label: "Focus Library: History",
        keywords: "library history batches results",
        run: () => {
          if (!useStore.getState().panels.library) togglePanel("library");
          setLibrarySection("history");
        },
      },
      {
        id: "library:openneuro",
        group: "Workspace",
        label: "Focus Library: OpenNeuro",
        keywords: "library openneuro stream datasets",
        run: () => {
          if (!useStore.getState().panels.library) togglePanel("library");
          setLibrarySection("openneuro");
        },
      },
    );

    for (const dock of ["bottom", "right", "left", "top"] as const) {
      if (dock === resultDock) continue;
      out.push({
        id: `dock:${dock}`,
        group: "Workspace",
        label: `Dock DDA result: ${dock}`,
        keywords: `dock result panel layout ${dock}`,
        run: () => inTransition(() => setResultDock(dock)),
      });
    }

    out.push(
      {
        id: "file:open",
        group: "Files",
        label: "Open recording files…",
        meta: "EDF, EDF+, BrainVision, CSV, ASCII, or .ddalab project",
        keywords: "open files edf brainvision csv",
        run: () => railActions.openFiles(),
      },
      {
        id: "file:folder",
        group: "Files",
        label: "Open folder…",
        meta: "Browse a BIDS directory or run a batch",
        keywords: "open folder bids directory batch",
        run: () => railActions.openFolder(),
      },
      {
        id: "file:demo",
        group: "Files",
        label: "Try sample iEEG recording (OpenNeuro ds003029)",
        meta: "Streams sub-pt01 ictal ECoG run-01 directly from OpenNeuro",
        keywords: "demo sample example openneuro ds003029 ieeg seizure",
        run: () => {
          void loadSampleRecording();
        },
      },
    );

    if (tabs.length > 0) {
      out.push({
        id: "file:export-project",
        group: "Files",
        label: "Export project (.ddalab)",
        meta: "Package open tabs, annotations, and results",
        keywords: "export project save ddalab",
        run: () => {
          if (!useStore.getState().panels.library) togglePanel("library");
          setLibrarySection("all");
          requestAnimationFrame(() => exportPanel.open(EXPORT_TRIGGER));
        },
      });
    }

    const nextTheme = theme === "dark" ? "light" : "dark";
    out.push({
      id: "theme:toggle",
      group: "Appearance",
      label: `Switch to ${nextTheme} theme`,
      keywords: "theme dark light appearance",
      run: () => inTransition(() => setTheme(nextTheme)),
    });

    return out;
  }, [tabs, activeTab, recording, liveLens, panels.library, panels.inspector, resultDock, theme]);

  const filtered = useMemo(() => {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (terms.length === 0) return items;
    return items.filter((item) => {
      const hay = `${item.group} ${item.label} ${item.meta ?? ""} ${item.keywords ?? ""}`.toLowerCase();
      return terms.every((t) => hay.includes(t));
    });
  }, [items, query]);

  const clampedIndex = filtered.length === 0 ? 0 : Math.min(activeIndex, filtered.length - 1);

  const execute = (item: PaletteItem) => {
    setCommandPaletteOpen(false);
    void item.run();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setActiveIndex((i) => (filtered.length === 0 ? 0 : (i + 1) % filtered.length));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setActiveIndex((i) => (filtered.length === 0 ? 0 : (i - 1 + filtered.length) % filtered.length));
    } else if (event.key === "Enter" && filtered[clampedIndex]) {
      event.preventDefault();
      execute(filtered[clampedIndex]);
    } else if (event.key === "Escape") {
      event.preventDefault();
      setCommandPaletteOpen(false);
    }
  };

  return (
    <dialog
      ref={dialogRef}
      className={styles.dialog}
      aria-label="Command palette"
      data-own-keys
      data-appear
      onClick={(event) => {
        if (event.target === dialogRef.current) setCommandPaletteOpen(false);
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") setCommandPaletteOpen(false);
      }}
    >
      <div className={styles.inner}>
        <div className={styles.inputRow}>
          <Search aria-hidden className={styles.searchIcon} />
          <input
            ref={inputRef}
            type="search"
            className={styles.input}
            aria-label="Search commands"
            placeholder="Jump to a tab, preset, filter, or workspace action…"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActiveIndex(0);
            }}
            onKeyDown={onKeyDown}
          />
          <kbd className={styles.hintKbd}>Esc</kbd>
        </div>
        <div className={styles.list} role="listbox" aria-label="Commands">
          {filtered.length === 0 ? (
            <p className={styles.empty}>No matching command.</p>
          ) : (
            filtered.map((item, idx) => (
              <button
                key={item.id}
                type="button"
                role="option"
                aria-selected={idx === clampedIndex}
                className={styles.item}
                data-active={idx === clampedIndex || undefined}
                onMouseEnter={() => setActiveIndex(idx)}
                onClick={() => execute(item)}
              >
                <span className={styles.itemMain}>
                  <span className={styles.itemLabel}>{item.label}</span>
                  {item.meta && <span className={styles.itemMeta}>{item.meta}</span>}
                </span>
                <span className={styles.groupTag}>{item.group}</span>
              </button>
            ))
          )}
        </div>
        <div className={styles.footer}>
          <span>↑ ↓ to navigate · Enter to run</span>
          <span>{filtered.length} commands</span>
        </div>
      </div>
    </dialog>
  );
}
