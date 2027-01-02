// DOM construction helpers.
//
// The UI never builds markup from strings: page titles, URLs and other text
// that comes from the web are attacker-controlled, so they are only ever
// assigned through `textContent` / attributes here. The documents are also
// served with `require-trusted-types-for 'script'`, which makes assigning a
// plain string to a markup sink throw instead of creating an injection point.

import { ICONS } from "./icons.js";

const SVG_NS = "http://www.w3.org/2000/svg";

function append(node, child) {
  if (child === null || child === undefined || child === false) return;
  if (Array.isArray(child)) {
    for (const item of child) append(node, item);
  } else if (child instanceof Node) {
    node.appendChild(child);
  } else {
    node.appendChild(document.createTextNode(String(child)));
  }
}

/**
 * Creates an element.
 *
 *   h("button.icon-btn.active", { title: "Back", onclick: fn, dataset: { id: 3 } }, icon("back"))
 *
 * `props` keys: `class` (string), `text`, `dataset`, `style` (object applied
 * through CSSOM), `attrs` (raw attributes), `on*` listeners, and any other
 * key is set as a DOM property.
 */
export function h(spec, props, ...children) {
  const dot = spec.indexOf(".");
  const node = document.createElement((dot < 0 ? spec : spec.slice(0, dot)) || "div");
  if (dot >= 0) {
    const classes = spec.slice(dot + 1);
    if (classes) node.className = classes.includes(".") ? classes.replaceAll(".", " ") : classes;
  }
  if (props && (props instanceof Node || typeof props !== "object" || Array.isArray(props))) {
    children.unshift(props);
    props = null;
  }
  if (props) {
    for (const key in props) {
      if (!Object.hasOwn(props, key)) continue;
      const value = props[key];
      if (value === undefined || value === null) continue;
      if (key === "class") {
        if (value) node.className = (node.className + " " + value).trim();
      } else if (key === "text") {
        node.textContent = String(value);
      } else if (key === "dataset") {
        for (const name in value) {
          if (!Object.hasOwn(value, name)) continue;
          const data = value[name];
          if (data !== undefined && data !== null) node.dataset[name] = String(data);
        }
      } else if (key === "style") {
        for (const name in value) {
          if (!Object.hasOwn(value, name)) continue;
          const css = value[name];
          if (name.startsWith("--")) node.style.setProperty(name, css);
          else node.style[name] = css;
        }
      } else if (key === "attrs") {
        for (const name in value) {
          if (!Object.hasOwn(value, name)) continue;
          const attr = value[name];
          if (attr !== undefined && attr !== null && attr !== false) {
            node.setAttribute(name, attr === true ? "" : String(attr));
          }
        }
      } else if (key.startsWith("on") && typeof value === "function") {
        node.addEventListener(key.slice(2).toLowerCase(), value);
      } else {
        node[key] = value;
      }
    }
  }
  append(node, children);
  return node;
}

/** Creates an inline SVG icon from the path table (no markup strings). */
export function icon(name, extraClass) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("class", extraClass ? "icon " + extraClass : "icon");
  const data = ICONS[name] || ICONS.dot;
  for (const d of Array.isArray(data) ? data : [data]) {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", d);
    svg.appendChild(path);
  }
  return svg;
}

/** Empties a node. */
export function clear(node) {
  node.replaceChildren();
  return node;
}

/** Replaces the children of `node`. */
export function mount(node, ...children) {
  const fragment = document.createDocumentFragment();
  append(fragment, children);
  node.replaceChildren(fragment);
  return node;
}

export function $(selector, root) {
  return (root || document).querySelector(selector);
}

export function $$(selector, root) {
  return Array.from((root || document).querySelectorAll(selector));
}

let graphemes = null;

/**
 * The first character of `text` as a reader sees it, for a letter tile or an
 * avatar. One UTF-16 unit is half an emoji ("📚" is two), and an emoji can
 * be several joined into one picture ("👩‍💻"), so the text is cut where the
 * engine says a character ends. Empty for empty text.
 */
export function initial(text) {
  const value = String(text || "").trim();
  if (!value) return "";
  try {
    graphemes = graphemes || new Intl.Segmenter(undefined, { granularity: "grapheme" });
    for (const { segment } of graphemes.segment(value)) return segment;
  } catch {
    // No segmenter: at least never half of a character.
  }
  return Array.from(value)[0];
}

/**
 * A favicon element: the image when a `data:` URL is known, otherwise a
 * letter tile derived from the host. Remote favicon URLs are never loaded by
 * the UI (that would be a request outside the tab's network context).
 */
export function favicon(dataUrl, label) {
  if (typeof dataUrl === "string" && dataUrl.startsWith("data:image/")) {
    // An icon the engine cannot draw (damaged, of a kind it has no
    // decoder for) gives way to the letter, never a broken image.
    const img = h("img.favicon", { src: dataUrl, alt: "", draggable: false });
    img.addEventListener("error", () => img.replaceWith(letterTile(label)), { once: true });
    return img;
  }
  return letterTile(label);
}

const STRIP_SCHEME_WWW = /^(https?:\/\/)?(www\.)?/;

/** The letter tile of a site with no icon: its first letter, a hue of its own. */
function letterTile(label) {
  const name = (label || "").replace(STRIP_SCHEME_WWW, "");
  const letter = initial(name) || "•";
  const slash = name.indexOf("/");
  const host = slash < 0 ? name : name.slice(0, slash);
  // A colour of its own for each site, so letters are told apart.
  return h("span.favicon.letter", { text: letter, style: { "--letter-hue": String(hueOf(host || letter)) } });
}

/** A hue (0-359) of its own for a name, the same each time. */
export function hueOf(text) {
  let hash = 0;
  for (const char of String(text)) hash = (hash * 31 + char.codePointAt(0)) >>> 0;
  return hash % 360;
}

/** The browser's logo (`ui/img/logo.png`), as decoration beside its name. */
export function brandLogo(className) {
  return h("img.brand-logo", {
    class: className || "",
    src: "/img/logo.png",
    alt: "",
    draggable: false,
    attrs: { "aria-hidden": "true" },
  });
}

/** Debounces `fn` by `ms`. */
export function debounce(fn, ms) {
  let timer = 0;
  const schedule = (...args) => {
    clearTimeout(timer);
    timer = setTimeout(() => fn(...args), ms);
  };
  schedule.cancel = () => clearTimeout(timer);
  return schedule;
}

/** Reads a query parameter of the document URL. */
export function queryParam(name) {
  return new URLSearchParams(location.search).get(name);
}
