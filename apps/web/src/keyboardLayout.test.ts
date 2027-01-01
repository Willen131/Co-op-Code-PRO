import { afterEach, assert, describe, it } from "vite-plus/test";
import { getKeyboardLayoutMap, trackKeyboardLayout } from "./keyboardLayout";

let stop: (() => void) | undefined;
afterEach(() => {
  stop?.();
  stop = undefined;
});

function pendingLayout() {
  let resolve!: (layout: Map<string, string>) => void;
  const promise = new Promise<Map<string, string>>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

describe("trackKeyboardLayout", () => {
  it.each([false, true])(
    "loads, refreshes on focus/layoutchange, ignores stale/failed refreshes, and cleans up (events: %s)",
    async (supportsEvents) => {
      let layout = Promise.resolve(new Map([["KeyQ", "a"]]));
      const keyboardTarget = supportsEvents ? new EventTarget() : null;
      const keyboard = Object.assign(keyboardTarget ?? {}, {
        getLayoutMap: () => layout,
      });
      const focusTarget = new EventTarget();
      stop = trackKeyboardLayout(keyboard, focusTarget);
      await layout;
      assert.strictEqual(getKeyboardLayoutMap()?.get("KeyQ"), "a");

      const pending = pendingLayout();
      layout = pending.promise;
      focusTarget.dispatchEvent(new Event("focus"));
      // Focus refresh keeps previous layout until resolved.
      assert.strictEqual(getKeyboardLayoutMap()?.get("KeyQ"), "a");
      pending.resolve(new Map([["KeyQ", "q"]]));
      await layout;
      assert.strictEqual(getKeyboardLayoutMap()?.get("KeyQ"), "q");

      if (keyboardTarget) {
        const nextPending = pendingLayout();
        layout = nextPending.promise;
        keyboardTarget.dispatchEvent(new Event("layoutchange"));
        // Explicit layoutchange clears the stale layout immediately.
        assert.strictEqual(getKeyboardLayoutMap(), undefined);
        nextPending.resolve(new Map([["KeyQ", "z"]]));
        await layout;
        assert.strictEqual(getKeyboardLayoutMap()?.get("KeyQ"), "z");
      }

      const prevKey = getKeyboardLayoutMap()?.get("KeyQ");
      layout = Promise.reject(new Error("Permission denied"));
      focusTarget.dispatchEvent(new Event("focus"));
      await layout.catch(() => undefined);
      assert.strictEqual(getKeyboardLayoutMap()?.get("KeyQ"), prevKey);

      layout = Promise.resolve(new Map([["KeyQ", "a"]]));
      stop();
      assert.strictEqual(getKeyboardLayoutMap(), undefined);
      focusTarget.dispatchEvent(new Event("focus"));
      await layout;
      assert.strictEqual(getKeyboardLayoutMap(), undefined);
    },
  );
});
