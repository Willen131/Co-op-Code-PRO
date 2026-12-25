import { mergeProps } from "@base-ui/react/merge-props";
import { useRender } from "@base-ui/react/use-render";
import { cva, type VariantProps } from "class-variance-authority";
import type * as React from "react";

import { cn } from "~/lib/utils";

const buttonVariants = cva(
  "[--control-icon-color:currentColor] [&_svg]:-mx-0.5 relative inline-flex shrink-0 cursor-pointer items-center justify-center gap-2 whitespace-nowrap rounded-full border font-medium text-base outline-none transition-[color,background-color,border-color,opacity,box-shadow,scale] duration-100 ease-snappy motion-reduce:transition-none [&:not([aria-haspopup]):not(:disabled):not([aria-disabled=true])]:will-change-[scale] [&:active:not([aria-haspopup])]:scale-[0.97] before:pointer-events-none before:absolute before:inset-0 before:rounded-full pointer-coarse:after:absolute pointer-coarse:after:size-full pointer-coarse:after:min-h-11 pointer-coarse:after:min-w-11 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background disabled:pointer-events-none disabled:opacity-64 aria-disabled:cursor-not-allowed aria-disabled:opacity-64 sm:text-sm [&_svg:not([class*='text-'])]:text-[var(--control-icon-color)] [&_svg:not([class*='size-'])]:size-4.5 sm:[&_svg:not([class*='size-'])]:size-4 [&_svg]:pointer-events-none [&_svg]:shrink-0",
  {
    defaultVariants: {
      size: "default",
      variant: "default",
    },
    variants: {
      size: {
        compact: "h-7 gap-1 px-2.5 text-xs [&_svg:not([class*='size-'])]:size-3.5",
        default: "h-9 px-3.5 sm:h-8",
        hero: "h-8 gap-1.75 px-3 text-[1.015rem] sm:h-[calc(1.75rem*1.16)] sm:px-3.5 sm:text-[1.015rem] [&_svg:not([class*='size-'])]:size-[calc(1rem*1.16)] sm:[&_svg:not([class*='size-'])]:size-[calc(1rem*1.16)]",
        icon: "size-9 sm:size-8",
        "icon-lg": "size-10 sm:size-9",
        "icon-micro": "size-5 p-0 [&_svg:not([class*='size-'])]:size-3",
        "icon-tiny": "size-4 p-0 [&_svg:not([class*='size-'])]:size-3",
        "icon-sm": "size-8 sm:size-7",
        "icon-sm-pill": "size-8 rounded-full before:rounded-full sm:size-7",
        "icon-xl":
          "size-11 sm:size-10 [&_svg:not([class*='size-'])]:size-5 sm:[&_svg:not([class*='size-'])]:size-4.5",
        "icon-xs":
          "size-7 sm:size-6 not-in-data-[slot=input-group]:[&_svg:not([class*='size-'])]:size-4 sm:not-in-data-[slot=input-group]:[&_svg:not([class*='size-'])]:size-3.5",
        lg: "h-10 px-4 sm:h-9",
        micro:
          "h-5 gap-1 px-2 text-[11px] sm:text-[11px] [&_svg:not([class*='size-'])]:size-3 sm:[&_svg:not([class*='size-'])]:size-3",
        multiline: "min-h-9 px-3.5 py-[calc(--spacing(1.5)-1px)] whitespace-normal sm:min-h-8",
        "touch-multiline":
          "min-h-11 px-3.5 py-[calc(--spacing(1.5)-1px)] whitespace-normal sm:min-h-8",
        sm: "h-8 gap-1.5 px-3 sm:h-7",
        "sm-pill": "h-8 gap-1.5 rounded-full px-3 sm:h-7",
        "sm-multiline":
          "min-h-8 gap-1.5 px-3 py-[calc(--spacing(1)-1px)] whitespace-normal sm:min-h-7",
        xl: "h-11 px-4.5 text-lg sm:h-10 sm:text-base [&_svg:not([class*='size-'])]:size-5 sm:[&_svg:not([class*='size-'])]:size-4.5",
        xs: "h-7 gap-1 px-2.5 text-sm sm:h-6 sm:text-xs [&_svg:not([class*='size-'])]:size-4 sm:[&_svg:not([class*='size-'])]:size-3.5",
      },
      variant: {
        default:
          "border-transparent bg-cta text-cta-fg [:hover,[data-pressed]]:opacity-92 [:active,[data-pressed]]:opacity-85",
        chip: "[--control-icon-color:var(--text-muted)] rounded-full border-hairline bg-canvas text-text-secondary before:rounded-full [:hover]:border-border-strong [:hover]:bg-subcard [:hover]:text-foreground aria-pressed:border-transparent aria-pressed:bg-chip-active aria-pressed:text-chip-active-fg aria-pressed:[--control-icon-color:var(--emerald-bright)] data-pressed:border-transparent data-pressed:bg-chip-active data-pressed:text-chip-active-fg",
        chipActive:
          "[--control-icon-color:var(--emerald-bright)] rounded-full border-transparent bg-chip-active text-chip-active-fg before:rounded-full [:hover,[data-pressed]]:opacity-92",
        cta: "rounded-full border-transparent bg-cta text-cta-fg before:rounded-full [:hover,[data-pressed]]:bg-cta-hover",
        "cta-accent":
          "[--control-icon-color:var(--cta-accent-fg)] rounded-full border-transparent bg-cta text-cta-accent-fg before:rounded-full [:hover,[data-pressed]]:bg-cta-hover",
        destructive:
          "border-destructive bg-destructive text-white [:hover,[data-pressed]]:bg-destructive/90",
        "destructive-outline":
          "border-destructive/30 bg-canvas text-destructive-foreground [:hover,[data-pressed]]:border-destructive/45 [:hover,[data-pressed]]:bg-destructive/8",
        ghost:
          "[--control-icon-color:var(--contrast-muted-foreground)] border-transparent text-foreground data-pressed:bg-track [:hover,[data-pressed]]:bg-track",
        "ghost-muted":
          "[--control-icon-color:currentColor] border-transparent text-muted-foreground data-pressed:bg-track [:hover,[data-pressed]]:bg-track [:hover,[data-pressed]]:text-foreground",
        "ghost-destructive":
          "[--control-icon-color:currentColor] border-transparent text-muted-foreground data-pressed:bg-track [:hover,[data-pressed]]:bg-track [:hover,[data-pressed]]:text-destructive",
        glass:
          "[--control-icon-color:var(--contrast-muted-foreground)] rounded-full border-border-strong bg-canvas text-foreground shadow-float-pill before:rounded-full [:hover,[data-pressed]]:bg-track",
        link: "border-transparent underline-offset-4 [:hover,[data-pressed]]:underline",
        "media-close":
          "[--control-icon-color:currentColor] border-transparent bg-black/65 text-white shadow-sm ring-1 ring-inset ring-white/20 [:hover,[data-pressed]]:bg-black/80 focus-visible:ring-white",
        "media-navigation":
          "[--control-icon-color:currentColor] absolute top-1/2 z-20 -translate-y-1/2 border-transparent text-white/90 [:hover,[data-pressed]]:bg-white/10 [:hover,[data-pressed]]:text-white focus-visible:ring-white focus-visible:ring-offset-transparent",
        outline:
          "[--control-icon-color:var(--contrast-muted-foreground)] border-border-strong bg-canvas text-foreground [:hover,[data-pressed]]:bg-track",
        overlay: "border-transparent bg-black/70 text-white/65 [:hover,[data-pressed]]:bg-black/90",
        secondary:
          "border-transparent bg-track text-foreground [:active,[data-pressed]]:bg-track-hover [:hover,[data-pressed]]:bg-track-hover",
        "warning-outline":
          "border-warning/32 bg-warning-surface text-warning-foreground [:hover,[data-pressed]]:border-warning/40 [:hover,[data-pressed]]:bg-warning/16 dark:[:hover,[data-pressed]]:bg-warning/24",
      },
    },
  },
);

