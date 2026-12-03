// Velocity Browser - the site: language, motion, gallery and the latest release.
"use strict";

(() => {
  const REPO = "Roskud/Browser-velocity";
  const root = document.documentElement;
  root.classList.add("js");
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // ------------------------------------------------------------ language --
  // The page is written in Russian; English replaces it. The language is
  // the visitor's (Russian for those who read it - Ukrainian, Belarusian and
  // Kazakh speakers included), unless they chose one here.

  const en = {
    title: "Velocity Browser — a Windows browser with built-in VPN and proxies",
    description:
      "A fast Windows browser on Chromium: built-in proxies and VPN (VLESS, REALITY, Hysteria 2), subscriptions that update themselves, per-site rules, ad blocking and a password manager.",
    "nav.features": "Features",
    "nav.vpn": "VPN & proxies",
    "nav.screens": "Screenshots",
    "nav.faq": "FAQ",
    "nav.download": "Download",
    "hero.badge": "New: VPN subscriptions update themselves",
    "hero.title1": "A browser with",
    "hero.title2": "built right in",
    "hero.lead":
      "A fast Windows browser on the Chromium engine. Proxies, VLESS, REALITY and Hysteria 2 VPN keys, rules for every site, ad blocking and a password manager — without extensions or separate apps.",
    "hero.cta": "Download for Windows",
    "hero.cta_sub": "latest version",
    "hero.portable": "Portable version",
    "hero.portable_sub": "one .exe, no install",
    "hero.meta": "Windows 10 and 11 · 64-bit · free",
    "chip.rule": "youtube.com → VPN",
    "chip.left": "Subscription: 27 days left",
    "chip.blocked": "Trackers blocked",
    "stats.rust": "browser core",
    "stats.engine": "Microsoft's WebView2 engine",
    "stats.size": "installer",
    "stats.langs": "interface languages",
    "features.eyebrow": "Features",
    "features.title": "Everything you need, already inside",
    "features.lead":
      "No need for a dozen extensions and a VPN client running on the side: Velocity does it itself and tells you honestly what is going on.",
    "f.proxy.t": "Proxies and VPN, no extra apps",
    "f.proxy.d":
      "HTTP, HTTPS, SOCKS5 and VPN keys: VLESS (REALITY, TLS, gRPC, XHTTP) and Hysteria 2. Passwords and keys are stored encrypted.",
    "f.sub.t": "Subscriptions update themselves",
    "f.sub.d":
      "Like Happ and v2rayN: paste the link once — keys update at every start and as often as the panel asks. Each key shows how many days and how much traffic are left.",
    "f.rules.t": "Rules for every site",
    "f.rules.d": "This site through the VPN, that one directly, an ad network blocked. A rule is one click away in the address bar.",
    "f.kill.t": "No silent leaks",
    "f.kill.d":
      "When a proxy stops responding, sites do not go out directly: kill switch, backup servers and rotation. Deleting a proxy never breaks your rules — the browser offers a replacement.",
    "f.ads.t": "Ad and tracker blocking",
    "f.ads.d": "A built-in filter, tracking prevention, a WebRTC policy, site permissions and clearing data on exit.",
    "f.pass.t": "Password manager",
    "f.pass.d": "Offers to save a password after you sign in, fills it in and suggests a strong one on sign-up. Kept in Windows' protected storage.",
    "f.import.t": "Move in within a minute",
    "f.import.d": "Bookmarks, history, open tabs and sign-ins from Chrome, Edge, Yandex Browser, Opera, Brave, Vivaldi and Firefox.",
    "f.ext.t": "Chrome and Edge extensions",
    "f.ext.d": "Install from the Chrome Web Store and Microsoft Edge Add-ons — with a clear list of permissions before you do.",
    "f.tabs.t": "Tabs that don't eat memory",
    "f.tabs.d": "Background tabs sleep and unload, and the Performance page shows the memory and CPU of every process.",
    "f.vol.t": "Volume up to 300%",
    "f.vol.d": "Every tab has its own volume — make a quiet video louder, or tone down a noisy tab.",
    "f.look.t": "Your look",
    "f.look.d": "Light, dark or system theme, six accents, floating tabs, animations and a new tab backdrop — every effect can be turned off on its own.",
    "f.start.t": "A start page that is yours",
    "f.start.d": "A clock, search, and the sites you added yourself. No tiles from your history — what you delete stays deleted.",
    "more.profiles": "Profiles",
    "more.private": "Private windows",
    "more.translate": "Page translation",
    "more.tabproxy": "A proxy per tab",
    "more.downloads": "Downloads with retry",
    "more.recover": "Recovery from engine crashes",
    "more.update": "One-click updates",
    "more.tray": "Minimize to tray",
    "vpn.eyebrow": "VPN subscriptions",
    "vpn.title": "Paste the link and forget it",
    "vpn.s1.t": "Paste a subscription link",
    "vpn.s1.d": "or vless:// and hy2:// keys. The browser shows what is inside before anything is added — and warns you about unsafe keys.",
    "vpn.s2.t": "Keys update themselves",
    "vpn.s2.d":
      "At every start and as often as the panel asks. Rules, favourites and order stay; a key that disappears is marked, not silently removed.",
    "vpn.s3.t": "Time and traffic in sight",
    "vpn.s3.d": "Small text under every key: how long until the subscription ends and how much traffic is used.",
    "demo.facts": "27 days left · 259 MB of ∞ · 3 keys",
    "demo.refresh": "Update",
    "demo.updated": "Updated just now · updates itself every 1 hour",
    "demo.k1": "Germany",
    "demo.k2": "Netherlands",
    "demo.k3": "Finland",
    "demo.new": "new",
    "demo.left": "⏱ 27 days left · 259 MB of ∞",
    "rules.eyebrow": "Routing",
    "rules.title": "Every site takes its own road",
    "rules.lead":
      "A rule is a site and an action: through a chosen proxy or VPN, directly, or blocked. The first match from the top wins, and “Check a route” tells you why a site goes the way it does.",
    "rules.t1": "Deleting a rule never touches its proxy",
    "rules.t2": "A proxy can be switched off without deleting it",
    "rules.t3": "A rule's site whose proxy is unavailable is blocked, not sent directly",
    "route.tab": "Tab",
    "route.direct": "→ direct",
    "route.block": "→ blocked",
    "screens.eyebrow": "A closer look",
    "screens.title": "Tidy, fast, nothing extra",
    "shot.newtab": "New tab",
    "shot.proxy": "Proxy Manager",
    "shot.privacy": "Privacy",
    "shot.extensions": "Extensions",
    "shot.settings": "Settings",
    "shot.performance": "Performance",
    "shot.dark": "Dark theme",
    "shot.light": "Light theme",
    "honest.title": "Honest about privacy",
    "honest.text":
      "Proxies and VPNs hide your network address, but they do not make you anonymous: signing in and cookies still tell sites who you are. Velocity does not promise the impossible — it shows where each site really goes and never sends traffic directly without your consent.",
    "dl.eyebrow": "Download",
    "dl.title": "Velocity Browser",
    "dl.loading": "The latest version on GitHub",
    "dl.installer": "Installer",
    "dl.portable": "Portable version",
    "dl.sums": "SHA256 checksums",
    "dl.all": "All versions",
    "dl.changes": "What's new",
    "dl.s1.t": "Download the installer",
    "dl.s1.d": "Windows 10 or 11 (x64) is needed. WebView2 comes with Windows 11; if it is missing, the installer offers to get it from Microsoft.",
    "dl.s2.t": "Confirm the start",
    "dl.s2.d": "The files are not signed with a certificate, so SmartScreen warns about an unknown publisher: “More info” → “Run anyway”.",
    "dl.s3.t": "Take the short setup",
    "dl.s3.d": "On the first start a wizard offers a theme and the basic connection settings — skip it and come back any time.",
    "faq.eyebrow": "Questions",
    "faq.title": "Frequently asked",
    "faq.q1": "Is it free?",
    "faq.a1": "Yes. Velocity is free and its source code is on GitHub. Proxies and VPN keys are your own — the browser sells no subscriptions.",
    "faq.q2": "Which VPNs and proxies are supported?",
    "faq.a2":
      "HTTP, HTTPS and SOCKS5 with user name and password; VLESS with REALITY, TLS, gRPC and XHTTP; Hysteria 2. Subscriptions in Base64 or plain text, Xray JSON and Clash YAML, with their title and traffic left.",
    "faq.q3": "Why does Windows warn me when installing?",
    "faq.a3":
      "The files are not yet signed with a paid certificate, so SmartScreen says “unknown publisher”. You can verify a file against SHA256SUMS.txt on the release page.",
    "faq.q4": "What happens if the VPN stops working?",
    "faq.a4":
      "By default sites do not open directly: the mandatory proxy (kill switch) is on. The browser tries a backup server and tells you about the problem. A direct connection only if you allowed it yourself.",
    "faq.q5": "How does the browser update?",
    "faq.a5": "Velocity tells you about a new version and updates with “Update now”. You can also install a new version over the old one — your profile stays.",
    "faq.q6": "Is there a macOS or Linux version?",
    "faq.a6": "Not yet: Velocity is built on the WebView2 engine and runs on Windows 10 and 11 (x64).",
    "footer.source": "Source code on GitHub",
    "footer.notices": "Third-party components",
    "footer.issues": "Report a problem",
    rotate: ["VPN", "proxies", "site rules", "ad blocking"],
    released: (date) => `Released ${date}`,
    sizeUnits: ["B", "KB", "MB", "GB"],
  };

  const ru = {
    title: document.title,
    description: document.querySelector('meta[name="description"]').content,
    rotate: ["VPN", "прокси", "правила для сайтов", "защита от рекламы"],
    released: (date) => `Опубликована ${date}`,
    sizeUnits: ["Б", "КБ", "МБ", "ГБ"],
  };
  // The Russian of every element is what the page itself says.
  for (const node of document.querySelectorAll("[data-i18n]")) ru[node.dataset.i18n] = node.textContent;

  const dictionaries = { ru, en };
  const RUSSIAN_READERS = ["ru", "uk", "be", "kk"];

  function detectLanguage() {
    const asked = new URLSearchParams(location.search).get("lang");
    if (asked && dictionaries[asked]) return asked;
    try {
      const saved = localStorage.getItem("velocity-site-lang");
      if (saved && dictionaries[saved]) return saved;
    } catch {
      // Storage may be off; the visitor's language then decides.
    }
    const languages = navigator.languages && navigator.languages.length ? navigator.languages : [navigator.language || "en"];
    for (const language of languages) {
      const base = String(language).toLowerCase().split("-")[0];
      if (RUSSIAN_READERS.includes(base)) return "ru";
      if (base === "en") return "en";
    }
    return "en";
  }

  let lang = detectLanguage();
  const listeners = [];

  function applyLanguage(next, remember) {
    lang = next;
    const dict = dictionaries[lang];
    root.lang = lang;
    document.title = dict.title;
    document.querySelector('meta[name="description"]').content = dict.description;
    for (const node of document.querySelectorAll("[data-i18n]")) {
      const text = dict[node.dataset.i18n];
      if (typeof text === "string") node.textContent = text;
    }
    for (const button of document.querySelectorAll(".lang button")) {
      const active = button.dataset.lang === lang;
      button.classList.toggle("active", active);
      button.setAttribute("aria-pressed", String(active));
    }
    if (remember) {
      try {
        localStorage.setItem("velocity-site-lang", lang);
      } catch {
        // Not remembered: the next visit asks the browser again.
      }
    }
    for (const listener of listeners) listener();
  }

  for (const button of document.querySelectorAll(".lang button")) {
    button.addEventListener("click", () => applyLanguage(button.dataset.lang, true));
  }

  // -------------------------------------------------------------- rotator --

  const rotator = document.querySelector(".rotator-word");
  let rotateIndex = 0;
  function showWord(index, animate) {
    const words = dictionaries[lang].rotate;
    const word = words[index % words.length];
    if (!animate || reduced) {
      rotator.textContent = word;
      return;
    }
    rotator.classList.add("out");
    setTimeout(() => {
      rotator.textContent = word;
      rotator.classList.remove("out");
    }, 320);
  }
  listeners.push(() => showWord(rotateIndex, false));
  if (!reduced) {
    setInterval(() => {
      if (document.hidden) return;
      rotateIndex += 1;
      showWord(rotateIndex, true);
    }, 2600);
  }

  // ---------------------------------------------------- reveal on scroll --

  const groups = new Map();
  for (const node of document.querySelectorAll(".reveal")) {
    const parent = node.parentElement;
    const index = groups.get(parent) || 0;
    groups.set(parent, index + 1);
    node.style.setProperty("--delay", `${Math.min(index, 8) * 70}ms`);
  }
  const revealed = (node) => {
    node.classList.add("in");
    for (const counter of node.querySelectorAll("[data-count]")) countUp(counter);
  };
  if ("IntersectionObserver" in window) {
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          revealed(entry.target);
          observer.unobserve(entry.target);
        }
      },
      { rootMargin: "0px 0px -8% 0px", threshold: 0.08 }
    );
    for (const node of document.querySelectorAll(".reveal")) observer.observe(node);
  } else {
    for (const node of document.querySelectorAll(".reveal")) revealed(node);
  }

  function countUp(node) {
    const target = Number(node.dataset.count) || 0;
    if (reduced) {
      node.textContent = target.toLocaleString(lang);
      return;
    }
    const started = performance.now();
    const step = (now) => {
      const progress = Math.min(1, (now - started) / 1600);
      const eased = 1 - Math.pow(1 - progress, 3);
      node.textContent = Math.round(target * eased).toLocaleString(lang);
      if (progress < 1) requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }

  // ------------------------------------------------------------------- nav --

  const nav = document.querySelector(".nav");
  const onScroll = () => nav.classList.toggle("scrolled", window.scrollY > 8);
  window.addEventListener("scroll", onScroll, { passive: true });
  onScroll();

  // ----------------------------------------------------------- pointer fx --

  if (!reduced && window.matchMedia("(pointer: fine)").matches) {
    for (const card of document.querySelectorAll(".card")) {
      card.addEventListener("pointermove", (event) => {
        const box = card.getBoundingClientRect();
        card.style.setProperty("--mx", `${event.clientX - box.left}px`);
        card.style.setProperty("--my", `${event.clientY - box.top}px`);
      });
    }
    const visual = document.querySelector(".hero-visual");
    const win = document.querySelector(".window");
    if (visual && win) {
      visual.addEventListener("pointermove", (event) => {
        const box = visual.getBoundingClientRect();
        const x = (event.clientX - box.left) / box.width - 0.5;
        const y = (event.clientY - box.top) / box.height - 0.5;
        win.style.transform = `rotateY(${-9 + x * 12}deg) rotateX(${5 - y * 10}deg)`;
        win.style.setProperty("--gx", `${(x + 0.5) * 100}%`);
        win.style.setProperty("--gy", `${(y + 0.5) * 100}%`);
      });
      visual.addEventListener("pointerleave", () => {
        win.style.transform = "";
      });
    }
  }

  // --------------------------------------------------------------- gallery --

  const shots = {
    newtab: { url: "velocity://newtab", width: 1180, height: 398 },
    proxy: { url: "velocity://proxy", width: 1180, height: 500 },
    privacy: { url: "velocity://privacy", width: 1180, height: 760 },
    extensions: { url: "velocity://extensions", width: 1180, height: 559 },
    settings: { url: "velocity://settings", width: 1180, height: 760 },
    performance: { url: "velocity://performance", width: 1180, height: 760 },
  };
  const image = document.querySelector(".gallery-img");
  const urlLabel = document.querySelector(".frame-url");
  const tabs = [...document.querySelectorAll(".tabs button")];
  function selectShot(name, focus) {
    const shot = shots[name];
    if (!shot) return;
    for (const tab of tabs) {
      const selected = tab.dataset.shot === name;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
      if (selected && focus) tab.focus();
    }
    urlLabel.textContent = shot.url;
    const swap = () => {
      image.width = shot.width;
      image.height = shot.height;
      image.src = `img/screenshot-${name}.png`;
      image.alt = tabs.find((tab) => tab.dataset.shot === name).textContent;
    };
    if (reduced) {
      swap();
      return;
    }
    image.classList.add("swap");
    setTimeout(() => {
      swap();
      const done = () => image.classList.remove("swap");
      if (image.complete) requestAnimationFrame(done);
      else image.addEventListener("load", done, { once: true });
    }, 220);
  }
  for (const tab of tabs) {
    tab.addEventListener("click", () => selectShot(tab.dataset.shot, false));
    tab.addEventListener("keydown", (event) => {
      const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
      if (!step) return;
      event.preventDefault();
      const at = tabs.indexOf(tab);
      selectShot(tabs[(at + step + tabs.length) % tabs.length].dataset.shot, true);
    });
  }
  selectShot("newtab", false);
  // Preloaded once the page is idle, so that a tab switches at once.
  window.addEventListener("load", () => {
    setTimeout(() => {
      for (const name of Object.keys(shots)) new Image().src = `img/screenshot-${name}.png`;
    }, 1200);
  });

  // ------------------------------------------------------ latest release --

  let release = null;

  function formatSize(bytes) {
    const units = dictionaries[lang].sizeUnits;
    let value = bytes;
    let unit = 0;
    while (value >= 1024 && unit < units.length - 1) {
      value /= 1024;
      unit += 1;
    }
    return `${value.toLocaleString(lang, { maximumFractionDigits: value >= 10 ? 0 : 1 })} ${units[unit]}`;
  }

  function showRelease() {
    if (!release) return;
    const version = String(release.tag_name || "").replace(/^v/, "");
    const assets = Array.isArray(release.assets) ? release.assets : [];
    const installer = assets.find((asset) => /setup\.exe$/i.test(asset.name));
    const portable = assets.find((asset) => asset.name === "velocity.exe");
    const sums = assets.find((asset) => /^SHA256SUMS/i.test(asset.name));
    const date = release.published_at ? new Date(release.published_at).toLocaleDateString(lang, { day: "numeric", month: "long", year: "numeric" }) : "";
    for (const node of document.querySelectorAll(".release-version")) node.textContent = version;
    for (const node of document.querySelectorAll(".release-date")) node.textContent = date ? dictionaries[lang].released(date) : "";
    for (const node of document.querySelectorAll(".release-line")) node.textContent = `v${version}${installer ? ` · ${formatSize(installer.size)}` : ""}`;
    if (installer) {
      for (const link of document.querySelectorAll(".download-installer")) link.href = installer.browser_download_url;
      for (const node of document.querySelectorAll(".installer-meta")) node.textContent = `${installer.name} · ${formatSize(installer.size)}`;
      for (const node of document.querySelectorAll(".installer-size")) node.textContent = `≈ ${formatSize(installer.size)}`;
    }
    if (portable) {
      for (const link of document.querySelectorAll(".download-portable")) link.href = portable.browser_download_url;
      for (const node of document.querySelectorAll(".portable-meta")) node.textContent = `velocity.exe · ${formatSize(portable.size)}`;
    }
    if (sums) for (const link of document.querySelectorAll(".sums-link")) link.href = sums.browser_download_url;
  }
  listeners.push(showRelease);

  // Without it the buttons still lead to the latest release on GitHub. What
  // GitHub said is kept for half an hour: its API answers a visitor only so
  // many times an hour.
  const CACHE_KEY = "velocity-site-release";
  const CACHE_MS = 30 * 60 * 1000;
  const keep = (data) => {
    try {
      const { tag_name, published_at, assets } = data;
      const slim = (assets || []).map(({ name, size, browser_download_url }) => ({ name, size, browser_download_url }));
      localStorage.setItem(CACHE_KEY, JSON.stringify({ at: Date.now(), data: { tag_name, published_at, assets: slim } }));
    } catch {
      // Not kept: asked again next time.
    }
  };
  let cached = null;
  try {
    cached = JSON.parse(localStorage.getItem(CACHE_KEY) || "null");
  } catch {
    cached = null;
  }
  if (cached && cached.data && cached.data.tag_name) {
    release = cached.data;
    showRelease();
  }
  if (!cached || Date.now() - cached.at > CACHE_MS) {
    fetch(`https://api.github.com/repos/${REPO}/releases/latest`, { headers: { Accept: "application/vnd.github+json" } })
      .then((response) => (response.ok ? response.json() : null))
      .then((data) => {
        if (data && data.tag_name) {
          release = data;
          keep(data);
          showRelease();
        }
      })
      .catch(() => {});
  }

  applyLanguage(lang, false);
})();
