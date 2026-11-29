// velocity://proxy - the Proxy Manager page.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors, defaults } = require("../mock-host");

async function open(page, overrides = {}, query = "theme=dark&lang=en") {
  const errors = collectErrors(page);
  await installMockHost(page, overrides);
  await page.goto(`/pages/proxy.html?${query}`);
  await expect.poll(() => page.evaluate(() => window.__mock.count("proxy.state"))).toBeGreaterThan(0);
  await expect(page.locator(".page-header h1")).toBeVisible();
  return errors;
}

const last = (page, cmd) => page.evaluate((cmd) => window.__mock.last(cmd), cmd);
const count = (page, cmd) => page.evaluate((cmd) => window.__mock.count(cmd), cmd);

test("lists proxies with what the last check measured", async ({ page }) => {
  const errors = await open(page);
  const rows = page.locator(".proxy-table tbody tr");
  await expect(rows).toHaveCount(3);
  // The proxy in use is marked.
  await expect(rows.nth(0)).toContainText("Frankfurt 1");
  await expect(rows.nth(0).locator(".badge.accent")).toHaveText("In use");
  // Measured latency, the address and the country the check service reported.
  await expect(rows.nth(0).locator(".probe.good")).toContainText("84 ms");
  await expect(rows.nth(0).locator(".probe.good")).toContainText("203.0.113.10");
  await expect(rows.nth(0).locator(".probe.good")).toContainText("DE");
  await expect(rows.nth(0).locator(".reliability")).toContainText("95%");
  // A failing proxy says why.
  await expect(rows.nth(2).locator(".probe.bad")).toContainText("Wrong user name or password");
  await expect(rows.nth(2).locator(".badge.danger")).toHaveText("Not responding");
  // User names are shown, passwords never are.
  await expect(rows.nth(0)).toContainText("alice");
  expect(await page.content()).not.toContain("password\":");
  expect(errors).toEqual([]);
});

test("filters by text, group and favorites", async ({ page }) => {
  await open(page);
  const rows = page.locator(".proxy-table tbody tr");
  await page.getByPlaceholder("Search by name").fill("socks");
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText("Amsterdam SOCKS");
  await page.getByPlaceholder("Search by name").fill("");
  await page.locator(".tools select").selectOption("EU");
  await expect(rows).toHaveCount(2);
  await page.getByText("Favorites only").click();
  await expect(rows).toHaveCount(1);
  await page.getByPlaceholder("Search by name").fill("nothing matches this");
  await expect(page.locator(".empty-state")).toContainText("No proxy matches");
});

test("switching proxy and mode goes through the host", async ({ page }) => {
  await open(page, { "proxy.activate": { restart: false }, "proxy.set_mode": { restart: false } });
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByRole("button", { name: "Use" }).click();
  expect(await last(page, "proxy.activate")).toEqual({ id: 8 });
  await page.locator(".mode-card .segmented button", { hasText: "Rotation" }).click();
  expect(await last(page, "proxy.set_mode")).toEqual({ mode: "rotation" });
  // PAC needs an address first: the mode is not switched blindly.
  const before = await count(page, "proxy.set_mode");
  await page.locator(".mode-card .segmented button", { hasText: "PAC script" }).click();
  expect(await count(page, "proxy.set_mode")).toBe(before);
  await expect(page.locator(".page-toast")).toContainText("PAC script first");
});

