import type { ContextMenuItem, ContextMenuSource } from "@coop-code/contracts";
import { msg } from "gt-react";

import { syncNativeSurfaceOcclusionNow } from "./browser/BrowserSurfaceSlot";
import {
  clampMenuPosition,
  positionSubmenu,
  resolveRootMenuPosition,
  SUBMENU_OFFSET_X,
} from "./contextMenuFallback.position";
import { sanitizeContextMenuItems } from "./contextMenuFallback.sanitize";
import {
  applyMenuItemState,
  createCheckIcon,
  createCheckSpacer,
  createSubmenuChevronIcon,
  MENU_DETAIL_CSS,
  MENU_HEADER_CSS,
  MENU_ITEM_CSS,
  MENU_LABEL_CSS,
  MENU_LIST_CSS,
  MENU_SEPARATOR_CSS,
  MENU_SURFACE_CLASS,
  MENU_SURFACE_CSS,
} from "./contextMenuFallback.styles";
import { m } from "./i18n/messages";
import { trackSafePolygon, type SafePolygonSide } from "./lib/safePolygon";
import { useThreadPopoutStore } from "./threadPopoutStore";

const SUBMENU_HOVER_INTENT_MS = 120;

interface SubmenuSafePolygon {
  readonly trigger: HTMLButtonElement;
  pendingAction: (() => void) | null;
  stop: () => void;
}

function getFocusedPopout() {
  return useThreadPopoutStore.getState().popouts.find((popout) => {
    try {
      return popout.window.document.hasFocus();
    } catch {
      return false;
    }
  });
}

function resolveSubmenuSide(trigger: HTMLElement, submenu: HTMLElement): SafePolygonSide {
  const triggerRect = trigger.getBoundingClientRect();
  const submenuRect = submenu.getBoundingClientRect();
  return submenuRect.left + submenuRect.width / 2 < triggerRect.left + triggerRect.width / 2
    ? "left"
    : "right";
}

function showTopLayerPopover(menu: HTMLDivElement): void {
  if (typeof menu.showPopover !== "function") return;
  menu.setAttribute("popover", "manual");
  try {
    menu.showPopover();
  } catch {
    // Ignore when the host environment or disconnected element rejects showPopover.
  }
}

function hideTopLayerPopover(menu: HTMLDivElement): void {
  if (typeof menu.hidePopover !== "function") return;
  try {
    if (menu.matches?.(":popover-open")) {
      menu.hidePopover();
    }
  } catch {
    // Ignore when already hidden or detached.
  }
}

function isNodeWithinMenuStack(
  target: EventTarget | null,
  menuStack: readonly HTMLDivElement[],
): boolean {
  // Cross-window popouts own nodes from another realm, so check nodeType rather than instanceof Node.
  if (
    typeof Node !== "undefined" &&
    target !== null &&
    typeof target === "object" &&
    "nodeType" in target
  ) {
    return menuStack.some((menu) => menu.contains(target as Node));
  }
  if (!target || typeof target !== "object") {
    return false;
  }

  let current: unknown = target;
  while (current && typeof current === "object") {
    if (menuStack.includes(current as HTMLDivElement)) {
      return true;
    }
    current = (current as { parent?: unknown }).parent;
  }
  return false;
}

function findFirstEnabledButton(menu: HTMLDivElement | undefined): HTMLButtonElement | null {
  if (!menu) return null;
  return (
    [...menu.querySelectorAll<HTMLButtonElement>("button")].find((button) => !button.disabled) ??
    null
  );
}

let activeContextMenuDismiss: ((restoreFocus?: boolean) => void) | null = null;

export function isContextMenuOpen(): boolean {
  return activeContextMenuDismiss !== null;
}

export function dismissContextMenu(restoreFocus = true): void {
  activeContextMenuDismiss?.(restoreFocus);
  activeContextMenuDismiss = null;
}

