import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";
import { ThemeCssEditor } from "./ThemeCssEditor";

it("ignores IME composing Enter in the custom CSS editor", async () => {
  const onChange = vi.fn();
  await using _screen = await render(<ThemeCssEditor value=":root {" onChange={onChange} />);
  const editor = page.getByRole("textbox", { name: "Custom CSS" });
  const textarea = editor.element() as HTMLTextAreaElement;
  textarea.focus();
  textarea.setSelectionRange(textarea.value.length, textarea.value.length);

  for (const composition of [
    { isComposing: true, keyCode: 13 },
    { isComposing: false, keyCode: 229 },
  ]) {
    const event = new KeyboardEvent("keydown", {
      key: "Enter",
      bubbles: true,
      cancelable: true,
      ...composition,
    });
    await act(() => textarea.dispatchEvent(event));
    expect(event.defaultPrevented, JSON.stringify(composition)).toBe(false);
    expect(onChange).not.toHaveBeenCalled();
  }

  await userEvent.keyboard("{Enter}");
  expect(onChange).toHaveBeenCalledWith(":root {\n  ");
});