test("adding a proxy sends the password once and never shows it again", async ({ page }) => {
  const errors = await open(page, {
    "proxy.add": { id: 12 },
    "proxy.test_draft": {
      checked_at: 1, ok: true, status: "ok", connect_ms: 20, tunnel_ms: 55, latency_ms: 101, total_ms: 180,
      external_ip: "198.51.100.77", country: "CA", source: "check.example", error: null,
    },
  });
  await page.getByRole("button", { name: "Add proxy" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("select").first().selectOption("socks5");
  // The default port follows the type.
  await expect(dialog.locator('input[type="number"]')).toHaveValue("1080");
  await dialog.locator('input[placeholder="proxy.example.com"]').fill("socks.example.net");
  await dialog.locator('input[autocomplete="off"]').fill("carol");
  await dialog.locator('input[type="password"]').fill("s3cret-pass");
  // The safety notes reflect the choice: SOCKS5 with a password is not encrypted.
  await expect(dialog.locator(".safety-notes")).toContainText("travel to the proxy unencrypted");

  await dialog.getByRole("button", { name: "Check" }).click();
  await expect(dialog.locator(".test-result")).toContainText("198.51.100.77");
  await expect(dialog.locator(".test-result")).toContainText("CA (as reported by check.example)");
  expect((await last(page, "proxy.test_draft")).proxy.password).toBe("s3cret-pass");

  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  const sent = await last(page, "proxy.add");
  expect(sent.proxy).toMatchObject({ kind: "socks5", host: "socks.example.net", port: 1080, username: "carol", password: "s3cret-pass" });
  expect(await page.content()).not.toContain("s3cret-pass");
  expect(errors).toEqual([]);
});

test("editing keeps the stored password unless a new one is typed", async ({ page }) => {
  await open(page, { "proxy.update": { id: 7 } });
  await page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).getByTitle("Edit").click();
  const dialog = page.locator(".dialog");
  // The stored password is not put into the field.
  await expect(dialog.locator('input[type="password"]')).toHaveValue("");
  await dialog.getByRole("button", { name: "Save" }).click();
  const kept = await last(page, "proxy.update");
  expect(kept.id).toBe(7);
  expect("password" in kept.proxy).toBe(false);

  await page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).getByTitle("Edit").click();
  await page.locator(".dialog").getByText("Remove the saved password").click();
  await page.locator(".dialog").getByRole("button", { name: "Save" }).click();
  expect((await last(page, "proxy.update")).proxy.password).toBe("");
});

test("a host error is shown in the dialog and nothing closes", async ({ page }) => {
  await open(page, { "proxy.add": { __error: { code: "bad_host", message: "'x y' is not a valid host name or IP address" } } });
  await page.getByRole("button", { name: "Add proxy" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Save" }).click();
  await expect(page.locator(".page-toast")).toContainText("not a valid host name");
  await expect(page.locator(".dialog")).toHaveCount(1);
});

test("import uses exactly the chosen format and previews the result", async ({ page }) => {
  const report = {
    accepted: 2, duplicates: 1, truncated: 0, rejected_count: 1,
    rejected: [{ line: 3, code: "wrong_shape", message: "expected host:port:user:password" }],
    sample: [{ kind: "http", host: "1.2.3.4", port: 8080, username: "alice", has_password: true }],
  };
  const errors = await open(page, {
    "proxy.import_preview": report,
    "proxy.import": { ...report, added: 2, existing: 0, ids: [20, 21] },
  });
  await page.getByRole("button", { name: "Import" }).first().click();
  const dialog = page.locator(".dialog");
  // Both required formats are offered by name.
  const formats = await dialog.locator("select").first().locator("option").allTextContents();
  expect(formats).toContain("host:port");
  expect(formats).toContain("host:port:user:password");
  await dialog.locator("select").first().selectOption("host_port_user_pass");
  await dialog.locator("textarea").fill("1.2.3.4:8080:alice:pw\n5.6.7.8:8080:bob:pw\nbroken");
  await expect(dialog.locator(".import-preview")).toContainText("Ready to import: 2");
  await expect(dialog.locator(".import-preview .rejected")).toContainText("Line 3: expected host:port:user:password");
  // Passwords in the preview are masked.
  await expect(dialog.locator(".import-preview .sample")).toContainText("••••••");
  expect(await last(page, "proxy.import_preview")).toMatchObject({ format: "host_port_user_pass", kind: "http" });

  await dialog.getByRole("button", { name: "Import" }).click();
  expect(await last(page, "proxy.import")).toMatchObject({ format: "host_port_user_pass" });
  await expect(page.locator(".page-toast")).toContainText("Added: 2");
  expect(errors).toEqual([]);
});

test("export includes passwords only after an explicit choice", async ({ page }) => {
  await open(page, { "proxy.export": { text: "203.0.113.10:8080\n", count: 3, extension: "txt" } });
  await page.getByRole("button", { name: "Export" }).first().click();
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".export-warning")).toBeHidden();
  await dialog.getByRole("button", { name: "Save to file" }).click();
  expect(await last(page, "proxy.export")).toEqual({ ids: [], format: "host_port", include_passwords: false });
});

