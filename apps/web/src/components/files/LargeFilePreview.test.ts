import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("./ReadOnlySourcePreview", () => ({ default: () => null }));
vi.mock("./FileMarkdownPreview", () => ({ FileMarkdownPreview: () => null }));

import {
  countLineBreaks,
  estimatedLines,
  HIGHLIGHT_MAX_LINES,
  shouldHighlightLargeFile,
} from "./LargeFilePreview";

describe("LargeFilePreview line estimation", () => {
  it("counts LF, CR, and CRLF line breaks accurately", () => {
    expect(countLineBreaks("a\nb\r\nc\rd")).toBe(3);
    expect(countLineBreaks("\n", true)).toBe(0);
    expect(countLineBreaks("plain")).toBe(0);
  });

  it("disables highlighting for dense large log files while keeping normal files highlighted", () => {
    const densePreview = `${"log line\n".repeat(1000)}`;
    const tenMegabytes = 10 * 1024 * 1024;
    expect(estimatedLines(densePreview, tenMegabytes)).toBeGreaterThan(HIGHLIGHT_MAX_LINES);
    expect(shouldHighlightLargeFile(densePreview, tenMegabytes)).toBe(false);

    const longLinePreview = `${"x".repeat(4000)}\n`.repeat(10);
    expect(shouldHighlightLargeFile(longLinePreview, 100 * 1024)).toBe(true);
  });
});
