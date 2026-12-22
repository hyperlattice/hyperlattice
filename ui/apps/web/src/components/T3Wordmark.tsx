import type { SVGProps } from "react";

/** Hyperlattice's mark. The file keeps its upstream name so that updates still merge. */
export function T3Wordmark(props: SVGProps<SVGSVGElement>) {
  return (
    <svg {...props} viewBox="212 212 600 600" xmlns="http://www.w3.org/2000/svg">
      <path
        fill="currentColor"
        d="m575 224 40 130 87 61-87 61-40 131-40-131-86-61 86-61zM449 415l40 132 86 60-86 61-40 131-41-131-86-61 86-60z"
        fillRule="evenodd"
      />
    </svg>
  );
}
