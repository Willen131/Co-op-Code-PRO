import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { AsyncResult } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { act, render } from "../../../test/render";
import {
  type TaskProgressDeferredWork,
  useTaskProgressWorkHistory,
} from "./useTaskProgressWorkHistory";

const read = vi.hoisted(() => vi.fn());
vi.mock("../../state/use-atom-command", () => ({ useAtomCommand: () => read }));
vi.mock("../../state/threads", () => ({ threadEnvironment: { loadEarlierHistory: {} } }));

const environmentId = EnvironmentId.make("remote");
const threadId = ThreadId.make("thread");

function Steps({ anchors }: Pick<TaskProgressDeferredWork, "anchors">) {
  const { load, loading, error } = useTaskProgressWorkHistory(environmentId, { threadId, anchors });
  return (
    <>
      <button type="button" onClick={load}>
        Open step
      </button>
      {loading && <p role="status">Loading</p>}
      {error && <p role="alert">{error}</p>}
    </>
  );
}

it("reads one page per click, retries a failed cursor, and waits for the next click", async () => {
  const pending = Promise.withResolvers<void>();
  read
    .mockReset()
    .mockReturnValueOnce(pending.promise.then(() => AsyncResult.success({ _tag: "error" })))
    .mockResolvedValue(AsyncResult.success({ _tag: "loaded" }));
  const older = { id: "a", cursor: "older" };
  const newer = { id: "b", cursor: "first" };
  await using screen = await render(<Steps anchors={[older, newer]} />);
  expect(read).not.toHaveBeenCalled();
  const open = screen.getByRole("button", { name: "Open step" });
  await open.click();
  await expect.element(screen.getByRole("status")).toBeVisible();
  await open.click();
  await act(() => pending.resolve());
  await expect.element(screen.getByRole("alert")).toBeVisible();
  await open.click();
  await expect.element(screen.getByRole("alert")).not.toBeInTheDocument();
  await screen.rerender(<Steps anchors={[older, { ...newer, cursor: "second" }]} />);
  expect(read).toHaveBeenCalledTimes(2);
  await open.click();
  expect(read.mock.calls.map(([request]) => request)).toEqual(
    ["first", "first", "second"].map((workPageCursor) => ({
      environmentId,
      input: { threadId, workAnchorId: "b", workPageCursor },
    })),
  );
});
