import { CircleHelpIcon } from "lucide-react";
import { Button } from "../ui/button";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";

export function SettingsHelp({ label, description }: { label: string; description: string }) {
  return (
    <Popover>
      <PopoverTrigger
        openOnHover
        render={<Button type="button" size="icon-xs" variant="ghost-muted" aria-label={label} />}
      >
        <CircleHelpIcon aria-hidden />
      </PopoverTrigger>
      <PopoverPopup
        aria-label={label}
        side="top"
        tooltipStyle
        className="max-w-64 whitespace-normal"
      >
        {description}
      </PopoverPopup>
    </Popover>
  );
}
