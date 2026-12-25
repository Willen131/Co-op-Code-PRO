import { VcsStatusResult } from "@coop-code/contracts";
import * as Schema from "effect/Schema";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";
import { describe, expect, it } from "vite-plus/test";

import {
  branchChangesStatusRevision,
  revisionedQuery,
  type VcsStatusRevisionInput,
  workingTreeStatusRevision,
} from "./revisionedQuery.ts";

const decodeStatus = Schema.decodeSync(VcsStatusResult);
const status = (
  insertions: number,
  path = "a.txt",
  refName = "dev",
  branchChanges?: VcsStatusResult["branchChanges"],
) =>
  decodeStatus({
    isRepo: true,
    hasPrimaryRemote: true,
    isDefaultRef: false,
    refName,
    hasWorkingTreeChanges: insertions > 0,
    workingTree: {
      rootPath: "/repo",
      files: insertions > 0 ? [{ path, insertions, deletions: 0 }] : [],
      insertions,
      deletions: 0,
    },
    ...(branchChanges === undefined ? {} : { branchChanges }),
    hasUpstream: true,
    aheadCount: 0,
    behindCount: 0,
    pr: null,
  });

describe("revisionedQuery", () => {
  it("rereads the Uncommitted list when Git status reports a commit no mutation made", async () => {
    let reads = 0;
    const query = Atom.make(() => (reads += 1)).pipe(Atom.keepAlive);
    const registry = AtomRegistry.make();
    const read = (current: VcsStatusRevisionInput) => {
      const detail = workingTreeStatusRevision(current);
      return registry.mount(revisionedQuery(query, null, detail === undefined ? {} : { detail }));
    };

    const dirty = read(status(1));
    await Promise.resolve();
    expect(reads).toBe(1);

    read(status(1));
    await Promise.resolve();
    expect(reads).toBe(1);

    read(status(0));
    await Promise.resolve();
    expect(reads).toBe(2);
    dirty();
    registry.dispose();
  });

  it("rereads when filesOmitted uses filesDigest at the same totals and tracks branchChanges", async () => {
    let reads = 0;
    const query = Atom.make(() => (reads += 1)).pipe(Atom.keepAlive);
    const registry = AtomRegistry.make();
    const omittedStatus = (filesDigest: string): VcsStatusRevisionInput => ({
      ...status(1),
      workingTree: {
        rootPath: "/repo",
        files: [],
        filesOmitted: true,
        fileCount: 1,
        filesDigest,
        insertions: 1,
        deletions: 0,
      },
    });
    const read = (current: VcsStatusRevisionInput) => {
      const detail = workingTreeStatusRevision(current);
      return registry.mount(revisionedQuery(query, null, detail === undefined ? {} : { detail }));
    };

    const first = read(omittedStatus("digest-a"));
    await Promise.resolve();
    expect(reads).toBe(1);

    read(omittedStatus("digest-a"));
    await Promise.resolve();
    expect(reads).toBe(1);

    read(omittedStatus("digest-b"));
    await Promise.resolve();
    expect(reads).toBe(2);

    const brA = branchChangesStatusRevision(
      status(0, "a.txt", "dev", { baseRef: "main", insertions: 2, deletions: 1 }),
    );
    const brB = branchChangesStatusRevision(
      status(0, "a.txt", "dev", { baseRef: "main", insertions: 5, deletions: 1 }),
    );
    expect(brA).not.toBe(brB);
    first();
    registry.dispose();
  });

  it("records startedUnder for unrevisioned initial reads and skips duplicate refresh while waiting", async () => {
    let reads = 0;
    let waiting = false;
    const query = Atom.make(() => {
      reads += 1;
      return waiting ? AsyncResult.waiting(AsyncResult.success(reads)) : AsyncResult.success(reads);
    }).pipe(Atom.keepAlive);
    const registry = AtomRegistry.make();

    const unmountInitial = registry.mount(
      revisionedQuery(query, undefined, { startedUnder: "rev-1" }),
    );
    await Promise.resolve();
    expect(reads).toBe(1);

    // Same revision does not refetch.
    const unmountSame = registry.mount(revisionedQuery(query, "rev-1"));
    await Promise.resolve();
    expect(reads).toBe(1);

    // Two concurrent stale readers share one refresh once the first triggers a waiting fetch.
    const unmountStale = registry.mount(revisionedQuery(query, "rev-2"));
    waiting = true;
    registry.refresh(query);
    expect(reads).toBe(2);
    await Promise.resolve();
    expect(reads).toBe(2);

    unmountInitial();
    unmountSame();
    unmountStale();
    registry.dispose();
  });
});
