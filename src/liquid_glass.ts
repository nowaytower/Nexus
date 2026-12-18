/**
 * Legacy liquid-glass helpers, intentionally reduced to inert compatibility
 * shims. The solid-surface UI never creates SVG goo filters, floating lens
 * layers or per-frame modal morph animations.
 */
export interface LiquidRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface LiquidLensOptions {
  axis: "x" | "y";
  goo?: boolean;
  magnify?: boolean;
  stiffness?: number;
  damping?: number;
  itemSelector: string;
  activeSelector: string;
  iconSelector?: string;
  onSelect: (itemEl: HTMLElement, index: number) => void;
}

export function isLiquidReducedMotion(): boolean {
  const mq = typeof window !== "undefined" && window.matchMedia
    ? window.matchMedia("(prefers-reduced-motion: reduce)")
    : null;
  return Boolean(mq?.matches) || document.documentElement.dataset.reduceMotion === "true";
}

export function isLiquidPerfMode(): boolean {
  return document.documentElement.dataset.perfMode === "true";
}

export function ensureGooFilter(): void {}

export function attachLiquidLens(
  _container: HTMLElement | null,
  _key: string,
  _opts: LiquidLensOptions
): void {}

export function animateModalMorphOpen(
  cardEl: HTMLElement | null,
  _triggerRect: DOMRect | null
): void {
  if (!cardEl) return;
  cardEl.classList.add("lg-morph-ready");
  cardEl.style.removeProperty("transform");
  cardEl.style.removeProperty("transform-origin");
  cardEl.style.removeProperty("opacity");
}

export function animateModalMorphClose(
  cardEl: HTMLElement | null,
  _triggerRect: DOMRect | null
): Promise<void> {
  if (cardEl) {
    cardEl.classList.add("lg-morph-ready");
    cardEl.style.removeProperty("transform");
    cardEl.style.removeProperty("transform-origin");
    cardEl.style.removeProperty("opacity");
  }
  return Promise.resolve();
}
