import type { SVGProps } from "react";
import logoUrl from "../../../../assets/prod/coop-code-19pct.svg";

export function CoopWordmark(props: SVGProps<SVGSVGElement>) {
  return (
    <svg {...props} viewBox="0 0 32 32">
      <image href={logoUrl} width="32" height="32" />
    </svg>
  );
}
