import type { ContextMenuItem } from "@coop-code/contracts";

function hasActionableItem<T extends string>(items: readonly ContextMenuItem<T>[]): boolean {
  return items.some((item) => item.header !== true);
}

export function sanitizeContextMenuItems<T extends string>(
  items: readonly ContextMenuItem<T>[],
): readonly ContextMenuItem<T>[] {
  const sanitized: ContextMenuItem<T>[] = [];
  let pendingSeparator = false;

  for (const item of items) {
    let nextItem: ContextMenuItem<T> = item;

    if (item.children !== undefined) {
      const sanitizedChildren = sanitizeContextMenuItems(item.children);
      if (!hasActionableItem(sanitizedChildren)) {
        if (item.separatorBefore === true && sanitized.length > 0) {
          pendingSeparator = true;
        }
        continue;
      }
      nextItem = { ...item, children: sanitizedChildren };
    }

    const needsSeparator =
      sanitized.length > 0 && (pendingSeparator || nextItem.separatorBefore === true);
    pendingSeparator = false;

    if (needsSeparator) {
      sanitized.push(
        nextItem.separatorBefore === true ? nextItem : { ...nextItem, separatorBefore: true },
      );
    } else if (nextItem.separatorBefore === true) {
      const { separatorBefore: _omitted, ...withoutSeparator } = nextItem;
      sanitized.push(withoutSeparator);
    } else {
      sanitized.push(nextItem);
    }
  }

  return sanitized;
}
