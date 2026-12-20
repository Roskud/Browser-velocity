// Ready-made lists of sites for the rules of the Proxy Manager.
//
// A domain is written without "*.": `example.com` in a rule already covers
// the domain and every subdomain of it (see the rules' syntax). The names of
// services are not translated; the names of categories are (`pm.preset.cat.*`).
//
// Pure data and functions only: the page builds its dialogs from them, and
// the interface tests check them without a page around.

const AI = [
  { id: "chatgpt", name: "ChatGPT", detail: "OpenAI", domains: ["chatgpt.com", "openai.com", "oaistatic.com", "oaiusercontent.com", "livekit.cloud"] },
  {
    id: "gemini",
    name: "Gemini",
    detail: "Google",
    domains: [
      "gemini.google.com",
      "aistudio.google.com",
      "generativelanguage.googleapis.com",
      "proactivebackend-pa.googleapis.com",
      "alkalimakersuite-pa.clients6.google.com",
      "aisandbox-pa.googleapis.com",
      "ai.google.dev",
      "robinfrontend-pa.googleapis.com",
      "geller-pa.googleapis.com",
      "waa-pa.clients6.google.com",
      "jnn-pa.googleapis.com",
      "alkali-pa.clients6.google.com",
      "webchannel-alkalimakersuite-pa.clients6.google.com",
      "signaler-pa.clients6.google.com",
      "ogads-pa.clients6.google.com",
      "peoplestack-pa.clients6.google.com",
      "assistant-s3-pa.googleapis.com",
      "bard.google.com",
      "makersuite.google.com",
      "gemini.google",
      "deepmind.google",
      "labs.google",
      "notebooklm.google",
      "notebooklm.google.com",
      "jules.google.com",
    ],
  },
  { id: "claude", name: "Claude", detail: "Anthropic", domains: ["claude.ai", "claude.com", "anthropic.com"] },
  { id: "grok", name: "Grok", detail: "xAI", domains: ["grok.com", "x.ai"] },
  { id: "perplexity", name: "Perplexity", domains: ["perplexity.ai", "pplx.ai"] },
  { id: "midjourney", name: "Midjourney", domains: ["midjourney.com"] },
  { id: "suno", name: "Suno", domains: ["suno.com", "suno.ai"] },
  { id: "elevenlabs", name: "ElevenLabs", domains: ["elevenlabs.io"] },
  { id: "devai", name: "Cursor / Copilot", nameKey: "pm.preset.devai", domains: ["cursor.com", "cursor.sh", "api.githubcopilot.com", "copilot.github.com"] },
];

/** The presets by category, in the order they are offered. */
export const PRESET_GROUPS = [
  {
    id: "video",
    presets: [
      {
        id: "youtube",
        name: "YouTube",
        domains: ["youtube.com", "youtu.be", "yt.be", "ytimg.com", "googlevideo.com", "ggpht.com", "youtube-nocookie.com", "youtubei.googleapis.com"],
      },
    ],
  },
  {
    id: "ai",
    presets: [
      ...AI,
      { id: "ai-all", name: "All AI", nameKey: "pm.preset.ai_all", combined: true, domains: uniqueDomains(AI.flatMap((preset) => preset.domains)) },
    ],
  },
  {
    id: "social",
    presets: [
      { id: "telegram", name: "Telegram", domains: ["t.me", "telegram.org", "telegram.me", "telegra.ph", "telesco.pe", "tg.dev", "tdesktop.com"] },
      { id: "discord", name: "Discord", domains: ["discord.com", "discordapp.com", "discordapp.net", "discord.gg", "discord.media", "discordcdn.com"] },
      { id: "instagram", name: "Instagram & Threads", domains: ["instagram.com", "cdninstagram.com", "ig.me", "threads.net", "threads.com"] },
      { id: "facebook", name: "Facebook", domains: ["facebook.com", "fb.com", "fbcdn.net"] },
      { id: "x", name: "X (Twitter)", domains: ["x.com", "twitter.com", "twimg.com", "t.co"] },
      { id: "linkedin", name: "LinkedIn", domains: ["linkedin.com", "licdn.com"] },
      { id: "viber", name: "Viber", domains: ["viber.com"] },
      { id: "signal", name: "Signal", domains: ["signal.org"] },
    ],
  },
  {
    id: "media",
    presets: [
      { id: "spotify", name: "Spotify", domains: ["spotify.com", "scdn.co", "spotifycdn.com"] },
      { id: "soundcloud", name: "SoundCloud", domains: ["soundcloud.com", "sndcdn.com"] },
      { id: "patreon", name: "Patreon", domains: ["patreon.com", "patreonusercontent.com"] },
    ],
  },
  {
    id: "work",
    presets: [
      { id: "figma", name: "Figma", domains: ["figma.com"] },
      { id: "canva", name: "Canva", domains: ["canva.com", "canva.dev"] },
      { id: "notion", name: "Notion", domains: ["notion.so", "notion.site"] },
      { id: "miro", name: "Miro", domains: ["miro.com"] },
      { id: "speedtest", name: "Speedtest", domains: ["speedtest.net", "ooklaserver.net"] },
      { id: "cloudflare", name: "Cloudflare", nameKey: "pm.preset.cloudflare", domains: ["challenges.cloudflare.com"] },
    ],
  },
];

