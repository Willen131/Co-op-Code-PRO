import { describe, expect, it } from "vite-plus/test";

import {
  breadcrumbPathOf,
  fileBreadcrumbChildren,
  fileBreadcrumbs,
  isListableHostFolder,
  joinHostPath,
  retainedBreadcrumbTrail,
  sameBreadcrumbPath,
  trailChildOf,
} from "./filePath";

describe("fileBreadcrumbs", () => {
  it("starts host paths outside the workspace at the filesystem root", () => {
    expect(fileBreadcrumbs("coop", "/tmp/coop-cleanup/report.md")).toEqual([
      { label: "tmp", path: "/tmp", kind: "directory" },
      { label: "coop-cleanup", path: "/tmp/coop-cleanup", kind: "directory" },
      { label: "report.md", path: "/tmp/coop-cleanup/report.md", kind: "file" },
    ]);
    expect(fileBreadcrumbs("coop", "C:\\Temp\\report.md")).toEqual([
      { label: "C:", path: "C:\\", kind: "directory" },
      { label: "Temp", path: "C:\\Temp", kind: "directory" },
      { label: "report.md", path: "C:\\Temp\\report.md", kind: "file" },
    ]);
    expect(fileBreadcrumbs("coop", "\\\\server\\share\\report.md").map((c) => c.path)).toEqual([
      "\\\\server",
      "\\\\server\\share",
      "\\\\server\\share\\report.md",
    ]);
  });

  it("builds home-relative breadcrumbs with navigable folders", () => {
    expect(fileBreadcrumbs("coop", "~/.claude/CLAUDE.md")).toEqual([
      { label: "~", path: "~/", kind: "directory" },
      { label: ".claude", path: "~/.claude", kind: "directory" },
      { label: "CLAUDE.md", path: "~/.claude/CLAUDE.md", kind: "file" },
    ]);
    expect(fileBreadcrumbs("coop", "~\\.claude/CLAUDE.md")).toEqual([
      { label: "~", path: "~/", kind: "directory" },
      { label: ".claude", path: "~/.claude", kind: "directory" },
      { label: "CLAUDE.md", path: "~/.claude/CLAUDE.md", kind: "file" },
    ]);
    expect(isListableHostFolder("~/")).toBe(true);
    expect(isListableHostFolder("~/.claude")).toBe(true);
  });

  it("keeps a literal backslash inside a workspace path segment", () => {
    expect(fileBreadcrumbs("coop", "dir\\one/report.txt")).toEqual([
      { label: "coop", path: "", kind: "project" },
      { label: "dir\\one", path: "dir\\one", kind: "directory" },
      { label: "report.txt", path: "dir\\one/report.txt", kind: "file" },
    ]);
  });

  it("keeps a project folder named ~ inside the project", () => {
    expect(fileBreadcrumbs("coop", "~").map((crumb) => crumb.path)).toEqual(["", "~"]);
  });
});

describe("breadcrumbPathOf", () => {
  it("keeps the home root listable", () => {
    expect(breadcrumbPathOf("~/")).toBe("~/");
  });
});

describe("fileBreadcrumbChildren", () => {
  const entries = [
    { path: "README.md", kind: "file" as const },
    { path: "src", kind: "directory" as const },
    { path: "src-old", kind: "directory" as const },
    { path: "src/index.ts", kind: "file" as const },
    { path: "src/lib", kind: "directory" as const },
    { path: "src/lib/file10.ts", kind: "file" as const },
    { path: "src/lib/file2.ts", kind: "file" as const },
    { path: "src-old/index.ts", kind: "file" as const },
  ];

  it("honors segment boundaries and sorts folders before files", () => {
    expect(fileBreadcrumbChildren(entries, "src")).toEqual([
      { path: "src/lib", kind: "directory", label: "lib" },
      { path: "src/index.ts", kind: "file", label: "index.ts" },
    ]);
  });
});

