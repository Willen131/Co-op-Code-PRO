import type { VcsRef } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import { buildBaseRefChoices, filterBaseRefChoices } from "./baseRefChoices";

function localRef(name: string): VcsRef {
  return { name, current: false, isDefault: false, worktreePath: null };
}

function remoteRef(name: string, remoteName?: string): VcsRef {
  return {
    name,
    isRemote: true,
    ...(remoteName !== undefined ? { remoteName } : {}),
    current: false,
    isDefault: false,
    worktreePath: null,
  };
}

describe("buildBaseRefChoices", () => {
  it("prefers origin remote when multiple remotes match a local branch and keeps unmatched remotes in order", () => {
    const localMain = localRef("main");
    const localFeat = localRef("feat/cache");
    const localOnly = localRef("local-only");
    const upstreamMain = remoteRef("upstream/main", "upstream");
    const originMain = remoteRef("origin/main", "origin");
    const forkFeat = remoteRef("fork/feat/cache", "fork");
    const otherFeat = remoteRef("other/feat/cache", "other");
    const remoteOnly = remoteRef("origin/release", "origin");

    const choices = buildBaseRefChoices(
      [localMain, localFeat, localOnly],
      [upstreamMain, originMain, forkFeat, otherFeat, remoteOnly],
    );

    expect(choices).toEqual([
      { id: "local:main", label: "main", local: localMain, remote: originMain },
      { id: "local:feat/cache", label: "feat/cache", local: localFeat, remote: forkFeat },
      { id: "local:local-only", label: "local-only", local: localOnly, remote: null },
      { id: "remote:upstream/main", label: "upstream/main", local: null, remote: upstreamMain },
      { id: "remote:other/feat/cache", label: "other/feat/cache", local: null, remote: otherFeat },
      { id: "remote:origin/release", label: "origin/release", local: null, remote: remoteOnly },
    ]);
  });

  it("matches remotes without remoteName by full name and never reuses a paired remote", () => {
    const first = localRef("trunk");
    const second = localRef("trunk");
    const bareRemote = remoteRef("trunk");

    const choices = buildBaseRefChoices([first, second], [bareRemote]);

    expect(choices).toEqual([
      { id: "local:trunk", label: "trunk", local: first, remote: bareRemote },
      { id: "local:trunk", label: "trunk", local: second, remote: null },
    ]);
  });
});

describe("filterBaseRefChoices", () => {
  it("matches label, local name, and remote name case-insensitively", () => {
    const choices = buildBaseRefChoices(
      [localRef("main"), localRef("feat/sidebar")],
      [remoteRef("origin/main", "origin"), remoteRef("upstream/hotfix", "upstream")],
    );

    expect(filterBaseRefChoices(choices, "   ")).toBe(choices);
    expect(filterBaseRefChoices(choices, "ORIGIN").map((choice) => choice.id)).toEqual([
      "local:main",
    ]);
    expect(filterBaseRefChoices(choices, "HOTFIX").map((choice) => choice.id)).toEqual([
      "remote:upstream/hotfix",
    ]);
  });
});
