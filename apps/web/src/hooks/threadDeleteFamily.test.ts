import { scopeThreadRef, scopedThreadKey } from "@coop-code/client-runtime/environment";
import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  collectActuallyDeletedThreadIds,
  collectDelegatedSubagentChildren,
  planBulkThreadDeletions,
  type ThreadDeleteFamilyMember,
} from "./threadDeleteFamily";

const env1 = EnvironmentId.make("env-1");
const env2 = EnvironmentId.make("env-2");
const tid = (value: string) => ThreadId.make(value);

function makeMember(
  id: string,
  opts: {
    parentId?: string | null;
    relationshipToParent?: "fork" | "subagent" | null;
    sideChat?: boolean;
    creationSource?: "web" | "mcp" | "provider" | "server";
    viaSource?: boolean;
    title?: string;
  } = {},
): ThreadDeleteFamilyMember {
  const memberId = tid(id);
  const parentThreadId = opts.parentId ? tid(opts.parentId) : null;
  return {
    id: memberId,
    title: opts.title ?? id,
    lineage: {
      parentThreadId,
      relationshipToParent: opts.relationshipToParent ?? null,
      rootThreadId: tid("root"),
      ...(opts.sideChat ? { sideChat: true } : {}),
    },
    ...(opts.creationSource && !opts.viaSource ? { creationSource: opts.creationSource } : {}),
    ...(opts.creationSource && opts.viaSource
      ? { source: { creationSource: opts.creationSource } }
      : {}),
  };
}

describe("threadDeleteFamily", () => {
  const family: ThreadDeleteFamilyMember[] = [
    makeMember("parent", { creationSource: "web" }),
    makeMember("app-child", {
      parentId: "parent",
      relationshipToParent: "subagent",
      creationSource: "mcp",
    }),
    makeMember("app-grandchild", {
      parentId: "app-child",
      relationshipToParent: "subagent",
      creationSource: "server",
    }),
    makeMember("provider-child", {
      parentId: "parent",
      relationshipToParent: "subagent",
      creationSource: "provider",
    }),
    makeMember("provider-via-source", {
      parentId: "app-child",
      relationshipToParent: "subagent",
      creationSource: "provider",
      viaSource: true,
    }),
    makeMember("under-provider", {
      parentId: "provider-child",
      relationshipToParent: "subagent",
      creationSource: "mcp",
    }),
    makeMember("parent-side-chat", {
      parentId: "parent",
      relationshipToParent: "fork",
      sideChat: true,
      creationSource: "web",
    }),
    makeMember("child-side-chat", {
      parentId: "app-child",
      relationshipToParent: "fork",
      sideChat: true,
      creationSource: "web",
    }),
    makeMember("fork", {
      parentId: "parent",
      relationshipToParent: "fork",
      creationSource: "web",
    }),
    makeMember("fork-subagent", {
      parentId: "fork",
      relationshipToParent: "subagent",
      creationSource: "mcp",
    }),
  ];

  it("collects only app-delegated subagents and excludes provider subagents, side chats, and forks", () => {
    expect(collectDelegatedSubagentChildren(tid("parent"), family)).toEqual([
      { id: tid("app-child"), title: "app-child" },
      { id: tid("app-grandchild"), title: "app-grandchild" },
      { id: tid("under-provider"), title: "under-provider" },
    ]);
  });

  it("collects actually deleted members for parent-only vs with delegated children", () => {
    expect(
      collectActuallyDeletedThreadIds({
        rootThreadId: tid("parent"),
        members: family,
      }),
    ).toEqual([tid("parent"), tid("provider-child"), tid("parent-side-chat")]);

    expect(
      collectActuallyDeletedThreadIds({
        rootThreadId: tid("parent"),
        members: family,
        delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
      }),
    ).toEqual([
      tid("parent"),
      tid("app-child"),
      tid("app-grandchild"),
      tid("provider-child"),
      tid("parent-side-chat"),
      tid("provider-via-source"),
      tid("child-side-chat"),
    ]);
  });
});

