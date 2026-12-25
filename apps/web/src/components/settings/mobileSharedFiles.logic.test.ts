import { describe, expect, it } from "vite-plus/test";

import {
  buildMobileBridgeHref,
  formatMobileDisplayPath,
  formatMobileEntryLabel,
  formatMobileFileMeta,
  formatMobileFileSize,
  getMiddleTruncateTailLength,
  getMobileLocationTitle,
  isCoopMobileFilesBridge,
  isWindowsPathRoot,
} from "./mobileSharedFiles.logic";

describe("formatMobileEntryLabel", () => {
  it("appends trailing slash only for directories without a trailing separator", () => {
    expect(formatMobileEntryLabel({ name: "C:\\", directory: true })).toBe("C:\\");
    expect(formatMobileEntryLabel({ name: "D:\\", directory: true })).toBe("D:\\");
    expect(formatMobileEntryLabel({ name: "F:\\", directory: true })).toBe("F:\\");
    expect(formatMobileEntryLabel({ name: "/", directory: true })).toBe("/");
    expect(formatMobileEntryLabel({ name: "dir/", directory: true })).toBe("dir/");
    expect(formatMobileEntryLabel({ name: "project", directory: true })).toBe("project/");
    expect(formatMobileEntryLabel({ name: "readme.md", directory: false })).toBe("readme.md");
  });
});

describe("isWindowsPathRoot", () => {
  it("detects Windows drive prefixes and backslash paths", () => {
    expect(isWindowsPathRoot("C:\\")).toBe(true);
    expect(isWindowsPathRoot("c:/")).toBe(true);
    expect(isWindowsPathRoot("D:")).toBe(true);
    expect(isWindowsPathRoot("\\\\server\\share")).toBe(true);
    expect(isWindowsPathRoot("/")).toBe(false);
    expect(isWindowsPathRoot("/repo")).toBe(false);
    expect(isWindowsPathRoot("")).toBe(false);
  });
});

describe("formatMobileDisplayPath", () => {
  it("formats Windows and POSIX paths without duplicate separators", () => {
    expect(formatMobileDisplayPath({ parts: ["ignored"] })).toBe("");
    expect(formatMobileDisplayPath({ root: "F:\\", parts: [] })).toBe("F:\\");
    expect(formatMobileDisplayPath({ root: "F:\\", parts: ["media"] })).toBe("F:\\media");
    expect(formatMobileDisplayPath({ root: "F:\\", parts: ["media", "a.png"], file: true })).toBe(
      "F:\\media\\a.png",
    );
    expect(formatMobileDisplayPath({ root: "F:", parts: ["", "docs", ""] })).toBe("F:\\docs");
    expect(formatMobileDisplayPath({ root: "/", parts: ["etc", "hosts"] })).toBe("/etc/hosts");
    expect(formatMobileDisplayPath({ root: "/repo/", parts: ["src", "readme.md"] })).toBe(
      "/repo/src/readme.md",
    );
  });
});

describe("getMobileLocationTitle", () => {
  it("picks the last non-empty part, root segment, drive root, or fallback", () => {
    expect(getMobileLocationTitle({ root: "F:\\", parts: ["media", "a.png"] }, "Files")).toBe(
      "a.png",
    );
    expect(getMobileLocationTitle({ root: "F:\\", parts: ["media", ""] }, "Files")).toBe("media");
    expect(getMobileLocationTitle({ root: "F:\\", parts: [] }, "Files")).toBe("F:\\");
    expect(getMobileLocationTitle({ root: "C:", parts: [] }, "Files")).toBe("C:");
    expect(getMobileLocationTitle({ root: "/", parts: [] }, "Files")).toBe("/");
    expect(getMobileLocationTitle({ root: "/Users/alice/repo/", parts: [] }, "Files")).toBe("repo");
    expect(getMobileLocationTitle({ root: "F:\\work\\demo\\", parts: [] }, "Files")).toBe("demo");
    expect(getMobileLocationTitle({ parts: [] }, "Files")).toBe("Files");
  });
});

