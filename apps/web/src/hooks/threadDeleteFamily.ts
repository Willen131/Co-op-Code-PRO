import { scopeThreadRef, scopedThreadKey } from "@coop-code/client-runtime/environment";
import {
  isProviderNativeSubagentThread,
  type OrchestrationV2AppThreadLineage,
  type OrchestrationV2CreationSource,
  type ProjectId,
  type ScopedThreadRef,
  type ThreadId,
} from "@coop-code/contracts";

export interface ThreadDeleteFamilyMember {
  readonly id: ThreadId;
  readonly title?: string | undefined;
  readonly projectId?: ProjectId | undefined;
  readonly lineage: OrchestrationV2AppThreadLineage;
  readonly creationSource?: OrchestrationV2CreationSource | undefined;
  readonly source?:
    | {
        readonly creationSource?: OrchestrationV2CreationSource | undefined;
      }
    | undefined;
}

export interface DeletableDelegatedChild {
  readonly id: ThreadId;
  readonly title: string;
}

function readMemberCreationSource(
  member: ThreadDeleteFamilyMember,
): OrchestrationV2CreationSource | undefined {
  return member.creationSource ?? member.source?.creationSource;
}

function isProviderSubagentMember(member: ThreadDeleteFamilyMember): boolean {
  const creationSource = readMemberCreationSource(member);
  return (
    creationSource !== undefined &&
    isProviderNativeSubagentThread({
      lineage: member.lineage,
      creationSource,
    })
  );
}

function isSideChatMember(member: ThreadDeleteFamilyMember): boolean {
  return member.lineage.sideChat === true;
}

function isAppDelegatedSubagentMember(member: ThreadDeleteFamilyMember): boolean {
  return (
    member.lineage.relationshipToParent === "subagent" &&
    !isSideChatMember(member) &&
    !isProviderSubagentMember(member)
  );
}

export function mergeFamilyMembers(
  primary: readonly ThreadDeleteFamilyMember[],
  supplementary?: readonly ThreadDeleteFamilyMember[] | undefined,
): ThreadDeleteFamilyMember[] {
  if (!supplementary || supplementary.length === 0) return [...primary];
  const merged: ThreadDeleteFamilyMember[] = [];
  const seen = new Set<ThreadId>();
  for (const member of primary) {
    if (seen.has(member.id)) continue;
    seen.add(member.id);
    merged.push(member);
  }
  for (const member of supplementary) {
    if (seen.has(member.id)) continue;
    seen.add(member.id);
    merged.push(member);
  }
  return merged;
}

export function collectDelegatedSubagentChildren(
  rootThreadId: ThreadId,
  members: readonly ThreadDeleteFamilyMember[],
): DeletableDelegatedChild[] {
  const byParent = new Map<ThreadId, ThreadDeleteFamilyMember[]>();
  for (const member of members) {
    const parentId = member.lineage.parentThreadId;
    // Attached children cannot be checked themselves, but can own delegates.
    // An independent fork starts a separate deletion family.
    if (
      !parentId ||
      (member.lineage.relationshipToParent !== "subagent" && !isSideChatMember(member))
    )
      continue;
    const siblings = byParent.get(parentId) ?? [];
    siblings.push(member);
    byParent.set(parentId, siblings);
  }

  const visited = new Set<ThreadId>([rootThreadId]);
  const queue: ThreadId[] = [rootThreadId];
  const children: DeletableDelegatedChild[] = [];
  for (const parentId of queue) {
    for (const child of byParent.get(parentId) ?? []) {
      if (visited.has(child.id)) continue;
      visited.add(child.id);
      queue.push(child.id);
      if (isAppDelegatedSubagentMember(child))
        children.push({ id: child.id, title: child.title ?? child.id });
    }
  }
  return children;
}

export function collectActuallyDeletedThreadIds(input: {
  readonly rootThreadId: ThreadId;
  readonly members: readonly ThreadDeleteFamilyMember[];
  readonly delegatedThreadIds?: readonly ThreadId[] | undefined;
}): ThreadId[] {
  const implicitByParent = new Map<ThreadId, ThreadId[]>();
  for (const member of input.members) {
    const parentId = member.lineage.parentThreadId;
    if (!parentId) continue;
    if (!isSideChatMember(member) && !isProviderSubagentMember(member)) continue;
    const siblings = implicitByParent.get(parentId) ?? [];
    siblings.push(member.id);
    implicitByParent.set(parentId, siblings);
  }

  const deleted: ThreadId[] = [];
  const visited = new Set<ThreadId>();
  const enqueue = (id: ThreadId) => {
    if (visited.has(id)) return;
    visited.add(id);
    deleted.push(id);
  };

  enqueue(input.rootThreadId);
  for (const delegatedId of input.delegatedThreadIds ?? []) {
    enqueue(delegatedId);
  }

  for (let index = 0; index < deleted.length; index += 1) {
    const parentId = deleted[index]!;
    for (const childId of implicitByParent.get(parentId) ?? []) {
      enqueue(childId);
    }
  }

  return deleted;
}