test("an export with passwords is left to the browser: the page gets no text", async ({ page }) => {
  // With passwords the host answers "confirm in my own bar" and nothing else.
  const errors = await open(page, { "proxy.export": { confirm: true, count: 3 } });
  await page.getByRole("button", { name: "Export" }).first().click();
  const dialog = page.locator(".dialog");
  await expect(dialog.getByRole("button", { name: "Copy" })).toBeEnabled();
  await dialog.getByText("Include passwords").click();
  await expect(dialog.locator(".export-warning")).toContainText("readable form");
  await expect(dialog.locator(".export-warning")).toContainText("writes the file itself");
  // Nothing to copy: the passwords never come here.
  await expect(dialog.getByRole("button", { name: "Copy" })).toBeDisabled();
  await dialog.locator("select").selectOption("json");
  // The page must not try to save a file of its own.
  let downloads = 0;
  page.on("download", () => (downloads += 1));
  await dialog.getByRole("button", { name: "Save to file" }).click();
  expect(await last(page, "proxy.export")).toEqual({ ids: [], format: "json", include_passwords: true });
  await expect(page.locator(".page-toast")).toContainText("Confirm the export in the bar");
  await page.waitForTimeout(200);
  expect(downloads).toBe(0);
  expect(errors).toEqual([]);
});

test("deleting asks first and names the consequences", async ({ page }) => {
  await open(page, { "proxy.delete": { deleted: 1 } });
  // Proxy 8 is used by a site rule.
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("Amsterdam SOCKS");
  await expect(dialog).toContainText("1 site rule that uses them will be deleted too");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "proxy.delete")).toBe(0);

  await page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).getByTitle("Delete").click();
  await expect(page.locator(".dialog")).toContainText("no proxy will be selected");
  await page.locator(".dialog").getByRole("button", { name: "Delete" }).click();
  expect(await last(page, "proxy.delete")).toEqual({ ids: [7] });
});

test("bulk actions work on the selection", async ({ page }) => {
  await open(page, { "proxy.test": { started: [7, 8] } });
  await expect(page.locator(".bulk-bar")).toBeHidden();
  const rows = page.locator(".proxy-table tbody tr");
  await rows.nth(0).locator('input[type="checkbox"]').check();
  await rows.nth(1).locator('input[type="checkbox"]').check();
  await expect(page.locator(".bulk-bar")).toContainText("2 selected");
  await page.locator(".bulk-bar").getByRole("button", { name: "Check" }).click();
  expect(await last(page, "proxy.test")).toEqual({ ids: [7, 8] });
});

test("check results pushed by the host update the row", async ({ page }) => {
  await open(page);
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  state.proxies[2].last_check = {
    checked_at: Date.now(), ok: true, status: "ok", connect_ms: 12, tunnel_ms: 30, latency_ms: 47, total_ms: 99,
    external_ip: "192.0.2.55", country: null, source: "www.cloudflare.com", error: null,
  };
  state.proxies[2].down = false;
  await page.evaluate((state) => {
    window.__mock.fixtures["proxy.state"] = state;
    window.__mock.emit("proxy.checked", { id: 9, result: state.proxies[2].last_check });
  }, state);
  const row = page.locator(".proxy-table tbody tr", { hasText: "Backup" });
  await expect(row.locator(".probe.good")).toContainText("192.0.2.55");
  // No country was reported, so none is shown.
  await expect(row.locator(".probe.good")).not.toContainText("·  ·");
  await expect(row.locator(".badge.danger")).toHaveCount(0);
});

