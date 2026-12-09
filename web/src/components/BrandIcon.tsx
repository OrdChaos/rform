export function BrandIcon() {
  return (
    <svg
      className="brand-icon"
      viewBox="0 0 32 32"
      fill="none"
      aria-hidden="true"
    >
      <rect width="32" height="32" rx="7" className="brand-icon-bg" />
      <path
        d="M9 10h14M9 16h10M9 22h7"
        className="brand-icon-stroke"
        strokeWidth="2.5"
        strokeLinecap="round"
      />
    </svg>
  );
}
