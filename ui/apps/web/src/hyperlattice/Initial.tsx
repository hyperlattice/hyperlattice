const HUES = [18, 48, 82, 140, 172, 215, 262, 300, 345] as const;

/** Spreads names well, so that people with the same letter rarely share a color. */
export function hueOf(name: string) {
  let value = 0x811c9dc5;
  for (const char of name.trim().toLowerCase()) {
    value = Math.imul(value ^ (char.codePointAt(0) ?? 0), 0x01000193);
  }
  value = Math.imul(value ^ (value >>> 15), 0x2c1b3c6d);
  return HUES[((value ^ (value >>> 13)) >>> 0) % HUES.length] ?? HUES[0];
}

/** Stands for a person: the first letter of their name, always in the same color. */
export function Initial({
  name,
  className,
  asleep = false,
}: {
  name: string;
  className?: string;
  asleep?: boolean;
}) {
  const hue = hueOf(name);
  const letter = [...name.trim()][0]?.toUpperCase() ?? "?";
  return (
    <svg
      viewBox="0 0 64 64"
      aria-hidden="true"
      className={className}
      style={asleep ? { filter: "grayscale(1)", opacity: 0.45 } : undefined}
    >
      <rect width="64" height="64" fill={`oklch(0.72 0.11 ${hue} / 0.24)`} />
      <text
        x="32"
        y="33.5"
        textAnchor="middle"
        dominantBaseline="central"
        fontSize="29"
        fontWeight="600"
        fill={`oklch(from var(--foreground) calc(0.42 + l * 0.42) 0.13 ${hue})`}
      >
        {letter}
      </text>
    </svg>
  );
}
