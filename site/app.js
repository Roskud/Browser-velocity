"use strict";

(() => {
  const REPO = "Roskud/Browser-velocity";
  const root = document.documentElement;
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const $ = selector => document.querySelector(selector);
  const all = selector => Array.from(document.querySelectorAll(selector));

  function detectLanguage() {
    const requested = new URLSearchParams(location.search).get("lang");
    if (["en", "ru"].includes(requested)) return requested;
    try {
      const saved = localStorage.getItem("velocity-site-lang");
      if (["ru", "en"].includes(saved)) return saved;
    } catch { /* Storage is optional. */ }
    for (const locale of navigator.languages || [navigator.language]) {
      if (/^(ru|uk|be|kk)\b/i.test(locale)) return "ru";
      if (/^en\b/i.test(locale)) return "en";
    }
    return "en";
  }

  let lang = detectLanguage();
  const local = (ru, en) => lang === "ru" ? ru : en;
  const translated = all("[data-en]").map(node => [node, node.textContent]);
  const labels = all("[data-label]").map(node => [node, node.getAttribute("aria-label")]);
  const title = document.title;
  const description = $('meta[name="description"]');
  const summary = description.content;

  function applyLanguage() {
    root.lang = lang;
    document.title = local(title, "Velocity Browser — VPN for a single tab");
    description.content = local(summary, "A free browser for Windows. Set a VPN and volume per tab and save rules for individual sites. Bring your own server or subscription.");
    for (const [node, text] of translated) node.textContent = local(text, node.dataset.en);
    for (const [node, text] of labels) node.setAttribute("aria-label", local(text, node.dataset.label));
    $("#lang span").textContent = lang.toUpperCase();
    $("#lang").setAttribute("aria-label", local("Switch to English", "Переключить на русский"));
    $("#lang").title = local("English", "Русский");
    for (const light of all(".lights button")) light.title = light.getAttribute("aria-label");
    renderDemo();
    renderRules();
    findTabs();
    calculate();
    selectShot(shot, false);
    showRelease();
  }

  $("#lang").onclick = () => {
    lang = local("en", "ru");
    try { localStorage.setItem("velocity-site-lang", lang); } catch { /* Page only. */ }
    if (new URLSearchParams(location.search).has("lang") && location.protocol !== "file:") {
      const url = new URL(location.href);
      url.searchParams.set("lang", lang);
      history.replaceState(null, "", url);
    }
    applyLanguage();
  };

  const mast = $(".mast");
  const menu = $("#menu");
  function setMenu(open) {
    mast.classList.toggle("open", open);
    menu.setAttribute("aria-expanded", String(open));
  }
  menu.onclick = () => {
    const open = !mast.classList.contains("open");
    setMenu(open);
    if (open) $("#nav-links a").focus({ preventScroll: true });
  };
  document.addEventListener("click", event => {
    if (!menu.contains(event.target)) setMenu(false);
  });
  document.addEventListener("keydown", event => {
    if (event.key === "Escape" && mast.classList.contains("open")) {
      setMenu(false);
      menu.focus();
    }
  });
  mast.addEventListener("focusout", event => {
    if (!mast.contains(event.relatedTarget)) setMenu(false);
  });
  const updateMast = () => mast.classList.toggle("stuck", scrollY > 8);
  addEventListener("scroll", updateMast, { passive: true });
  updateMast();

  if ("IntersectionObserver" in window) {
    const links = all("#nav-links a");
    const atReadingLine = new IntersectionObserver(entries => {
      for (const entry of entries) {
        const link = links.find(item => item.hash === "#" + entry.target.id);
        if (entry.isIntersecting) link.setAttribute("aria-current", "location");
        else link.removeAttribute("aria-current");
      }
    }, { rootMargin: "-25% 0px -65% 0px" });
    for (const link of links) atReadingLine.observe($(link.hash));
  }

  // Light follows the pointer only over the glass. No idle animation loop.
  const hero = $(".hero");
  const sea = $(".sea");
  if (!reduced && matchMedia("(pointer:fine)").matches) {
    let frame = 0;
    hero.addEventListener("pointermove", e => {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        const rect = sea.getBoundingClientRect();
        const x = ((e.clientX - rect.left) / rect.width - .20) / .60;
        const y = ((e.clientY - rect.top) / rect.height - .08) / .72;
        hero.classList.toggle("lit", x > 0 && x < 1 && y > 0 && y < 1);
        sea.style.setProperty("--x", x * 100 + "%");
        sea.style.setProperty("--y", y * 100 + "%");
      });
    });
    hero.onpointerleave = () => {
      cancelAnimationFrame(frame);
      frame = 0;
      hero.classList.remove("lit");
    };
  }
  const lights = all(".lights button");
  for (const light of lights) light.onclick = () => {
    if (light.getAttribute("aria-pressed") === "true") return;
    root.dataset.tone = light.dataset.tone;
    if (!reduced) {
      const wake = document.createElement("i");
      wake.className = "wake";
      wake.onanimationend = () => wake.remove();
      sea.append(wake);
    }
    for (const other of lights) other.setAttribute("aria-pressed", String(light === other));
  };

  // Sample data only. No websites are embedded and no traffic is redirected.
  const defaults = [
    { host: "youtube.com", server: "de", volume: 100 },
    { host: "mail.google.com", server: "direct", volume: 0 },
    { host: "open.spotify.com", server: "nl", volume: 45 },
  ];
  const demos = defaults.map(item => ({ ...item }));
  const picker = all(".picker button");
  const servers = all("[data-server]");
  const panel = $("#panel");
  const connection = $(".connection");
  const volume = $("#vol");
  // A tiny visual meter, driven by the slider rather than an audio stream.
  const levels = $(".levels");
  for (let i = 0; i < 36; i++) {
    const bar = document.createElement("i");
    bar.style.height = (8 + 24 * Math.abs(Math.sin(i * 7) * Math.cos(i * .15))) + "px";
    levels.append(bar);
  }
  let current = 0;
  function showPanel(open) {
    panel.hidden = !open;
    connection.setAttribute("aria-expanded", String(open));
  }
  function showVolume() {
    levels.style.setProperty("--level", Math.max(.03, Math.sqrt(volume.valueAsNumber / 150)));
    $("#volume output").value = volume.value + "%";
    volume.setAttribute("aria-valuetext", volume.value + "%");
  }
  function renderDemo() {
    const { host, server, volume: level } = demos[current];
    picker.forEach((button, i) => button.setAttribute("aria-pressed", String(i === current)));
    $(".location span").textContent = host;
    $(".scene").dataset.page = current;
    all(".caption").forEach((caption, i) => { caption.hidden = i !== current; });
    for (const button of servers) {
      const active = server === button.dataset.server;
      button.setAttribute("aria-pressed", String(active));
      if (active) $(".connection span").textContent = button.textContent;
    }
    $(".connection .flag").dataset.flag = server;
    connection.setAttribute("aria-label", local("Подключение", "Connection") + " · " + connection.textContent);
    volume.value = level;
    showVolume();
  }
  picker.forEach((button, i) => button.onclick = () => {
    current = i;
    showPanel(true);
    renderDemo();
  });
  for (const button of servers) button.onclick = () => {
    demos[current].server = button.dataset.server;
    renderDemo();
  };
  connection.onclick = () => showPanel(panel.hidden);
  panel.onkeydown = event => {
    if (event.key === "Escape") {
      showPanel(false);
      connection.focus();
    }
  };
  volume.oninput = () => {
    demos[current].volume = volume.valueAsNumber;
    showVolume();
  };
  $(".reset").onclick = () => {
    demos[current] = { ...defaults[current] };
    renderDemo();
  };

  const tools = all(".tools details");
  const samples = all(".sample");
  const workarea = $(".workarea");
  const narrow = matchMedia("(max-width: 740px)");
  function positionExample(index) {
    const parent = narrow.matches ? tools[index] : $(".workbench");
    if (workarea.parentElement !== parent) parent.append(workarea);
  }
  narrow.addEventListener("change", () => positionExample(Math.max(0, tools.findIndex(tool => tool.open))));
  function openTool(index) {
    positionExample(index);
    tools.forEach((tool, i) => { tool.open = i === index; });
    samples.forEach((sample, i) => { sample.hidden = i !== index; });
    $(".counter").textContent = "0" + (index + 1) + " / 04";
  }
  tools.forEach((tool, i) => {
    tool.querySelector("summary").onclick = event => {
      event.preventDefault();
      if (tool.open) return;
      openTool(i);
      if (narrow.matches) tool.scrollIntoView({ block: "start" });
    };
  });
  function followExample() {
    const index = tools.findIndex(tool => "#" + tool.id === location.hash);
    if (index >= 0) openTool(index);
    if (location.hash === "#volume") showPanel(true);
  }
  addEventListener("hashchange", followExample);
  openTool(0);
  followExample();

  const lock = $(".lock input");
  function renderRules() {
    const names = { vpn: "VPN", direct: local("Напрямую", "Direct"), block: local("Блокировать", "Block") };
    for (const button of all(".rule button")) {
      const host = button.parentElement.querySelector("span").textContent;
      button.textContent = names[button.dataset.route];
      button.setAttribute("aria-label", host + " · " + button.textContent + local(". Сменить маршрут", ". Change route"));
    }
    $(".lock-result").textContent = lock.checked
      ? local("При сбое VPN сайт не откроется напрямую.", "If the VPN fails, the site will not connect directly.")
      : local("При сбое VPN возможно прямое подключение.", "If the VPN fails, the site may connect directly.");
  }
  for (const button of all(".rule button")) button.onclick = () => {
    button.dataset.route = { vpn: "direct", direct: "block", block: "vpn" }[button.dataset.route];
    renderRules();
  };
  lock.onchange = renderRules;

  const query = $(".finder input");
  const results = $(".results");
  function findTabs() {
    const sources = local(["Открыта", "Недавно закрыта", "История", "Закладка"], ["Open", "Recently closed", "History", "Bookmark"]);
    query.placeholder = local("гтхб", "gthb");
    const letters = query.value.toLowerCase().replace(/\s/g, "");
    results.replaceChildren();
    ["GitHub гитхаб", "YouTube ютуб", "Wikipedia википедия", "Rust"].forEach((name, i) => {
      let pos = 0;
      for (const c of name.toLowerCase()) if (c === letters[pos]) pos++;
      if (pos !== letters.length) return;
      const row = document.createElement("div");
      const note = document.createElement("small");
      note.textContent = sources[i];
      row.append(name.split(" ")[0], note);
      results.append(row);
    });
    if (!results.childElementCount) results.textContent = local("Совпадений нет", "No matches");
  }
  query.oninput = findTabs;
  const examples = all(".math button");
  let example = 0;
  function calculate() {
    examples.forEach((button, i) => button.setAttribute("aria-pressed", String(i === example)));
    $(".result").value = ["500", "20 °C", local("5 000 м", "5,000 m")][example];
  }
  examples.forEach((button, i) => button.onclick = () => {
    example = i;
    calculate();
  });
  for (const toggle of all(".switch, .shortcuts button")) toggle.onclick = () => {
    const pressed = toggle.getAttribute("aria-pressed") !== "true";
    toggle.setAttribute("aria-pressed", String(pressed));
    if (toggle.matches(".shortcuts button")) toggle.textContent = pressed ? "W" : "+";
  };

  // The Pages build gives the script and its screenshots the same revision.
  const revision = new URL(document.currentScript.src).search;
  const shots = {
    newtab: ["Выберите город, валюты и сайты для быстрого доступа.", "Pick a city, currencies and shortcuts to your favourite sites."],
    proxy: ["Сравните задержку и добавьте сервер в избранное.", "Compare latency and save a server to your favourites."],
    countries: ["Выберите страну или откройте список отдельных серверов.", "Choose a country or browse individual servers."],
    search: ["Найдите вкладку, закладку или страницу из истории.", "Search tabs, bookmarks and your browsing history."],
    rules: ["Укажите адрес и проверьте, через какой сервер откроется сайт.", "Enter an address to see which server the site will use."],
    privacy: ["Проверьте подключение и настройте разрешения сайтов.", "Check your connection and manage site permissions."],
    extensions: ["Выберите, какие расширения показывать на панели.", "Choose which extensions appear on the toolbar."],
    settings: ["Смените тему, цвет и размер элементов интерфейса.", "Change the theme, accent colour and spacing."],
    performance: ["Посмотрите, сколько памяти используют процессы браузера.", "See how much memory browser processes use."],
  };
  const seg = document.querySelector(".seg");
  const image = document.querySelector(".gallery-img");
  const shotName = name => $("#shot-" + name + " span").textContent;
  const tabs = [...seg.querySelectorAll("button")];
  for (const tab of tabs) {
    const thumbnail = document.createElement("img");
    thumbnail.alt = "";
    thumbnail.loading = "lazy";
    thumbnail.src = `img/screenshot-${tab.dataset.shot}.png${revision}`;
    tab.prepend(thumbnail);
  }
  let shot = "newtab";
  function selectShot(name, focus) {
    if (!shots[name]) return;
    shot = name;
    for (const tab of tabs) {
      const selected = tab.dataset.shot === name;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
      if (selected && focus) tab.focus();
    }
    document.querySelector(".gallery-preview").setAttribute("aria-labelledby", "shot-" + name);
    const [ruNote, enNote] = shots[name];
    document.querySelector(".shot-note").textContent = lang === "ru" ? ruNote : enNote;
    const url = `img/screenshot-${name}.png${revision}`;
    image.alt = shotName(name);
    const counter = document.createElement("small");
    counter.textContent = (tabs.findIndex(tab => tab.dataset.shot === name) + 1) + " / " + tabs.length;
    document.querySelector(".shot-current").replaceChildren(image.alt, counter);
    const changed = image.getAttribute("src") !== url;
    if (changed) image.src = url;
    if (viewer.open) showLarge();
    if (!changed) return;
    for (const link of document.querySelectorAll(".frame-body, .full-size")) link.href = url;
    if (!reduced) image.animate([{ opacity: 0.3, transform: "scale(.985)" }, { opacity: 1, transform: "scale(1)" }], { duration: 280 });
  }
  function moveShot(step, focus) {
    const index = tabs.findIndex(tab => tab.dataset.shot === shot);
    selectShot(tabs[(index + step + tabs.length) % tabs.length].dataset.shot, focus);
  }
  for (const tab of tabs) {
    tab.addEventListener("click", () => selectShot(tab.dataset.shot, false));
    tab.addEventListener("keydown", (event) => {
      const step = { ArrowRight: 1, ArrowLeft: -1, ArrowUp: -1, ArrowDown: 1 }[event.key];
      if (!step) return;
      event.preventDefault();
      moveShot(step, true);
    });
  }
  document.querySelector(".shot-controls .previous").onclick = () => moveShot(-1, false);
  document.querySelector(".shot-controls .next").onclick = () => moveShot(1, false);
  // Keep the large view and the inline gallery on the same screenshot.
  const viewer = document.querySelector(".viewer");
  const stage = viewer.querySelector(".viewer-stage");
  const large = viewer.querySelector(".viewer-image");
  const zoom = viewer.querySelector(".viewer-zoom");
  const dots = tabs.map((tab) => {
    const dot = document.createElement("button");
    dot.type = "button";
    dot.append(tab.querySelector("img").cloneNode());
    dot.addEventListener("click", () => selectShot(tab.dataset.shot, false));
    viewer.querySelector(".viewer-dots").append(dot);
    return dot;
  });

  function setZoom(on, x = 0.5, y = 0.5) {
    zoom.setAttribute("aria-pressed", String(on));
    stage.classList.toggle("zoomed", on);
    if (!on) return;
    stage.scrollLeft = large.offsetWidth * x - stage.clientWidth / 2;
    stage.scrollTop = large.offsetHeight * y - stage.clientHeight / 2;
  }
  function showLarge() {
    setZoom(false);
    const position = tabs.findIndex(tab => tab.dataset.shot === shot);
    viewer.querySelector("#viewer-title").textContent = image.alt;
    viewer.querySelector(".viewer-index").textContent = `${position + 1} / ${tabs.length}`;
    dots.forEach((dot, i) => {
      dot.setAttribute("aria-label", shotName(tabs[i].dataset.shot));
      dot.setAttribute("aria-current", String(i === position));
    });
    viewer.querySelector(".viewer-caption").textContent = document.querySelector(".shot-note").textContent;
    large.alt = image.alt;
    large.src = image.src;
    if (!reduced) large.animate([{opacity: .45, scale: ".985"}, {opacity: 1, scale: "1"}], {duration: 210});
  }
  for (const link of all(".frame-body, .full-size, .example-link")) {
    if (!viewer.showModal) break;
    link.setAttribute("aria-haspopup", "dialog");
    link.addEventListener("click", event => {
      if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || event.button) return;
      event.preventDefault();
      if (link.dataset.slide) selectShot(link.dataset.slide, false);
      showLarge();
      viewer.showModal();
    });
  }
  viewer.querySelector(".viewer-close").onclick = () => viewer.close();
  viewer.querySelector(".viewer-prev").onclick = () => moveShot(-1, false);
  viewer.querySelector(".viewer-next").onclick = () => moveShot(1, false);
  zoom.onclick = () => setZoom(!stage.classList.contains("zoomed"));
  viewer.addEventListener("keydown", event => {
    if (event.altKey || event.metaKey || event.ctrlKey) return;
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      if (stage.classList.contains("zoomed") && event.target === stage) return;
      moveShot(event.key === "ArrowLeft" ? -1 : 1, false);
    } else if (event.key === "+" || event.key === "=" || event.key === "-") {
      setZoom(event.key !== "-");
    } else return;
    event.preventDefault();
  });
  viewer.addEventListener("click", event => {
    if (event.target === viewer || event.target === stage) viewer.close();
  });
  large.addEventListener("click", event => {
    const rect = large.getBoundingClientRect();
    setZoom(!stage.classList.contains("zoomed"), (event.clientX - rect.left) / rect.width,
            (event.clientY - rect.top) / rect.height);
  });

  // One-finger swipes change slides. At higher magnification the image
  // scrolls natively on touchscreens and can be dragged with the mouse.
  function enableSwipe(target) {
    let drag;
    let suppressClick = false;
    target.addEventListener("pointerdown", event => {
      drag = null;
      suppressClick = false;
      if (!event.isPrimary || event.button !== 0 || event.ctrlKey || event.metaKey) return;
      const pan = target === large && stage.classList.contains("zoomed");
      if (pan && event.pointerType === "touch") return;
      drag = { x: event.clientX, y: event.clientY, pan, left: stage.scrollLeft, top: stage.scrollTop };
      target.setPointerCapture(event.pointerId);
    });
    target.addEventListener("pointermove", event => {
      if (!drag) return;
      const dx = event.clientX - drag.x, dy = event.clientY - drag.y;
      if (Math.hypot(dx, dy) > 8) suppressClick = true;
      if (drag.pan) stage.scrollTo(drag.left - dx, drag.top - dy);
    });
    target.addEventListener("pointerup", event => {
      if (!drag) return;
      const dx = event.clientX - drag.x, dy = event.clientY - drag.y;
      if (!drag.pan && Math.abs(dx) > Math.max(42, Math.abs(dy) * 1.6)) {
        suppressClick = true;
        moveShot(dx < 0 ? 1 : -1, false);
      }
      drag = null;
    });
    target.addEventListener("pointercancel", () => { drag = null; });
    target.addEventListener("click", event => {
      if (suppressClick && event.detail) {
        event.preventDefault();
        event.stopImmediatePropagation();
      }
      suppressClick = false;
    }, true);
  }
  enableSwipe(image);
  enableSwipe(large);
  seg.setAttribute("aria-orientation", "vertical");

  // Keep the GitHub release links usable if the API is unavailable.
  const repoURL = "https://github.com/" + REPO;
  const cacheKey = "velocity-site-release-3";
  let release = null;
  function showRelease() {
    if (!release || typeof release.tag_name !== "string" || !Array.isArray(release.assets)) return;
    const version = release.tag_name.replace(/^v/, "");
    for (const label of all(".release-version")) label.textContent = "v" + version;
    const prefix = repoURL + "/releases/download/" + encodeURIComponent(release.tag_name) + "/";
    const files = [
      [/setup\.exe$/i, ".download-installer", ".installer-meta", "EXE"],
      [/-windows-x64\.zip$/i, ".download-portable", ".portable-meta", "ZIP"],
      [/^sha256sums\.txt$/i, ".sums-link"],
    ];
    for (const [pattern, selector, meta, type] of files) {
      const file = release.assets.find(asset => asset && pattern.test(asset.name)
        && typeof asset.browser_download_url === "string" && asset.browser_download_url.startsWith(prefix));
      if (!file) continue;
      for (const link of all(selector)) link.href = file.browser_download_url;
      if (meta && file.size > 0) {
        const size = (file.size / 1048576).toLocaleString(lang, { maximumFractionDigits: 1 });
        $(meta).textContent = type + " · " + size + local(" МБ", " MB");
      }
    }
  }

  async function loadRelease() {
    try {
      const cached = JSON.parse(localStorage.getItem(cacheKey));
      if (cached?.data && Date.now() - cached.at < 30 * 60 * 1000) {
        release = cached.data;
        showRelease();
        return;
      }
    } catch { /* Storage is optional. */ }
    try {
      const response = await fetch("https://api.github.com/repos/" + REPO + "/releases/latest");
      if (!response.ok) return;
      const { tag_name, assets } = await response.json();
      release = { tag_name, assets: assets.map(({ name, size, browser_download_url }) => ({ name, size, browser_download_url })) };
      showRelease();
      localStorage.setItem(cacheKey, JSON.stringify({ at: Date.now(), data: release }));
    } catch { /* The HTML links already point to the latest release. */ }
  }

  applyLanguage();
  loadRelease();
})();
