import { expect, it } from "vite-plus/test";
import { outputFileChanges } from "./outputFileChanges";
import { deriveContextOutputGroups } from "./threadDetailsContext.logic";

const workspaceRoot = "/repo";
const path = "src/main.ts";
const dynamic = (toolName: string, input: unknown) =>
  ({ type: "dynamic_tool", runId: "run", status: "completed", toolName, input }) as const;

// Projected turn items after the provider adapters have unwrapped their wire envelopes.
it.each([
  [
    "codex",
    {
      type: "file_change",
      runId: "run",
      fileName: "old.ts",
      changes: [{ operation: "update", oldPath: "old.ts", path }],
    },
  ],
  [
    "claudeAgent",
    dynamic("MultiEdit", { file_path: path, edits: [{ old_string: "a", new_string: "b" }] }),
  ],
  [
    "cursor",
    dynamic("strReplace", { relativeWorkspacePath: path, oldString: "a", newString: "b" }),
  ],
  ["grok", dynamic("edit", { locations: [{ path, line: 1 }] })],
  ["fx", { ...dynamic("other", { rawInput: "source", locations: [{ path }] }), kind: "edit" }],
  [
    "opencode",
    dynamic("apply_patch", {
      patchText: "*** Begin Patch\n*** Add File: src/main.ts\n+abc\n*** End Patch",
    }),
  ],
  [
    "antigravity",
    dynamic("multi_replace_file_content", { TargetFile: path, ReplacementChunks: [] }),
  ],
  ["kiro", dynamic("fs_write", { command: "create", path, file_text: "" })],
  ["pi", dynamic("write", { path, content: "text" })],
  ["muse", dynamic("edit_file", { filePath: path })],
  ["acpRegistry", dynamic("mcp__filesystem__write_file", { arguments: { path } })],
  ["claude-work", dynamic("NotebookEdit", { notebook_path: path })],
  ["cursor-mcp", dynamic("mcp", { toolName: "write_file", toolArguments: { path } })],
  ["acp-client", dynamic("client_write_text_file", { path })],
  ["custom-acp", dynamic("mcp_filesystem_edit_file", { rawInput: { path } })],
] as const)("collects the projected %s write target once", (driver, item) => {
  const { changed } = deriveContextOutputGroups({ workspaceRoot, turnItems: [{ item }] });
  expect(
    changed.map((file) => file.displayPath),
    driver,
  ).toEqual([path]);
});

it("keeps all nested targets, without scanning arbitrary content or old paths", () => {
  const paths = Array.from({ length: 12 }, (_, i) => "file" + i + ".ts");
  const item = dynamic("apply_edits", {
    rawInput: { arguments: JSON.stringify({ edits: paths.map((file_path) => ({ file_path })) }) },
    locations: [{ path: paths[0] }],
    content: { path: "fake.ts" },
  });
  expect(
    deriveContextOutputGroups({ workspaceRoot, turnItems: [{ item }] })
      .changed.map((file) => file.name)
      .sort(),
  ).toEqual([...paths].sort());
});

it("ignores non-file tools and unsuccessful changes", () => {
  const turnItems = [
    "TodoWrite",
    "credit",
    "dispatch",
    "preview_changes",
    "read_file",
    "mcp__wiki__edit_page",
    "thread_update",
    "rewrite_query",
    "replace_text_preview",
  ].map((toolName) => ({ item: dynamic(toolName, { path }) }));
  const unsuccessful = (["failed", "cancelled", "interrupted", "rolled_back"] as const).flatMap(
    (status) => [
      { item: { ...dynamic("write", { path }), status } },
      { item: { type: "file_change" as const, runId: null, fileName: path, status } },
    ],
  );
  expect(
    deriveContextOutputGroups({ workspaceRoot, turnItems: [...turnItems, ...unsuccessful] })
      .changed,
  ).toEqual([]);
});

it("uses the MCP move destination even when ACP also lists the source", () => {
  const item = dynamic("mcp__filesystem__move_file", {
    source: "src/old.ts",
    destination: path,
    locations: [{ path: "src/old.ts" }, { path }],
  });
  const groups = deriveContextOutputGroups({ workspaceRoot, turnItems: [{ item }] });
  expect(groups.changed.map((file) => file.relativePath)).toEqual([path]);
});

it("records move targets and deletions in mixed MCP edit batches", () => {
  const operations = [
    { op: "move", path: "old", to: "new" },
    { op: "delete", path: "obsolete" },
    { op: "write", path: "Makefile" },
  ];
  for (const tool of ["mcp__coop__coop_direct_edit", "apply_edits"]) {
    const { changed } = deriveContextOutputGroups({
      workspaceRoot,
      turnItems: [{ item: dynamic(tool, { operations }) }],
    });
    expect(changed.map(({ name, deleted }) => [name, deleted])).toEqual([
      ["Makefile", false],
      ["obsolete", true],
      ["new", false],
    ]);
  }
  expect(outputFileChanges(dynamic("move_file", { from: "old", to: path }))).toMatchObject([
    { oldPath: "old", path },
  ]);
  expect(outputFileChanges(dynamic("write_file", { to: path }))).toMatchObject([{ path }]);
  expect(
    outputFileChanges(dynamic("replace", { path, from: "old text", to: "new text" })),
  ).toMatchObject([{ path }]);
});

it("classifies nested MCP reads before collecting paths or projected locations", () => {
  const view = { command: "view", path };
  for (const item of [
    dynamic("mcp", { toolName: "str_replace_editor", arguments: view }),
    dynamic("mcp__editor__str_replace_editor", {
      rawInput: { arguments: JSON.stringify(view) },
      locations: [{ path }],
    }),
    dynamic("mcp__fs__edit_file", { toolArguments: { kind: "read", path } }),
  ]) {
    expect(outputFileChanges(item)).toBeNull();
  }
  const write = dynamic("mcp", {
    toolName: "str_replace_editor",
    arguments: { command: "str_replace", path },
  });
  expect(outputFileChanges(write)).toMatchObject([{ path }]);
  const wrapped = dynamic("tools/call", {
    params: { name: "write_file", arguments: JSON.stringify({ path }) },
  });
  expect(outputFileChanges(wrapped)).toMatchObject([{ path }]);
});

it("excludes view commands and explicit read kinds", () => {
  const turnItems = [
    { item: dynamic("str_replace_editor", { command: "view", path }) },
    { item: { ...dynamic("write_to_file", { path }), kind: "read" } },
  ];
  expect(deriveContextOutputGroups({ workspaceRoot, turnItems }).changed).toEqual([]);
});