export function showContextMenuFallback<T extends string>(
  items: readonly ContextMenuItem<T>[],
  position?: { x: number; y: number },
  source?: ContextMenuSource,
): Promise<T | null> {
  dismissContextMenu();
  const sanitizedItems = sanitizeContextMenuItems(items);
  if (sanitizedItems.length === 0) {
    return Promise.resolve(null);
  }

  return new Promise<T | null>((resolve) => {
    const popout = getFocusedPopout();
    const view = popout?.window ?? window;
    const ownerDocument = popout?.window.document ?? document;
    let focusedElement = ownerDocument.activeElement;
    while (focusedElement?.shadowRoot?.activeElement) {
      focusedElement = focusedElement.shadowRoot.activeElement;
    }
    const previouslyFocusedElement =
      focusedElement !== null && typeof (focusedElement as HTMLElement).focus === "function"
        ? (focusedElement as HTMLElement)
        : null;
    const menuStack: HTMLDivElement[] = [];
    const submenuTriggerStack: Array<HTMLButtonElement | undefined> = [];
    const safePolygonByLevel: Array<SubmenuSafePolygon | undefined> = [];
    let isDisposed = false;
    let canDismissFromPointer = false;
    let submenuIntentTimer: ReturnType<typeof setTimeout> | null = null;

    const stopSafePolygonFromLevel = (minLevel: number) => {
      for (let index = minLevel; index < safePolygonByLevel.length; index += 1) {
        const guard = safePolygonByLevel[index];
        if (!guard) continue;
        safePolygonByLevel[index] = undefined;
        guard.stop();
      }
      safePolygonByLevel.length = Math.min(safePolygonByLevel.length, minLevel);
    };

    const cancelSubmenuIntent = () => {
      if (submenuIntentTimer !== null) {
        clearTimeout(submenuIntentTimer);
        submenuIntentTimer = null;
      }
    };

    const scheduleSubmenuIntent = (action: () => void) => {
      cancelSubmenuIntent();
      submenuIntentTimer = setTimeout(() => {
        submenuIntentTimer = null;
        if (!isDisposed) action();
      }, SUBMENU_HOVER_INTENT_MS);
    };

    const dismiss = (restoreFocus = true) => cleanup(null, restoreFocus);

    const cleanup = (result: T | null, restoreFocus = true) => {
      if (isDisposed) return;
      isDisposed = true;
      cancelSubmenuIntent();
      stopSafePolygonFromLevel(0);
      if (activeContextMenuDismiss === dismiss) {
        activeContextMenuDismiss = null;
      }
      ownerDocument.removeEventListener("keydown", onKeyDown, true);
      ownerDocument.removeEventListener("pointerdown", onPointerDown, true);
      ownerDocument.removeEventListener("contextmenu", onContextMenu, true);
      ownerDocument.removeEventListener("focusin", onFocusIn);
      view.removeEventListener("blur", onWindowBlur);
      view.removeEventListener("coop-surface-focus", onWindowBlur);
      const shouldRestoreFocus =
        restoreFocus && isNodeWithinMenuStack(ownerDocument.activeElement, menuStack);
      for (const menu of menuStack) {
        hideTopLayerPopover(menu);
        menu.remove();
      }
      if (ownerDocument === document) syncNativeSurfaceOcclusionNow();
      if (shouldRestoreFocus && previouslyFocusedElement?.isConnected) {
        previouslyFocusedElement.focus({ preventScroll: true });
      }
      resolve(result);
    };

    const closeMenusFromLevel = (level: number) => {
      cancelSubmenuIntent();
      stopSafePolygonFromLevel(Math.max(0, level - 1));
      let removedAny = false;
      while (menuStack.length > level) {
        submenuTriggerStack.pop()?.setAttribute("aria-expanded", "false");
        const removed = menuStack.pop();
        if (removed) {
          hideTopLayerPopover(removed);
          removed.remove();
          removedAny = true;
        }
      }
      if (removedAny && ownerDocument === document) syncNativeSurfaceOcclusionNow();
    };

    const closeTopLevelOrDismiss = (level: number) => {
      const parent = submenuTriggerStack[level];
      if (parent) {
        parent.focus({ preventScroll: true });
        closeMenusFromLevel(level);
      } else {
        cleanup(null);
      }
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.defaultPrevented ||
        event.isComposing ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey
      ) {
        return;
      }
      const level = menuStack.findIndex((menu) =>
        isNodeWithinMenuStack(ownerDocument.activeElement, [menu]),
      );
      if (level < 0) {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation?.();
          event.stopImmediatePropagation?.();
          closeTopLevelOrDismiss(menuStack.length - 1);
        }
        return;
      }
      const menu = menuStack[level]!;
      const buttons = [...menu.querySelectorAll<HTMLButtonElement>("button")].filter(
        (button) => !button.disabled,
      );
      const index = buttons.indexOf(ownerDocument.activeElement as HTMLButtonElement);
      let target: HTMLButtonElement | undefined;
      switch (event.key) {
        case "ArrowDown":
          if (buttons.length > 0) target = buttons[(index + 1) % buttons.length];
          break;
        case "ArrowUp":
          if (buttons.length > 0) {
            target =
              buttons[
                (index < 0 ? buttons.length - 1 : index - 1 + buttons.length) % buttons.length
              ];
          }
          break;
        case "Home":
          target = buttons[0];
          break;
        case "End":
          target = buttons.at(-1);
          break;
        case "ArrowRight":
          if (buttons[index]?.getAttribute?.("aria-haspopup") !== "menu") return;
          cancelSubmenuIntent();
          stopSafePolygonFromLevel(0);
          buttons[index]?.click();
          break;
        case " ":
        case "Enter":
          // Keyboard activation must not depend on the opening pointer gesture's frame.
          cancelSubmenuIntent();
          stopSafePolygonFromLevel(0);
          canDismissFromPointer = true;
          buttons[index]?.click();
          break;
        case "ArrowLeft":
          if (level === 0) return;
        // Fall through to cancel this submenu only.
        case "Escape":
          closeTopLevelOrDismiss(level);
          break;
        case "Tab":
          // Tab closes the menu and continues from the element that opened it.
          cleanup(null);
          return;
        default:
          return;
      }
      stopSafePolygonFromLevel(0);
      event.preventDefault();
      event.stopPropagation?.();
      event.stopImmediatePropagation?.();
      if (target && target !== submenuTriggerStack[level + 1]) closeMenusFromLevel(level + 1);
      target?.focus({ preventScroll: true });
      target?.scrollIntoView?.({ block: "nearest" });
    };

    const onFocusIn = (event: FocusEvent) => {
      const target = event.target;
      // Keep modal dialog focus guards from pulling focus out of an active context menu.
      if (
        target !== null &&
        typeof target === "object" &&
        "hasAttribute" in target &&
        typeof (target as Element).hasAttribute === "function" &&
        (target as Element).hasAttribute("data-base-ui-focus-guard")
      ) {
        menuStack.at(-1)?.focus({ preventScroll: true });
        return;
      }
      if (!isNodeWithinMenuStack(target, menuStack)) cleanup(null, false);
    };

    const onWindowBlur = () => cleanup(null, false);

    const onPointerDown = (event: PointerEvent) => {
      if (!canDismissFromPointer || isNodeWithinMenuStack(event.target, menuStack)) {
        return;
      }
      cleanup(null);
    };

    const onContextMenu = (event: MouseEvent) => {
      if (isNodeWithinMenuStack(event.target, menuStack)) {
        event.preventDefault();
        return;
      }
      if (!canDismissFromPointer) {
        return;
      }
      event.preventDefault();
      cleanup(null);
    };

    const openMenu = (
      entries: readonly ContextMenuItem<T>[],
      preferredLeft: number,
      preferredTop: number,
      level: number,
      parentTrigger?: HTMLButtonElement,
    ) => {
      closeMenusFromLevel(level);

      const menu = ownerDocument.createElement("div");
      menu.className = MENU_SURFACE_CLASS;
      menu.style.cssText = MENU_SURFACE_CSS;
      menu.style.left = `${preferredLeft}px`;
      menu.style.top = `${preferredTop}px`;
      menu.dataset.level = String(level);
      menu.dataset.contextMenu = "true";
      menu.setAttribute("role", "menu");
      menu.setAttribute("aria-label", parentTrigger?.textContent ?? m(msg("Context menu")));
      menu.tabIndex = -1;

      const inner = ownerDocument.createElement("div");
      inner.style.cssText = MENU_LIST_CSS;

      const hasCheckedColumn = entries.some(
        (entry) => entry.header !== true && typeof entry.checked === "boolean",
      );
      let lastChildWasSeparator = false;

      for (const item of entries) {
        if (item.separatorBefore === true && inner.children.length > 0 && !lastChildWasSeparator) {
          const separator = ownerDocument.createElement("div");
          separator.style.cssText = MENU_SEPARATOR_CSS;
          separator.dataset.contextMenuSeparator = "true";
          separator.setAttribute("role", "separator");
          inner.appendChild(separator);
          lastChildWasSeparator = true;
        }

        if (item.header === true) {
          const header = ownerDocument.createElement("div");
          header.style.cssText = MENU_HEADER_CSS;
          header.textContent = item.label;
          inner.appendChild(header);
          lastChildWasSeparator = false;
          continue;
        }

        const hasChildren = Array.isArray(item.children) && item.children.length > 0;
        const isLeafDestructive =
          !hasChildren && (item.destructive === true || item.id === ("delete" as T));
        const isDisabled = item.disabled === true;

        const button = ownerDocument.createElement("button");
        button.type = "button";
        button.disabled = isDisabled;
        button.tabIndex = -1;
        button.setAttribute(
          "role",
          typeof item.checked === "boolean" ? "menuitemradio" : "menuitem",
        );
        button.setAttribute("aria-disabled", String(isDisabled));
        button.style.cssText = MENU_ITEM_CSS;
        applyMenuItemState(button, {
          destructive: isLeafDestructive,
          disabled: isDisabled,
          highlighted: false,
        });

        if (typeof item.checked === "boolean") {
          button.setAttribute("aria-checked", item.checked ? "true" : "false");
          button.appendChild(
            (item.checked ? createCheckIcon(ownerDocument) : null) ??
              createCheckSpacer(ownerDocument),
          );
        } else if (hasCheckedColumn) {
          button.appendChild(createCheckSpacer(ownerDocument));
        }

        const label = ownerDocument.createElement("span");
        label.style.cssText = MENU_LABEL_CSS;
        label.textContent = item.label;
        button.appendChild(label);

        if (item.detail) {
          // The comma gives screen readers a pause between label and detail.
          button.setAttribute("aria-label", `${item.label}, ${item.detail}`);
          const detail = ownerDocument.createElement("span");
          detail.style.cssText = MENU_DETAIL_CSS;
          detail.textContent = item.detail;
          button.appendChild(detail);
        }

        if (hasChildren) {
          button.setAttribute("aria-haspopup", "menu");
          button.setAttribute("aria-expanded", "false");
          const chevron = createSubmenuChevronIcon(ownerDocument);
          if (chevron) {
            button.appendChild(chevron);
          }
        }

        if (!isDisabled) {
          let isHovered = false;
          let isFocused = false;
          const updateHighlight = () => {
            applyMenuItemState(button, {
              destructive: isLeafDestructive,
              disabled: false,
              highlighted: isHovered || isFocused,
            });
          };
          const openSubmenu = (focusFirstItem = false) => {
            if (submenuTriggerStack[level + 1] !== button || !menuStack[level + 1]) {
              const rect = button.getBoundingClientRect();
              openMenu(item.children!, rect.right + SUBMENU_OFFSET_X, rect.top, level + 1, button);
              button.setAttribute("aria-expanded", "true");
            }
            if (focusFirstItem) {
              findFirstEnabledButton(menuStack[level + 1])?.focus({ preventScroll: true });
            }
          };
          const activateHover = () => {
            button.focus({ preventScroll: true });
            isHovered = true;
            updateHighlight();
            if (hasChildren) {
              if (submenuTriggerStack[level + 1] === button) {
                cancelSubmenuIntent();
              } else {
                scheduleSubmenuIntent(() => openSubmenu(false));
              }
            } else if (menuStack.length > level + 1) {
              scheduleSubmenuIntent(() => closeMenusFromLevel(level + 1));
            } else {
              cancelSubmenuIntent();
            }
          };
          button.addEventListener("mouseenter", () => {
            const guard = safePolygonByLevel[level];
            if (guard) {
              if (guard.trigger === button) {
                stopSafePolygonFromLevel(level);
                cancelSubmenuIntent();
                button.focus({ preventScroll: true });
                isHovered = true;
                updateHighlight();
              } else {
                guard.pendingAction = activateHover;
              }
              return;
            }
            activateHover();
          });
          button.addEventListener("mouseleave", (event) => {
            isHovered = false;
            updateHighlight();
            const activeGuard = safePolygonByLevel[level];
            if (activeGuard) {
              if (activeGuard.pendingAction === activateHover) {
                activeGuard.pendingAction = isNodeWithinMenuStack(event.relatedTarget, [menu])
                  ? () => closeMenusFromLevel(level + 1)
                  : null;
              }
              return;
            }
            if (
              hasChildren &&
              submenuTriggerStack[level + 1] === button &&
              Number.isFinite(event.clientX) &&
              Number.isFinite(event.clientY)
            ) {
              const submenu = menuStack[level + 1];
              if (!submenu || isNodeWithinMenuStack(event.relatedTarget, [submenu])) {
                return;
              }
              const guard: SubmenuSafePolygon = {
                trigger: button,
                pendingAction: isNodeWithinMenuStack(event.relatedTarget, [menu])
                  ? () => closeMenusFromLevel(level + 1)
                  : null,
                stop: () => {},
              };
              safePolygonByLevel[level] = guard;
              const tracker = trackSafePolygon({
                reference: button,
                floating: submenu,
                side: resolveSubmenuSide(button, submenu),
                origin: { x: event.clientX, y: event.clientY },
                leaveEvent: {
                  type: event.type,
                  clientX: event.clientX,
                  clientY: event.clientY,
                  target: event.target,
                  relatedTarget: event.relatedTarget,
                },
                hasOpenChild: () => menuStack.length > level + 2,
                onLand() {
                  if (safePolygonByLevel[level] === guard) {
                    safePolygonByLevel[level] = undefined;
                  }
                },
                onClose() {
                  if (safePolygonByLevel[level] !== guard) return;
                  safePolygonByLevel[level] = undefined;
                  const nextAction = guard.pendingAction;
                  if (nextAction) nextAction();
                  else closeMenusFromLevel(level + 1);
                },
              });
              if (tracker.active) {
                guard.stop = tracker.stop;
              } else if (safePolygonByLevel[level] === guard) {
                safePolygonByLevel[level] = undefined;
              }
            }
          });
          button.addEventListener("focus", () => {
            isFocused = true;
            updateHighlight();
          });
          button.addEventListener("blur", () => {
            isFocused = false;
            updateHighlight();
          });

          if (hasChildren) {
            button.addEventListener("click", (event) => {
              event.preventDefault();
              cancelSubmenuIntent();
              stopSafePolygonFromLevel(level);
              openSubmenu(true);
            });
          } else {
            button.addEventListener("click", () => {
              stopSafePolygonFromLevel(level);
              if (canDismissFromPointer) cleanup(item.id);
            });
          }
        }

        inner.appendChild(button);
        lastChildWasSeparator = false;
      }

      menu.appendChild(inner);

      menu.addEventListener("mouseenter", () => {
        if (level > 0) {
          stopSafePolygonFromLevel(level - 1);
          cancelSubmenuIntent();
          if (!isNodeWithinMenuStack(ownerDocument.activeElement, [menu])) {
            menu.focus({ preventScroll: true });
          }
        }
      });
      // Like a native menu, take thumb Back/Forward presses instead of letting Chromium
      // run the app router's history underneath.
      const swallowThumbButton = (event: MouseEvent) => {
        if (event.button === 3 || event.button === 4) event.preventDefault();
      };
      menu.addEventListener("mousedown", swallowThumbButton);
      menu.addEventListener("mouseup", swallowThumbButton);

      ownerDocument.body.appendChild(menu);
      showTopLayerPopover(menu);
      menuStack[level] = menu;
      submenuTriggerStack[level] = parentTrigger;

      if (!parentTrigger) {
        clampMenuPosition(menu, preferredLeft, preferredTop, view, ownerDocument);
      } else {
        positionSubmenu(menu, parentTrigger, preferredLeft, preferredTop, view, ownerDocument);
      }
      if (ownerDocument === document) syncNativeSurfaceOcclusionNow();

      requestAnimationFrame(() => {
        if (isDisposed || !menu.isConnected) return;
        if (!parentTrigger) {
          clampMenuPosition(menu, preferredLeft, preferredTop, view, ownerDocument);
        } else {
          positionSubmenu(menu, parentTrigger, preferredLeft, preferredTop, view, ownerDocument);
        }
        if (ownerDocument === document) syncNativeSurfaceOcclusionNow();
      });
    };

    ownerDocument.addEventListener("keydown", onKeyDown, true);
    ownerDocument.addEventListener("pointerdown", onPointerDown, true);
    ownerDocument.addEventListener("contextmenu", onContextMenu, true);

    const anchor = resolveRootMenuPosition(position, previouslyFocusedElement);
    openMenu(sanitizedItems, anchor.left, anchor.top, 0);
    activeContextMenuDismiss = dismiss;

    // A keyboard-opened menu starts on its first action; pointer menus focus the menu container.
    const shouldFocusFirstAction =
      source === "keyboard" ||
      (source === undefined &&
        typeof previouslyFocusedElement?.matches === "function" &&
        previouslyFocusedElement.matches(":focus-visible") &&
        !previouslyFocusedElement.matches('input, textarea, select, [contenteditable="true"]'));
    const firstAction = shouldFocusFirstAction ? findFirstEnabledButton(menuStack[0]) : null;
    (firstAction ?? menuStack[0])?.focus({ preventScroll: true });

    ownerDocument.addEventListener("focusin", onFocusIn);
    view.addEventListener("blur", onWindowBlur);
    view.addEventListener("coop-surface-focus", onWindowBlur);

    requestAnimationFrame(() => {
      canDismissFromPointer = true;
    });
  });
}
