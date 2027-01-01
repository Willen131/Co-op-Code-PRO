import "~/index.css";
import { Dialog as DialogPrimitive } from "@base-ui/react/dialog";
import { createRef, StrictMode } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { requestConfirmDialog, resetConfirmDialogForTests } from "~/confirmDialog";
import { act, render } from "../../../test/render";
import { ConfirmDialogHost } from "../ConfirmDialogHost";
import { Button } from "./button";
import {
  Dialog,
  DialogAction,
  DialogClose,
  DialogPopup,
  DialogPortal,
  DialogTitle,
  DialogTrigger,
  DialogViewport,
} from "./dialog";
import { OpenPopupRegistration, PopupActionsProvider } from "./open-popups";

it("dismisses registered popups once per opening with a kept-mounted portal", async () => {
  const close = vi.fn();
  const actions = { current: { close } };
  const view = (open: boolean) => (
    <StrictMode>
      <PopupActionsProvider value={actions}>
        <OpenPopupRegistration />
      </PopupActionsProvider>
      <Dialog open={open}>
        <DialogPortal keepMounted>
          <DialogViewport>
            <DialogPrimitive.Popup aria-label="Edit script" />
          </DialogViewport>
        </DialogPortal>
      </Dialog>
    </StrictMode>
  );
  await using screen = await render(view(false));
  expect(document.querySelector('[data-slot="dialog-viewport"]')).toHaveAttribute("hidden");
  expect(close).not.toHaveBeenCalled();
  await screen.rerender(view(true));
  expect(close).toHaveBeenCalledTimes(1);
  await screen.rerender(view(true));
  await screen.rerender(view(false));
  expect(close).toHaveBeenCalledTimes(1);
  await screen.rerender(view(true));
  expect(close).toHaveBeenCalledTimes(2);
});

describe("dialog initial focus", () => {
  it.each([
    { label: "generic", options: undefined, focused: "Cancel", confirmed: false },
    {
      label: "destructive opt-in",
      options: { variant: "destructive", initialFocus: "confirm" },
      focused: "Cancel",
      confirmed: false,
    },
    { label: "opt-in", options: { initialFocus: "confirm" }, focused: "Confirm", confirmed: true },
  ] as const)(
    "focuses $focused for a $label confirmation",
    async ({ options, focused, confirmed }) => {
      resetConfirmDialogForTests();
      await using _screen = await render(<ConfirmDialogHost />);
      let confirmation: Promise<boolean> | undefined;
      await act(() => {
        confirmation = requestConfirmDialog("Continue?", options);
      });

      await expect.element(page.getByRole("button", { name: focused, exact: true })).toHaveFocus();
      await userEvent.keyboard("{Enter}");
      await expect(confirmation).resolves.toBe(confirmed);
    },
  );

  it("defaults delegated deletion on while folder deletion still requires opting in", async () => {
    resetConfirmDialogForTests();
    await using screen = await render(<ConfirmDialogHost />);
    let selected = true;
    let removeFolder = false;
    let result: Promise<boolean> | undefined;
    await act(() => {
      result = requestConfirmDialog("Delete parent?", {
        variant: "destructive",
        choices: [
          {
            label: "Also delete delegated conversations",
            defaultChecked: true,
            items: [{ id: "child", title: "Review changes" }],
            onChange: (checked) => {
              selected = checked;
            },
          },
          {
            label: "Also permanently delete the generated folder",
            detail: "/scratch/generated",
            onChange: (checked) => {
              removeFolder = checked;
            },
          },
        ],
      });
    });
    const choice = screen.getByRole("checkbox", { name: "Also delete delegated conversations" });
    const folderChoice = screen.getByRole("checkbox", {
      name: "Also permanently delete the generated folder",
    });
    await expect.element(screen.getByText("/scratch/generated")).toBeVisible();
    await expect.element(folderChoice).not.toBeChecked();
    await expect.element(choice).toBeChecked();
    await choice.click();
    await expect.element(choice).not.toBeChecked();
    expect(selected).toBe(false);
    await choice.click();
    await expect.element(screen.getByText("Review changes")).toBeVisible();
    expect(selected).toBe(true);
    expect(removeFolder).toBe(false);
    await folderChoice.click();
    expect(removeFolder).toBe(true);
    await expect.element(choice).toBeChecked();
    await screen.getByRole("button", { name: "Cancel" }).click();
    await expect(result).resolves.toBe(false);
  });

  it("focuses the dialog action and keeps the caller's popup ref", async () => {
    const popup = createRef<HTMLDivElement>();
    await using _screen = await render(
      <Dialog>
        <DialogTrigger>Open retry</DialogTrigger>
        <DialogPopup ref={popup}>
          <DialogTitle>Import failed</DialogTitle>
          <DialogClose>Cancel</DialogClose>
          <DialogAction>Try again</DialogAction>
        </DialogPopup>
      </Dialog>,
    );
    await act(() => page.getByRole("button", { name: "Open retry" }).element().focus());
    await userEvent.keyboard("{Enter}");

    await expect.element(page.getByRole("button", { name: "Try again" })).toHaveFocus();
    expect(popup.current).toBe(page.getByRole("dialog").element());
  });

  it.each(["disabled action", "caller initialFocus"] as const)(
    "falls back to Cancel for a %s",
    async (reason) => {
      const cancel = createRef<HTMLButtonElement>();
      await using _screen = await render(
        <Dialog defaultOpen>
          <DialogPopup {...(reason === "caller initialFocus" ? { initialFocus: cancel } : {})}>
            <DialogTitle>Install update?</DialogTitle>
            <DialogClose ref={cancel} render={<Button variant="outline" />}>
              Cancel
            </DialogClose>
            <DialogAction disabled={reason === "disabled action"}>Install</DialogAction>
          </DialogPopup>
        </Dialog>,
      );

      await expect.element(page.getByRole("button", { name: "Cancel", exact: true })).toHaveFocus();
    },
  );

  it("focuses the popup instead of the action when opened by touch", async () => {
    await using _screen = await render(
      <Dialog>
        <DialogTrigger>Open installer</DialogTrigger>
        <DialogPopup>
          <DialogTitle>Install relay client</DialogTitle>
          <DialogClose>Cancel</DialogClose>
          <DialogAction>Install</DialogAction>
        </DialogPopup>
      </Dialog>,
    );

    const trigger = page.getByRole("button", { name: "Open installer" }).element();
    await act(() => {
      trigger.dispatchEvent(
        new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch" }),
      );
      trigger.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, pointerType: "touch" }));
      trigger.dispatchEvent(
        new PointerEvent("click", { bubbles: true, pointerType: "touch", detail: 1 }),
      );
    });

    await expect.element(page.getByRole("dialog")).toHaveFocus();
  });
});
