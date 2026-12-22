// Velocity Browser - the site: language, the living background, liquid
// glass, the little demos, and the latest release.
"use strict";

(() => {
  const REPO = "Roskud/Browser-velocity";
  const root = document.documentElement;
  root.classList.add("js");
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const finePointer = window.matchMedia("(pointer: fine)").matches;

  // ------------------------------------------------------------ language --
  // Written in Russian; English replaces it. Russian for those who read it
  // (Ukrainian, Belarusian and Kazakh speakers too), unless chosen here.

  const en = {
    "strip.0": "Per-tab proxy",
    "strip.1": "Volume up to 300%",
    "strip.2": "Link previews",
    "strip.3": "Fuzzy tab search",
    "strip.4": "Inline calculations",
    "strip.5": "Per-site rules",
    "demo.choose": "Choose a tab",
    "demo.mail": "Mail",
    "demo.music": "Music",
    "find.title": "Find a tab with a few letters",
    "find.note": "Ctrl + Shift + A searches tabs, bookmarks and history. Try “gthb” or “rust”.",
    "find.label": "Search tabs",
    "calc.title": "Select text to calculate",
    "calc.note": "In Velocity, select an expression or measurement to see the result. Here, choose an example.",
    title: "Velocity Browser — a Windows browser with built-in VPN and proxies",
    description: "Choose VPN for one tab, adjust volume up to 300% and preview links in place. Free for Windows 10 and 11.",
    "nav.inside": "Inside",
    "nav.vpn": "VPN",
    "nav.screens": "Screenshots",
    "nav.faq": "FAQ",
    "nav.download": "Download",
    "hero.badge": "What's new in this version",
    "hero.l1": "VPN for",
    "hero.l2": "one tab",
    "hero.lead": "Use your own server for YouTube and connect directly to your email. Save a rule to use the same connection next time.",
    "hero.cta": "Download for Windows",
    "hero.cta_sub": "latest version",
    "hero.demo": "Try the demo",
    "hero.demo_sub": "right on this page",
    "hero.meta": "Free · Windows 10 and 11 · x64",
    "float.rule": "youtube.com → VPN",
    "float.left": "27 days left",
    "float.blocked": "trackers blocked",
    "inside.title": "Try it here",
    "inside.lead": "Set the server and volume, then switch tabs. This demo leaves your connection unchanged.",
    "b.servers.t": "Tab connection",
    "b.servers.d": "In Velocity, right-click a tab and choose its proxy. Here, just pick a server.",
    "b.servers.via": "Selected",
    "srv.de": "Germany",
    "srv.nl": "Netherlands",
    "srv.fi": "Finland",
    "srv.direct": "Direct",
    "srv.direct_d": "no proxy",
    "b.sub.t": "How much data is left?",
    "b.sub.d": "When your provider shares usage and expiry, both appear next to your server.",
    "b.sub.days": "days left",
    "b.sub.updated": "updated just now",
    "b.sub.keys": "3 keys · 1 new",
    "b.vol.t": "Tab volume up to 300%",
    "b.kill.t": "If the server goes offline",
    "b.kill.label": "Mandatory proxy",
    "b.kill.on": "Sites that require this proxy will wait until it reconnects.",
    "b.kill.off": "Proxy down — sites would go out directly, and you're told.",
    "b.rules.t": "Choose which sites use VPN",
    "b.rules.d": "Choose a server or a group with automatic failover for each site. Try the button next to an address.",
    "b.rules.direct": "direct",
    "b.rules.block": "block",
    "b.import.t": "Bring your bookmarks",
    "b.import.d": "Choose a browser to import from.",
    "b.import.yandex": "Yandex Browser",
    "b.theme.t": "Your look",
    "b.theme.d": "Dark, light or as Windows. Six accents.",
    "b.theme.flip": "Switch theme",
    "b.tabs.t": "Tabs fall asleep",
    "b.tabs.d": "Background tabs can free up memory. You choose how long they wait.",
    "b.tabs.group": "Tabs",
    "b.start.add": "Add a site",
    "b.ext.t": "Chrome and Edge extensions",
    "b.ext.d": "From the Chrome Web Store and Edge Add-ons — permissions shown first.",
    "b.start.t": "Shortcuts and widgets",
    "b.start.d": "Add your favourite sites, the weather, exchange rates or a note.",
    "vpn.title": "Connect your own VPN",
    "vpn.s1.t": "Open the proxy manager",
    "vpn.s1.d": "Press Alt + P and paste your key or subscription link. Your VPN provider supplies the servers.",
    "vpn.s2.t": "Pick a server",
    "vpn.s2.d": "Check which servers are available and add your favourites to the quick menu.",
    "vpn.s3.t": "Save a rule for a site",
    "vpn.s3.d": "Use the built-in address lists for YouTube, Discord or ChatGPT. Your rules survive subscription updates.",
    "demo.facts": "27 days left · 259 MB of ∞ · 3 keys",
    "demo.refresh": "Update",
    "demo.left": "⏱ 27 days left · 259 MB of ∞",
    "demo.new": "new",
    "screens.title": "Inside Velocity",
    "shot.rules": "Site rules",
    "shot.prev": "Previous screenshot",
    "shot.next": "Next screenshot",
    "shot.zoom": "Full size",
    "shot.newtab": "New tab",
    "shot.proxy": "Proxies",
    "shot.privacy": "Privacy",
    "shot.extensions": "Extensions",
    "shot.settings": "Settings",
    "shot.performance": "Performance",
    "honest.title": "What sites can see",
    "honest.text": "A site sees the address of your chosen server. Signing in or keeping cookies can still identify you.",
    "dl.loading": "The latest version on GitHub",
    "dl.installer": "Installer",
    "dl.portable": "Portable version",
    "dl.sums": "SHA256",
    "dl.all": "All versions",
    "dl.changes": "What's new",
    "dl.github": "Source code",
    "dl.s1.t": "Download the installer",
    "dl.s1.d": "For Windows 10 and 11 (x64). If you chose ZIP, extract the entire archive and run velocity.exe.",
    "dl.s2.t": "Check the download",
    "dl.s2.d": "If Windows warns about an unknown publisher, check the file against SHA256SUMS.txt on the release page.",
    "dl.s3.t": "Take the short setup",
    "dl.s3.d": "On the first start a wizard offers a theme and the basic connection settings — skip it and come back any time.",
    "faq.title": "Questions",
    "faq.q1": "Is it free?",
    "faq.a1": "Yes. Velocity is free and its source code is on GitHub. Proxies and VPN keys are your own — the browser sells no subscriptions.",
    "faq.country": "Can I choose a country instead of a server?",
    "faq.countryAnswer": "Yes. If your subscription labels servers by country, pick a country in the proxy menu. Velocity checks its servers and selects the available one with the lowest latency. If it fails, Velocity tries another server in the same country and subscription. You can still pick a server manually in Proxy Manager.",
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
    "faq.a6": "The main release is for Windows 10 and 11 (x64).",
    "faq.q7": "Does Velocity collect data about me?",
    "faq.a7":
      "No: the browser has no telemetry and no usage statistics. On its own it only goes online to look for a new version on GitHub and to refresh your subscriptions; page translation, leak checks, extension stores and an error report — only when you ask, and you see the whole report before it goes. The background services of Chromium that go online on their own are turned off in Velocity.",
    "faq.q8": "Do DNS lookups or WebRTC leak around the VPN?",
    "faq.a8": "Mandatory proxy mode restricts DNS and WebRTC. Check your connection on the Privacy page.",
    "faq.q9": "Where are my passwords kept?",
    "faq.a9":
      "Only on your computer, in the browser's profile, encrypted by Windows: only your Windows account can read them. They are sent nowhere, and a site gets a password only after you picked the sign-in yourself.",
    "footer.source": "Source code on GitHub",
    "footer.issues": "Report a problem",
    "footer.notices": "Third-party components",
    released: (date) => `Released ${date}`,
    sizeUnits: ["B", "KB", "MB", "GB"],
    servers: { de: "Germany", nl: "Netherlands", fi: "Finland", direct: "direct connection" },
    routeLabel: (host, route) => `${host} → ${route}. Change the road`,
    tabLabel: (number, live) => `Tab ${number}: ${live ? "open" : "asleep"}`,
    imported: (from) => `Done: ${from.join(", ")} — bookmarks, history and sign-ins are here.`,
  };

  const ru = {
    title: document.title,
    description: document.querySelector('meta[name="description"]').content,
    released: (date) => `Опубликована ${date}`,
    sizeUnits: ["Б", "КБ", "МБ", "ГБ"],
    servers: { de: "Германия", nl: "Нидерланды", fi: "Финляндия", direct: "прямое подключение" },
    "b.kill.off": "Прокси упал — сайты пойдут напрямую, и браузер об этом скажет.",
    "b.rules.direct": "напрямую",
    "b.rules.block": "блок",
    "b.tabs.group": "Вкладки",
    routeLabel: (host, route) => `${host} → ${route}. Сменить путь`,
    tabLabel: (number, live) => `Вкладка ${number}: ${live ? "открыта" : "спит"}`,
    imported: (from) => `Готово: ${from.join(", ")} — закладки, история и входы на месте.`,
  };
  for (const node of document.querySelectorAll("[data-i18n]")) {
    if (!(node.dataset.i18n in ru)) ru[node.dataset.i18n] = node.textContent;
  }
  for (const node of document.querySelectorAll("[data-i18n-label]")) {
    if (!(node.dataset.i18nLabel in ru)) ru[node.dataset.i18nLabel] = node.getAttribute("aria-label");
  }
  const dictionaries = { ru, en };
  const RUSSIAN_READERS = ["ru", "uk", "be", "kk"];

  function detectLanguage() {
    const asked = new URLSearchParams(location.search).get("lang");
    if (asked && dictionaries[asked]) return asked;
    try {
      const saved = localStorage.getItem("velocity-site-lang");
      if (saved && dictionaries[saved]) return saved;
    } catch {
      // Storage may be off; the visitor's languages decide.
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
  const t = (key) => dictionaries[lang][key];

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
    for (const node of document.querySelectorAll("[data-i18n-label]")) {
      const text = dict[node.dataset.i18nLabel];
      if (typeof text === "string") node.setAttribute("aria-label", text);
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
        // Not remembered.
      }
    }
    for (const listener of listeners) listener();
  }
  for (const button of document.querySelectorAll(".lang button")) {
    button.addEventListener("click", () => applyLanguage(button.dataset.lang, true));
  }

  // ---------------------------------------------------- living background --
  // A flowing field in the logo's colours, with a ribbon of light like the
  // road through its V. Drawn small and stretched: it is soft anyway.

  const canvas = document.querySelector(".bg");
  (function background() {
    const gl = canvas.getContext("webgl", { antialias: false, alpha: false, powerPreference: "low-power" });
    if (!gl) return;
    const vertex = "attribute vec2 p;void main(){gl_Position=vec4(p,0.,1.);}";
    const fragment = `
precision mediump float;
uniform vec2 res; uniform float time; uniform vec2 mouse; uniform float scroll;
float hash(vec2 p){return fract(sin(dot(p,vec2(127.1,311.7)))*43758.5453);}
float noise(vec2 p){vec2 i=floor(p),f=fract(p);vec2 u=f*f*(3.-2.*f);
  return mix(mix(hash(i),hash(i+vec2(1,0)),u.x),mix(hash(i+vec2(0,1)),hash(i+vec2(1,1)),u.x),u.y);}
float fbm(vec2 p){float v=0.,a=.5;for(int i=0;i<5;i++){v+=a*noise(p);p=p*2.03+vec2(1.7,9.2);a*=.5;}return v;}
void main(){
  vec2 uv=gl_FragCoord.xy/res; vec2 p=(gl_FragCoord.xy-.5*res)/res.y;
  float t=time*.045;
  p.y+=scroll*.35;
  p+=(mouse-.5)*.08;
  vec2 q=vec2(fbm(p*1.3+vec2(0.,t)),fbm(p*1.3+vec2(5.2,1.3)-t));
  vec2 w=vec2(fbm(p*1.5+2.2*q+vec2(1.7,9.2)+t*1.4),fbm(p*1.5+2.2*q+vec2(8.3,2.8)-t));
  float f=fbm(p*1.15+2.6*w);
  vec3 ink=vec3(.024,.032,.098);
  vec3 cyan=vec3(.12,.9,1.),blue=vec3(.18,.42,1.),indigo=vec3(.27,.19,1.),violet=vec3(.55,.18,1.),magenta=vec3(.84,.3,1.);
  vec3 col=mix(blue,violet,smoothstep(.2,.9,w.x));
  col=mix(col,cyan,smoothstep(.45,.95,q.y)*.8);
  col=mix(col,magenta,smoothstep(.55,1.,w.y)*.55);
  col=mix(col,indigo,smoothstep(.6,1.,q.x)*.4);
  float glow=smoothstep(.32,.92,f);
  vec3 c=mix(ink,col,glow*.78);
  // the ribbon of light
  float y=.18*sin(p.x*1.6+t*7.)+.08*sin(p.x*3.7-t*5.)-.05;
  float d=abs(p.y-y);
  float ribbon=exp(-d*d*900.)*.55+exp(-d*d*60.)*.18;
  ribbon*=smoothstep(-1.3,-.2,p.x)*smoothstep(1.6,.4,p.x);
  c+=ribbon*mix(cyan,vec3(1.),.5);
  // depth: darker at the edges and further down the page
  c*=.55+.45*smoothstep(1.6,.15,length(p*vec2(.8,1.)));
  c*=1.-.25*smoothstep(.0,1.,scroll);
  gl_FragColor=vec4(c,1.);
}`;
    const compile = (type, source) => {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      return gl.getShaderParameter(shader, gl.COMPILE_STATUS) ? shader : null;
    };
    const vs = compile(gl.VERTEX_SHADER, vertex);
    const fs = compile(gl.FRAGMENT_SHADER, fragment);
    if (!vs || !fs) return;
    const program = gl.createProgram();
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return;
    gl.useProgram(program);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    const location = gl.getAttribLocation(program, "p");
    gl.enableVertexAttribArray(location);
    gl.vertexAttribPointer(location, 2, gl.FLOAT, false, 0, 0);
    const uRes = gl.getUniformLocation(program, "res");
    const uTime = gl.getUniformLocation(program, "time");
    const uMouse = gl.getUniformLocation(program, "mouse");
    const uScroll = gl.getUniformLocation(program, "scroll");
    const mouse = { x: 0.5, y: 0.5, tx: 0.5, ty: 0.5 };
    const SCALE = 0.42;
    const resize = () => {
      canvas.width = Math.max(1, Math.round(innerWidth * SCALE));
      canvas.height = Math.max(1, Math.round(innerHeight * SCALE));
      gl.viewport(0, 0, canvas.width, canvas.height);
    };
    resize();
    addEventListener("resize", () => {
      resize();
      if (reduced) requestAnimationFrame(frame);
    });
    addEventListener(
      "pointermove",
      (event) => {
        mouse.tx = event.clientX / innerWidth;
        mouse.ty = 1 - event.clientY / innerHeight;
      },
      { passive: true }
    );
    const started = performance.now();
    let last = 0;
    const frame = (now) => {
      if (!reduced) requestAnimationFrame(frame);
      if (document.hidden || (!reduced && now - last < 33)) return;
      last = now;
      mouse.x += (mouse.tx - mouse.x) * 0.05;
      mouse.y += (mouse.ty - mouse.y) * 0.05;
      const scroll = Math.min(1, scrollY / Math.max(1, document.body.scrollHeight - innerHeight));
      gl.uniform2f(uRes, canvas.width, canvas.height);
      gl.uniform1f(uTime, reduced ? 40 : (now - started) / 1000 + 40);
      gl.uniform2f(uMouse, mouse.x, mouse.y);
      gl.uniform1f(uScroll, scroll);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    };
    if (reduced) document.addEventListener("visibilitychange", () => {
      if (!document.hidden) requestAnimationFrame(frame);
    });
    requestAnimationFrame((now) => {
      frame(now + 40);
      canvas.classList.add("ready");
    });
  })();

  // ----------------------------------------------------------- liquid glass --
  // In Chromium the edge of a glass surface bends what is behind it: a
  // displacement map made for the surface's own size and corners, used by
  // an SVG filter in its backdrop-filter. Elsewhere the glass stays frosted.

  const chromium = !!(navigator.userAgentData && navigator.userAgentData.brands && navigator.userAgentData.brands.some((brand) => /Chromium|Chrome|Edge/.test(brand.brand)));
  const SVGNS = "http://www.w3.org/2000/svg";
  const defs = document.querySelector(".svg-defs defs");
  let filterSeq = 0;

  function displacementMap(width, height, radius, bezel) {
    const scale = Math.min(1, 220 / Math.max(width, height));
    const W = Math.max(8, Math.round(width * scale));
    const H = Math.max(8, Math.round(height * scale));
    const r = Math.min(radius * scale, W / 2, H / 2);
    const b = Math.max(2, bezel * scale);
    const map = document.createElement("canvas");
    map.width = W;
    map.height = H;
    const context = map.getContext("2d");
    const image = context.createImageData(W, H);
    const data = image.data;
    for (let y = 0; y < H; y += 1) {
      for (let x = 0; x < W; x += 1) {
        const px = x + 0.5 - W / 2;
        const py = y + 0.5 - H / 2;
        const qx = Math.abs(px) - (W / 2 - r);
        const qy = Math.abs(py) - (H / 2 - r);
        let distance;
        let nx;
        let ny;
        if (qx > 0 && qy > 0) {
          const length = Math.hypot(qx, qy) || 1;
          distance = r - length;
          nx = qx / length;
          ny = qy / length;
        } else if (qx > qy) {
          distance = r - qx;
          nx = 1;
          ny = 0;
        } else {
          distance = r - qy;
          nx = 0;
          ny = 1;
        }
        nx *= Math.sign(px) || 1;
        ny *= Math.sign(py) || 1;
        const edge = Math.max(0, Math.min(1, 1 - distance / b));
        const strength = edge * edge * (3 - 2 * edge);
        const index = (y * W + x) * 4;
        data[index] = 128 + nx * strength * 127;
        data[index + 1] = 128 + ny * strength * 127;
        data[index + 2] = 128;
        data[index + 3] = 255;
      }
    }
    context.putImageData(image, 0, 0);
    return map.toDataURL();
  }

  const LIQUID = {
    // [backdrop after the bend, depth of the bend in px, width of the bezel as a share of the smaller side]
    lens: ["blur(1.2px) saturate(1.6) brightness(1.1)", 30, 0.62],
    orb: ["blur(2px) saturate(1.8) brightness(1.06)", 60, 0.3],
    default: ["blur(5px) saturate(1.9) brightness(1.05)", 44, 0.45],
  };

  function makeLiquid(element) {
    const kind = element.dataset.liquid;
    const [after, depth, bezelShare] = LIQUID[kind] || LIQUID.default;
    const id = `lg-${(filterSeq += 1)}`;
    const filter = document.createElementNS(SVGNS, "filter");
    filter.setAttribute("id", id);
    filter.setAttribute("x", "0");
    filter.setAttribute("y", "0");
    filter.setAttribute("width", "100%");
    filter.setAttribute("height", "100%");
    filter.setAttribute("color-interpolation-filters", "sRGB");
    const image = document.createElementNS(SVGNS, "feImage");
    image.setAttribute("x", "0");
    image.setAttribute("y", "0");
    image.setAttribute("preserveAspectRatio", "none");
    image.setAttribute("result", "map");
    const displace = document.createElementNS(SVGNS, "feDisplacementMap");
    displace.setAttribute("in", "SourceGraphic");
    displace.setAttribute("in2", "map");
    displace.setAttribute("scale", String(depth));
    displace.setAttribute("xChannelSelector", "R");
    displace.setAttribute("yChannelSelector", "G");
    filter.append(image, displace);
    defs.append(filter);
    let drawn = "";
    const draw = () => {
      const box = element.getBoundingClientRect();
      const width = Math.round(box.width);
      const height = Math.round(box.height);
      if (!width || !height || `${width}x${height}` === drawn) return;
      drawn = `${width}x${height}`;
      const radius = parseFloat(getComputedStyle(element).borderTopLeftRadius) || 0;
      const bezel = Math.min(width, height) * bezelShare;
      image.setAttribute("href", displacementMap(width, height, Math.min(radius, width / 2, height / 2), bezel));
      image.setAttribute("width", String(width));
      image.setAttribute("height", String(height));
      element.style.backdropFilter = `url(#${id}) ${after}`;
    };
    draw();
    if ("ResizeObserver" in window) {
      let pending = 0;
      new ResizeObserver(() => {
        clearTimeout(pending);
        pending = setTimeout(draw, 120);
      }).observe(element);
    }
  }

  if (chromium && !reduced) {
    for (const element of document.querySelectorAll("[data-liquid]")) {
      // Coloured glass is opaque: nothing behind it to bend.
      if (element.classList.contains("btn-accent")) continue;
      makeLiquid(element);
    }
  }

  // Light that follows the pointer over glass.
  if (finePointer && !reduced) {
    for (const glass of document.querySelectorAll(".glass, .btn-glass")) {
      glass.addEventListener("pointermove", (event) => {
        const box = glass.getBoundingClientRect();
        glass.style.setProperty("--px", `${event.clientX - box.left}px`);
        glass.style.setProperty("--py", `${event.clientY - box.top}px`);
      });
    }
  }

  // Tiles lean towards the pointer, the hero's cards drift with it, and the
  // download buttons are drawn to it - with a mouse or a pen, and only
  // where motion is welcome.
  if (finePointer && !reduced) {
    for (const tile of document.querySelectorAll(".bento .tile")) {
      tile.addEventListener("pointermove", (event) => {
        const box = tile.getBoundingClientRect();
        const x = (event.clientX - box.left) / box.width - 0.5;
        const y = (event.clientY - box.top) / box.height - 0.5;
        tile.style.setProperty("--tilt", `${(-y).toFixed(3)} ${x.toFixed(3)} 0 ${(Math.hypot(x, y) * 9).toFixed(2)}deg`);
        tile.classList.add("tilting");
      });
      tile.addEventListener("pointerleave", () => {
        tile.classList.remove("tilting");
        tile.style.removeProperty("--tilt");
      });
    }

    const art = document.querySelector(".hero-art");
    const heroSection = document.querySelector(".hero");
    if (art && heroSection) {
      heroSection.addEventListener("pointermove", (event) => {
        const box = heroSection.getBoundingClientRect();
        art.style.setProperty("--hx", ((event.clientX - box.left) / box.width - 0.5).toFixed(3));
        art.style.setProperty("--hy", ((event.clientY - box.top) / box.height - 0.5).toFixed(3));
      });
      heroSection.addEventListener("pointerleave", () => {
        art.style.setProperty("--hx", "0");
        art.style.setProperty("--hy", "0");
      });
    }

    for (const button of document.querySelectorAll(".cta .btn-lg, .dock-buttons .btn-lg")) {
      button.classList.add("magnet");
      button.addEventListener("pointermove", (event) => {
        const box = button.getBoundingClientRect();
        const dx = event.clientX - (box.left + box.width / 2);
        const dy = event.clientY - (box.top + box.height / 2);
        button.style.setProperty("--pull", `${(dx * 0.12).toFixed(1)}px ${(dy * 0.22).toFixed(1)}px`);
      });
      button.addEventListener("pointerleave", () => button.style.removeProperty("--pull"));
    }
  }

  // -------------------------------------------------------------- the lens --
  // Follows the pointer over the hero; drifts on its own otherwise.

  const hero = document.querySelector(".hero");
  const lens = document.querySelector(".lens");
  if (hero && lens && !reduced) {
    const size = () => lens.offsetWidth || 190;
    const state = { x: hero.clientWidth * 0.18, y: 140, tx: 0, ty: 0, pointer: false, last: 0 };
    hero.addEventListener("pointermove", (event) => {
      const box = hero.getBoundingClientRect();
      state.tx = event.clientX - box.left - size() / 2;
      state.ty = event.clientY - box.top - size() / 2;
      state.pointer = true;
      state.last = performance.now();
    });
    hero.addEventListener("pointerleave", () => (state.pointer = false));
    const step = (now) => {
      requestAnimationFrame(step);
      if (document.hidden) return;
      if (!state.pointer || now - state.last > 4000) {
        // A slow figure of eight over the logo beside the headline: the
        // headline itself stays easy to read; the pointer may bring the
        // lens over it.
        const s = now / 5200;
        const art = hero.querySelector(".hero-art") || hero.querySelector("h1");
        const copy = art.getBoundingClientRect();
        const box = hero.getBoundingClientRect();
        state.tx = copy.left - box.left + (copy.width - size()) * (0.5 + 0.45 * Math.sin(s));
        state.ty = copy.top - box.top + (copy.height - size()) * (0.5 + 0.4 * Math.sin(s * 2));
      }
      state.x += (state.tx - state.x) * 0.08;
      state.y += (state.ty - state.y) * 0.08;
      lens.style.setProperty("--lx", `${state.x.toFixed(1)}px`);
      lens.style.setProperty("--ly", `${state.y.toFixed(1)}px`);
    };
    requestAnimationFrame(step);
  }

  // ---------------------------------------------------- reveal on scroll --

  const groups = new Map();
  for (const node of document.querySelectorAll(".rise")) {
    const parent = node.parentElement;
    const index = groups.get(parent) || 0;
    groups.set(parent, index + 1);
    node.style.setProperty("--delay", `${Math.min(index, 10) * 60}ms`);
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
    for (const node of document.querySelectorAll(".rise")) observer.observe(node);
  } else {
    for (const node of document.querySelectorAll(".rise")) revealed(node);
  }

  function countUp(node) {
    const target = Number(node.dataset.count) || 0;
    if (node.dataset.counting) return;
    node.dataset.counting = "1";
    if (reduced) {
      node.textContent = target.toLocaleString(lang);
      return;
    }
    const started = performance.now();
    const step = (now) => {
      const progress = Math.min(1, (now - started) / 1800);
      const eased = 1 - Math.pow(1 - progress, 3);
      node.textContent = Math.round(target * eased).toLocaleString(lang);
      if (progress < 1) requestAnimationFrame(step);
      else node.dataset.value = String(target);
    };
    requestAnimationFrame(step);
  }

  // ------------------------------------------------------------- demos ----

  // Servers: pick one.
  const serversTile = document.querySelector(".t-servers");
  const options = [...document.querySelectorAll(".servers li")];
  const via = document.querySelector(".route-now .via");
  let server = "de";
  function chooseServer(name, focus) {
    server = name;
    for (const option of options) {
      const chosen = option.dataset.server === name;
      option.setAttribute("aria-selected", String(chosen));
      option.tabIndex = chosen ? 0 : -1;
      if (chosen && focus) option.focus();
    }
    via.textContent = t("servers")[name];
    serversTile.classList.toggle("direct", name === "direct");
  }
  for (const option of options) {
    option.addEventListener("click", () => chooseServer(option.dataset.server, false));
    option.addEventListener("keydown", (event) => {
      const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[event.key];
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        chooseServer(option.dataset.server, true);
      } else if (step) {
        event.preventDefault();
        const at = options.indexOf(option);
        chooseServer(options[(at + step + options.length) % options.length].dataset.server, true);
      }
    });
  }
  listeners.push(() => chooseServer(server, false));

  // Volume.
  const range = document.querySelector(".vol-range");
  const volumeTile = document.querySelector(".t-volume");
  const volumeValue = document.querySelector(".vol-value");
  const eq = document.querySelector(".eq");
  const showVolume = () => {
    const value = Number(range.value);
    volumeValue.textContent = `${value}%`;
    range.style.setProperty("--fill", `${(value / 300) * 100}%`);
    eq.style.setProperty("--v", String(Math.max(0.05, value / 300)));
    volumeTile.classList.toggle("boost", value > 100);
  };
  range.addEventListener("input", showVolume);
  showVolume();

  // Kill switch.
  const kill = document.querySelector(".kill-toggle");
  const killNote = document.querySelector(".kill-note");
  const showKill = () => {
    killNote.textContent = t(kill.checked ? "b.kill.on" : "b.kill.off");
    killNote.classList.toggle("ok", kill.checked);
    killNote.classList.toggle("warn", !kill.checked);
  };
  kill.addEventListener("change", showKill);
  listeners.push(showKill);

  // Switching the sample tab restores both controls without changing the network.
  const demos = [
    { server: "de", volume: 100 },
    { server: "direct", volume: 0 },
    { server: "nl", volume: 45 },
  ];
  let current = 0;
  const picker = [...document.querySelectorAll(".demo-picker button")];
  picker.forEach((button, index) => button.addEventListener("click", () => {
    demos[current] = { server, volume: range.valueAsNumber };
    current = index;
    picker.forEach((item, i) => item.setAttribute("aria-pressed", String(i === index)));
    chooseServer(demos[index].server, false);
    range.value = demos[index].volume;
    showVolume();
  }));

  const query = document.querySelector(".find-input");
  const results = document.querySelector(".find-results");
  function findTabs() {
    const labels = lang === "ru" ? ["Открыта", "Недавно закрыта", "История", "Закладка"] : ["Open", "Recently closed", "History", "Bookmark"];
    const letters = query.value.toLowerCase().replace(/\s/g, "");
    results.replaceChildren();
    ["GitHub гитхаб", "YouTube ютуб", "Wikipedia википедия", "Rust"].forEach((title, i) => {
      let pos = 0;
      for (const c of title.toLowerCase()) if (c === letters[pos]) pos++;
      if (pos !== letters.length) return;
      const row = document.createElement("div");
      const note = document.createElement("small");
      note.textContent = labels[i];
      row.append(title.split(" ")[0], note);
      results.append(row);
    });
    if (!results.childElementCount) results.textContent = lang === "ru" ? "Совпадений нет" : "No matches";
  }
  query.addEventListener("input", findTabs);
  const examples = [...document.querySelectorAll(".calculations button")];
  const answer = document.querySelector(".calc-value");
  let example = 0;
  function showCalculation() {
    examples.forEach((item, i) => item.setAttribute("aria-pressed", String(i === example)));
    answer.textContent = ["500", "20 °C", lang === "ru" ? "5 000 м" : "5,000 m"][example];
  }
  examples.forEach((button, i) => button.addEventListener("click", () => {
    example = i;
    showCalculation();
  }));
  listeners.push(() => {
    if (["гтхб", "gthb"].includes(query.value)) query.value = lang === "ru" ? "гтхб" : "gthb";
    findTabs();
    showCalculation();
  });

  // Theme.
  const themeTile = document.querySelector(".t-theme");
  document.querySelector(".theme-flip").addEventListener("click", () => themeTile.classList.toggle("light"));

  // Rules: each site's road changes with a click.
  const ROUTES = ["vpn", "direct", "block"];
  const routeName = (route) => (route === "vpn" ? "VPN" : t(`b.rules.${route}`));
  const routeButtons = [...document.querySelectorAll(".rules .to")];
  const showRoute = (button) => {
    const route = button.dataset.route;
    button.classList.remove(...ROUTES);
    button.classList.add(route);
    button.textContent = routeName(route);
    const host = button.parentElement.querySelector(".host").textContent;
    button.setAttribute("aria-label", t("routeLabel")(host, routeName(route)));
    button.parentElement.dataset.route = route;
  };
  for (const button of routeButtons) {
    button.addEventListener("click", () => {
      button.dataset.route = ROUTES[(ROUTES.indexOf(button.dataset.route) + 1) % ROUTES.length];
      showRoute(button);
      if (reduced) return;
      button.classList.remove("flip");
      void button.offsetWidth;
      button.classList.add("flip");
    });
  }
  listeners.push(() => routeButtons.forEach(showRoute));

  // Tabs: wake one, and the one you leave falls asleep.
  const tabButtons = [...document.querySelectorAll(".tabs-demo button")];
  let liveTab = 0;
  const showTabs = () =>
    tabButtons.forEach((button, at) => {
      const live = at === liveTab;
      button.className = live ? "tab-live" : "tab-zz";
      button.textContent = live ? "●" : "z";
      button.setAttribute("aria-pressed", String(live));
      button.setAttribute("aria-label", t("tabLabel")(at + 1, live));
    });
  tabButtons.forEach((button, at) =>
    button.addEventListener("click", () => {
      liveTab = at;
      showTabs();
    })
  );
  listeners.push(showTabs);

  // Start page: the sites are the ones you add.
  const startDemo = document.querySelector(".start-demo");
  const plus = startDemo.querySelector(".plus");
  const MORE_SITES = ["W", "M", "R"];
  plus.addEventListener("click", () => {
    const added = startDemo.querySelectorAll(".added");
    if (added.length >= MORE_SITES.length) {
      for (const site of added) site.remove();
      return;
    }
    const site = document.createElement("span");
    site.className = "added";
    site.setAttribute("aria-hidden", "true");
    site.textContent = MORE_SITES[added.length];
    startDemo.insertBefore(site, plus);
  });

  // Moving in: pick the browsers you come from.
  const importChips = [...document.querySelectorAll(".import-chips button")];
  const importNote = document.querySelector(".import-note");
  const showImported = () => {
    const done = importChips.filter((chip) => chip.getAttribute("aria-pressed") === "true").map((chip) => chip.textContent);
    importNote.textContent = done.length ? t("imported")(done) : "";
  };
  for (const chip of importChips) {
    chip.addEventListener("click", () => {
      chip.setAttribute("aria-pressed", String(chip.getAttribute("aria-pressed") !== "true"));
      showImported();
    });
  }
  listeners.push(showImported);

  // ------------------------------------------------------------- gallery --

  // The Pages build gives the script and its screenshots the same revision.
  const revision = new URL(document.currentScript.src).search;
  const shots = {
    newtab: ["newtab", "Выберите город, валюты и сайты для быстрого доступа.", "Pick a city, currencies and shortcuts to your favourite sites."],
    proxy: ["proxy", "Сравните задержку и добавьте сервер в избранное.", "Compare latency and save a server to your favourites."],
    rules: ["proxy", "Укажите адрес и проверьте, через какой сервер откроется сайт.", "Enter an address to see which server the site will use."],
    privacy: ["privacy", "Проверьте подключение и настройте разрешения сайтов.", "Check your connection and manage site permissions."],
    extensions: ["extensions", "Выберите, какие расширения показывать на панели.", "Choose which extensions appear on the toolbar."],
    settings: ["settings", "Смените тему, цвет и размер элементов интерфейса.", "Change the theme, accent colour and spacing."],
    performance: ["performance", "Посмотрите, сколько памяти используют процессы браузера.", "See how much memory browser processes use."],
  };
  const seg = document.querySelector(".seg");
  const thumb = document.createElement("span");
  thumb.className = "seg-thumb";
  seg.prepend(thumb);
  const image = document.querySelector(".gallery-img");
  const urlLabel = document.querySelector(".frame-url");
  const tabs = [...seg.querySelectorAll("button")];
  let shot = "newtab";
  const placeThumb = () => {
    const active = tabs.find((tab) => tab.dataset.shot === shot);
    if (!active) return;
    thumb.style.width = `${active.offsetWidth}px`;
    thumb.style.height = `${active.offsetHeight}px`;
    thumb.style.transform = `translate(${active.offsetLeft}px, ${active.offsetTop}px)`;
  };
  function selectShot(name, focus) {
    if (!shots[name]) return;
    shot = name;
    for (const tab of tabs) {
      const selected = tab.dataset.shot === name;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
      if (selected && focus) tab.focus();
    }
    placeThumb();
    const [page, ruNote, enNote] = shots[name];
    urlLabel.textContent = "velocity://" + page;
    document.querySelector(".shot-note").textContent = lang === "ru" ? ruNote : enNote;
    const url = `img/screenshot-${name}.png${revision}`;
    image.alt = t("shot." + name);
    const counter = document.createElement("small");
    counter.textContent = (tabs.findIndex(tab => tab.dataset.shot === name) + 1) + " / " + tabs.length;
    document.querySelector(".shot-current").replaceChildren(image.alt, counter);
    if (image.getAttribute("src") === url) return;
    image.src = url;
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
  let start;
  image.addEventListener("touchstart", event => {
    start = event.touches.length === 1 ? event.touches[0] : null;
  }, { passive: true });
  image.addEventListener("touchend", event => {
    if (!start) return;
    const dx = event.changedTouches[0].clientX - start.clientX;
    const dy = event.changedTouches[0].clientY - start.clientY;
    start = null;
    if (Math.abs(dx) > Math.max(50, Math.abs(dy) * 2)) moveShot(dx < 0 ? 1 : -1, false);
  });
  seg.setAttribute("aria-orientation", "vertical");
  addEventListener("resize", placeThumb);
  listeners.push(() => selectShot(shot, false));
  addEventListener("load", placeThumb);

  // ------------------------------------------- the release and the stars --
  // From GitHub's API, kept for half an hour (it answers a visitor only so
  // many times an hour). Without it the links still lead to the release.

  const CACHE_MS = 30 * 60 * 1000;
  function cached(key, url, pick, show) {
    let entry = null;
    try {
      entry = JSON.parse(localStorage.getItem(key) || "null");
    } catch {
      entry = null;
    }
    if (entry && entry.data) show(entry.data);
    if (entry && Date.now() - entry.at < CACHE_MS) return;
    fetch(url, { headers: { Accept: "application/vnd.github+json" } })
      .then((response) => (response.ok ? response.json() : null))
      .then((json) => {
        if (!json) return;
        const data = pick(json);
        if (!data) return;
        try {
          localStorage.setItem(key, JSON.stringify({ at: Date.now(), data }));
        } catch {
          // Not kept.
        }
        show(data);
      })
      .catch(() => {});
  }

  // The key change of a release: its notes carry it as hidden lines
  // (`<!-- highlight-ru: ... -->`, `<!-- highlight-en: ... -->`) from its
  // section of CHANGELOG.md. Notes without them keep "What's new".
  const clean = (text) => text.replace(/\s+/g, " ").replace(/\.\s*$/, "").trim().slice(0, 140);
  function highlightsOf(body) {
    const text = String(body || "");
    const marked = (language) => {
      const match = new RegExp(`<!--\\s*highlight-${language}:\\s*([\\s\\S]*?)\\s*-->`).exec(text);
      return match ? clean(match[1]) : "";
    };
    return { ru: marked("ru"), en: marked("en") };
  }

  let release = null;
  function formatSize(bytes) {
    const units = t("sizeUnits");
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
    const assets = release.assets || [];
    const installer = assets.find((asset) => /setup\.exe$/i.test(asset.name));
    const portable = assets.find((asset) => /-windows-x64\.zip$/i.test(asset.name));
    const sums = assets.find((asset) => /^SHA256SUMS/i.test(asset.name));
    const date = release.published_at ? new Date(release.published_at).toLocaleDateString(lang, { day: "numeric", month: "long", year: "numeric" }) : "";
    for (const node of document.querySelectorAll(".release-version")) node.textContent = version;
    for (const node of document.querySelectorAll(".release-tag")) node.textContent = version;
    for (const node of document.querySelectorAll(".release-date")) node.textContent = date ? t("released")(date) : "";
    for (const node of document.querySelectorAll(".release-line")) node.textContent = `v${version}${installer ? ` · ${formatSize(installer.size)}` : ""}`;
    const highlight = release.highlight && release.highlight[lang];
    for (const node of document.querySelectorAll(".release-highlight")) {
      if (!highlight || node.textContent === highlight) continue;
      node.textContent = highlight;
      node.closest("a").title = highlight;
      node.classList.remove("fresh");
      void node.offsetWidth;
      node.classList.add("fresh");
    }
    if (release.html_url) for (const link of document.querySelectorAll(".release-chip")) link.href = release.html_url;
    if (installer && isAllowedAssetUrl(installer.browser_download_url)) {
      for (const link of document.querySelectorAll(".download-installer")) link.href = installer.browser_download_url;
      for (const node of document.querySelectorAll(".installer-meta")) node.textContent = `EXE · ${formatSize(installer.size)}`;
    }
    if (portable && isAllowedAssetUrl(portable.browser_download_url)) {
      for (const link of document.querySelectorAll(".download-portable")) link.href = portable.browser_download_url;
      for (const node of document.querySelectorAll(".portable-meta")) node.textContent = `ZIP · ${formatSize(portable.size)}`;
    }
    if (sums && isAllowedAssetUrl(sums.browser_download_url)) for (const link of document.querySelectorAll(".sums-link")) link.href = sums.browser_download_url;
  }
  const ASSET_URL_PREFIX = `https://github.com/${REPO}/releases/download/`;
  const isAllowedAssetUrl = (url) => typeof url === "string" && url.startsWith(ASSET_URL_PREFIX);
  listeners.push(showRelease);
  cached(
    "velocity-site-release-2",
    `https://api.github.com/repos/${REPO}/releases/latest`,
    (json) =>
      json.tag_name
        ? {
            tag_name: json.tag_name,
            published_at: json.published_at,
            html_url: String(json.html_url || "").startsWith(`https://github.com/${REPO}/`) ? json.html_url : "",
            highlight: highlightsOf(json.body),
            assets: (json.assets || [])
              .filter((asset) => isAllowedAssetUrl(asset.browser_download_url))
              .map(({ name, size, browser_download_url }) => ({ name, size, browser_download_url })),
          }
        : null,
    (data) => {
      release = data;
      showRelease();
    }
  );
  cached(
    "velocity-site-stars",
    `https://api.github.com/repos/${REPO}`,
    (json) => (typeof json.stargazers_count === "number" ? { stars: json.stargazers_count } : null),
    (data) => {
      for (const node of document.querySelectorAll(".stars")) {
        node.textContent = data.stars.toLocaleString(lang);
        node.hidden = false;
      }
    }
  );

  applyLanguage(lang, false);
})();
