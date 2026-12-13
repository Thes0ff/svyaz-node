import { useId } from "react";

/**
 * «Связь» logo: an open “С” with a live signal dot in its opening.
 * Geometry mirrors `assets/brand/svyaz-logo.svg`; colours come from the design
 * tokens (`--accent`, `--accent-2`, `--accent-ink`), so both themes stay crisp.
 * `plain` drops the rounded tile (glyph only, tinted with `currentColor`).
 */
export default function BrandLogo({
  size = 48,
  plain = false,
  title,
  className,
}: {
  size?: number;
  plain?: boolean;
  title?: string;
  className?: string;
}) {
  const titleId = useId();
  return (
    <svg
      className={`brand-logo${className ? ` ${className}` : ""}`}
      width={size}
      height={size}
      viewBox="0 0 512 512"
      role={title ? "img" : undefined}
      aria-labelledby={title ? titleId : undefined}
      aria-hidden={title ? undefined : true}
      focusable="false"
    >
      {title && <title id={titleId}>{title}</title>}
      {!plain && <rect width="512" height="512" rx="116" fill="var(--accent, #2f66e6)" />}
      <path
        d="M366.3 169.8A140 140 0 1 0 366.3 342.2"
        fill="none"
        stroke={plain ? "currentColor" : "var(--accent-ink, #fff)"}
        strokeWidth="58"
        strokeLinecap="round"
      />
      <circle cx="384" cy="256" r="31" fill={plain ? "currentColor" : "var(--accent-2, #3ad29f)"} />
    </svg>
  );
}
