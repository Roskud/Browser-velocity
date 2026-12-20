// Ready-made site lists for the rules of the Proxy Manager (ui/js/lib/presets.js)
// and how the page offers them.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors } = require("../mock-host");

/** Runs `fn(lib)` with lib/presets.js imported inside the page. */
function withPresets(page, fn, arg) {
  // An expression Playwright evaluates itself: the page's CSP forbids eval.
  return page.evaluate(`(async () => { const lib = await import("/js/lib/presets.js"); return (${fn})(lib, ${JSON.stringify(arg ?? null)}); })()`);
}

test.describe("preset lists", () => {
  test.beforeEach(async ({ page }) => {
    await page.goto("/overlay.html?lang=en");
  });

  test("every preset lists bare, unique domains a rule can hold", async ({ page }) => {
    const report = await withPresets(page, (lib) =>
      lib.allPresets().map((preset) => ({
        id: preset.id,
        count: preset.domains.length,
        unique: new Set(preset.domains).size,
        bad: preset.domains.filter((domain) => domain.startsWith("*.") || /[\s,/]/.test(domain) || domain !== domain.toLowerCase()),
      }))
    );
    const ids = report.map((item) => item.id);
    expect(new Set(ids).size).toBe(ids.length);
    for (const item of report) {
      expect(item.bad, item.id).toEqual([]);
      expect(item.unique, item.id).toBe(item.count);
      expect(item.count, item.id).toBeGreaterThan(0);
      expect(item.count, item.id).toBeLessThanOrEqual(64);
    }
  });

  test("the lists named in the request are there as asked", async ({ page }) => {
    const pick = await withPresets(page, (lib) =>
      Object.fromEntries(["youtube", "chatgpt", "telegram", "x", "cloudflare", "devai"].map((id) => [id, lib.presetById(id).domains]))
    );
    expect(pick.youtube).toEqual(["youtube.com", "youtu.be", "yt.be", "ytimg.com", "googlevideo.com", "ggpht.com", "youtube-nocookie.com", "youtubei.googleapis.com"]);
    expect(pick.chatgpt).toEqual(["chatgpt.com", "openai.com", "oaistatic.com", "oaiusercontent.com", "livekit.cloud"]);
    expect(pick.telegram).toEqual(["t.me", "telegram.org", "telegram.me", "telegra.ph", "telesco.pe", "tg.dev", "tdesktop.com"]);
    expect(pick.x).toEqual(["x.com", "twitter.com", "twimg.com", "t.co"]);
    expect(pick.cloudflare).toEqual(["challenges.cloudflare.com"]);
    expect(pick.devai).toEqual(["cursor.com", "cursor.sh", "api.githubcopilot.com", "copilot.github.com"]);
    const gemini = await withPresets(page, (lib) => lib.presetById("gemini").domains);
    expect(gemini).toEqual(
      expect.arrayContaining([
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
        "signaler-pa.clients6.google.com",
        "gemini.google",
        "labs.google",
        "notebooklm.google.com",
      ])
    );
  });

  test("'All AI' is every AI preset's domains, each once", async ({ page }) => {
    const { all, union } = await withPresets(page, (lib) => {
      const ai = lib.PRESET_GROUPS.find((group) => group.id === "ai").presets.filter((preset) => !preset.combined);
      return { all: lib.presetById("ai-all").domains, union: [...new Set(ai.flatMap((preset) => preset.domains))] };
    });
    expect(all).toEqual(union);
    expect(all).toContain("claude.ai");
    expect(all).toContain("x.ai");
  });

  test("appending keeps what is written and adds no repeats", async ({ page }) => {
    const result = await withPresets(page, (lib) => [
      lib.appendDomains("", ["a.com", "b.com"]),
      lib.appendDomains("my.site\nA.com  \n", ["a.com", "b.com", "b.com"]),
      lib.appendDomains("x.com, y.com", ["y.com"]),
      lib.appendDomains("keep.example.", ["keep.example"]),
    ]);
    expect(result[0]).toEqual({ text: "a.com\nb.com", added: 2 });
    expect(result[1]).toEqual({ text: "my.site\nA.com\nb.com", added: 1 });
    expect(result[2]).toEqual({ text: "x.com, y.com", added: 0 });
    expect(result[3].added).toBe(0);
  });

  test("separate rules are noted with the preset's name; merged ones list each site once", async ({ page }) => {
    const result = await withPresets(page, (lib) => {
      const presets = ["grok", "x"].map(lib.presetById);
      return { separate: lib.rulesForPresets(presets, "separate"), merged: lib.rulesForPresets(presets, "merge") };
    });
    expect(result.separate).toEqual([
      { pattern: "grok.com\nx.ai", note: "Grok" },
      { pattern: "x.com\ntwitter.com\ntwimg.com\nt.co", note: "X (Twitter)" },
    ]);
    expect(result.merged).toEqual([{ pattern: "grok.com\nx.ai\nx.com\ntwitter.com\ntwimg.com\nt.co", note: "Grok, X (Twitter)" }]);
  });

  test("large merged presets reach Rust with every name and site intact", async ({ page }) => {
    const { rules, names, sites } = await withPresets(page, (lib) => {
      const presets = lib.allPresets();
      return {
        rules: lib.rulesForPresets(presets, "merge"),
        names: presets.map((item) => lib.presetName(item)).join(", "),
        sites: [...new Set(presets.flatMap((item) => item.domains))],
      };
    });
    expect(sites.length).toBeGreaterThan(64);
    expect(names.length).toBeGreaterThan(200);
    expect(rules).toEqual([{ note: names, pattern: sites.join("\n") }]);
  });
});