test("status notices state plainly what happens to traffic", async ({ page }) => {
  const blocked = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  Object.assign(blocked, { blocked: true, status: "blocked", current_id: null });
  await open(page, { "proxy.state": blocked });
  await expect(page.locator(".notice.danger")).toContainText("nothing is sent directly");

  const fallback = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  Object.assign(fallback, { direct_fallback: true, kill_switch: false, status: "fallback", current_id: null });
  await page.evaluate((state) => {
    window.__mock.fixtures["proxy.state"] = state;
    window.__mock.emit("proxy.changed", null);
  }, fallback);
  await expect(page.locator(".notice.warn")).toContainText("DIRECTLY");

  const restart = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  restart.gateway = { running: false, wanted: true, port: null };
  await page.evaluate((state) => {
    window.__mock.fixtures["proxy.state"] = state;
    window.__mock.emit("proxy.changed", null);
  }, restart);
  await expect(page.locator(".notice.warn")).toContainText("has to restart");
  await page.locator(".notice.warn").getByRole("button", { name: "Restart now" }).click();
  expect(await count(page, "app.restart")).toBe(1);
});

test("site rules: list, toggle, add and inspect a route", async ({ page }) => {
  const errors = await open(page, {
    "proxy.rule_add": { id: 9 },
    "proxy.rule_update": { id: 3 },
    "proxy.explain": { host: "git.work.example", route: "proxy", proxy: { id: 8, name: "Amsterdam SOCKS" }, why: "rule", rule_id: 1, effective: true },
  });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  const rules = page.locator(".list-item.rule");
  await expect(rules).toHaveCount(3);
  await expect(rules.nth(0)).toContainText("work.example");
  await expect(rules.nth(0).locator(".rule-target")).toContainText("Amsterdam SOCKS");
  await expect(rules.nth(1).locator(".rule-target.block")).toBeVisible();
  // A rule may list several domains, each shown on its own line.
  await expect(rules.nth(1).locator(".rule-pattern")).toHaveCount(2);
  await expect(rules.nth(1)).toContainText("*.ads.example");
  await expect(rules.nth(1)).toContainText("tracker.example");
  // What a rule does and does not cover is stated on the page.
  await expect(page.locator(".notice").first()).toContainText("follow the rules for those domains");

  await rules.nth(2).locator(".switch").click();
  expect(await last(page, "proxy.rule_update")).toMatchObject({ id: 3, rule: { pattern: "192.168.0.0/16", enabled: true } });

  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.locator(".dialog");
  // Several domains at once, one per line - sent as typed; the host
  // canonicalizes and stores them.
  await dialog.locator('textarea[placeholder^="example.com"]').fill("youtube.com\n*.googlevideo.com");
  await dialog.locator(".segmented button", { hasText: "Directly" }).click();
  await dialog.getByRole("button", { name: "Save" }).click();
  expect(await last(page, "proxy.rule_add")).toMatchObject({ rule: { pattern: "youtube.com\n*.googlevideo.com", action: "direct", proxy_id: null, enabled: true } });

  await page.locator('input[placeholder="www.example.com"]').fill("git.work.example");
  await page.getByRole("button", { name: "Show route" }).click();
  expect(await last(page, "proxy.explain")).toEqual({ host: "git.work.example" });
  await expect(page.locator(".explain-output")).toContainText('through "Amsterdam SOCKS"');
  await expect(page.locator(".explain-output")).toContainText("Site rule: work.example");
  expect(errors).toEqual([]);
});

test("a rule with many domains shows a few and expands on demand", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  state.rules[1].pattern = "a.example\nb.example\nc.example\nd.example\ne.example";
  await open(page, { "proxy.state": state });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  const rule = page.locator(".list-item.rule").nth(1);
  // Only the first three are shown, with a control for the rest.
  await expect(rule.locator(".rule-pattern")).toHaveCount(3);
  const more = rule.locator(".rule-more");
  await expect(more).toHaveText("show 2 more");
  await more.click();
  await expect(rule.locator(".rule-pattern")).toHaveCount(5);
  await expect(rule.locator(".rule-more")).toHaveText("collapse");
  await rule.locator(".rule-more").click();
  await expect(rule.locator(".rule-pattern")).toHaveCount(3);
});

