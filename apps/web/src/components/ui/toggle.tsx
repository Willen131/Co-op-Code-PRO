import { Toggle as TogglePrimitive } from "@base-ui/react/toggle";
import { cva, type VariantProps } from "class-variance-authority";

import { cn } from "~/lib/utils";

const toggleVariants = cva(
  "[&_svg]:-mx-0.5 relative inline-flex shrink-0 cursor-pointer select-none items-center justify-center gap-2 whitespace-nowrap rounded-full border font-medium text-base text-foreground outline-none transition-[color,background-color,border-color,box-shadow,scale] duration-150 ease-snappy active:not-disabled:scale-97 motion-reduce:transition-none before:pointer-events-none before:absolute before:inset-0 before:rounded-full pointer-coarse:after:absolute pointer-coarse:after:size-full pointer-coarse:after:min-h-11 pointer-coarse:after:min-w-11 hover:bg-track focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background disabled:pointer-events-none disabled:opacity-64 aria-disabled:opacity-64 data-pressed:bg-track-hover data-pressed:text-foreground sm:text-sm [&_svg:not([class*='opacity-'])]:opacity-80 [&_svg:not([class*='size-'])]:size-4.5 sm:[&_svg:not([class*='size-'])]:size-4 [&_svg]:pointer-events-none [&_svg]:shrink-0",
  {
    defaultVariants: {
      size: "default",
      variant: "default",
    },
    variants: {
      size: {
        compact:
          "h-7 min-w-7 rounded-full px-2 text-xs before:rounded-full [&_svg:not([class*='size-'])]:size-3.5",
        default: "h-9 min-w-9 px-2.5 sm:h-8 sm:min-w-8",
        lg: "h-10 min-w-10 px-3 sm:h-9 sm:min-w-9",
        segmented: "h-6 min-w-0 rounded-full px-2.5 text-xs before:rounded-full",
        sm: "h-8 min-w-8 px-2 sm:h-7 sm:min-w-7",
        xs: "h-7 min-w-7 rounded-full px-1.5 sm:h-6 sm:min-w-6",
      },
      variant: {
        default: "border-transparent",
        chip: "rounded-full border-hairline bg-canvas px-3.5 text-text-secondary before:rounded-full hover:border-border-strong hover:bg-subcard hover:text-foreground data-pressed:border-transparent data-pressed:bg-chip-active data-pressed:text-chip-active-fg data-pressed:hover:bg-chip-active [&_[data-chip-dot]]:size-1.5 [&_[data-chip-dot]]:rounded-full [&_[data-chip-dot]]:bg-text-faint data-pressed:[&_[data-chip-dot]]:bg-emerald-bright",
        pill: "border-transparent rounded-full px-3 font-normal text-muted-foreground hover:bg-track data-pressed:bg-float-pill data-pressed:text-foreground data-pressed:shadow-float-pill",
        ghost:
          "border-transparent text-foreground shadow-none [:disabled,:active,[data-pressed]]:shadow-none before:shadow-none hover:bg-track data-pressed:bg-track data-pressed:text-foreground disabled:opacity-100 disabled:text-muted-foreground disabled:[&_svg]:opacity-100",
        outline:
          "border-border-strong bg-canvas text-foreground shadow-none hover:bg-track data-pressed:bg-track-hover",
        segmented:
          "rounded-full border-transparent text-text-muted shadow-none transition-[color,background-color,box-shadow,scale] before:hidden hover:bg-transparent hover:text-foreground data-pressed:bg-float-pill data-pressed:text-foreground data-pressed:shadow-float-pill",
      },
    },
  },
);

function Toggle({
  className,
  variant,
  size,
  ...props
}: TogglePrimitive.Props & VariantProps<typeof toggleVariants>) {
  return (
    <TogglePrimitive
      className={cn(toggleVariants({ className, size, variant }))}
      data-slot="toggle"
      {...props}
    />
  );
}

export { Toggle, toggleVariants };