type ButtonVariant = NonNullable<VariantProps<typeof buttonVariants>["variant"]>;
type ButtonSize = NonNullable<VariantProps<typeof buttonVariants>["size"]>;

interface ButtonProps extends useRender.ComponentProps<"button"> {
  variant?: ButtonVariant;
  size?: ButtonSize;
}

function Button({ className, variant, size, render, ...props }: ButtonProps) {
  const typeValue: React.ButtonHTMLAttributes<HTMLButtonElement>["type"] = render
    ? undefined
    : "button";

  const defaultProps = {
    className: cn(buttonVariants({ className, size, variant })),
    "data-slot": "button",
    type: typeValue,
  };

  return useRender({
    defaultTagName: "button",
    props: mergeProps<"button">(defaultProps, props),
    render,
  });
}

export { Button, buttonVariants, type ButtonSize, type ButtonVariant };

const inlineButtonVariants = cva(
  "inline-flex shrink-0 cursor-pointer items-center gap-0.5 font-medium underline-offset-2 [text-align:var(--inline-button-text-align,center)] [white-space:var(--inline-button-white-space,nowrap)] hover:underline focus-visible:outline-2 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-64",
  {
    defaultVariants: { tone: "default" },
    variants: {
      touchTarget: {
        padded: "pointer-coarse:min-h-11 pointer-coarse:px-1.5",
      },
      tone: {
        default: "text-foreground",
        muted: "text-muted-foreground hover:text-foreground",
        destructive: "text-destructive/80 hover:text-destructive",
        picker:
          "gap-1 text-foreground decoration-from-font underline-offset-4 data-popup-open:underline",
      },
    },
  },
);

export function InlineButton({
  className,
  tone,
  touchTarget,
  render,
  ...props
}: useRender.ComponentProps<"button"> & VariantProps<typeof inlineButtonVariants>) {
  const defaultProps = {
    className: cn(inlineButtonVariants({ tone, touchTarget }), className),
    "data-slot": "inline-button",
    type: render ? undefined : ("button" as const),
  };
  return useRender({
    defaultTagName: "button",
    props: mergeProps<"button">(defaultProps, props),
    render,
  });
}