test("rotation settings are saved as a whole object", async ({ page }) => {
  await open(page, { "settings.set": { restart_required: false }, "proxy.rotate_now": { name: "Amsterdam SOCKS" } });
  await page.locator(".nav-item", { hasText: "Rotation" }).click();
  await expect(page.locator(".notice").first()).toContainText("not the active mode");
  await page.locator(".row", { hasText: "One proxy per site" }).locator(".switch").click();
  const sent = await last(page, "settings.set");
  expect(sent.key).toBe("proxy_rotation");
  expect(sent.value).toMatchObject({ sticky_per_site: true, strategy: "round_robin", interval_secs: 600, schedule: ["08:30"] });
  // The promise about transfers in progress is on the page.
  await expect(page.locator(".content")).toContainText("finish on the proxy they started on");
});

test("safety: the kill switch and failover are explicit settings", async ({ page }) => {
  await open(page, { "settings.set": { restart_required: false } });
  await page.locator(".nav-item", { hasText: "Failover & safety" }).click();
  await page.locator(".row", { hasText: "Block connections when no proxy is available" }).locator(".switch").click();
  expect(await last(page, "settings.set")).toEqual({ key: "proxy_kill_switch", value: false });
  // No claim of anonymity anywhere - the opposite is stated.
  await expect(page.locator(".facts")).toContainText("does not make you anonymous");
});

test("diagnostics: a direct check under a mandatory proxy needs confirmation", async ({ page }) => {
  await open(page, {
    "proxy.check_direct": {
      checked_at: 1, ok: true, status: "ok", connect_ms: 9, tunnel_ms: 9, latency_ms: 40, total_ms: 70,
      external_ip: "192.0.2.1", country: null, source: "www.cloudflare.com", error: null,
    },
    "proxy.pac": { text: 'function FindProxyForURL(url, host) {\n  return "DIRECT";\n}\n' },
  });
  await page.locator(".nav-item", { hasText: "Diagnostics" }).click();
  await expect(page.locator(".table")).toContainText("Frankfurt 1");
  await page.getByRole("button", { name: "Check directly" }).click();
  await expect(page.locator(".dialog")).toContainText("reveals your own address");
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "proxy.check_direct")).toBe(0);
  await page.getByRole("button", { name: "Check directly" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Check directly" }).click();
  await expect(page.locator(".test-result")).toContainText("192.0.2.1");
  // The country was not reported, and the page says so instead of guessing.
  await expect(page.locator(".test-result")).toContainText("not reported");

  await page.getByRole("button", { name: "Show" }).click();
  await expect(page.locator("pre.pac")).toContainText("FindProxyForURL");
});

test("renders in Russian", async ({ page }) => {
  const errors = await open(page, {}, "theme=dark&lang=ru");
  await expect(page.locator(".page-header h1")).toHaveText("Менеджер прокси");
  await expect(page.locator(".proxy-table tbody tr").first().locator(".badge.accent")).toHaveText("Используется");
  await page.locator(".nav-item", { hasText: "Резерв и защита" }).click();
  await expect(page.locator(".facts")).toContainText("не делает вас анонимным");
  expect(errors).toEqual([]);
});

// ------------------------------------------------------------------ VPN keys --

const KEY = "vless://b831381d-6324-4d53-ad4f-8cda48b30811@198.51.100.7:443?security=reality&pbk=Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw&sni=www.example.com&sid=6ba85179&flow=xtls-rprx-vision#Frankfurt";

test("a VPN key is shown before it is added, and added as pasted", async ({ page }) => {
  const errors = await open(page);
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("Add a VPN key");
  const add = dialog.locator('[data-action="add-keys"]');
  await expect(add).toBeDisabled();

  await dialog.locator("textarea").fill(KEY);
  await expect(dialog.locator(".key-row.ok")).toHaveCount(1);
  await expect(dialog.locator(".key-row.ok .key-name")).toHaveText("Frankfurt");
  await expect(dialog.locator(".key-row.ok .key-sub")).toHaveText("198.51.100.7:443 · REALITY + Vision");
  await expect(dialog.locator(".key-count")).toHaveText("Can be added: 1 of 1");
  expect(await last(page, "proxy.key_preview")).toEqual({ text: KEY, allow_insecure: false });
  await expect(add).toBeEnabled();

  await dialog.locator('input[list="pm-groups"]').fill("VPN");
  await add.click();
  expect(await last(page, "proxy.key_add")).toEqual({ text: KEY, allow_insecure: false, group: "VPN" });
  await expect(page.locator(".page-toast")).toContainText("Added: 1, updated: 0, already there: 0, left out: 0");
  await expect(dialog).toHaveCount(0);
  // The key itself is nowhere on the page afterwards.
  expect(await page.content()).not.toContain("b831381d");
  expect(errors).toEqual([]);
});