describe("retainedBreadcrumbTrail", () => {
  it.each([
    ["apps/web/src", "apps/web", "apps/web/src"],
    ["apps/web/src", "", "apps/web/src"],
    ["apps/web/src", "apps/web/src", "apps/web/src"],
    ["apps/web/src", "apps/mobile", "apps/mobile"],
    ["src/lib", "src-old", "src-old"],
    ["apps/web", "apps/web/src/main.tsx", "apps/web/src/main.tsx"],
    ["apps/web/src", "/tmp/report", "/tmp/report"],
    ["/tmp/report", "", ""],
    ["C:\\Temp\\a", "", ""],
    ["/Users/me/projects/scope", "/Users/me", "/Users/me/projects/scope"],
    ["/Users/me/projects/scope", "/Users/me/proj", "/Users/me/proj"],
    ["/Volumes/Work/a", "/Volumes/Work/a/", "/Volumes/Work/a"],
    ["C:\\Users\\me\\scope", "C:\\", "C:\\Users\\me\\scope"],
    ["C:\\Users\\me\\scope", "C:\\Users", "C:\\Users\\me\\scope"],
    ["C:\\Users\\me\\scope", "D:\\", "D:\\"],
    ["\\\\nas\\share\\docs\\notes", "\\\\nas\\share", "\\\\nas\\share\\docs\\notes"],
    ["C:/Temp/a/b.ts", "c:\\temp\\a", "C:/Temp/a/b.ts"],
    ["C:\\Temp\\a\\b.ts", "C:/", "C:\\Temp\\a\\b.ts"],
    ["/C:/Temp/a/b.ts", "C:/Temp", "/C:/Temp/a/b.ts"],
    ["//nas/share/docs/notes", "\\\\nas\\share", "//nas/share/docs/notes"],
  ])("from trail %j to %j keeps %j", (trail, path, expected) => {
    expect(retainedBreadcrumbTrail(trail, path)).toBe(expected);
  });
});

describe("Windows mixed-slash host paths", () => {
  it("normalizes mixed slashes and slash-prefixed Windows drives across breadcrumbs and trails", () => {
    expect(fileBreadcrumbs("coop", "C:/Temp/sub\\file.ts")).toEqual([
      { label: "C:", path: "C:\\", kind: "directory" },
      { label: "Temp", path: "C:\\Temp", kind: "directory" },
      { label: "sub", path: "C:\\Temp\\sub", kind: "directory" },
      { label: "file.ts", path: "C:\\Temp\\sub\\file.ts", kind: "file" },
    ]);
    expect(fileBreadcrumbs("coop", "/C:/Temp/file.ts").map((c) => c.path)).toEqual([
      "C:\\",
      "C:\\Temp",
      "C:\\Temp\\file.ts",
    ]);
    expect(isListableHostFolder("C:/")).toBe(true);
    expect(isListableHostFolder("/C:/Temp/")).toBe(true);
    expect(isListableHostFolder("//server/share/docs")).toBe(true);
    expect(sameBreadcrumbPath("C:/Temp/Sub/", "c:\\temp\\sub")).toBe(true);
    expect(sameBreadcrumbPath("C:/Temp/Sub", "D:\\Temp\\Sub")).toBe(false);
    expect(trailChildOf("C:/Temp", "c:\\temp\\sub\\file.ts")).toBe("sub");
    expect(trailChildOf("C:/", "/C:/Temp/file.ts")).toBe("Temp");
    expect(trailChildOf("C:/Temp", "C:/Temp")).toBeNull();
  });

  it("joins host folders and relative subfiles without mixed or doubled separators", () => {
    expect(joinHostPath("C:/Temp/", "sub/app.ts")).toBe("C:\\Temp\\sub\\app.ts");
    expect(joinHostPath("C:/", "sub/app.ts")).toBe("C:\\sub\\app.ts");
    expect(joinHostPath("C:", "sub/app.ts")).toBe("C:\\sub\\app.ts");
    expect(joinHostPath("~\\", "notes/todo.md")).toBe("~/notes/todo.md");
    expect(joinHostPath("//nas/share/", "docs/plan.md")).toBe("\\\\nas\\share\\docs\\plan.md");
  });
});
