import { describe, expect, it } from "vite-plus/test";

import { createLegacyTextEncodingDetector } from "./legacyTextEncoding.ts";

describe("createLegacyTextEncodingDetector", () => {
  it("identifies GB18030 Chinese bytes", () => {
    // "你好世界中文" in GB2312/GB18030
    const gbBytes = new Uint8Array([
      0xc4, 0xe3, 0xba, 0xc3, 0xca, 0xc0, 0xbd, 0xe7, 0xd6, 0xd0, 0xce, 0xc4,
    ]);
    const detector = createLegacyTextEncodingDetector();
    detector.push(gbBytes);
    expect(detector.encoding()).toBe("gb18030");
  });

  it("identifies EUC-KR Korean bytes across streamed chunks", () => {
    // "안녕하세요 한국어" in EUC-KR / CP949
    const eucKrBytes = new Uint8Array([
      0xbe, 0xc8, 0xb3, 0xe7, 0xc7, 0xcf, 0xbc, 0xbc, 0xbf, 0xe4, 0x20, 0xc7, 0xd1, 0xb1, 0xb9,
      0xbe, 0xee,
    ]);
    const detector = createLegacyTextEncodingDetector();
    detector.push(eucKrBytes.subarray(0, 5));
    detector.push(eucKrBytes.subarray(5));
    expect(detector.encoding()).toBe("euc-kr");
  });

  it("falls back to gb18030 for ASCII, single-character ties, and invalid EUC-KR bytes", () => {
    const asciiDetector = createLegacyTextEncodingDetector();
    asciiDetector.push(new TextEncoder().encode("plain ascii text"));
    expect(asciiDetector.encoding()).toBe("gb18030");

    const invalidEucKr = createLegacyTextEncodingDetector();
    invalidEucKr.push(new Uint8Array([0xff, 0xfe, 0x80, 0x00]));
    expect(invalidEucKr.encoding()).toBe("gb18030");
  });
});
