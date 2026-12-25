import { useGT } from "gt-react";
import { useCallback } from "react";
import { LoaderCircleIcon } from "lucide-react";
import { cva, type VariantProps } from "class-variance-authority";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { cn } from "~/lib/utils";

// No default size: inside a Button the parent's svg rule sizes the glyph.
const spinnerVariants = cva("motion-safe:visible-animate-spin", {
  variants: {
    size: {
      xs: "size-3",
      sm: "size-3.5",
      md: "size-4",
      lg: "size-5",
    },
    tone: {
      current: "",
      muted: "text-muted-foreground",
    },
  },
  defaultVariants: { tone: "current" },
});

function Spinner({
  className,
  size,
  tone,
  ref,
  style,
  ...props
}: React.ComponentPropsWithRef<typeof LoaderCircleIcon> & VariantProps<typeof spinnerVariants>) {
  const gt = useGT();
  // oxlint-disable-next-line coop/no-manual-memo -- React 19 detaches changed callback refs and unobserves the SVG.
  const attach = useCallback(
    (node: SVGSVGElement | null) => {
      if (!node) return;
      const stop = observeVisibleAnimation(node);
      const cleanup = typeof ref === "function" ? ref(node) : undefined;
      if (ref && typeof ref !== "function") ref.current = node;
      return () => {
        stop?.();
        if (typeof cleanup === "function") cleanup();
        else if (typeof ref === "function") ref(null);
        else if (ref) ref.current = null;
      };
    },
    [ref],
  );
  return (
    <LoaderCircleIcon
      aria-label={gt("Loading")}
      className={cn(spinnerVariants({ size, tone }), className)}
      role="status"
      {...props}
      ref={attach}
      style={{ ...style, animationPlayState: "var(--visible-animation-state, running)" }}
    />
  );
}

export { Spinner };