export interface BulkDeleteExecutionEntry {
  readonly target: ScopedThreadRef;
  readonly threadKey: string;
  readonly delegatedThreadIds: readonly ThreadId[] | undefined;
  readonly members: readonly ThreadDeleteFamilyMember[];
  readonly coveredThreadKeys: readonly string[];
}

export interface BulkThreadDeletionPlan {
  readonly uniqueTargets: readonly ScopedThreadRef[];
  readonly unselectedDelegated: ReadonlyArray<{ readonly id: string; readonly title: string }>;
  readonly buildEntries: (includeDelegated: boolean) => BulkDeleteExecutionEntry[];
}

export function planBulkThreadDeletions(input: {
  readonly targets: readonly ScopedThreadRef[];
  readonly membersByTargetKey: ReadonlyMap<string, readonly ThreadDeleteFamilyMember[]>;
}): BulkThreadDeletionPlan {
  const uniqueTargets: ScopedThreadRef[] = [];
  const selectedKeys = new Set<string>();
  for (const target of input.targets) {
    const key = scopedThreadKey(target);
    if (selectedKeys.has(key)) continue;
    selectedKeys.add(key);
    uniqueTargets.push(target);
  }

  const targetInfos = uniqueTargets.map((target) => {
    const threadKey = scopedThreadKey(target);
    const members = input.membersByTargetKey.get(threadKey) ?? [];
    const delegatedChildren = collectDelegatedSubagentChildren(target.threadId, members);
    const delegatedIds = delegatedChildren.map((child) => child.id);
    const implicitOnlyIds = collectActuallyDeletedThreadIds({
      rootThreadId: target.threadId,
      members,
    });
    const withDelegatedIds = collectActuallyDeletedThreadIds({
      rootThreadId: target.threadId,
      members,
      delegatedThreadIds: delegatedIds,
    });
    const toKey = (id: ThreadId) => scopedThreadKey(scopeThreadRef(target.environmentId, id));
    const implicitCoveredKeys = new Set(implicitOnlyIds.map(toKey));
    const allCoveredKeys = new Set(withDelegatedIds.map(toKey));
    return {
      target,
      threadKey,
      members,
      delegatedChildren,
      delegatedIds,
      implicitCoveredKeys,
      allCoveredKeys,
    };
  });

  const unselectedDelegated: { readonly id: string; readonly title: string }[] = [];
  const seenUnselectedKeys = new Set<string>();
  for (const info of targetInfos) {
    for (const child of info.delegatedChildren) {
      const childKey = scopedThreadKey(scopeThreadRef(info.target.environmentId, child.id));
      if (selectedKeys.has(childKey) || seenUnselectedKeys.has(childKey)) continue;
      seenUnselectedKeys.add(childKey);
      unselectedDelegated.push({ id: childKey, title: child.title });
    }
  }

  const buildEntries = (includeDelegated: boolean): BulkDeleteExecutionEntry[] => {
    const coveredByTarget = new Map(
      targetInfos.map((info) => [
        info.threadKey,
        includeDelegated ? info.allCoveredKeys : info.implicitCoveredKeys,
      ]),
    );
    const nested = new Set<string>();
    for (const [parent, descendants] of coveredByTarget) {
      for (const child of descendants) {
        // A corrupt cycle must never reduce a nonempty selection to an empty plan.
        const reverse = coveredByTarget.get(child);
        if (reverse && !reverse.has(parent)) nested.add(child);
      }
    }
    return targetInfos
      .filter((info) => !nested.has(info.threadKey))
      .map((info) => ({
        target: info.target,
        threadKey: info.threadKey,
        delegatedThreadIds:
          includeDelegated && info.delegatedIds.length > 0 ? info.delegatedIds : undefined,
        members: info.members,
        coveredThreadKeys: [...(includeDelegated ? info.allCoveredKeys : info.implicitCoveredKeys)],
      }));
  };

  return {
    uniqueTargets,
    unselectedDelegated,
    buildEntries,
  };
}