describe("formatMobileFileSize", () => {
  it("formats byte sizes across B, KB, MB, and GB with non-negative finite guards", () => {
    expect(formatMobileFileSize(-10)).toBe("0B");
    expect(formatMobileFileSize(Number.NaN)).toBe("0B");
    expect(formatMobileFileSize(Number.POSITIVE_INFINITY)).toBe("0B");
    expect(formatMobileFileSize(0)).toBe("0B");
    expect(formatMobileFileSize(1023)).toBe("1023B");
    expect(formatMobileFileSize(1024)).toBe("1.0KB");
    expect(formatMobileFileSize(1536)).toBe("1.5KB");
    expect(formatMobileFileSize(10 * 1024)).toBe("10KB");
    expect(formatMobileFileSize(1024 * 1024)).toBe("1.0MB");
    expect(formatMobileFileSize(2.5 * 1024 * 1024)).toBe("2.5MB");
    expect(formatMobileFileSize(1024 ** 3)).toBe("1.0GB");
  });
});

describe("formatMobileFileMeta", () => {
  it("joins extension, size, and positive dimensions with middle dots", () => {
    expect(
      formatMobileFileMeta({
        fileName: "photo.png",
        sizeBytes: 1536,
        dimensions: { width: 1920, height: 1080 },
      }),
    ).toBe("PNG · 1.5KB · 1920×1080");
    expect(
      formatMobileFileMeta({ fileName: "icon", mimeType: "image/svg+xml", sizeBytes: 512 }),
    ).toBe("SVG · 512B");
    expect(
      formatMobileFileMeta({
        fileName: ".gitignore",
        sizeBytes: 128,
        dimensions: { width: 0, height: 100 },
      }),
    ).toBe("128B");
    expect(
      formatMobileFileMeta({
        fileName: "archive.veryLongExt",
        mimeType: "application/zip; charset=binary",
        sizeBytes: 1024,
        dimensions: null,
      }),
    ).toBe("ZIP · 1.0KB");
  });
});

describe("buildMobileBridgeHref", () => {
  it("returns null for missing root or directory preview and encodes valid requests", () => {
    expect(buildMobileBridgeHref({ parts: [] }, "reveal")).toBeNull();
    expect(buildMobileBridgeHref({ root: "F:\\", parts: ["media"] }, "preview")).toBeNull();
    expect(buildMobileBridgeHref({ root: "F:\\", parts: ["media"] }, "reveal")).toBe(
      "/mobile/shared-file?root=F%3A%5C&path=media&kind=directory&mode=reveal",
    );
    expect(
      buildMobileBridgeHref({ root: "/repo", parts: ["a", "b.png"], file: true }, "preview"),
    ).toBe("/mobile/shared-file?root=%2Frepo&path=a%2Fb.png&kind=file&mode=preview");
  });
});

describe("isCoopMobileFilesBridge", () => {
  it("detects the CoopMobileFiles/1 user agent marker", () => {
    expect(isCoopMobileFilesBridge("Mozilla/5.0 CoopMobileFiles/1 Safari")).toBe(true);
    expect(isCoopMobileFilesBridge("Mozilla/5.0 Safari")).toBe(false);
    expect(isCoopMobileFilesBridge("")).toBe(false);
  });
});

describe("getMiddleTruncateTailLength", () => {
  it("clamps tail length between 8 and 16 based on extension length", () => {
    expect(getMiddleTruncateTailLength("README")).toBe(8);
    expect(getMiddleTruncateTailLength(".env")).toBe(8);
    expect(getMiddleTruncateTailLength("photo.png")).toBe(8);
    expect(getMiddleTruncateTailLength("report.markdown")).toBe(13);
    expect(getMiddleTruncateTailLength("report.123456789")).toBe(14);
    expect(getMiddleTruncateTailLength("report.1234567890")).toBe(8);
  });
});
