import * as DateTime from "effect/DateTime";
import { expect, it } from "vite-plus/test";
import { deriveContextOutputGroups } from "./threadDetailsContext.logic";

it("resolves repository and active cwd paths independently and deduplicates Windows variants", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot: "C:\\Repo\\apps\\web\\",
    repositoryRoot: "C:/Repo",
    checkpoints: [
      {
        status: "ready",
        runId: null,
        capturedAt: DateTime.makeUnsafe(0),
        ordinalWithinScope: 0,
        files: [
          "apps/web/src/a.ts",
          "apps/api/src/a.ts",
          "apps/web/Dockerfile",
          "apps/web/.myconfig",
          "apps/web/a.xyz",
        ].map((path) => ({ path, kind: "modified", additions: 1, deletions: 0 })),
      },
    ],
    turnItems: [
      "src/a.ts",
      "/c:/repo/apps/Web/src/A.ts",
      "file:///C:/Repo/apps/web/src/a.ts",
      "../api/src/a.ts",
      "Makefile",
    ].map((fileName) => ({ item: { type: "file_change", runId: null, fileName } })),
    messages: [
      {
        role: "assistant",
        streaming: false,
        text: "[a](src/a.ts) [b](../api/src/a.ts) [unknown](ref.xyz) [doc](docs/index.md)",
      },
    ],
  });
  expect(groups.changed).toHaveLength(6);
  expect(groups.changed.find((f) => f.relativePath === "src/a.ts")).toMatchObject({
    fullPath: "C:/Repo/apps/web/src/a.ts",
    source: "checkpoint",
  });
  expect(
    groups.changed.find((f) => f.fullPath === "C:/Repo/apps/api/src/a.ts")?.relativePath,
  ).toBeNull();
  expect(groups.referenced.map((f) => f.fullPath)).toEqual(["C:/Repo/apps/web/docs/index.md"]);
});

it("opens literal Git tilde paths by absolute path to avoid gateway home expansion", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot: "/repo/app",
    repositoryRoot: "/repo",
    checkpoints: [
      {
        runId: null,
        capturedAt: DateTime.makeUnsafe(0),
        ordinalWithinScope: 1,
        status: "ready",
        files: ["app/~/a.ts", "app/~", "app/~normal.ts"].map((path) => ({
          path,
          kind: "added",
          additions: 1,
          deletions: 0,
        })),
      },
    ],
  });
  expect(groups.changed.map((file) => file.relativePath ?? file.fullPath)).toEqual([
    "~normal.ts",
    "/repo/app/~",
    "/repo/app/~/a.ts",
  ]);
});

it("does not invent a root, strip real filename suffixes or treat URLs as paths", () => {
  const names = [
    "relative.ts",
    "https://example.org/a.ts",
    "/tmp/out (1)",
    "/tmp/x:42",
    "/tmp/name#L2",
    "/tmp/file.txt",
  ];
  const result = deriveContextOutputGroups({
    turnItems: names.map((fileName) => ({ item: { type: "file_change", runId: null, fileName } })),
  });
  expect(result.changed.map((f) => f.fullPath)).toEqual(names.slice(2).reverse());
});

it("matches UNC and extended Windows paths without merging POSIX case variants", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot: "\\\\Host\\Share\\repo",
    turnItems: [
      "x.ts",
      "\\\\?\\UNC\\host\\share\\repo\\X.ts",
      "file://host/share/repo/X.ts",
      "\\\\?\\D:\\docs\\a.md",
      "D:/docs/A.md",
      "/src/A.ts",
      "/src/a.ts",
    ].map((fileName) => ({ item: { type: "file_change", runId: null, fileName } })),
  });
  expect(groups.changed).toHaveLength(4);
  expect(groups.changed.filter((file) => file.relativePath)).toHaveLength(1);
});

it("retains real changes in noisy folders while confining checkpoint paths to their repo", () => {
  const result = deriveContextOutputGroups({
    workspaceRoot: "/repo/app",
    repositoryRoot: "/repo",
    checkpoints: [
      {
        runId: null,
        capturedAt: DateTime.makeUnsafe(0),
        ordinalWithinScope: 1,
        status: "ready",
        files: [
          "app/.tmp/generator",
          "node_modules/plugin/Makefile",
          "../outside",
          ".git/config",
        ].map((path) => ({ path, kind: "added", additions: 1, deletions: 0 })),
      },
    ],
    turnItems: [{ item: { type: "file_change", fileName: ".plans/notes", runId: null } }],
    messages: [{ role: "assistant", streaming: false, text: "[ignored](.tmp/only-linked.md)" }],
  });
  expect(result.changed.map((item) => item.fullPath)).toEqual([
    "/repo/app/.plans/notes",
    "/repo/node_modules/plugin/Makefile",
    "/repo/app/.tmp/generator",
  ]);
  expect(result.referenced).toEqual([]);
});
