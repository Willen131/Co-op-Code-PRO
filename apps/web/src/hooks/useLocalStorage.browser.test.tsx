import * as Schema from "effect/Schema";
import { expect, it, vi } from "vite-plus/test";
import { act, render } from "../../test/render";
import { useLocalStorage, writeLocalStorageValue } from "./useLocalStorage";

it("keeps the decoded snapshot stable until the stored value changes", async () => {
  const key = "useLocalStorage.browser.test";
  const schema = Schema.Array(Schema.String);
  const empty: ReadonlyArray<string> = [];
  const observed = vi.fn<(value: ReadonlyArray<string>) => void>();
  using _storage = {
    [Symbol.dispose]: () => localStorage.removeItem(key),
  };
  writeLocalStorageValue(key, ["saved"], empty, schema);

  function View({ label }: { label: string }) {
    const [value] = useLocalStorage(key, empty, schema);
    observed(value);
    return (
      <p>
        {label} {value.join(", ")}
      </p>
    );
  }

  // This hook only reads localStorage.
  await using screen = await render(<View label="Before" />, { router: false });
  const first = observed.mock.lastCall![0];
  await screen.rerender(<View label="After" />);
  await expect.element(screen.getByText("After saved")).toBeVisible();
  expect(observed.mock.lastCall![0]).toBe(first);

  await act(() => writeLocalStorageValue(key, ["updated"], empty, schema));
  await expect.element(screen.getByText("After updated")).toBeVisible();
  expect(observed.mock.lastCall![0]).not.toBe(first);
});