/** Every preset, in the order of the groups. */
export function allPresets() {
  return PRESET_GROUPS.flatMap((group) => group.presets);
}

/** The preset of an id, or null. */
export function presetById(id) {
  return allPresets().find((preset) => preset.id === id) || null;
}

/** The name a preset is shown and noted under: its translation, if any. */
export function presetName(preset, translate) {
  if (preset.nameKey && typeof translate === "function") {
    const text = translate(preset.nameKey);
    if (text && text !== preset.nameKey) return text;
  }
  return preset.name;
}

/** How a site is compared with another: case, spaces and a final dot do not count. */
function siteKey(site) {
  return site.trim().toLowerCase().replace(/\.$/, "");
}

/** The sites of a rule's text: one per line or separated by commas, blanks dropped. */
export function splitSites(text) {
  return String(text || "")
    .split(/[\n,;]/)
    .map((site) => site.trim())
    .filter(Boolean);
}

/** Sites without repeats, in their first order. */
export function uniqueDomains(sites) {
  const seen = new Set();
  const out = [];
  for (const site of sites) {
    const key = siteKey(site);
    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push(site.trim());
  }
  return out;
}

/**
 * The text of a rule's sites with `domains` added after what is there: the
 * lines already written are kept as they are, a site already listed is not
 * added again. Returns the new text and how many sites were added.
 */
export function appendDomains(text, domains) {
  const present = new Set(splitSites(text).map(siteKey));
  const added = [];
  for (const domain of domains) {
    const key = siteKey(domain);
    if (!key || present.has(key)) continue;
    present.add(key);
    added.push(domain.trim());
  }
  if (!added.length) return { text: String(text || ""), added: 0 };
  const kept = String(text || "").replace(/\s+$/, "");
  return { text: (kept ? kept + "\n" : "") + added.join("\n"), added: added.length };
}

// Shared services require explicit opt-in. Some older presets already
// list individual hosts. Only offer the remaining exact destinations.
const GEMINI_SHARED = [
  "www.google.com", "accounts.google.com", "www.gstatic.com", "ssl.gstatic.com",
  "waa-pa.clients6.google.com", "ogads-pa.clients6.google.com",
  "push.clients6.google.com", "content.googleapis.com",
];

export function geminiSharedHosts(text) {
  const sites = new Set(text.split(/[\s,;]+/).map(siteKey));
  if (!sites.has("gemini.google.com")) return null;
  return GEMINI_SHARED.filter((host) => !sites.has(host) && !sites.has("=" + host)).map((host) => "=" + host);
}

/** The sites of several presets together, without repeats. */
export function mergePresets(presets) {
  return uniqueDomains(presets.flatMap((preset) => preset.domains));
}

/** Pass whole groups to Rust, which applies storage limits and numbers parts. */
export function rulesForPresets(presets, mode, translate) {
  const named = presets.map((preset) => ({ name: presetName(preset, translate), domains: uniqueDomains(preset.domains) }));
  if (mode === "merge" && named.length) {
    return [{ note: named.map((item) => item.name).join(", "), pattern: mergePresets(named).join("\n") }];
  }
  return named.map(({ name, domains }) => ({ note: name, pattern: domains.join("\n") }));
}