test("keys that cannot be used are named, and a careless key needs consent", async ({ page }) => {
  const preview = {
    subscription: false,
    total: 4,
    usable: 1,
    needs_consent: 1,
    keys: [
      { line: 1, ok: true, name: "", host: "2001:db8::1", port: 8443, summary: "TLS", notes: [] },
      { line: 2, ok: false, code: "unsupported_transport", subject: "ws", message: "the link uses the transport 'ws'" },
      { line: 3, ok: false, code: "other_protocol", subject: "vmess", message: "the key is for the protocol 'vmess'" },
      { line: 5, ok: false, code: "insecure_needs_consent", subject: null, message: "the link switches off the verification" },
    ],
  };
  const errors = await open(page, { "proxy.key_preview": preview });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("several\nlines");
  await expect(dialog.locator(".key-row")).toHaveCount(4);
  // A key without a name is listed by its address.
  await expect(dialog.locator(".key-row.ok .key-name")).toHaveText("[2001:db8::1]:8443");
  const bad = dialog.locator(".key-row.bad");
  await expect(bad.nth(0)).toHaveText("Line 2: the transport “ws” is not supported (only TCP is)");
  await expect(bad.nth(1)).toHaveText("Line 3: a key of the protocol “vmess” - only VLESS is supported");
  await expect(bad.nth(2)).toContainText("Line 5: the key switches off the verification");
  await expect(dialog.locator(".key-count")).toHaveText("Can be added: 1 of 4");

  // The consent is the user's to give: the box is offered, not ticked.
  const consent = dialog.locator(".check-row", { hasText: "allowInsecure" });
  await expect(consent).toBeVisible();
  await expect(consent.locator("input")).not.toBeChecked();
  await consent.locator("input").check();
  await expect.poll(async () => (await last(page, "proxy.key_preview")).allow_insecure).toBe(true);
  await dialog.locator('[data-action="add-keys"]').click();
  expect((await last(page, "proxy.key_add")).allow_insecure).toBe(true);
  expect(errors).toEqual([]);
});

test("text without a key cannot be added", async ({ page }) => {
  await open(page, { "proxy.key_preview": { subscription: false, total: 0, usable: 0, needs_consent: 0, keys: [] } });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("hello");
  await expect(dialog.locator(".notice.warn")).toContainText("There are no keys in this text");
  await expect(dialog.locator('[data-action="add-keys"]')).toBeDisabled();
  expect(await count(page, "proxy.key_add")).toBe(0);
});

test("a subscription address is fetched, and a certificate nobody vouches for is the user's decision", async ({ page }) => {
  const address = "https://198.51.100.9:2096/sub/abcdef";
  const fingerprint = Array.from({ length: 32 }, (_, index) => index.toString(16).padStart(2, "0").toUpperCase()).join(":");
  const errors = await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { untrusted: { fingerprint, detail: "the certificate was not accepted" } },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill(address);
  await expect(dialog.locator(".notice")).toContainText("This is a subscription address");
  await expect(dialog.locator('[data-action="add-keys"]')).toBeDisabled();
  // Nothing is fetched until the user asks.
  expect(await count(page, "proxy.key_fetch")).toBe(0);

  await dialog.locator('[data-action="fetch"]').click();
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: address });
  // The server's certificate is not trusted: the fingerprint is shown and
  // nothing has been taken from the server.
  await expect(dialog.locator(".notice.warn")).toContainText("could not be verified");
  await expect(dialog.locator(".fingerprint")).toHaveText(fingerprint);
  await expect(dialog.locator('[data-action="add-keys"]')).toBeDisabled();

  // The user accepts exactly that certificate; the keys arrive.
  await page.evaluate(() => {
    window.__mock.fixtures["proxy.key_fetch"] = { text: "FETCHED-KEYS", unprotected: false };
    window.__mock.fixtures["proxy.key_preview"] = {
      subscription: false,
      total: 2,
      usable: 2,
      needs_consent: 0,
      keys: [
        { line: 1, ok: true, name: "A", host: "198.51.100.9", port: 443, summary: "REALITY + Vision", notes: [] },
        { line: 2, ok: true, name: "B", host: "198.51.100.9", port: 8443, summary: "TLS, certificate not verified", notes: [] },
      ],
    };
  });
  await dialog.locator('[data-action="trust"]').click();
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: address, trusted: fingerprint });
  await expect(dialog.locator(".notice.ok")).toContainText("The keys were fetched");
  await expect(dialog.locator(".key-row.ok")).toHaveCount(2);
  // What is previewed and added is what was fetched, not the address.
  expect((await last(page, "proxy.key_preview")).text).toBe("FETCHED-KEYS");
  await dialog.locator('[data-action="add-keys"]').click();
  expect((await last(page, "proxy.key_add")).text).toBe("FETCHED-KEYS");
  expect(errors).toEqual([]);
});

