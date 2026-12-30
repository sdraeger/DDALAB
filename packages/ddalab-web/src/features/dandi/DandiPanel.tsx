// DANDI Archive browser in the library rail: search public Dandisets, list NWB assets,
// and stream NWB recordings directly in place over HTTP Range requests.
import { type FormEvent, useRef, useState } from "react";
import { openInput } from "../../app/recordings";
import { bytes, messageOf, count as plural } from "../../core/words";
import controls from "../../styles/controls.module.css";
import rail from "../library/LibraryRail.module.css";
import styles from "../openneuro/OpenNeuroPanel.module.css";
import {
  type DandiAsset,
  type DandiHit,
  dandiRecordingInput,
  listNwbAssets,
  resolveAssetUrl,
  searchDandisets,
} from "./api";

type Status = { kind: "idle" } | { kind: "busy"; text: string } | { kind: "error"; text: string };

export function DandiPanel() {
  const [query, setQuery] = useState("");
  const [status, setStatus] = useState<Status>({ kind: "idle" });
  const [hits, setHits] = useState<DandiHit[] | null>(null);
  const [total, setTotal] = useState(0);
  const [selected, setSelected] = useState<{ dandiset: DandiHit; assets: DandiAsset[] } | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  const latest = useRef(0);

  async function run<T>(text: string, task: (sig: AbortSignal) => Promise<T>, onOk: (res: T) => void) {
    abortRef.current?.abort();
    const ac = new AbortController();
    abortRef.current = ac;
    const mine = ++latest.current;
    setStatus({ kind: "busy", text });
    try {
      const res = await task(ac.signal);
      if (mine !== latest.current) return;
      onOk(res);
      setStatus({ kind: "idle" });
    } catch (err) {
      if (mine === latest.current && (err as Error)?.name !== "AbortError") {
        setStatus({ kind: "error", text: messageOf(err) });
      }
    }
  }

  const onSearch = (e: FormEvent) => {
    e.preventDefault();
    void run(
      "Searching DANDI",
      (sig) => searchDandisets(query, 1, sig),
      (page) => {
        setHits(page.hits);
        setTotal(page.count);
        setSelected(null);
      },
    );
  };

  const openDandiset = (dandiset: DandiHit) => {
    void run(
      `Loading DANDI:${dandiset.id}`,
      (sig) => listNwbAssets(dandiset.id, dandiset.version, sig),
      (assets) => setSelected({ dandiset, assets }),
    );
  };

  const streamAsset = (dandiset: DandiHit, asset: DandiAsset) => {
    void run(
      `Opening ${asset.name}`,
      async (sig) => {
        const directUrl = await resolveAssetUrl(dandiset.id, dandiset.version, asset, sig);
        await openInput(dandiRecordingInput(dandiset, asset, directUrl), { signal: sig });
      },
      () => {},
    );
  };

  return (
    <section className={rail.section} aria-label="DANDI Archive">
      <h2 className={rail.heading}>DANDI Archive (NWB)</h2>
      <form className={styles.search} onSubmit={onSearch}>
        <input
          type="search"
          aria-label="Search DANDI Archive"
          placeholder="Search DANDI (e.g. ieeg, 000019)"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className={controls.input}
        />
        <button type="submit" className={controls.button}>
          Search
        </button>
      </form>
      {status.kind === "busy" && (
        <p className={rail.hint} aria-live="polite">
          {status.text}…
        </p>
      )}
      {status.kind === "error" && (
        <p role="alert" className={rail.error}>
          {status.text}
        </p>
      )}
      {selected ? (
        <div className={styles.browse}>
          <div className={styles.trail}>
            <button type="button" className={controls.quiet} onClick={() => setSelected(null)}>
              ← Results
            </button>
            <span>
              DANDI:{selected.dandiset.id} ({selected.dandiset.version})
            </span>
          </div>
          {selected.assets.length === 0 ? (
            <p className={rail.hint}>No .nwb assets found in this version.</p>
          ) : (
            <ul className={rail.entries}>
              {selected.assets.map((asset) => (
                <li key={asset.assetId} className={rail.recent}>
                  <button
                    type="button"
                    className={controls.quiet}
                    title={asset.path}
                    onClick={() => streamAsset(selected.dandiset, asset)}
                  >
                    {asset.name}
                  </button>
                  <span className={rail.entryMeta}>{bytes(asset.size)}</span>
                </li>
              ))}
            </ul>
          )}
        </div>
      ) : hits ? (
        <>
          <p className={rail.hint}>{plural(total, "Dandiset")}</p>
          <ul className={rail.entries}>
            {hits.map((ds) => (
              <li key={ds.id} className={rail.recent}>
                <button
                  type="button"
                  className={controls.quiet}
                  title={ds.name}
                  onClick={() => openDandiset(ds)}
                >
                  DANDI:{ds.id} · {ds.name}
                </button>
                <span className={rail.entryMeta}>
                  {plural(ds.assetCount, "file")} · {bytes(ds.size)}
                </span>
              </li>
            ))}
          </ul>
        </>
      ) : (
        <p className={rail.hint}>Stream public NWB recordings from DANDI over HTTP Range requests.</p>
      )}
    </section>
  );
}