async function openRules(page) {
  const errors = collectErrors(page);
  await installMockHost(page, { "proxy.rule_add": { id: 9 }, "proxy.rules_add": { added: 2 } });
  await page.goto("/pages/proxy.html?theme=dark&lang=en");
  await expect(page.locator(".page-header h1")).toBeVisible();
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  await expect(page.locator(".page-header h1")).toHaveText("Site rules");
  return errors;
}

const calls = (page, cmd) => page.evaluate((cmd) => window.__mock.calls.filter((call) => call.cmd === cmd).map((call) => call.args), cmd);

test("a rule's note is shown as its title above its sites", async ({ page }) => {
  const errors = await openRules(page);
  const first = page.locator(".list-item.rule").first();
  await expect(first.locator(".rule-note")).toHaveText("office");
  // Above the list of sites, not under it.
  const note = await first.locator(".rule-note").boundingBox();
  const sites = await first.locator(".rule-patterns").boundingBox();
  expect(note.y).toBeLessThan(sites.y);
  await expect(page.locator(".list-item.rule").nth(1).locator(".rule-note")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("presets are added as a rule of each, noted with their names, through the proxy chosen", async ({ page }) => {
  const errors = await openRules(page);
  await page.locator('.page-header [data-action="presets"]').click();
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".preset-group")).toHaveCount(5);
  await expect(dialog.locator('[data-preset="youtube"]')).toContainText("8 sites");
  await dialog.locator('[data-preset="youtube"]').click();
  await dialog.locator('[data-preset="telegram"]').click();
  await expect(dialog.locator(".preset-summary")).toContainText("Chosen: 2");
  // "Through a proxy" is the default; the proxy is one of the list.
  await dialog.locator('[data-action="rule-proxy"]').click();
  await dialog.locator('[data-value="8"]').click();
  await dialog.locator('[data-action="preset-separate"]').click();
  await expect(dialog).toHaveCount(0);
  const batches = await calls(page, "proxy.rules_add");
  expect(batches).toHaveLength(1);
  expect(await calls(page, "proxy.rule_add")).toEqual([]);
  expect(batches[0].split).toBe(false);
  const added = batches[0].rules;
  expect(added.map((args) => args.note)).toEqual(["YouTube", "Telegram"]);
  expect(added[0]).toMatchObject({ action: "proxy", proxy_id: 8, enabled: true });
  expect(added[0].pattern.split("\n")).toHaveLength(8);
  expect(errors).toEqual([]);
});

test("presets merged into one rule list each site once", async ({ page }) => {
  await openRules(page);
  await page.locator('.page-header [data-action="presets"]').click();
  const dialog = page.locator(".dialog");
  await dialog.locator('[data-preset="chatgpt"]').click();
  await dialog.locator('[data-preset="ai-all"]').click();
  await dialog.locator(".segmented button", { hasText: "Directly" }).click();
  await dialog.locator('[data-action="preset-merge"]').click();
  await expect(dialog).toHaveCount(0);
  const batches = await calls(page, "proxy.rules_add");
  expect(batches).toHaveLength(1);
  expect(await calls(page, "proxy.rule_add")).toEqual([]);
  expect(batches[0].split).toBe(true);
  const added = batches[0].rules;
  expect(added).toHaveLength(1);
  const sites = added[0].pattern.split("\n");
  expect(new Set(sites).size).toBe(sites.length);
  expect(sites).toContain("chatgpt.com");
  expect(added[0]).toMatchObject({ action: "direct", proxy_id: null, note: "ChatGPT, All AI" });
});

test("nothing chosen adds nothing and says so", async ({ page }) => {
  await openRules(page);
  await page.locator('.page-header [data-action="presets"]').click();
  const dialog = page.locator(".dialog");
  await dialog.locator('[data-action="preset-separate"]').click();
  await expect(dialog.locator(".preset-summary.warn")).toBeVisible();
  expect(await calls(page, "proxy.rules_add")).toEqual([]);
  expect(await calls(page, "proxy.rule_add")).toEqual([]);
});

test("a preset inserted in the rule editor adds its sites after those typed, and names an empty note", async ({ page }) => {
  await openRules(page);
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.locator(".dialog");
  const sites = dialog.locator("textarea");
  await sites.fill("my.example\nyoutube.com");
  const picker = dialog.locator('[data-action="preset-insert"]');
  await picker.click();
  await dialog.locator('[data-value="youtube"]').click();
  const lines = (await sites.inputValue()).split("\n");
  expect(lines[0]).toBe("my.example");
  expect(lines.filter((line) => line === "youtube.com")).toHaveLength(1);
  expect(lines).toHaveLength(9);
  const note = dialog.locator("input.input").last();
  await expect(note).toHaveValue("YouTube");
  // A note already written is kept.
  await note.fill("Mine");
  await picker.click();
  await dialog.locator('[data-value="discord"]').click();
  await expect(note).toHaveValue("Mine");
  await expect(picker).toHaveAttribute("aria-expanded", "false");
  await dialog.getByRole("button", { name: "Save" }).click();
  const added = await calls(page, "proxy.rule_add");
  expect(added[0].rule.note).toBe("Mine");
  expect(added[0].rule.pattern).toContain("discord.gg");
});

test("the themed rule picker fits a narrow dialog and Escape closes the list before the dialog", async ({ page }) => {
  await page.setViewportSize({ width: 420, height: 600 });
  await openRules(page);
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.getByRole("dialog");
  const picker = dialog.locator('[data-action="preset-insert"]');
  await picker.focus();
  await picker.press("ArrowDown");
  await expect(picker).toHaveAttribute("aria-expanded", "true");
  await expect(dialog.locator(".rule-choice-option:focus")).toHaveCount(1);

  const panel = dialog.locator(".rule-choice-panel:visible");
  const [dialogBox, panelBox] = await Promise.all([dialog.boundingBox(), panel.boundingBox()]);
  expect(panelBox.x).toBeGreaterThan(dialogBox.x);
  expect(panelBox.x + panelBox.width).toBeLessThan(dialogBox.x + dialogBox.width);

  await page.keyboard.press("Escape");
  await expect(dialog).toBeVisible();
  await expect(picker).toBeFocused();
  await expect(picker).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
});

test("filtering templates by domain never submits the parent rule", async ({ page }) => {
  await openRules(page);
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.locator(".rule-choice-option")).toHaveCount(0);
  const picker = dialog.locator('[data-action="preset-insert"]');
  await picker.click();
  const search = dialog.getByRole("searchbox");
  await search.fill("no-match.invalid");
  await search.press("Enter");
  await expect(dialog.getByRole("status")).toContainText("No matches");
  await search.fill("YTIMG.COM");
  await search.press("Enter");
  await expect(dialog.locator("textarea")).toHaveValue(/youtube\.com/);
  await expect(picker).toHaveAttribute("aria-expanded", "false");
  await expect(await calls(page, "proxy.rule_add")).toEqual([]);
  await picker.click();
  await expect(search).toHaveValue("");
  await expect(dialog.locator('[data-value="discord"]')).toBeVisible();
});

