import { describe, expect, it, vi } from "vite-plus/test";
import { startPermissionUpdateNotices } from "./PermissionUpdateNotice";

const { notify } = vi.hoisted(() => ({ notify: vi.fn() }));

vi.mock("../state/presentation", async () => {
  const { Atom } = await import("effect/reactivity");
  const identities = ["phone", "browser"].map((label) => ({ label, environmentId: label }));
  return {
    environmentSummaries: {
      identitiesAtom: Atom.make(identities),
      environmentIdsAtom: Atom.make(identities.map(({ environmentId }) => environmentId)),
    },
  };
});
vi.mock("../state/session", async () => {
  const { Atom, AsyncResult } = await import("effect/reactivity");
  return {
    environmentSession: {
      sessionStateAtom: Atom.family((id: string) =>
        Atom.make(
          AsyncResult.success({
            authenticated: true,
            permissions: ["orchestration:read", "orchestration:operate"],
            ...(id === "phone" && { mobileAccess: true }),
          }),
        ),
      ),
    },
  };
});
vi.mock("../hooks/useLocalStorage", () => ({ readLocalStorageValue: () => false }));
vi.mock("./ui/toast", () => ({ toastManager: { add: notify, close: vi.fn() } }));
vi.mock("../i18n/messages", () => ({ m: (message: unknown) => message }));
vi.mock("gt-react", () => ({
  msg: (message: string, values?: { label: string }) => values?.label ?? message,
}));

describe("permission update notices", () => {
  it("warns only the legacy browser environment when a paired phone has the same grants", () => {
    notify.mockClear();
    const stop = startPermissionUpdateNotices();
    try {
      expect(notify.mock.calls.map(([notice]) => notice.title)).toEqual(["browser"]);
    } finally {
      stop();
    }
  });
});
