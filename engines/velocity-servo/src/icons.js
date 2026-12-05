// Velocity on Servo: the browser's own icons in its interface and internal
// pages. Servo draws an inline <svg> from its markup alone: the CSS of the
// document (`.icon { fill: none; stroke: currentColor }`) does not reach
// it, and `currentColor` is black. This gives each icon the presentation
// attributes its CSS asks for and its text colour as `color` (which SVG
// takes for `currentColor`), and keeps that colour when the theme, a class
// or the pointer changes it. Only in the browser's own documents.
(() => {
  const own = ["velocity-ui.localhost", "velocity-internal.localhost"];
  if (location.protocol !== "https:" || !own.includes(location.hostname)) return;
  const set = (svg, name, value) => {
    if (value && svg.getAttribute(name) !== value) svg.setAttribute(name, value);
  };
  const paint = (svg) => {
    const style = getComputedStyle(svg);
    const filled = svg.classList.contains("filled");
    set(svg, "color", style.color);
    set(svg, "fill", filled ? "currentColor" : "none");
    set(svg, "stroke", filled ? "none" : "currentColor");
    const width = parseFloat(style.strokeWidth);
    set(svg, "stroke-width", Number.isFinite(width) && width > 0 ? String(width) : "1.75");
    set(svg, "stroke-linecap", "round");
    set(svg, "stroke-linejoin", "round");
  };
  let queued = false;
  const paintAll = () => {
    queued = false;
    for (const svg of document.querySelectorAll("svg.icon")) paint(svg);
  };
  const later = () => {
    if (!queued) {
      queued = true;
      requestAnimationFrame(paintAll);
    }
  };
  const start = () => {
    paintAll();
    new MutationObserver((changes) => {
      // Only changes of the document's own, not those made here.
      if (changes.some((change) => !(change.type === "attributes" && change.target instanceof SVGElement))) later();
    }).observe(document.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ["class", "style", "data-theme", "disabled", "aria-disabled", "aria-pressed", "aria-checked"] });
    for (const type of ["pointerover", "pointerout", "focusin", "focusout", "pointerdown", "pointerup"]) {
      document.addEventListener(type, later, true);
    }
    matchMedia("(prefers-color-scheme: dark)").addEventListener?.("change", later);
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start, { once: true });
  else start();
})();