describe("planBulkThreadDeletions", () => {
  const family: ThreadDeleteFamilyMember[] = [
    makeMember("parent", { creationSource: "web" }),
    makeMember("child-a", {
      parentId: "parent",
      relationshipToParent: "subagent",
      creationSource: "mcp",
    }),
    makeMember("child-b", {
      parentId: "parent",
      relationshipToParent: "subagent",
      creationSource: "mcp",
    }),
    makeMember("grandchild", {
      parentId: "child-a",
      relationshipToParent: "subagent",
      creationSource: "mcp",
    }),
    makeMember("provider-child", {
      parentId: "parent",
      relationshipToParent: "subagent",
      creationSource: "provider",
    }),
    makeMember("side-chat", {
      parentId: "parent",
      relationshipToParent: "fork",
      sideChat: true,
      creationSource: "web",
    }),
    makeMember("fork", {
      parentId: "parent",
      relationshipToParent: "fork",
      creationSource: "web",
    }),
  ];

  const key = (environmentId: EnvironmentId, id: string) =>
    scopedThreadKey(scopeThreadRef(environmentId, tid(id)));

  it("deduplicates child+parent in either order when including delegated, and preserves unselected subtrees on uncheck", () => {
    const parentRef = scopeThreadRef(env1, tid("parent"));
    const childARef = scopeThreadRef(env1, tid("child-a"));
    const membersByTargetKey = new Map([
      [scopedThreadKey(parentRef), family],
      [scopedThreadKey(childARef), family],
    ]);

    const plan = planBulkThreadDeletions({
      targets: [childARef, parentRef],
      membersByTargetKey,
    });

    expect(plan.unselectedDelegated).toEqual([
      { id: key(env1, "grandchild"), title: "grandchild" },
      { id: key(env1, "child-b"), title: "child-b" },
    ]);

    const withDelegated = plan.buildEntries(true);
    expect(withDelegated.map((e) => e.target.threadId)).toEqual([tid("parent")]);
    expect(withDelegated[0]?.delegatedThreadIds).toEqual([
      tid("child-a"),
      tid("child-b"),
      tid("grandchild"),
    ]);
    expect(withDelegated[0]?.coveredThreadKeys).toContain(key(env1, "child-a"));
    expect(withDelegated[0]?.coveredThreadKeys).toContain(key(env1, "provider-child"));
    expect(withDelegated[0]?.coveredThreadKeys).toContain(key(env1, "side-chat"));
    expect(withDelegated[0]?.coveredThreadKeys).not.toContain(key(env1, "fork"));

    const withoutDelegated = plan.buildEntries(false);
    expect(withoutDelegated.map((e) => e.target.threadId)).toEqual([tid("child-a"), tid("parent")]);
    expect(withoutDelegated.map((e) => e.delegatedThreadIds)).toEqual([undefined, undefined]);
  });

  it("always deduplicates provider subagents and side chats, keeps forks independent, and scopes by environment", () => {
    const parent1 = scopeThreadRef(env1, tid("parent"));
    const provider1 = scopeThreadRef(env1, tid("provider-child"));
    const sideChat1 = scopeThreadRef(env1, tid("side-chat"));
    const fork1 = scopeThreadRef(env1, tid("fork"));
    const child2 = scopeThreadRef(env2, tid("child-a"));
    const membersByTargetKey = new Map([
      [scopedThreadKey(parent1), family],
      [scopedThreadKey(provider1), family],
      [scopedThreadKey(sideChat1), family],
      [scopedThreadKey(fork1), family],
      [scopedThreadKey(child2), [makeMember("child-a", { creationSource: "web" })]],
    ]);

    const plan = planBulkThreadDeletions({
      targets: [provider1, sideChat1, fork1, parent1, child2],
      membersByTargetKey,
    });

    expect(plan.buildEntries(false).map((e) => e.threadKey)).toEqual([
      key(env1, "fork"),
      key(env1, "parent"),
      key(env2, "child-a"),
    ]);
    expect(plan.buildEntries(true).map((e) => e.threadKey)).toEqual([
      key(env1, "fork"),
      key(env1, "parent"),
      key(env2, "child-a"),
    ]);
  });
});
