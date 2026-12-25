import { createContext, use, useEffect, useRef, type ComponentProps, type RefObject } from "react";

type PopupActionsRef = RefObject<{ close: () => void } | null>;

// One entry per mounted popup; a submenu's popup shares its root menu's actions.
const openPopups = new Set<{ actionsRef: PopupActionsRef }>();
const PopupActionsContext = createContext<PopupActionsRef | null>(null);

/**
 * Popups sit above dialogs so they can open inside one. A dialog opened from the keyboard gets no
 * outside press to dismiss popups opened before it, so it closes them here.
 */
function closeOpenPopups(): void {
  for (const { actionsRef } of Array.from(openPopups)) actionsRef.current?.close();
}

function DialogViewport({ open, ...props }: ComponentProps<"div"> & { open: boolean }) {
  const wasOpen = useRef(false);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- dismiss registered popups once per opening, including when the portal stays mounted
  useEffect(() => {
    if (open && !wasOpen.current) closeOpenPopups();
    wasOpen.current = open;
  }, [open]);
  return <div {...props} />;
}

export function renderDialogViewport(props: ComponentProps<"div">, state: { open: boolean }) {
  return <DialogViewport {...props} open={state.open} />;
}

/** Gives a popup root the actions ref its popup registers with while open. */
export function usePopupActionsRef<Actions extends { close: () => void }>(
  actionsRef: RefObject<Actions | null> | undefined,
): RefObject<Actions | null> {
  const localActionsRef = useRef<Actions | null>(null);
  return actionsRef ?? localActionsRef;
}

export const PopupActionsProvider = PopupActionsContext;

/** Rendered inside a popup's portal, so it is mounted exactly while the popup is open. */
export function OpenPopupRegistration(): null {
  const actionsRef = use(PopupActionsContext);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- tracks this popup in the module-level set while it is mounted
  useEffect(() => {
    if (!actionsRef) return;
    const entry = { actionsRef };
    openPopups.add(entry);
    return () => {
      openPopups.delete(entry);
    };
  }, [actionsRef]);
  return null;
}
