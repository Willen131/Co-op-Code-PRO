import { expect, it } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";
import { render } from "../../test/render";
import { guardFormComposition } from "./formComposition";

it("keeps candidate Enter local and lets a second field submit via native form behavior", async () => {
  const stop = guardFormComposition(window);
  let enters = 0;
  let submits = 0;
  try {
    await using screen = await render(
      <form
        onSubmit={(event) => {
          event.preventDefault();
          submits++;
        }}
        onKeyDown={(event) => {
          if (event.key === "Enter") enters++;
        }}
      >
        <input aria-label="Title" />
        <input aria-label="Branch" />
        <button type="submit">Save</button>
      </form>,
    );
    const title = screen.getByRole("textbox", { name: "Title" });
    const branch = screen.getByRole("textbox", { name: "Branch" });
    await title.click();
    const input = title.element();
    const enter = (extra: KeyboardEventInit = {}) =>
      input.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...extra }),
      );
    expect(enter({ keyCode: 229 })).toBe(true);
    input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    expect(enter({ isComposing: true })).toBe(true);
    expect(enter()).toBe(true);
    await userEvent.keyboard("{Enter}");
    input.dispatchEvent(new CompositionEvent("compositionend", { data: "合", bubbles: true }));
    expect(enter()).toBe(false);
    expect(enters).toBe(0);
    expect(submits).toBe(0);
    await branch.click();
    await userEvent.keyboard("{Enter}");
    expect(enters).toBe(1);
    expect(submits).toBe(1);
    stop();
    expect(enter()).toBe(true);
    expect(enters).toBe(2);
  } finally {
    stop();
  }
});

it("consumes only the first WebKit commit Enter and clears a cancelled composition on blur", async () => {
  const stop = guardFormComposition(window);
  const keys: string[] = [];
  try {
    await using screen = await render(
      <textarea aria-label="Description" onKeyDown={(event) => keys.push(event.key)} />,
    );
    const field = screen.getByLabelText("Description").element();
    field.focus();
    const enter = () =>
      field.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          code: "NumpadEnter",
          bubbles: true,
          cancelable: true,
        }),
      );
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "字" }));
    expect(enter()).toBe(false);
    expect(enter()).toBe(true);
    expect(keys).toEqual(["Enter"]);
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    field.blur();
    field.focus();
    await userEvent.keyboard("{Enter}");
    expect(keys).toEqual(["Enter", "Enter"]);
    await expect.element(screen.getByLabelText("Description")).toHaveValue("\n");
  } finally {
    stop();
  }
});

it("leaves candidate keys to terminal, browser preview and rich-text editor handlers", async () => {
  const stop = guardFormComposition(window);
  const keys: string[] = [];
  try {
    await using screen = await render(
      <div onKeyDown={(event) => keys.push(event.key)}>
        <div data-terminal-owner="drawer">
          <textarea aria-label="Terminal" />
        </div>
        <div data-server-browser-surface="tab">
          <textarea aria-label="Browser page" />
        </div>
        <div data-composer-rich-text="true" contentEditable aria-label="Composer" />
      </div>,
    );
    for (const label of ["Terminal", "Browser page", "Composer"]) {
      const field = screen.getByLabelText(label).element();
      field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
      field.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true, isComposing: true }),
      );
      field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "文" }));
      field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    }
    expect(keys).toEqual(Array.from({ length: 6 }, () => "Enter"));
  } finally {
    stop();
  }
});
