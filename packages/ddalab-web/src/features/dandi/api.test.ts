import { describe, expect, it } from "vitest";
import { dandiRecordingInput, parseAssetsPage, parseDandisetsPage, pickDirectAssetUrl } from "./api";

describe("dandi api", () => {
  it("parses published and draft dandisets cleanly", () => {
    const page = parseDandisetsPage({
      count: 2,
      next: "https://api.dandiarchive.org/api/dandisets/?page=2",
      results: [
        {
          identifier: "000019",
          most_recent_published_version: {
            version: "0.220126.1903",
            name: "Human single-neuron dataset",
            asset_count: 14,
            size: 123456,
          },
        },
        {
          identifier: "000999",
          most_recent_published_version: null,
          draft_version: {
            version: "draft",
            name: "Draft iEEG study",
            asset_count: 3,
            size: 4096,
          },
        },
      ],
    });
    expect(page.count).toBe(2);
    expect(page.hasNext).toBe(true);
    expect(page.hits.map((h) => [h.id, h.version])).toEqual([
      ["000019", "0.220126.1903"],
      ["000999", "draft"],
    ]);
  });

  it("filters NWB assets and builds HTTP Range RecordingInput", () => {
    const assets = parseAssetsPage({
      results: [
        { asset_id: "uuid-1", path: "sub-01/sub-01_ecephys.nwb", size: 5_000_000 },
        { asset_id: "uuid-2", path: "sub-01/readme.txt", size: 100 },
      ],
    });
    expect(assets).toHaveLength(1);
    const input = dandiRecordingInput(
      { id: "000019", name: "Human dataset", version: "0.220126.1903", assetCount: 1, size: 5_000_000 },
      assets[0],
    );
    expect(input.kind).toBe("url");
    if (input.kind === "url") {
      expect(input.primary).toBe("sub-01_ecephys.nwb");
      expect(input.files[0].url).toBe("https://api.dandiarchive.org/api/assets/uuid-1/download/");
      expect(input.dataset?.id).toBe("DANDI:000019");
      expect(input.dataset?.doi).toBe("10.48324/dandi.000019/0.220126.1903");
    }
    const direct = pickDirectAssetUrl(
      [
        "https://api.dandiarchive.org/api/assets/uuid-1/download/",
        "https://dandiarchive.s3.amazonaws.com/blobs/ab/cd/ef",
      ],
      assets[0].downloadUrl,
    );
    expect(direct).toBe("https://dandiarchive.s3.amazonaws.com/blobs/ab/cd/ef");
  });
});
