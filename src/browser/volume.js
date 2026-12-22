// The volume of a tab, set by the browser (src/browser/volume.rs puts the
// level in as `s.gain`). Runs in every frame of the page; running it again
// only changes the level.
(() => {
  const s =
    window.__velocityVolume ||
    (window.__velocityVolume = { ctx: null, comp: null, nodes: new WeakMap(), base: new WeakMap(), drm: new WeakSet(), gain: 1, watching: false, armed: false, waking: 0 });
  s.gain = __VELOCITY_GAIN__;
  const ownSource = (el) => {
    // Widevine/EME protected media outputs silence through Web Audio API;
    // never hijack its audio pipeline for a >100% boost.
    if (el.mediaKeys) return false;
    if (s.drm.has(el)) return false;
    const src = el.currentSrc || el.src;
    if (/^(blob|data|mediastream):/.test(src)) return true;
    try {
      return new URL(src, location.href).origin === location.origin || !!el.crossOrigin;
    } catch (e) {
      return false;
    }
  };
  const ensureOut = () => {
    if (!s.comp && s.ctx) {
      const c = s.ctx.createDynamicsCompressor();
      c.threshold.value = -3;
      c.knee.value = 6;
      c.ratio.value = 12;
      c.attack.value = 0.003;
      c.release.value = 0.15;
      c.connect(s.ctx.destination);
      s.comp = c;
    }
    return s.comp || s.ctx.destination;
  };
  // An audio context starts only after the user has clicked or typed in
  // the page. A start asked for before that is not kept by the engine: it
  // is asked again at the user's first click or key, and then the media
  // is routed - the user does not have to set the volume once more.
  const wake = () => {
    if (!s.ctx || s.ctx.state === "running") return;
    const now = Date.now();
    if (now - s.waking < 1000) return;
    s.waking = now;
    s.ctx.resume().then(
      () => {
        s.waking = 0;
        if (s.ctx.state === "running") all();
      },
      () => {
        s.waking = 0;
      }
    );
  };
  const ready = () => {
    if (!s.ctx) {
      try {
        s.ctx = new AudioContext();
      } catch (e) {
        return false;
      }
    }
    if (!s.armed) {
      s.armed = true;
      const onGesture = () => {
        // Once routed, a player still depends on this context at 100%
        // or below. Resume it after system sleep or a device interruption.
        if (s.gain > 1 || s.routed) {
          s.waking = 0;
          wake();
        }
      };
      for (const ev of ["pointerdown", "keydown", "touchend"]) window.addEventListener(ev, onGesture, true);
    }
    if (s.ctx.state !== "running") wake();
    return s.ctx.state === "running";
  };
  // Above 100% the sound goes through a limiter, so that a boost never
  // clips; at 100% and below it does not, and the page sounds as it was
  // made. A change of level glides over a few milliseconds: a jump
  // clicks in the speakers.
  const route = (node) => {
    const out = s.gain > 1 ? ensureOut() : s.ctx.destination;
    if (node.out !== out) {
      try {
        node.disconnect();
      } catch (e) {}
      node.connect(out);
      node.out = out;
    }
    try {
      node.gain.setTargetAtTime(s.gain, s.ctx.currentTime, 0.015);
    } catch (e) {
      node.gain.value = s.gain;
    }
  };
  // Quieter than the page plays it needs no audio context at all: the
  // element's own volume is lowered (from the level the page had set),
  // which works for media of any site and before any click.
  // The page's own volume control moved meanwhile (the level is not the
  // one set here): that is the page's level now, and the tab's is taken
  // from it - the page's slider is not undone at the next "play".
  const setOwnVolume = (el, factor) => {
    let kept = s.base.get(el);
    if (!kept) {
      kept = { base: el.volume, applied: el.volume, factor: 1 };
      s.base.set(el, kept);
    } else if (Math.abs(el.volume - kept.applied) > 0.001) {
      kept.base = kept.factor > 0 ? Math.min(1, el.volume / kept.factor) : el.volume;
    }
    const wanted = Math.max(0, Math.min(1, kept.base * factor));
    if (Math.abs(el.volume - wanted) > 0.001) el.volume = wanted;
    kept.applied = el.volume;
    kept.factor = factor;
    if (factor === 1) s.base.delete(el);
  };
  const hook = (el) => {
    const known = s.nodes.get(el);
    if (known) {
      if (s.ctx.state !== "running") wake();
      route(known);
      return "applied";
    }
    if (s.gain <= 1) {
      setOwnVolume(el, s.gain);
      return "applied";
    }
    // A boost: the element plays at the page's own level until it is routed.
    if (s.base.has(el)) setOwnVolume(el, 1);
    // A media source node permanently captures the player. Wait for the
    // selected source and its metadata (including any attached DRM keys).
    if (!el.mediaKeys && !el.srcObject && !el.src.startsWith("data:") &&
        (!el.currentSrc || el.readyState < HTMLMediaElement.HAVE_METADATA)) return "pending";
    if (!ownSource(el)) return "cross";
    if (!ready()) return "click";
    try {
      const gain = s.ctx.createGain();
      gain.gain.value = s.gain;
      s.ctx.createMediaElementSource(el).connect(gain);
      route(gain);
      s.nodes.set(el, gain);
      s.routed = true;
      return "applied";
    } catch (e) {
      return "applied";
    }
  };
  const collectMedia = (root, out, budget) => {
    if (!root || budget.left <= 0) return;
    if (s.gain !== 1 && root instanceof ShadowRoot) s.observer.observe(root, { childList: true, subtree: true });
    if (root instanceof HTMLMediaElement) out.add(root);
    for (const el of root.querySelectorAll("video, audio")) out.add(el);
    if (root.shadowRoot) collectMedia(root.shadowRoot, out, budget);
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
    for (let node = walker.nextNode(); node && budget.left > 0; node = walker.nextNode()) {
      budget.left -= 1;
      if (node.shadowRoot) collectMedia(node.shadowRoot, out, budget);
    }
  };
  const all = () => {
    const media = new Set();
    collectMedia(document, media, { left: 2000 });
    return Array.from(media, hook);
  };
  if (!s.watching) {
    s.watching = true;
    document.addEventListener(
      "encrypted",
      (e) => {
        const target = (typeof e.composedPath === "function" && e.composedPath()[0]) || e.target;
        if (target instanceof HTMLMediaElement) s.drm.add(target);
      },
      true
    );
    for (const ev of ["play", "playing", "loadedmetadata", "canplay"]) {
      document.addEventListener(
        ev,
        (e) => {
          const target = (typeof e.composedPath === "function" && e.composedPath()[0]) || e.target;
          if (target instanceof HTMLMediaElement && (s.gain !== 1 || s.nodes.has(target))) hook(target);
        },
        true
      );
    }
    // Batch added elements only. Text changes and removals in a chat need
    // no scan. Bound the queue even when timers in hidden tabs are throttled.
    const pending = new Set();
    let queued = false;
    let overflow = false;
    s.observer = new MutationObserver((records) => {
      if (s.gain === 1 || overflow) return;
      outer: for (const record of records) {
        for (const node of record.addedNodes) {
          if (node.nodeType !== Node.ELEMENT_NODE) continue;
          pending.add(node);
          if (pending.size > 256) {
            overflow = true;
            pending.clear();
            break outer;
          }
        }
      }
      if (queued || (!overflow && !pending.size)) return;
      queued = true;
      setTimeout(() => {
        queued = false;
        const full = overflow;
        overflow = false;
        const roots = Array.from(pending);
        pending.clear();
        if (s.gain === 1) return;
        if (full) return all();
        const media = new Set();
        const budget = { left: 2000 };
        for (const root of roots) {
          if (!root.isConnected) continue;
          if (!budget.left) return all();
          collectMedia(root, media, budget);
        }
        media.forEach(hook);
      }, 200);
    });
  }
  if (s.gain === 1) s.observer.disconnect();
  else s.observer.observe(document, { childList: true, subtree: true });
  const results = all();
  if (results.includes("click")) return "click";
  if (results.length && results.every((r) => r === "cross")) return "cross";
  return "applied";
})()
