import { describe, expect, it } from "vite-plus/test";

import { iccProfileIsDisplayP3, readImageColorSpace } from "./imageCanvas";

function buildDisplayP3IccProfile(): Uint8Array<ArrayBuffer> {
  const primaries: ReadonlyArray<readonly [number, number, number, number]> = [
    [0x7258595a, 0.5151, 0.2412, -0.0011],
    [0x6758595a, 0.292, 0.6922, 0.0419],
    [0x6258595a, 0.1571, 0.0666, 0.7841],
  ];
  const headerAndTable = 132 + primaries.length * 12;
  const profile = new Uint8Array(headerAndTable + primaries.length * 20);
  const view = new DataView(profile.buffer);
  view.setUint32(128, primaries.length);
  primaries.forEach(([sig, x, y, z], index) => {
    const entry = 132 + index * 12;
    const tag = headerAndTable + index * 20;
    view.setUint32(entry, sig);
    view.setUint32(entry + 4, tag);
    view.setUint32(entry + 8, 20);
    view.setUint32(tag, 0x58595a20);
    view.setInt32(tag + 8, Math.round(x * 65536));
    view.setInt32(tag + 12, Math.round(y * 65536));
    view.setInt32(tag + 16, Math.round(z * 65536));
  });
  return profile;
}

describe("imageCanvas Display-P3 detection", () => {
  it("recognizes Display-P3 ICC primaries", () => {
    const profile = buildDisplayP3IccProfile();
    expect(iccProfileIsDisplayP3(new DataView(profile.buffer), 0, profile.byteLength)).toBe(true);
    expect(iccProfileIsDisplayP3(new DataView(new Uint8Array(16).buffer), 0, 16)).toBe(false);
  });

  it("detects Display-P3 PNG via cICP chunk", async () => {
    const png = new Uint8Array(8 + 12 + 4);
    png.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 0);
    const view = new DataView(png.buffer);
    view.setUint32(8, 4);
    view.setUint32(12, 0x63494350); // cICP
    png[16] = 12; // Display P3 primaries
    expect(await readImageColorSpace(new Blob([png], { type: "image/png" }))).toBe("display-p3");
  });

  it("detects Display-P3 JPEG across split APP2 ICC segments", async () => {
    const profile = buildDisplayP3IccProfile();
    const mid = Math.floor(profile.length / 2);
    const makeSegment = (seq: number, total: number, payload: Uint8Array) => {
      const sig = new TextEncoder().encode("ICC_PROFILE\0");
      const length = 2 + sig.length + 2 + payload.length;
      const out = new Uint8Array(2 + length);
      out[0] = 0xff;
      out[1] = 0xe2;
      new DataView(out.buffer).setUint16(2, length);
      out.set(sig, 4);
      out[16] = seq;
      out[17] = total;
      out.set(payload, 18);
      return out;
    };
    const seg2 = makeSegment(2, 2, profile.subarray(mid));
    const seg1 = makeSegment(1, 2, profile.subarray(0, mid));
    const jpeg = new Uint8Array(2 + seg2.length + seg1.length + 2);
    jpeg.set([0xff, 0xd8], 0);
    jpeg.set(seg2, 2);
    jpeg.set(seg1, 2 + seg2.length);
    jpeg.set([0xff, 0xd9], 2 + seg2.length + seg1.length);
    expect(await readImageColorSpace(new Blob([jpeg], { type: "image/jpeg" }))).toBe("display-p3");
  });

  it("detects Display-P3 WebP via ICCP chunk and defaults to srgb otherwise", async () => {
    const profile = buildDisplayP3IccProfile();
    const pad = profile.length % 2;
    const webp = new Uint8Array(12 + 8 + profile.length + pad);
    const view = new DataView(webp.buffer);
    view.setUint32(0, 0x52494646); // RIFF
    view.setUint32(4, webp.length - 8, true);
    view.setUint32(8, 0x57454250); // WEBP
    view.setUint32(12, 0x49434350); // ICCP
    view.setUint32(16, profile.length, true);
    webp.set(profile, 20);
    expect(await readImageColorSpace(new Blob([webp], { type: "image/webp" }))).toBe("display-p3");
    expect(await readImageColorSpace(new Blob([new Uint8Array(20)]))).toBe("srgb");
  });
});
