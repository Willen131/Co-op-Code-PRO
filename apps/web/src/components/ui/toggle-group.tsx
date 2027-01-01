import type { Toggle as TogglePrimitive } from "@base-ui/react/toggle";
import { ToggleGroup as ToggleGroupPrimitive } from "@base-ui/react/toggle-group";
import type { VariantProps } from "class-variance-authority";
import * as React from "react";

import { observeResize } from "~/lib/observeResize";
import { cn } from "~/lib/utils";
import { Toggle as ToggleComponent, type toggleVariants } from "~/components/ui/toggle";

function placeIndicator(indicator: HTMLElement, group: HTMLElement, first: boolean) {
  const pressed = group.querySelector<HTMLElement>(":scope > [data-slot=toggle][data-pressed]");
  if (!pressed || pressed.offsetWidth === 0) {
    delete group.dataset.indicatorReady;
    return true;
  }
  if (first) indicator.style.transition = "none";
  indicator.style.width = `${pressed.offsetWidth}px`;
  indicator.style.height = `${pressed.offsetHeight}px`;
  indicator.style.transform = `translate(${pressed.offsetLeft}px, ${pressed.offsetTop}px)`;
  group.dataset.indicatorReady = "";
  if (first) {
    void indicator.offsetWidth;
    indicator.style.transition = "";
  }
  return false;
}

function observeSegmentedIndicator(indicator: HTMLElement, group: HTMLElement): () => void {
  let first = placeIndicator(indicator, group, true);
  const update = () => {
    first = placeIndicator(indicator, group, first);
  };
  const mutations = new MutationObserver(update);
  mutations.observe(group, { attributeFilter: ["data-pressed"], childList: true, subtree: true });
  const stopResize = observeResize(group, update);
  return () => {
    mutations.disconnect();
    stopResize();
    delete group.dataset.indicatorReady;
  };
}

/** Slides one pill under the pressed segment by writing styles directly, so selection changes skip React. */
function SegmentedIndicator() {
  const ref = React.useRef<HTMLSpanElement>(null);
  React.useLayoutEffect(() => {
    const indicator = ref.current;
    const group = indicator?.parentElement;
    if (!indicator || !group) return;
    return observeSegmentedIndicator(indicator, group);
  }, []);
  return (
    <span
      aria-hidden
      className="pointer-events-none absolute top-0 left-0 hidden rounded-full bg-float-pill shadow-float-pill transition-[transform,width,height] duration-220 ease-snappy will-change-transform in-data-indicator-ready:block motion-reduce:transition-none"
      data-slot="toggle-group-indicator"
      ref={ref}
    />
  );
}

const ToggleGroupContext = React.createContext<VariantProps<typeof toggleVariants>>({
  size: "default",
  variant: "default",
});

function ToggleGroup({
  className,
  variant = "segmented",
  size: sizeProp,
  orientation = "horizontal",
  children,
  ...props
}: ToggleGroupPrimitive.Props & VariantProps<typeof toggleVariants>) {
  const size =
    sizeProp === undefined ? (variant === "segmented" ? "segmented" : "default") : sizeProp;
  const value = { size, variant };
  return (
    <ToggleGroupPrimitive
      className={cn(
        "flex w-fit *:focus-visible:z-10 dark:*:[[data-slot=separator]:has(+[data-slot=toggle]:hover)]:before:bg-input/64 dark:*:[[data-slot=separator]:has(+[data-slot=toggle][data-pressed])]:before:bg-input dark:*:[[data-slot=toggle]:hover+[data-slot=separator]]:before:bg-input/64 dark:*:[[data-slot=toggle][data-pressed]+[data-slot=separator]]:before:bg-input",
        orientation === "horizontal"
          ? "*:pointer-coarse:after:min-w-auto"
          : "*:pointer-coarse:after:min-h-auto",
        variant === "segmented"
          ? "relative gap-0.5 rounded-full border border-hairline bg-track p-0.5 data-indicator-ready:*:data-[slot=toggle]:data-pressed:bg-transparent data-indicator-ready:*:data-[slot=toggle]:data-pressed:shadow-none"
          : variant === "default"
            ? "gap-0.5"
            : variant === "chip"
              ? "flex-wrap gap-2"
              : orientation === "horizontal"
                ? "*:not-first:not-data-[slot=separator]:before:-start-[0.5px] *:not-last:not-data-[slot=separator]:before:-end-[0.5px] *:not-first:rounded-s-none *:not-last:rounded-e-none *:not-first:border-s-0 *:not-last:border-e-0 *:not-first:before:rounded-s-none *:not-last:before:rounded-e-none"
                : "*:not-first:not-data-[slot=separator]:before:-top-[0.5px] *:not-last:not-data-[slot=separator]:before:-bottom-[0.5px] flex-col *:not-first:rounded-t-none *:not-last:rounded-b-none *:not-first:border-t-0 *:not-last:border-b-0 *:not-first:before:rounded-t-none *:not-last:before:rounded-b-none *:data-[slot=toggle]:not-last:before:hidden dark:*:last:before:hidden dark:*:first:before:block",
        className,
      )}
      data-size={size}
      data-slot="toggle-group"
      data-variant={variant}
      orientation={orientation}
      {...props}
    >
      {variant === "segmented" ? <SegmentedIndicator /> : null}
      <ToggleGroupContext value={value}>{children}</ToggleGroupContext>
    </ToggleGroupPrimitive>
  );
}

function Toggle({
  className,
  children,
  variant,
  size,
  ...props
}: TogglePrimitive.Props & VariantProps<typeof toggleVariants>) {
  const context = React.use(ToggleGroupContext);

  const resolvedVariant = variant ?? context.variant;
  const resolvedSize = size ?? context.size;

  return (
    <ToggleComponent
      className={className}
      data-size={resolvedSize}
      data-variant={resolvedVariant}
      size={resolvedSize}
      variant={resolvedVariant}
      {...props}
    >
      {children}
    </ToggleComponent>
  );
}

export { ToggleGroup, Toggle, Toggle as ToggleGroupItem };
