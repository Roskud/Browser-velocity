// Reader view: the article of the page, without what is around it (menus,
// ads, comments), in a calm layout over the page - in a closed shadow root,
// so that neither the page's styles nor its scripts reach into it.
// src/browser/reader.rs puts the interface's words in place of the
// marker below. Run again, it closes the view; it answers "opened",
// "closed" or "none" (no article found).
(() => {
  const STRINGS = __READER_STRINGS__;
  const KEY = "__velocityReader";
  const open = window[KEY];
  if (open && open.host && open.host.isConnected) {
    open.close();
    return "closed";
  }

  // ------------------------------------------------------------ the article --
  const NEGATIVE = /(^|[\s_-])(comment|comments|sidebar|side-bar|aside|footer|foot|nav|navbar|menu|breadcrumb|share|sharing|social|related|recommend|promo|sponsor|advert|ad|ads|banner|popup|modal|cookie|subscribe|newsletter|widget|toolbar|tags?|meta|login|signup|pagination)([\s_-]|$)/i;
  const POSITIVE = /(^|[\s_-])(article|content|entry|post|story|text|body|main|blog|news)([\s_-]|$)/i;
  const SKIP = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "IFRAME", "OBJECT", "EMBED", "FORM", "BUTTON", "INPUT", "SELECT", "TEXTAREA", "SVG", "CANVAS", "NAV", "ASIDE", "FOOTER", "HEADER", "DIALOG"]);
  const textOf = (node) => (node.textContent || "").replace(/\s+/g, " ").trim();
  const classOf = (el) => `${el.className && typeof el.className === "string" ? el.className : ""} ${el.id || ""}`;
  const hidden = (el) => {
    if (el.hidden || el.getAttribute("aria-hidden") === "true") return true;
    const style = getComputedStyle(el);
    return style.display === "none" || style.visibility === "hidden";
  };
  const linkDensity = (el) => {
    const all = textOf(el).length || 1;
    let links = 0;
    for (const a of el.querySelectorAll("a")) links += textOf(a).length;
    return links / all;
  };

  const pickRoot = () => {
    // What the page itself says is its article, when it holds enough text.
    for (const selector of ["[itemprop='articleBody']", "article", "main", "[role='main']"]) {
      const found = [...document.querySelectorAll(selector)].filter((el) => !hidden(el) && textOf(el).length > 400);
      if (found.length === 1) return found[0];
      if (found.length > 1 && selector !== "article") return found.sort((a, b) => textOf(b).length - textOf(a).length)[0];
    }
    // Otherwise the block whose paragraphs weigh the most (as Readability
    // scores them: length, commas, and the names it is given).
    const scores = new Map();
    for (const p of document.querySelectorAll("p, pre, td, blockquote, li")) {
      const text = textOf(p);
      if (text.length < 25 || hidden(p)) continue;
      const score = 1 + (text.match(/[,，、]/g) || []).length + Math.min(3, Math.floor(text.length / 100));
      let parent = p.parentElement;
      for (let level = 0; parent && level < 3 && parent !== document.documentElement; level += 1, parent = parent.parentElement) {
        scores.set(parent, (scores.get(parent) || 0) + score / (level + 1));
      }
    }
    let best = null;
    let bestScore = 0;
    for (const [el, raw] of scores) {
      const name = classOf(el);
      let score = raw * (1 - linkDensity(el));
      if (NEGATIVE.test(name)) score *= 0.3;
      if (POSITIVE.test(name)) score *= 1.4;
      if (score > bestScore) {
        best = el;
        bestScore = score;
      }
    }
    return best && textOf(best).length > 400 ? best : null;
  };

  const root = pickRoot();
  if (!root) return "none";

  // ---------------------------------------------- a clean copy of the text --
  // Built anew, element by element, with only the tags and attributes that
  // make up text: nothing of the page runs in it, and no style of it comes.
  const KEEP = new Set(["P", "H1", "H2", "H3", "H4", "H5", "H6", "UL", "OL", "LI", "BLOCKQUOTE", "PRE", "CODE", "EM", "I", "STRONG", "B", "U", "S", "SUB", "SUP", "BR", "HR", "A", "IMG", "FIGURE", "FIGCAPTION", "TABLE", "THEAD", "TBODY", "TR", "TD", "TH", "DL", "DT", "DD", "MARK", "SMALL", "Q", "CITE", "ABBR", "TIME", "PICTURE"]);
  const BLOCKS = new Set(["DIV", "SECTION", "ARTICLE", "MAIN", "SPAN", "FONT", "CENTER", "DETAILS", "SUMMARY"]);
  const webUrl = (value) => {
    try {
      const url = new URL(value, location.href);
      return url.protocol === "http:" || url.protocol === "https:" ? url.href : null;
    } catch (e) {
      return null;
    }
  };
  const imageUrl = (img) => {
    const src = img.currentSrc || img.src || img.getAttribute("data-src") || img.getAttribute("data-original") || "";
    if (/^data:image\//i.test(src)) return src;
    return webUrl(src);
  };
  let words = 0;
  const copy = (node, depth) => {
    if (depth > 40) return null;
    if (node.nodeType === Node.TEXT_NODE) {
      words += (node.textContent.match(/\S+/g) || []).length;
      return document.createTextNode(node.textContent);
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return null;
    const tag = node.tagName.toUpperCase();
    if (SKIP.has(tag) || hidden(node)) return null;
    // A block named as an ad, a share bar, comments... goes, unless it is
    // a long text of its own with few links (a misnamed article part).
    if (node !== root && NEGATIVE.test(classOf(node)) && (textOf(node).length < 300 || linkDensity(node) > 0.3)) return null;
    if (tag === "IMG") {
      const src = imageUrl(node);
      if (!src || (node.naturalWidth && node.naturalWidth < 48)) return null;
      const img = document.createElement("img");
      img.src = src;
      img.alt = node.alt || "";
      img.loading = "lazy";
      img.referrerPolicy = "no-referrer";
      return img;
    }
    const keep = KEEP.has(tag);
    const out = keep ? document.createElement(tag.toLowerCase()) : document.createDocumentFragment();
    if (tag === "A") {
      const href = webUrl(node.getAttribute("href") || "");
      if (href) {
        out.setAttribute("href", href);
        out.setAttribute("target", "_blank");
        out.setAttribute("rel", "noopener noreferrer");
      }
    }
    for (const child of node.childNodes) {
      const copied = copy(child, depth + 1);
      if (copied) out.append(copied);
    }
    if (!keep && BLOCKS.has(tag) && tag !== "SPAN" && tag !== "FONT") {
      // A block of the page's own kind keeps its paragraphs apart.
      const wrap = document.createElement("div");
      wrap.append(out);
      return wrap.childNodes.length ? wrap : null;
    }
    return out;
  };
  const body = copy(root, 0);
  if (!body || words < 60) return "none";

  // ------------------------------------------------------------- the view --
  const titleOf = () => {
    const og = document.querySelector("meta[property='og:title']");
    const h1 = root.querySelector("h1") || document.querySelector("h1");
    return (og && og.content.trim()) || (h1 && textOf(h1)) || document.title || location.hostname;
  };
  const title = titleOf();
  // The page's own first heading would repeat the title.
  const firstHeading = body.querySelector && body.querySelector("h1");
  if (firstHeading && textOf(firstHeading) === title) firstHeading.remove();
  const author = document.querySelector("meta[name='author']");
  const minutes = Math.max(1, Math.round(words / 200));

  const host = document.createElement("velocity-reader");
  const shadow = host.attachShadow({ mode: "closed" });
  const css = `
:host { all: initial; position: fixed; inset: 0; z-index: 2147483647; display: block; }
.scroll { position: absolute; inset: 0; overflow-y: auto; background: var(--bg); color: var(--fg);
  font: var(--size)/1.7 Georgia, "Times New Roman", serif; transition: background .2s, color .2s; }
.light { --bg: #fbfbf9; --fg: #1d1d1f; --muted: #6b6b70; --line: #e4e4e0; --link: #3b5bdb; --bar: rgba(251,251,249,.92); }
.sepia { --bg: #f4ecd8; --fg: #3b2f1e; --muted: #7a6a52; --line: #e0d4b8; --link: #8a4b0f; --bar: rgba(244,236,216,.92); }
.dark { --bg: #17181b; --fg: #e2e2e5; --muted: #9a9aa2; --line: #2c2d31; --link: #9db4ff; --bar: rgba(23,24,27,.92); }
.bar { position: sticky; top: 0; display: flex; gap: 6px; align-items: center; justify-content: flex-end;
  padding: 8px 14px; background: var(--bar); backdrop-filter: blur(8px); border-bottom: 1px solid var(--line);
  font: 13px/1 system-ui, "Segoe UI", sans-serif; }
.bar .site { margin-right: auto; color: var(--muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
button { font: inherit; color: var(--fg); background: transparent; border: 1px solid var(--line); border-radius: 8px;
  min-width: 32px; height: 30px; padding: 0 10px; cursor: pointer; }
button:hover, button:focus-visible { border-color: var(--link); outline: none; }
button.on { border-color: var(--link); color: var(--link); }
article { max-width: var(--width); margin: 0 auto; padding: 40px 24px 120px; }
h1.title { font-size: 2em; line-height: 1.2; margin: 0 0 .4em; }
.meta { color: var(--muted); font: 14px/1.5 system-ui, "Segoe UI", sans-serif; margin-bottom: 2em; }
h1, h2, h3, h4 { line-height: 1.3; margin: 1.6em 0 .6em; }
p, ul, ol, blockquote, pre, figure, table { margin: 0 0 1.1em; }
img { max-width: 100%; height: auto; border-radius: 6px; display: block; margin: 1em auto; }
figcaption { color: var(--muted); font-size: .85em; text-align: center; }
a { color: var(--link); }
blockquote { border-left: 3px solid var(--line); margin-left: 0; padding-left: 1em; color: var(--muted); }
pre, code { font-family: Consolas, "Cascadia Mono", monospace; font-size: .85em; }
pre { overflow-x: auto; padding: 12px; background: var(--line); border-radius: 6px; }
table { border-collapse: collapse; display: block; overflow-x: auto; }
td, th { border: 1px solid var(--line); padding: 4px 8px; }
@media (prefers-reduced-motion: reduce) { .scroll { transition: none; } }
`;
  const dark = matchMedia("(prefers-color-scheme: dark)").matches;
  const saved = window.__velocityReaderPrefs && typeof window.__velocityReaderPrefs === "object"
    ? window.__velocityReaderPrefs
    : (window.__velocityReaderPrefs = {});
  let size = Math.min(26, Math.max(14, Number(saved.size) || 19));
  let theme = ["light", "sepia", "dark"].includes(saved.theme) ? saved.theme : dark ? "dark" : "light";
  const scroll = document.createElement("div");
  scroll.setAttribute("role", "dialog");
  scroll.setAttribute("aria-label", STRINGS.title);
  const apply = () => {
    scroll.className = `scroll ${theme}`;
    scroll.style.setProperty("--size", `${size}px`);
    scroll.style.setProperty("--width", `${Math.round(size * 36)}px`);
    for (const button of themeButtons) button.classList.toggle("on", button.dataset.theme === theme);
  };
  const remember = () => {
    saved.size = size;
    saved.theme = theme;
  };
  const button = (text, label, action) => {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = text;
    b.title = label;
    b.setAttribute("aria-label", label);
    b.addEventListener("click", action);
    return b;
  };
  const site = document.createElement("span");
  site.className = "site";
  site.textContent = location.hostname.replace(/^www\./, "");
  const themeButtons = [
    ["light", STRINGS.light],
    ["sepia", STRINGS.sepia],
    ["dark", STRINGS.dark],
  ].map(([name, label]) => {
    const b = button(label, label, () => {
      theme = name;
      apply();
      remember();
    });
    b.dataset.theme = name;
    return b;
  });
  const bar = document.createElement("div");
  bar.className = "bar";
  bar.append(
    site,
    button("A−", STRINGS.smaller, () => {
      size = Math.max(14, size - 1);
      apply();
      remember();
    }),
    button("A+", STRINGS.larger, () => {
      size = Math.min(26, size + 1);
      apply();
      remember();
    }),
    ...themeButtons,
    button("✕", STRINGS.close, () => close())
  );
  const article = document.createElement("article");
  const h1 = document.createElement("h1");
  h1.className = "title";
  h1.textContent = title;
  const meta = document.createElement("div");
  meta.className = "meta";
  meta.textContent = [author && author.content.trim(), STRINGS.minutes.replace("{n}", String(minutes))].filter(Boolean).join(" · ");
  article.append(h1, meta, body);
  scroll.append(bar, article);
  let adopted = false;
  try {
    if ("adoptedStyleSheets" in shadow && typeof CSSStyleSheet === "function") {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(css);
      shadow.adoptedStyleSheets = [sheet];
      adopted = true;
    }
  } catch (e) {}
  if (!adopted) {
    const style = document.createElement("style");
    style.textContent = css;
    shadow.append(style);
  }
  shadow.append(scroll);
  apply();

  // The page under it does not scroll, and Escape closes the view.
  const overflow = document.documentElement.style.overflow;
  document.documentElement.style.overflow = "hidden";
  const onKey = (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close();
    }
  };
  window.addEventListener("keydown", onKey, true);
  const close = () => {
    window.removeEventListener("keydown", onKey, true);
    document.documentElement.style.overflow = overflow;
    host.remove();
    delete window[KEY];
  };
  window[KEY] = { host, close };
  (document.body || document.documentElement).append(host);
  scroll.tabIndex = -1;
  scroll.focus({ preventScroll: true });
  return "opened";
})()
