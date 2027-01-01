import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../test/render";
import { ChatSiteDialog } from "./ChatSiteDialog";

it("blocks implicit form submit when IME Enter is pressed in ChatSiteDialog", async () => {
  const onSave = vi.fn();
  await using _screen = await render(
    <ChatSiteDialog
      site={{ id: "", name: "", url: "https://example.com" }}
      onSave={onSave}
      onDelete={vi.fn()}
      onClose={vi.fn()}
    />,
  );
  const nameInput = page.getByRole("textbox", { name: "Name" });
  await nameInput.fill("测试站点");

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
    await act(() => nameInput.element().dispatchEvent(event));
    expect(event.defaultPrevented, JSON.stringify(composition)).toBe(true);
    expect(onSave).not.toHaveBeenCalled();
  }

  await userEvent.keyboard("{Enter}");
  expect(onSave).toHaveBeenCalledOnce();
});
