import type { ReactNode } from "react";

export interface ActivityRowTriggerProps {
  readonly label: ReactNode;
  readonly accessibleLabel?: string | undefined;
  readonly tooltip?: string | undefined;
  readonly expanded?: boolean | undefined;
  readonly canExpand?: boolean | undefined;
  readonly running?: boolean | undefined;
  readonly failed?: boolean | undefined;
  readonly warning?: boolean | undefined;
  readonly badges?: ReactNode | undefined;
  readonly actions?: ReactNode | undefined;
  readonly onToggle?: (() => void) | undefined;
  readonly children?: ReactNode | undefined;
  readonly workEntryId?: string | undefined;
  readonly v2ItemType?: string | undefined;
  readonly v2ItemVisibility?: string | undefined;
}

export interface ActivityNestedCardProps {
  readonly headerLeft?: ReactNode | undefined;
  readonly headerRight?: ReactNode | undefined;
  readonly failed?: boolean | undefined;
  readonly children: ReactNode;
  readonly footer?: ReactNode | undefined;
  readonly className?: string | undefined;
}

export interface ActivityInnerWellProps {
  readonly children: ReactNode;
  readonly flush?: boolean | undefined;
  readonly className?: string | undefined;
}
