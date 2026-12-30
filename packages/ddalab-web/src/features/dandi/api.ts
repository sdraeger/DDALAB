// DANDI Archive REST API client: searches public Dandisets, lists NWB assets, and builds
// HTTP Range RecordingInput objects that stream NWB files directly in place via core/sources.ts.
import type { DatasetSource, RecordingInput } from "../../core/engine";

const API_BASE = "https://api.dandiarchive.org/api";
const UNREACHABLE = "DANDI Archive could not be reached. Recordings on this computer still open.";

export interface DandiHit {
  id: string;
  name: string;
  version: string;
  assetCount: number;
  size: number;
}

export interface DandiAsset {
  assetId: string;
  path: string;
  name: string;
  size: number;
  downloadUrl: string;
}

export interface DandiSearchPage {
  hits: DandiHit[];
  count: number;
  hasNext: boolean;
}

interface RawVersion {
  version?: string;
  name?: string;
  asset_count?: number;
  size?: number;
}

interface RawDandiset {
  identifier?: string;
  most_recent_published_version?: RawVersion | null;
  draft_version?: RawVersion | null;
}

export function parseDandisetsPage(payload: {
  count?: number;
  next?: string | null;
  results?: RawDandiset[];
}): DandiSearchPage {
  const hits: DandiHit[] = [];
  for (const item of payload.results ?? []) {
    const id = item.identifier?.trim();
    if (!id) continue;
    const ver = item.most_recent_published_version ?? item.draft_version;
    if (!ver?.version) continue;
    hits.push({
      id,
      name: ver.name?.trim() || `DANDI:${id}`,
      version: ver.version,
      assetCount: ver.asset_count ?? 0,
      size: ver.size ?? 0,
    });
  }
  return {
    hits,
    count: payload.count ?? hits.length,
    hasNext: Boolean(payload.next),
  };
}

export function parseAssetsPage(payload: {
  results?: { asset_id?: string; path?: string; size?: number }[];
}): DandiAsset[] {
  const out: DandiAsset[] = [];
  for (const row of payload.results ?? []) {
    const assetId = row.asset_id?.trim();
    const path = row.path?.trim();
    if (!assetId || !path?.toLowerCase().endsWith(".nwb")) continue;
    const name = path.split("/").at(-1) || path;
    out.push({
      assetId,
      path,
      name,
      size: row.size ?? 0,
      downloadUrl: `${API_BASE}/assets/${encodeURIComponent(assetId)}/download/`,
    });
  }
  return out;
}

export async function searchDandisets(
  query: string,
  page = 1,
  signal?: AbortSignal,
): Promise<DandiSearchPage> {
  const params = new URLSearchParams({
    page: String(page),
    page_size: "20",
    ordering: "-modified",
  });
  const trimmed = query.trim();
  if (trimmed) params.set("search", trimmed);
  const res = await fetch(`${API_BASE}/dandisets/?${params}`, { signal }).catch((err: Error) => {
    throw err.name === "AbortError" ? err : new Error(UNREACHABLE);
  });
  if (!res.ok) throw new Error(`DANDI answered ${res.status}`);
  return parseDandisetsPage(await res.json());
}

export async function listNwbAssets(
  dandisetId: string,
  version: string,
  signal?: AbortSignal,
): Promise<DandiAsset[]> {
  const url = `${API_BASE}/dandisets/${encodeURIComponent(dandisetId)}/versions/${encodeURIComponent(version)}/assets/?glob=*.nwb&page_size=50`;
  const res = await fetch(url, { signal }).catch((err: Error) => {
    throw err.name === "AbortError" ? err : new Error(UNREACHABLE);
  });
  if (!res.ok) throw new Error(`DANDI assets answered ${res.status}`);
  return parseAssetsPage(await res.json());
}

export function dandiSourceOf(dandiset: DandiHit, asset: DandiAsset): DatasetSource {
  const doi = dandiset.version !== "draft" ? `10.48324/dandi.${dandiset.id}/${dandiset.version}` : "";
  const citation = doi
    ? `${dandiset.name}. DANDI Archive (DANDI:${dandiset.id}/${dandiset.version}). https://doi.org/${doi}`
    : `${dandiset.name}. DANDI Archive (DANDI:${dandiset.id}/${dandiset.version}).`;
  return {
    id: `DANDI:${dandiset.id}`,
    tag: dandiset.version,
    path: asset.path,
    name: dandiset.name,
    doi,
    license: "",
    citation,
  };
}

export function pickDirectAssetUrl(contentUrl: unknown, fallback: string): string {
  if (Array.isArray(contentUrl)) {
    const s3 = contentUrl.find(
      (u): u is string => typeof u === "string" && /^https:\/\/[^/]*s3\.amazonaws\.com\//i.test(u),
    );
    if (s3) return s3;
  }
  return fallback;
}

/**
 * Resolves the direct CORS-enabled S3 blob URL for a DANDI asset via its metadata `contentUrl`,
 * avoiding the 302 redirect on `/api/assets/{id}/download/` which lacks `Access-Control-Allow-Origin`.
 */
export async function resolveAssetUrl(
  dandisetId: string,
  version: string,
  asset: DandiAsset,
  signal?: AbortSignal,
): Promise<string> {
  const url = `${API_BASE}/dandisets/${encodeURIComponent(dandisetId)}/versions/${encodeURIComponent(version)}/assets/${encodeURIComponent(asset.assetId)}/`;
  const res = await fetch(url, { signal }).catch((err: Error) => {
    throw err.name === "AbortError" ? err : new Error(UNREACHABLE);
  });
  if (!res.ok) return asset.downloadUrl;
  const meta = (await res.json()) as { contentUrl?: unknown };
  return pickDirectAssetUrl(meta.contentUrl, asset.downloadUrl);
}

export function dandiRecordingInput(
  dandiset: DandiHit,
  asset: DandiAsset,
  directUrl?: string,
): RecordingInput {
  return {
    kind: "url",
    primary: asset.name,
    files: [{ name: asset.name, url: directUrl ?? asset.downloadUrl, size: asset.size }],
    dataset: dandiSourceOf(dandiset, asset),
  };
}