test("Gemini can add shared Google hosts explicitly without changing the route or other sites", async ({ page }) => {
  const errors = await openRules(page);
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.getByRole("dialog");
  const sites = dialog.locator("textarea");
  const add = dialog.locator('[data-action="gemini-shared"]');
  await sites.fill("fakegemini.google.com");
  await expect(add).toBeHidden();
  await sites.fill("mine.example");
  await dialog.locator('[data-action="preset-insert"]').click();
  await dialog.locator('[data-value="gemini"]').click();
  await expect(add).toBeVisible();
  await expect(dialog).toContainText("Google Search");
  await expect(sites).not.toHaveValue(/www\.google\.com/);
  await dialog.getByText("Directly", { exact: true }).click();
  await expect(add).toBeHidden();
  await dialog.getByText("Through a proxy", { exact: true }).click();
  await dialog.locator('[data-action="rule-proxy"]').click();
  await dialog.locator('[data-value="8"]').click();
  await add.click();
  await expect(add).toBeHidden();
  expect(await calls(page, "proxy.rule_add")).toEqual([]);
  await dialog.getByRole("button", { name: "Save" }).click();
  const [{ rule }] = await calls(page, "proxy.rule_add");
  expect(rule).toMatchObject({ proxy_id: 8, note: "Gemini", action: "proxy" });
  const lines = rule.pattern.split("\n");
  expect(lines).toEqual(expect.arrayContaining(["mine.example", "gemini.google.com", "=www.google.com", "=accounts.google.com", "=www.gstatic.com"]));
  expect(lines.filter((line) => line.endsWith("waa-pa.clients6.google.com"))).toHaveLength(1);
  expect(lines).not.toContain("google.com");
  expect(lines).not.toContain("mail.google.com");
  expect(errors).toEqual([]);
});

test("Gemini exact-only and unrelated entries stay untouched when typing a quick rule", async ({ page }) => {
  await page.setViewportSize({ width: 420, height: 600 });
  await openRules(page);
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.getByRole("dialog");
  const sites = dialog.locator("textarea");
  const add = dialog.locator('[data-action="gemini-shared"]');
  await sites.fill("=gemini.google.com");
  await expect(add).toBeHidden();
  await sites.fill("Gemini.Google.com.");
  await expect(add).toBeVisible();
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await add.click();
  await expect(sites).toHaveValue(/^Gemini\.Google\.com\.\n/);
  await expect(sites).toHaveValue(/=waa-pa\.clients6\.google\.com/);
  await sites.fill("unrelated.org");
  await expect(add).toBeHidden();
});
