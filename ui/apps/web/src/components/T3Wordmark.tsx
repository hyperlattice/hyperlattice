import type { SVGProps } from "react";

/** Hyperlattice's mark. The file keeps its upstream name so that updates still merge. */
export function T3Wordmark(props: SVGProps<SVGSVGElement>) {
  return (
    <svg {...props} viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg">
      <path
        d="M12 3 3 12l9 9 9-9-9-9Zm0 0v18M3 12h18"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.5"
        opacity="0.55"
      />
      <g fill="currentColor">
        <circle cx="12" cy="3" r="2.4" />
        <circle cx="21" cy="12" r="2.4" />
        <circle cx="12" cy="21" r="2.4" />
        <circle cx="3" cy="12" r="2.4" />
        <circle cx="12" cy="12" r="3.2" />
      </g>
    </svg>
  );
}