test("a failed fetch says why and adds nothing", async ({ page }) => {
  await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { __error: { code: "bad_status", message: "the server answered with status 404" } },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("https://sub.example/x");
  await dialog.locator('[data-action="fetch"]').click();
  await expect(dialog.locator(".notice.danger")).toContainText("The keys could not be fetched: the server answered with status 404");
  await expect(dialog.locator('[data-action="add-keys"]')).toBeDisabled();
});

function withKey() {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  state.proxies.push({
    id: 12, name: "Frankfurt", kind: "vless", host: "198.51.100.7", port: 443, username: "", has_password: true, favorite: false,
    group: "VPN", notes: "my own note", position: 4, created_at: 1, updated_at: 1, last_check: null, reliability: { ok: 0, total: 0 },
    reliability_percent: null, down: false, error: null, password_unreadable: false, checking: false,
    safety: ["link_encrypted", "vless_tls_fingerprint", "operator_sees_destinations"], is_key: true, detail: "REALITY + Vision",
    traffic: { connections: 0, failures: 0, bytes_up: 0, bytes_down: 0 },
  });
  return state;
}

test("a key is listed as a VPN, and only how it is listed can be edited", async ({ page }) => {
  const errors = await open(page, { "proxy.state": withKey(), "proxy.update": { id: 12 } });
  const row = page.locator(".proxy-table tbody tr", { hasText: "Frankfurt" }).last();
  await expect(row.locator(".kind.vless")).toHaveText("VPN");
  await expect(row.locator(".cell-sub")).toHaveText("198.51.100.7:443 · REALITY + Vision · VPN");

  await row.getByTitle("Edit").click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("198.51.100.7:443 · REALITY + Vision");
  // No address, port, user name or password to type: the key says it all.
  await expect(dialog.locator('input[type="password"]')).toHaveCount(0);
  await expect(dialog.locator('input[type="number"]')).toHaveCount(0);
  await expect(dialog.locator(".safety-note")).toHaveCount(3);
  await expect(dialog.locator(".safety-note").nth(1)).toContainText("does not look like an ordinary browser");
  const inputs = dialog.locator('input[type="text"]');
  await expect(inputs.nth(0)).toHaveValue("Frankfurt");
  await expect(inputs.nth(2)).toHaveValue("my own note");
  await inputs.nth(0).fill("Home VPN");
  await dialog.getByRole("button", { name: "Save" }).click();
  expect(await last(page, "proxy.update")).toEqual({
    id: 12,
    proxy: { name: "Home VPN", kind: "vless", host: "198.51.100.7", port: 443, group: "VPN", favorite: false, notes: "my own note" },
  });
  expect(errors).toEqual([]);
});

test("the note of a proxy is the user's own text", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  state.proxies[0].notes = "bought in March";
  await open(page, { "proxy.state": state });
  await page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).getByTitle("Edit").click();
  const dialog = page.locator(".dialog");
  await expect(dialog.locator('input[maxlength="500"]')).toHaveValue("bought in March");
});
