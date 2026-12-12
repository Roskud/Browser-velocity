// Dictionary consistency: every string exists in every language, and every
// key used by the UI code is defined.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const ui = path.resolve(__dirname, "..", "..", "ui");

function loadDictionary(lang) {
  const source = fs.readFileSync(path.join(ui, "i18n", `${lang}.js`), "utf8");
  const body = source.slice(source.indexOf("export default") + "export default".length).trim().replace(/;\s*$/, "");
  // The dictionaries are plain object literals.
  return Function(`"use strict"; return (${body});`)();
}

test("CEF permission prompts identify the site in every language", () => {
  const source = fs.readFileSync(path.join(ui, "../src/webview/cef/permissions.rs"), "utf8")
    .split("#[cfg(test)]")[0];
  const kinds = new Set(Array.from(source.matchAll(/"([a-z_]+)"/g), match => match[1]));
  for (const kind of ["camera", "microphone", "camera_and_microphone", "screen", "clipboard_read"]) {
    expect(kinds.has(kind), kind).toBe(true);
  }
  for (const lang of ["en", "ru", "uk"]) {
    const dict = loadDictionary(lang);
    for (const kind of kinds) {
      expect(dict[`permission.ask.${kind}`], `${lang}: ${kind}`).toContain("{site}");
    }
  }
});

function walk(dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(dir, entry.name);
    return entry.isDirectory() ? walk(full) : [full];
  });
}

const en = loadDictionary("en");
const ru = loadDictionary("ru");
const uk = loadDictionary("uk");
const translations = { ru, uk };
const plural = (key) => key.replace(/#(one|few|many|other)$/, "");

test("every interface language defines the same strings as English", () => {
  const enKeys = new Set(Object.keys(en).map(plural));
  for (const [name, dict] of Object.entries(translations)) {
    const keys = new Set(Object.keys(dict).map(plural));
    expect([...enKeys].filter((key) => !keys.has(key)), `${name} lacks`).toEqual([]);
    expect([...keys].filter((key) => !enKeys.has(key)), `${name} has extra`).toEqual([]);
  }
});

test("placeholders match between languages", () => {
  const placeholders = (text) => (text.match(/\{\w+\}/g) || []).sort().join(",");
  for (const [name, dict] of Object.entries(translations)) {
    const mismatched = Object.keys(en).filter((key) => dict[key] !== undefined && placeholders(en[key]) !== placeholders(dict[key]));
    expect(mismatched, name).toEqual([]);
  }
});

test("no string is empty", () => {
  for (const dict of [en, ru, uk]) {
    expect(Object.entries(dict).filter(([, value]) => typeof value !== "string" || value.trim() === "")).toEqual([]);
  }
});

test("Russian and Ukrainian plural forms cover every category", () => {
  for (const [name, dict] of Object.entries(translations)) {
    const bases = new Set(Object.keys(dict).filter((key) => key.includes("#")).map(plural));
    for (const base of bases) {
      for (const category of ["one", "few", "many", "other"]) {
        expect(dict[`${base}#${category}`], `${name} ${base}#${category}`).toBeDefined();
      }
    }
  }
});

test("every literal key used by the UI is defined", () => {
  const keys = new Set(Object.keys(en).map(plural));
  const missing = [];
  const sources = [...walk(path.join(ui, "js")), ...walk(ui).filter((file) => file.endsWith(".html"))];
  for (const file of sources) {
    const text = fs.readFileSync(file, "utf8");
    const patterns = [
      /\bt\(\s*"([a-z0-9_.#]+)"/g,
      /\btn\(\s*"([a-z0-9_.]+)"/g,
      /data-i18n(?:-title|-placeholder|-aria)?="([a-z0-9_.]+)"/g,
      /(?:text_key|label_key|title_key)\s*:\s*"([a-z0-9_.]+)"/g,
      /initPage\(\s*"([a-z0-9_.]+)"/g,
    ];
    for (const pattern of patterns) {
      for (const match of text.matchAll(pattern)) {
        const key = match[1];
        if (key.endsWith(".")) continue; // dynamic prefix: "downloads.state." + state
        if (!keys.has(key)) missing.push(`${path.relative(ui, file)}: ${key}`);
      }
    }
  }
  expect(missing).toEqual([]);
});

test("keys the Rust host sends to the UI are defined", () => {
  const keys = new Set(Object.keys(en).map(plural));
  const src = path.resolve(ui, "..", "src");
  const missing = [];
  for (const file of walk(src).filter((f) => f.endsWith(".rs"))) {
    const text = fs.readFileSync(file, "utf8");
    for (const match of text.matchAll(/"((?:toast|infobar|permission|common|page_menu)\.[a-z0-9_.]+)"/g)) {
      const key = match[1];
      // Command names ("infobar.action") share prefixes with string keys.
      if (key.endsWith(".") || key === "infobar.action") continue;
      if (!keys.has(key)) missing.push(`${path.relative(src, file)}: ${key}`);
    }
  }
  expect(missing).toEqual([]);
});
