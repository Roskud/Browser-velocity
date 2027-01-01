// velocity://privacy: protection, browsing data, site permissions, leak checks.
//
// The leak checks talk to public services and to WebRTC from inside the page.
// Here both are replaced with stand-ins, so the tests never leave the machine
// and the page's reading of the answers is what gets verified.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

/** Opens the page; `section` is the part of the address after velocity://privacy/. */
async function open(page, overrides = {}, section = "", lang = "en") {
  const errors = collectErrors(page);
  await installMockHost(page, { "page.init": { ...defaults["page.init"], section }, ...overrides });
  await page.goto(`/pages/privacy.html?theme=dark&lang=${lang}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("privacy.state"))).toBeGreaterThan(0);
  return errors;
}

const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);
const state = (change) => {
  const copy = JSON.parse(JSON.stringify(defaults["privacy.state"]));
  change(copy);
  return { "privacy.state": copy };
};

/** Answers the address-echo service: `answers` maps host name to a body. */
async function echoService(page, answers) {
  const asked = [];
  await page.route(/^https:\/\/api(64)?\.ipify\.org\//, (route) => {
    const url = new URL(route.request().url());
    asked.push(url.hostname);
    const answer = answers[url.hostname];
    if (answer === undefined) return route.abort("failed");
    return route.fulfill({
      status: 200,
      contentType: "application/json",
      headers: { "Access-Control-Allow-Origin": "*" },
      body: JSON.stringify(answer),
    });
  });
  return asked;
}

/** Replaces RTCPeerConnection with one that reports the given candidates. */
async function fakeWebRtc(page, candidates) {
  await page.addInitScript((lines) => {
    window.__rtc = { created: 0, closed: 0, servers: null };
    window.RTCPeerConnection = class {
      constructor(config) {
        window.__rtc.created += 1;
        window.__rtc.servers = config && config.iceServers;
        this.onicecandidate = null;
      }
      createDataChannel() {
        return {};
      }
      async createOffer() {
        return { type: "offer", sdp: "" };
      }
      async setLocalDescription() {
        setTimeout(() => {
          for (const candidate of lines) if (this.onicecandidate) this.onicecandidate({ candidate: { candidate } });
          if (this.onicecandidate) this.onicecandidate({ candidate: null });
        }, 0);
      }
      close() {
        window.__rtc.closed += 1;
      }
    };
  }, candidates);
}

test("protection: switches go to settings, counters come from the host", async ({ page }) => {
  const errors = await open(page, { "settings.set": { restart_required: false } });
  await expect(page.locator(".page-header h1")).toHaveText("Protection");
  // A short title that fits the sidebar on one line.
  await expect(page.locator(".sidebar-title")).toHaveText("Privacy");
  await expect(page.locator(".tile", { hasText: "Requests blocked this session" }).locator(".tile-value")).toHaveText("14");
  await expect(page.locator(".tile", { hasText: "Domains on the list" })).toContainText("127");
  await expect(page.locator(".tile", { hasText: "Domains on the list" })).toContainText("125 built in, the rest are yours");
  // The same words as in Settings, and no explanation where the name says it all.
  await expect(page.locator(".row", { hasText: "Block ads" }).locator(".desc")).toHaveText("Hides ads and blocks known tracking services.");
  await expect(page.locator(".row", { hasText: "send notifications" }).locator(".desc")).toHaveCount(0);
  // The fixture is a Windows build: blocking is active, no caveat is shown.
  await expect(page.locator(".notice")).toHaveCount(0);

  await page.locator(".row", { hasText: "Block ads" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "adblock_enabled", value: false });
  await page.locator(".row", { hasText: "Tracking prevention" }).locator("select").selectOption("strict");
  expect(await last(page, "settings.set")).toEqual({ key: "tracking_prevention", value: "strict" });
  await page.locator(".row", { hasText: "WebRTC" }).locator("select").selectOption("disable_non_proxied_udp");
  expect(await last(page, "settings.set")).toEqual({ key: "webrtc_policy", value: "disable_non_proxied_udp" });
  expect(errors).toEqual([]);
});

test("protection: a build without request blocking says so", async ({ page }) => {
  await open(page, state((s) => (s.filter.active = false)));
  await expect(page.locator(".notice")).toContainText("not active in this development build");
});

test("protection: own rules are saved as typed and survive a refresh from the host", async ({ page }) => {
  await open(page, { "privacy.set_rules": { blocked: 2, allowed: 1, ignored: 3, total: 128 } });
  const rules = page.locator("textarea");
  await expect(rules).toHaveValue("ads.example.com\n||tracker.example^");
  await rules.fill("ads.example.com\n||tracker.example^\n@@||needed.example^\n##.banner");
  // The host announces a settings change while the text is being edited:
  // the page re-renders, the unsaved text must still be there.
  await page.evaluate(() => window.__mock.emit("settings.changed", {}));
  await expect.poll(() => count(page, "privacy.state")).toBeGreaterThan(1);
  await expect(rules).toHaveValue("ads.example.com\n||tracker.example^\n@@||needed.example^\n##.banner");

  await page.getByRole("button", { name: "Save" }).click();
  expect(await last(page, "privacy.set_rules")).toEqual({ text: "ads.example.com\n||tracker.example^\n@@||needed.example^\n##.banner" });
  await expect(page.locator(".tools .hint")).toHaveText("Saved. Blocked: 2, exceptions: 1, skipped: 3. Domains on the list: 128.");
});

test("protection: blocking can be switched back on for a site", async ({ page }) => {
  await open(page);
  const site = page.locator(".list-item", { hasText: "news.example" });
  await site.getByRole("button", { name: "Turn on again" }).click();
  expect(await last(page, "privacy.set_site_protection")).toEqual({ host: "news.example", protect: true });
});

test("data: clearing names what goes away and asks before doing it", async ({ page }) => {
  const errors = await open(page, { "privacy.clear_data": { cleared: true } }, "data");
  await expect(page.locator(".page-header h1")).toHaveText("Browsing data");
  // One column: a short name, and what it means under it.
  const lefts = await page.locator(".checklist .check").evaluateAll((boxes) => boxes.map((box) => Math.round(box.getBoundingClientRect().left)));
  expect(new Set(lefts).size).toBe(1);
  await expect(page.locator(".check-row", { has: page.locator(".check-label", { hasText: /^Cookies$/ }) }).locator(".check-hint")).toHaveText("Signs you out of most sites");
  // Cookies and cache are preselected; add history.
  await page.getByText("Browsing history").click();
  await page.getByRole("button", { name: "Clear selected data" }).click();
  const dialog = page.locator(".dialog");
  // The kinds are listed as words of a sentence.
  await expect(dialog).toContainText("This will delete: browsing history, cookies, cached files, storage of proxies with no open tabs (2). This can't be undone.");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "privacy.clear_data")).toBe(0);

  await page.getByRole("button", { name: "Clear selected data" }).click();
  // The separate stores of proxy tabs that are not open are named too: they
  // can only be removed as a whole.
  await expect(page.locator(".check-row", { hasText: "Storage of 2 proxies with no open tabs" })).toContainText("Removed entirely");
  await page.locator(".dialog").getByRole("button", { name: "Clear selected data" }).click();
  await expect.poll(() => last(page, "privacy.clear_data")).toEqual({ history: true, cookies: true, cache: true, proxy_stores: true });
  await expect(page.locator(".page-toast")).toContainText("Browsing data cleared");
  // Stores that are open are cleared like the main one, and the page says so.
  await expect(page.locator(".section-note", { hasText: "storage of 1 proxy with open tabs" })).toBeVisible();
  // What the profile clears by itself on exit is stated, not guessed.
  await expect(page.locator(".section", { hasText: "Clear when Velocity closes" })).toContainText("Cleared when Velocity closes: cookies and site data.");
  expect(errors).toEqual([]);
});

test("data: the unused stores are a choice of their own", async ({ page }) => {
  await open(page, { "privacy.clear_data": { cleared: true, stores_cleared: 2, stores_removed: 0, stores_failed: 0 } }, "data");
  await page.getByText("removed entirely").click();
  await page.getByRole("button", { name: "Clear selected data" }).click();
  await expect(page.locator(".dialog")).not.toContainText("no open tabs");
  await page.locator(".dialog").getByRole("button", { name: "Clear selected data" }).click();
  await expect.poll(() => last(page, "privacy.clear_data")).toEqual({ cookies: true, cache: true });
});

test("data: without separate stores nothing about them is shown or sent", async ({ page }) => {
  await open(page, { ...state((s) => (s.stores = { open: 0, unused: 0 })), "privacy.clear_data": { cleared: true } }, "data");
  await expect(page.getByText("removed entirely")).toHaveCount(0);
  await expect(page.getByText("open tabs")).toHaveCount(0);
  await page.getByRole("button", { name: "Clear selected data" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Clear selected data" }).click();
  await expect.poll(() => last(page, "privacy.clear_data")).toEqual({ cookies: true, cache: true });
});

test("data: a store that is still in use is reported, not counted as cleared", async ({ page }) => {
  await open(page, { "privacy.clear_data": { cleared: true, stores_cleared: 1, stores_removed: 1, stores_failed: 1 } }, "data");
  await page.getByRole("button", { name: "Clear selected data" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Clear selected data" }).click();
  await expect(page.locator(".page-toast.danger")).toContainText("the storage of 1 proxy is still in use and wasn't cleared");
});

test("data: a failed clear is reported, not presented as done", async ({ page }) => {
  await open(page, { "privacy.clear_data": { __error: { code: "clear_failed", message: "the engine refused" } } }, "data");
  await page.getByRole("button", { name: "Clear selected data" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Clear selected data" }).click();
  await expect(page.locator(".page-toast")).toContainText("The web engine could not clear the data.");
  await expect(page.locator(".page-toast", { hasText: "Browsing data cleared" })).toHaveCount(0);
});

test("permissions: stored decisions are listed and can be forgotten one by one", async ({ page }) => {
  await open(page, {}, "permissions");
  const rows = page.locator("tbody tr");
  await expect(rows).toHaveCount(2);
  // Named like in the address bar; the full origin is on hover.
  await expect(rows.nth(0).locator("td").first()).toHaveText("meet.example");
  await expect(rows.nth(0).locator("td").first()).toHaveAttribute("title", "https://meet.example");
  await expect(rows.nth(0)).toContainText("Camera");
  await expect(rows.nth(0).locator(".badge")).toHaveText("Allowed");
  await expect(rows.nth(1).locator(".badge")).toHaveText("Blocked");
  // Regression guard: flex actions must live inside the cell so buttons never
  // overlap the decision badge (seen with "Разрешено" / "Запретить").
  const badgeBox = await rows.nth(0).locator(".badge").boundingBox();
  const blockBox = await rows.nth(0).getByRole("button", { name: "Block" }).boundingBox();
  expect(badgeBox && blockBox).toBeTruthy();
  expect(badgeBox.x + badgeBox.width).toBeLessThanOrEqual(blockBox.x);
  await rows.nth(1).getByRole("button", { name: "Forget" }).click();
  expect(await last(page, "privacy.permission_remove")).toEqual({ origin: "https://maps.example", kind: "geolocation" });
});

test("permissions: nothing stored is an explained empty state", async ({ page }) => {
  await open(page, state((s) => (s.permissions = [])), "permissions");
  await expect(page.locator(".empty-state")).toContainText("No stored decisions");
});

test("permissions: decisions can be toggled, added manually and filtered through Rust", async ({ page }) => {
  await open(
    page,
    {
      "privacy.permissions_query": {
        items: [{ origin: "https://maps.example", kind: "geolocation", allow: false, updated_at: 1 }],
        total: 2,
        allowed: 1,
        blocked: 1,
      },
    },
    "permissions"
  );
  const rows = page.locator("tbody tr");
  await expect(rows).toHaveCount(2);
  await rows.nth(0).getByRole("button", { name: "Block" }).click();
  await expect.poll(() => last(page, "privacy.permission_set")).toEqual({
    origin: "https://meet.example",
    kind: "camera",
    allow: false,
  });

  await page.getByPlaceholder("Site, e.g. discord.com").fill("discord.com");
  await page.locator(".perm-add").getByRole("button", { name: "Allow" }).click();
  await expect.poll(() => last(page, "privacy.permission_set")).toEqual({
    origin: "discord.com",
    kind: "microphone",
    allow: true,
  });

  await page.getByPlaceholder("Search by site or permission").fill("maps");
  await expect.poll(() => last(page, "privacy.permissions_query")).toEqual({ query: "maps" });
  await expect(rows).toHaveCount(1);
  await expect(rows.nth(0)).toContainText("maps.example");
});

test("leak checks: the proxied address differs from the direct one", async ({ page }) => {
  const asked = await echoService(page, { "api.ipify.org": { ip: "203.0.113.10" }, "api64.ipify.org": { ip: "203.0.113.10" } });
  const errors = await open(
    page,
    { "privacy.check_direct": { checked_at: 1, ok: true, status: "ok", external_ip: "198.51.100.77", country: null, source: "www.cloudflare.com", error: null } },
    "diagnostics"
  );
  await expect(page.locator(".notice.ok").first()).toContainText("sent to the proxy and resolved there");

  await page.getByRole("button", { name: "Check through the browser" }).click();
  const box = page.locator(".diag-box").first();
  await expect(box).toContainText("203.0.113.10");
  await expect(page.locator(".diag-source")).toHaveText("Source: api.ipify.org");
  expect(asked.sort()).toEqual(["api.ipify.org", "api64.ipify.org"]);

  // The proxy is mandatory: a request around it needs an explicit yes.
  await page.getByRole("button", { name: "Check directly" }).click();
  await expect(page.locator(".dialog")).toContainText("reveals your own address");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "privacy.check_direct")).toBe(0);

  await page.getByRole("button", { name: "Check directly" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Check directly" }).click();
  await expect(page.locator(".diag-box", { hasText: "Without a proxy" })).toContainText("198.51.100.77");
  await expect(page.locator(".notice.ok", { hasText: "traffic is going through the proxy" })).toBeVisible();
  expect(errors).toEqual([]);
});

test("leak checks: the same address with and without the proxy is called out", async ({ page }) => {
  await echoService(page, { "api.ipify.org": { ip: "198.51.100.77" }, "api64.ipify.org": { ip: "198.51.100.77" } });
  await open(
    page,
    {
      ...state((s) => (s.diagnostics.kill_switch = false)),
      "privacy.check_direct": { checked_at: 1, ok: true, status: "ok", external_ip: "198.51.100.77", country: null, source: "www.cloudflare.com", error: null },
    },
    "diagnostics"
  );
  await page.getByRole("button", { name: "Check through the browser" }).click();
  await expect(page.locator(".diag-box").first()).toContainText("198.51.100.77");
  // Without the kill switch no confirmation is needed.
  await page.getByRole("button", { name: "Check directly" }).click();
  await expect(page.locator(".notice.danger")).toContainText("NOT going through a proxy");
});

test("leak checks: an IPv6 address next to the IPv4 one is a warning, an unreachable service is not a result", async ({ page }) => {
  await echoService(page, { "api.ipify.org": { ip: "203.0.113.10" }, "api64.ipify.org": { ip: "2001:db8::17" } });
  await open(page, {}, "diagnostics");
  await page.getByRole("button", { name: "Check through the browser" }).click();
  await expect(page.locator(".diag-box").first()).toContainText("2001:db8::17");
  await expect(page.locator(".notice.warn")).toContainText("this IPv6 address may be your own");
});

test("leak checks: a service that cannot be reached is reported as such", async ({ page }) => {
  await echoService(page, {});
  await open(page, {}, "diagnostics");
  await page.getByRole("button", { name: "Check through the browser" }).click();
  const box = page.locator(".diag-box").first();
  await expect(box).toContainText("the service could not be reached");
  await expect(page.locator(".notice.warn")).toHaveCount(0);
});

test("leak checks: WebRTC candidates are shown as the engine reports them", async ({ page }) => {
  await fakeWebRtc(page, [
    "candidate:1 1 udp 2113937151 4c1a9d3e-7c2f-4d8e-9f0a-112233445566.local 51234 typ host generation 0",
    "candidate:2 1 udp 1677729535 198.51.100.77 51234 typ srflx raddr 0.0.0.0 rport 0 generation 0",
  ]);
  await open(page, {}, "diagnostics");
  await page.getByRole("button", { name: "Check WebRTC" }).click();
  await expect(page.locator(".notice.warn")).toContainText("WebRTC exposes a public address to pages: 198.51.100.77", { timeout: 8000 });
  await expect(page.locator(".diag-box")).toContainText("4c1a9d3e-7c2f-4d8e-9f0a-112233445566.local");
  const rtc = await page.evaluate(() => window.__rtc);
  expect(rtc.created).toBe(1);
  expect(rtc.closed).toBe(1);
});

test("leak checks: only masked local candidates means nothing public was exposed", async ({ page }) => {
  await fakeWebRtc(page, ["candidate:1 1 udp 2113937151 4c1a9d3e-7c2f-4d8e-9f0a-112233445566.local 51234 typ host generation 0"]);
  await open(page, {}, "diagnostics");
  await page.getByRole("button", { name: "Check WebRTC" }).click();
  await expect(page.locator(".notice.ok", { hasText: "No public address was exposed through WebRTC." })).toBeVisible({ timeout: 8000 });
});

test("leak checks: the DNS note follows the actual route, and limits are stated", async ({ page }) => {
  await open(page, state((s) => Object.assign(s.diagnostics, { proxy_mode: "direct", kill_switch: false, dns: "local", gateway: false })), "diagnostics");
  await expect(page.locator(".section", { hasText: "DNS lookups" })).toContainText("looked up by this computer's own DNS settings");
  await expect(page.locator(".diag-limits")).toContainText("A hidden IP address is not anonymity: accounts, cookies and browser traits still identify you.");
});

test("leak checks: a failed direct check and a failed WebRTC check are told in words", async ({ page }) => {
  await page.addInitScript(() => {
    window.RTCPeerConnection = class {
      constructor() {
        throw new Error("RTCPeerConnection is gone");
      }
    };
  });
  await open(
    page,
    {
      ...state((s) => (s.diagnostics.kill_switch = false)),
      "privacy.check_direct": { checked_at: 1, ok: false, status: "target_unreachable", external_ip: null, country: null, source: null, error: "connection refused (os error 10061)" },
    },
    "diagnostics",
    "ru"
  );
  await page.getByRole("button", { name: "Проверить напрямую" }).click();
  await expect(page.locator(".notice.danger")).toHaveText("Не удалось напрямую связаться с сервисом проверки.");
  await page.getByRole("button", { name: "Проверить WebRTC" }).click();
  await expect(page.locator(".notice.danger").nth(1)).toHaveText("Не удалось выполнить проверку WebRTC.");
  await expect(page.locator("#app")).not.toContainText(/os error|RTCPeerConnection|target_unreachable/);
});

test("russian: the page is fully translated", async ({ page }) => {
  const errors = await open(page, {}, "diagnostics", "ru");
  await expect(page.locator(".page-header h1")).toHaveText("Проверка утечек");
  await expect(page.locator(".diag-limits")).toContainText("Скрытый IP-адрес — ещё не анонимность");
  for (const name of ["Защита", "Данные браузера", "Разрешения сайтов"]) {
    await page.locator(".nav-item", { hasText: name }).click();
    await expect(page.locator(".page-header h1")).toHaveText(name);
    // An untranslated key would show up as its dotted name.
    expect(await page.locator("#app").innerText()).not.toMatch(/\b(pv|set|pm)\.[a-z_.]+/);
  }
  expect(errors).toEqual([]);
});

test("the filter lists are shown with what is known of them and are switched", async ({ page }) => {
  const errors = await open(page);
  const lists = page.locator(".section", { hasText: "Filter lists" });
  await expect(lists).toContainText("EasyList");
  await expect(lists).toContainText("71,234 rules, updated");
  await expect(lists).toContainText("Could not be fetched");
  await expect(lists).toContainText("Off");
  const row = lists.locator(".row", { hasText: "EasyPrivacy" });
  await row.locator("input[type=checkbox], .toggle, [role=switch]").first().click();
  expect(await last(page, "privacy.set_list")).toEqual({ id: "easyprivacy", enabled: true });
  await lists.locator("[data-action=update-lists]").click();
  expect(await count(page, "privacy.update_lists")).toBe(1);
  expect(errors).toEqual([]);
});

test("data: private cleanup does not offer normal history or unused proxy stores", async ({ page }) => {
  await open(page, { ...state(s => { s.private = true; }), "privacy.clear_data": { cleared: true } }, "data");
  await expect(page.getByText("Download list", { exact: true })).toBeVisible();
  expect(await page.locator(".check-row", { hasText: "Browsing history" }).count()).toBe(0);
  await page.getByText("Download list", { exact: true }).click();
  await page.getByRole("button", { name: "Clear selected data" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Clear selected data" }).click();
  await expect.poll(() => last(page, "privacy.clear_data")).toEqual({ downloads: true, cookies: true, cache: true });
});

test("private permissions never render normal profile decisions or remove actions", async ({ page }) => {
  await open(page, state(s => { s.private = true; }), "permissions");
  await expect(page.locator(".perm-results")).toHaveCount(1);
  await expect(page.locator(".perm-table, .perm-add")).toHaveCount(0);
  await expect(page.locator(".perm-count")).toHaveText("Results: 0");
  expect(await count(page, "privacy.permission_remove")).toBe(0);
});
