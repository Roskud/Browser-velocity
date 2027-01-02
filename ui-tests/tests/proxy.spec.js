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
/** Opens the "More" menu of the page header and picks an item. */
async function fromMenu(page, action) {
  await page.locator('.page-header [data-action="more"]').click();
  await page.locator(`.page-menu [data-action="${action}"]`).click();
}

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
  await page.getByPlaceholder("Search proxies").fill("socks");
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText("Amsterdam SOCKS");
  await page.getByPlaceholder("Search proxies").fill("");
  await page.locator(".tools select").selectOption("EU");
  await expect(rows).toHaveCount(2);
  await page.getByText("Favorites only").click();
  await expect(rows).toHaveCount(1);
  await page.getByPlaceholder("Search proxies").fill("nothing matches this");
  await expect(page.locator(".empty-state")).toContainText("No proxy matches");
});

test("switching proxy and mode goes through the host", async ({ page }) => {
  await open(page, { "proxy.activate": { restart: false }, "proxy.set_mode": { restart: false } });
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByRole("button", { name: "Use" }).click();
  expect(await last(page, "proxy.activate")).toEqual({ id: 8 });
  await page.locator('[data-action="mode-options"]').click();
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
  await fromMenu(page, "import");
  const dialog = page.locator(".dialog");
  // Both required formats are offered by name.
  const formats = await dialog.locator("select").first().locator("option").allTextContents();
  expect(formats).toContain("host:port");
  expect(formats).toContain("host:port:user:password");
  await dialog.locator("select").first().selectOption("host_port_user_pass");
  await dialog.locator("textarea").fill("1.2.3.4:8080:alice:pw\n5.6.7.8:8080:bob:pw\nbroken");
  await expect(dialog.locator(".import-preview")).toContainText("To be added: 2");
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
  await fromMenu(page, "export");
  const dialog = page.locator(".dialog");
  await expect(dialog.locator(".export-warning")).toBeHidden();
  await dialog.getByRole("button", { name: "Save to file" }).click();
  expect(await last(page, "proxy.export")).toEqual({ ids: [], format: "host_port", include_passwords: false });
});

test("an export with passwords is left to the browser: the page gets no text", async ({ page }) => {
  // With passwords the host answers "confirm in my own bar" and nothing else.
  const errors = await open(page, { "proxy.export": { confirm: true, count: 3 } });
  await fromMenu(page, "export");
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

test("deleting a proxy used by rules offers ranked replacements and keeps the rules", async ({ page }) => {
  await open(page, { "proxy.delete": { deleted: 1 }, "proxy.activate": { restart: false } });
  // Proxy 8 is used by a site rule; the alternatives are a working proxy
  // and one that is temporarily down.
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("Amsterdam SOCKS");
  await expect(dialog).toContainText("1 site rule uses");
  await expect(dialog.locator(".delete-rule-chip")).toHaveText(["work.example"]);
  // What is known about each alternative: type, state, latency - the
  // working one first and recommended, the one that is down after it.
  const rows = dialog.locator(".replacement-row");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0)).toContainText("Frankfurt 1");
  await expect(rows.nth(0)).toContainText("HTTP");
  await expect(rows.nth(0)).toContainText(/Working · 84\s*ms/);
  await expect(rows.nth(0).locator(".badge.ok")).toHaveText("recommended");
  await expect(rows.nth(1)).toContainText("Backup");
  await expect(rows.nth(1)).toContainText("Temporarily unavailable");
  await expect(dialog.locator("select").first()).toHaveValue("proxy:7");
  await expect(dialog.locator("select").first().locator("optgroup")).toHaveCount(2);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "proxy.delete")).toBe(0);

  // Reassigning the affected rule sends an explicit resolution.
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  await page.locator(".dialog").getByRole("button", { name: "Apply and delete" }).click();
  expect(await last(page, "proxy.delete")).toEqual({
    ids: [8],
    resolutions: [{ rule_id: 1, action: "proxy", proxy_id: 7 }],
  });
  await expect(page.locator(".page-toast")).toContainText("1 rule moved to the new proxy");

  // A proxy nothing uses: a plain confirmation.
  await page.locator(".proxy-table tbody tr", { hasText: "Backup" }).getByTitle("Delete").click();
  await expect(page.locator(".dialog .replacement-row")).toHaveCount(0);
  await page.locator(".dialog").getByRole("button", { name: "Delete" }).click();
  expect(await last(page, "proxy.delete")).toEqual({ ids: [9] });
});

test("deleting the proxy every site goes through picks the next connection first", async ({ page }) => {
  await open(page, { "proxy.delete": { deleted: 1 }, "proxy.activate": { restart: false }, "proxy.set_mode": { restart: false } });
  await page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).getByTitle("Delete").click();
  const dialog = page.locator(".dialog");
  const next = dialog.locator("label.field", { hasText: "Connection for all sites instead" }).locator("select");
  // The working alternative is suggested; never "no connection".
  await expect(next).toHaveValue("proxy:8");
  await dialog.getByRole("button", { name: "Apply and delete" }).click();
  await expect.poll(() => count(page, "proxy.delete")).toBe(1);
  // The new proxy is chosen before the old one goes.
  const calls = await page.evaluate(() => window.__mock.calls.map((c) => c.cmd).filter((cmd) => cmd === "proxy.activate" || cmd === "proxy.delete"));
  expect(calls).toEqual(["proxy.activate", "proxy.delete"]);
  expect(await last(page, "proxy.activate")).toEqual({ id: 8 });
  expect(await last(page, "proxy.delete")).toEqual({ ids: [7], resolutions: [] });

  // Or a direct connection, when that is what the user picks.
  await page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).getByTitle("Delete").click();
  await page.locator(".dialog label.field", { hasText: "Connection for all sites instead" }).locator("select").selectOption("direct");
  await page.locator(".dialog").getByRole("button", { name: "Apply and delete" }).click();
  await expect.poll(() => count(page, "proxy.set_mode")).toBe(1);
  expect(await last(page, "proxy.set_mode")).toEqual({ mode: "direct" });
});

test("deleting multiple rules' proxy allows per-rule replacements or safe behavior when none left", async ({ page }) => {
  const twoRulesState = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  twoRulesState.rules = [
    { id: 1, position: 1, pattern: "alpha.example", action: "proxy", proxy_id: 8, enabled: true, note: "" },
    { id: 2, position: 2, pattern: "beta.example", action: "proxy", proxy_id: 8, enabled: true, note: "" },
  ];
  await open(page, { "proxy.state": twoRulesState, "proxy.delete": { deleted: 1 } });
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  const dialog = page.locator(".dialog");
  await dialog.locator(".segmented button", { hasText: "Per rule" }).click();
  const selects = dialog.locator(".delete-per-rule select");
  await expect(selects).toHaveCount(2);
  await selects.nth(0).selectOption("proxy:7");
  await selects.nth(1).selectOption("direct");
  await dialog.getByRole("button", { name: "Apply and delete" }).click();
  expect(await last(page, "proxy.delete")).toEqual({
    ids: [8],
    resolutions: [
      { rule_id: 1, action: "proxy", proxy_id: 7 },
      { rule_id: 2, action: "direct", proxy_id: null },
    ],
  });

  // No alternatives left: the rules are switched off unless "direct" is
  // chosen explicitly - nothing goes direct on its own.
  const soleState = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  soleState.mode = "direct";
  soleState.proxies = [soleState.proxies[1]];
  soleState.rules = [{ id: 1, position: 1, pattern: "only.example", action: "proxy", proxy_id: 8, enabled: true, note: "" }];
  await open(page, { "proxy.state": soleState, "proxy.delete": { deleted: 1 } });
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  const soleDialog = page.locator(".dialog");
  await expect(soleDialog).toContainText("There is no other proxy or VPN key");
  await expect(soleDialog.locator(".segmented button.active")).toHaveText("Switch the rule off (keep it)");
  await soleDialog.getByRole("button", { name: "Apply and delete" }).click();
  expect(await last(page, "proxy.delete")).toEqual({
    ids: [8],
    resolutions: [{ rule_id: 1, action: "disable", proxy_id: null }],
  });
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  await page.locator(".dialog .segmented button", { hasText: "Direct connection for these sites" }).click();
  await page.locator(".dialog").getByRole("button", { name: "Apply and delete" }).click();
  expect(await last(page, "proxy.delete")).toEqual({
    ids: [8],
    resolutions: [{ rule_id: 1, action: "direct", proxy_id: null }],
  });
  // Cancelling deletes nothing.
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  await page.locator(".dialog").getByRole("button", { name: "Cancel" }).click();
  expect(await count(page, "proxy.delete")).toBe(2);
});

test("a proxy can be switched off and on without being deleted", async ({ page }) => {
  const errors = await open(page);
  const amsterdam = page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" });
  // Its rule's sites would be refused meanwhile: said before it happens.
  await amsterdam.locator('[data-action="proxy-disable"]').click();
  const confirm = page.locator(".dialog");
  await expect(confirm).toContainText("1 site rule uses it (work.example)");
  await expect(confirm).toContainText("not opened directly");
  await confirm.getByRole("button", { name: "Switch off" }).click();
  expect(await last(page, "proxy.set_enabled")).toEqual({ ids: [8], enabled: false });

  // The proxy every site goes through is not switched off from under the user.
  await page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).locator('[data-action="proxy-disable"]').click();
  await expect(page.locator(".page-toast")).toContainText("Choose another proxy or connection first");
  expect(await count(page, "proxy.set_enabled")).toBe(1);

  // A proxy that is off says so, and is switched on in one click.
  const offState = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  offState.proxies[1].enabled = false;
  await open(page, { "proxy.state": offState });
  const off = page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" });
  await expect(off).toHaveClass(/\boff\b/);
  await expect(off.locator(".badge.off")).toHaveText("Off");
  await off.locator('[data-action="proxy-enable"]').click();
  expect(await last(page, "proxy.set_enabled")).toEqual({ ids: [8], enabled: true });
  // In bulk as well.
  await page.locator(".proxy-table tbody tr").nth(2).locator("input.check").check();
  await page.locator('.bulk-bar [data-action="bulk-enable"]').click();
  expect(await last(page, "proxy.set_enabled")).toEqual({ ids: [9], enabled: true });
  expect(errors).toEqual([]);
});

test("rules show deleted, switched off and unavailable proxies as different states", async ({ page }) => {
  const stateWithKinds = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  stateWithKinds.proxies[1].enabled = false;
  stateWithKinds.rules = [
    { id: 1, position: 1, pattern: "off.example", action: "proxy", proxy_id: 8, enabled: true, note: "" },
    { id: 2, position: 2, pattern: "down.example", action: "proxy", proxy_id: 9, enabled: true, note: "" },
    { id: 3, position: 3, pattern: "gone.example", action: "proxy", proxy_id: null, enabled: false, note: "" },
    { id: 4, position: 4, pattern: "ok.example", action: "proxy", proxy_id: 7, enabled: false, note: "" },
  ];
  await open(page, { "proxy.state": stateWithKinds, "proxy.rule_update": { id: 3 } });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  const rules = page.locator(".list-item.rule");
  await expect(rules.nth(0).locator(".rule-target")).toHaveAttribute("data-state", "disabled");
  await expect(rules.nth(0).locator(".rule-target")).toContainText("Switched off");
  await expect(rules.nth(1).locator(".rule-target")).toHaveAttribute("data-state", "down");
  await expect(rules.nth(1).locator(".rule-target")).toContainText("Temporarily unavailable");
  await expect(rules.nth(2).locator(".rule-target")).toHaveAttribute("data-state", "deleted");
  await expect(rules.nth(2).locator(".rule-target")).toContainText("Proxy deleted");
  // Switched off by the user (the rule) is not a problem of its proxy.
  await expect(rules.nth(3)).toHaveClass(/disabled/);
  await expect(rules.nth(3).locator(".rule-target")).toHaveAttribute("data-state", "ok");

  // The quick switch: proxies with their state, the working ones first.
  await rules.nth(2).locator(".rule-target").click();
  const menu = page.locator(".page-menu");
  await expect(menu.locator(".page-menu-item").first()).toContainText("Frankfurt 1 · HTTP · Working, 84");
  // A rule whose proxy was deleted is switched on again by choosing one.
  await menu.locator(".page-menu-item", { hasText: "Frankfurt 1" }).click();
  expect(await last(page, "proxy.rule_update")).toEqual({
    id: 3,
    rule: { pattern: "gone.example", action: "proxy", proxy_id: 7, enabled: true, note: "" },
  });
  // A switched-off proxy is switched on from its rule.
  await rules.nth(0).locator(".rule-target").click();
  await page.locator('.page-menu [data-action="proxy-on"]').click();
  expect(await last(page, "proxy.set_enabled")).toEqual({ ids: [8], enabled: true });
});

test("deleting a rule asks confirmation and leaves proxy intact, and rule rows display type and latency", async ({ page }) => {
  await open(page, { "proxy.rule_delete": { deleted: true } });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  const firstRule = page.locator(".list-item.rule").first();
  await expect(firstRule.locator(".rule-kind")).toHaveText("SOCKS5");
  await expect(firstRule.locator(".rule-latency")).toContainText(/131\s*ms/);
  await expect(firstRule.locator(".status-dot.ok")).toBeVisible();

  await firstRule.getByTitle("Delete").click();
  const confirm = page.locator(".dialog");
  await expect(confirm).toContainText("Only the routing rule");
  await confirm.getByRole("button", { name: "Delete" }).click();
  expect(await last(page, "proxy.rule_delete")).toEqual({ id: 1 });
  expect(await count(page, "proxy.delete")).toBe(0);
});

test("selected site rules can be deleted together, only after confirmation", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.rules = [1, 2, 3].map(id => ({ ...state.rules[0], id, pattern: `site${id}.example`, position: id }));
  await open(page, { "proxy.state": state, "proxy.rules_delete": { deleted: 2 } });
  await page.getByText("Site rules", { exact: true }).click();
  await page.locator('[data-rule-select="1"]').press("Space");
  await page.locator('[data-rule-select="3"]').check();
  await expect(page.locator("[data-rule-count]")).toHaveText("2 selected");
  const selected = page.getByRole("button", { name: "Delete selected rules" });
  await selected.click();
  let dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Rules to delete: 2");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(page.locator('[data-rule-select="1"]')).toBeChecked();
  expect(await count(page, "proxy.rules_delete")).toBe(0);
  await selected.click();
  await page.evaluate(() => { window.__mock.fixtures["proxy.state"].rules = window.__mock.fixtures["proxy.state"].rules.filter(rule => rule.id === 2); });
  await dialog.getByRole("button", { name: "Delete", exact: true }).click();
  expect(await last(page, "proxy.rules_delete")).toEqual({ ids: [1, 3] });
  expect(await count(page, "proxy.delete")).toBe(0);
  await expect(page.locator(".list-item.rule")).toHaveCount(1);
  await expect(page.locator('[data-action="add-rule"]')).toBeFocused();
});

test("delete all site rules confirms a fixed list and leaves concurrently added rules alone", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.rules = [1, 2].map(id => ({ ...state.rules[0], id, pattern: `site${id}.example`, position: id }));
  await open(page, { "proxy.state": state, "proxy.rules_delete": { deleted: 2 } });
  await page.getByText("Site rules", { exact: true }).click();
  await page.getByRole("button", { name: "Delete all rules" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Rules to delete: 2");
  await page.evaluate(() => {
    const state = window.__mock.fixtures["proxy.state"];
    state.rules = [{ ...state.rules[0], id: 9, pattern: "new.example" }];
    window.__mock.emit("proxy.changed", {});
  });
  await expect(page.locator('[data-rule-select="9"]')).toBeAttached();
  await dialog.getByRole("button", { name: "Delete", exact: true }).click();
  expect(await last(page, "proxy.rules_delete")).toEqual({ ids: [1, 2] });
  await expect(page.locator('[data-rule-select="9"]')).toBeAttached();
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
  const ruleScope = page.locator(".notice").first();
  await expect(ruleScope).toContainText("the destination of each connection, not the tab");
  await expect(ruleScope).toContainText("default route, which may be direct");
  await expect(page.getByText("To proxy a whole tab", { exact: false })).toBeVisible();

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

  // The rule just explained is edited: the explanation it gave is no
  // longer necessarily true, and must not linger looking current.
  await rules.nth(0).locator(".switch").click();
  await expect(page.locator(".explain-output")).toBeEmpty();
  expect(errors).toEqual([]);
});

test("site rules: a route explained earlier is cleared when a proxy or rule changes, here or elsewhere", async ({ page }) => {
  const errors = await open(page, {
    "proxy.explain": { host: "git.work.example", route: "proxy", proxy: { id: 8, name: "Amsterdam SOCKS" }, why: "rule", rule_id: 1, effective: true },
  });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  await page.locator('input[placeholder="www.example.com"]').fill("git.work.example");
  await page.getByRole("button", { name: "Show route" }).click();
  await expect(page.locator(".explain-output")).toContainText('through "Amsterdam SOCKS"');

  // Another window changes a proxy or rule: the host says so without any
  // action taken here.
  await page.evaluate(() => window.__mock.emit("proxy.changed"));
  await expect(page.locator(".explain-output")).toBeEmpty();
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
  await expect(page.locator(".page-header h1")).toHaveText("Прокси");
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
  await expect(bad.nth(0)).toHaveText("Line 2: the transport “ws” is not supported (TCP, gRPC and XHTTP are)");
  await expect(bad.nth(1)).toHaveText("Line 3: a key of the protocol “vmess” — only VLESS and Hysteria 2 are supported");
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
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: address, device: true });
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
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: address, trusted: fingerprint, device: true });
  await expect(dialog.locator(".notice.ok")).toContainText("The keys were fetched");
  await expect(dialog.locator(".key-row.ok")).toHaveCount(2);
  // What is previewed and added is what was fetched, not the address.
  expect((await last(page, "proxy.key_preview")).text).toBe("FETCHED-KEYS");
  await dialog.locator('[data-action="add-keys"]').click();
  expect((await last(page, "proxy.key_add")).text).toBe("FETCHED-KEYS");
  // The subscription goes with its keys, to keep them up to date: its
  // address and how it was fetched (the certificate the user accepted, the
  // device) - so that the next fetch is made the same way.
  expect((await last(page, "proxy.key_add")).subscription).toEqual({ url: address, device: true, trusted: fingerprint });
  expect(errors).toEqual([]);
});

test("a transient preview failure right after a successful fetch is not shown as a failed fetch", async ({ page }) => {
  const address = "https://198.51.100.9:2096/sub/abcdef";
  const errors = await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { text: "FETCHED-KEYS", unprotected: false },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill(address);
  await expect(dialog.locator(".notice")).toContainText("This is a subscription address");

  // The fetch itself succeeds; only the preview call that follows it (of
  // the keys just fetched, not the address) fails.
  await page.evaluate(() => {
    window.__mock.fixtures["proxy.key_preview"] = { __error: { code: "busy", message: "the database worker is busy" } };
  });
  await dialog.locator('[data-action="fetch"]').click();
  // The fetch's own success notice stays - this was never a fetch failure.
  await expect(dialog.locator(".notice.ok")).toContainText("The keys were fetched");
  await expect(dialog.locator(".notice.danger")).toHaveCount(0);
  // The preview failure is reported on its own, as a toast.
  await expect(page.locator(".page-toast")).toContainText("Something went wrong");
  expect(errors).toEqual([]);
});

test("a late preview refresh does not overwrite the untrusted certificate prompt", async ({ page }) => {
  const address = "https://sub.example/untrusted-race";
  const fingerprint = "AA:BB:CC:11:22:33";
  const errors = await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { untrusted: { fingerprint } },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill(address);
  await expect(dialog.locator('[data-action="fetch"]')).toBeVisible();

  // Hold the next preview response so it resolves only after fetchKeys has
  // already mounted the untrusted certificate fingerprint.
  await page.evaluate(() => {
    const orig = window.ipc.postMessage;
    window.__heldPreviews = [];
    let holdNext = true;
    window.ipc.postMessage = (text) => {
      const msg = JSON.parse(text);
      if (msg.cmd === "proxy.key_preview" && holdNext) {
        holdNext = false;
        window.__mock.token = msg.t;
        window.__mock.calls.push({ cmd: msg.cmd, args: msg.args });
        window.__heldPreviews.push(() => {
          const receive = window["__vb_" + msg.t];
          receive({ id: msg.id, ok: true, data: window.__mock.fixtures["proxy.key_preview"] });
        });
        return;
      }
      orig(text);
    };
  });

  // Trimming preserves the address while queueing an overlapping preview refresh.
  await dialog.locator("textarea").fill(`${address} `);
  await expect.poll(() => page.evaluate(() => window.__heldPreviews.length)).toBe(1);

  await dialog.locator('[data-action="fetch"]').click();
  await expect(dialog.locator(".fingerprint")).toHaveText(fingerprint);
  await expect(dialog.locator('[data-action="trust"]')).toBeVisible();

  // Resolving the stale preview and triggering another same-address refresh
  // must keep the certificate prompt intact.
  await page.evaluate(() => {
    for (const finish of window.__heldPreviews) finish();
  });
  await dialog.locator("textarea").fill(address);
  await page.waitForTimeout(350);
  await expect(dialog.locator(".fingerprint")).toHaveText(fingerprint);
  await expect(dialog.locator('[data-action="trust"]')).toBeVisible();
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
  await expect(dialog.locator(".notice.danger")).toHaveText("The keys could not be fetched: the subscription server returned an error.");
  await expect(dialog.locator('[data-action="add-keys"]')).toBeDisabled();
});

test("a subscription that does not take this device says so in its own words, and adds nothing", async ({ page }) => {
  const notice = "⚠️ Это приложение не поддерживает контроль устройств. Включите отправку HWID";
  await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { __error: { code: "device_not_accepted", message: notice } },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("https://sub.example/x");
  // The device option is offered with a subscription address, and it is on.
  await expect(dialog.locator("label.check-row", { hasText: "identifier" }).locator("input")).toBeChecked();
  await dialog.locator('[data-action="fetch"]').click();
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: "https://sub.example/x", device: true });
  await expect(dialog.locator(".notice.danger")).toContainText("does not accept this device");
  await expect(dialog.locator(".notice.danger .mono")).toHaveText(notice);
  await expect(dialog.locator('[data-action="add-keys"]')).toBeDisabled();
});

test("a device identifier that cannot be kept says so in the dialog, and adds nothing", async ({ page }) => {
  // The host could not read or create its identifier file. That error is not
  // a panel notice, so the host's own words stay out of the dialog and the
  // Velocity text is shown instead.
  const errors = await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { __error: { code: "device_id", message: "the identifier of this installation could not be kept" } },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("https://sub.example/x");
  await dialog.locator('[data-action="fetch"]').click();
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: "https://sub.example/x", device: true });
  await expect(dialog.locator(".notice.danger")).toHaveText(
    "The keys could not be fetched: Velocity could not read or create its device identifier in the data folder; check that the folder is writable."
  );
  await expect(dialog.locator(".notice.danger .mono")).toHaveCount(0);
  await expect(dialog.locator('[data-action="add-keys"]')).toBeDisabled();
  expect(await count(page, "proxy.key_add")).toBe(0);
  expect(errors).toEqual([]);
});

test("the device option can be left off, and then nothing about the device is sent", async ({ page }) => {
  await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { text: "FETCHED-KEYS", unprotected: false },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("https://sub.example/x");
  await dialog.locator("label.check-row", { hasText: "identifier" }).locator("input").uncheck();
  await dialog.locator('[data-action="fetch"]').click();
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: "https://sub.example/x", device: false });
});

test("an http subscription hides the device option and sends no device identifier, and truncated key lists warn", async ({ page }) => {
  await open(page, {
    "proxy.key_preview": { subscription: true, device_eligible: false, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { text: "FETCHED-KEYS", unprotected: true },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toContainText("gRPC");
  await expect(dialog).toContainText("XHTTP");
  await dialog.locator("textarea").fill("http://sub.example/x");
  await expect(dialog.locator("label.check-row", { hasText: "identifier" })).toBeHidden();
  await dialog.locator('[data-action="fetch"]').click();
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: "http://sub.example/x", device: false });

  await page.evaluate(() => {
    window.__mock.fixtures["proxy.key_preview"] = {
      subscription: false,
      total: 1000,
      usable: 1000,
      truncated: true,
      limit: 1000,
      needs_consent: 0,
      keys: [],
    };
  });
  await dialog.locator("textarea").fill("vless://test");
  await expect(dialog.locator(".notice.warn", { hasText: "Only the first 1000 keys were read" })).toBeVisible();
  await expect(page.locator(".page-toast-region")).toHaveCount(0);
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
  await expect(row.locator(".cell-sub")).toHaveText("198.51.100.7:443 · REALITY + Vision · VPN", { useInnerText: true });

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

// ------------------------------------------------------- words and layout --

test("the header keeps the main actions; the rest are in a menu", async ({ page }) => {
  await open(page, { "proxy.test": { started: [7, 8, 9] } });
  const header = page.locator(".page-header");
  await expect(header.locator("h1")).toHaveText("Proxies");
  await expect(header.getByRole("button", { name: "Add proxy" })).toBeVisible();
  await expect(header.getByRole("button", { name: "VPN key" })).toBeVisible();
  await expect(header.getByRole("button", { name: "Import" })).toHaveCount(0);
  await expect(header.getByRole("button", { name: "Check all proxies" })).toBeVisible();
  await page.locator('.page-header [data-action="more"]').click();
  await expect(page.locator(".page-menu-item")).toHaveText(["Import…", "Export…"]);
});

test("checking all proxies shows its progress and what came of it, while the page stays usable", async ({ page }) => {
  await open(page, { "proxy.test": { started: [7, 8, 9] } });
  await page.locator('.page-header [data-action="test-all"]').click();
  expect(await last(page, "proxy.test")).toEqual({ ids: [] });
  const panel = page.locator(".pm-batch");
  await expect(panel).toContainText("Checking proxies: 0 of 3");
  // Not started twice while it runs.
  await expect(page.locator('.page-header [data-action="test-all"]')).toBeDisabled();
  const checked = (id, result) => page.evaluate(([id, result]) => window.__mock.emit("proxy.checked", { id, result }), [id, result]);
  await checked(7, { ok: true, status: "ok", latency_ms: 120, checked_at: Date.now(), error: null });
  await expect(panel).toContainText("Checking proxies: 1 of 3");
  // Meanwhile the page is usable.
  await page.locator(".search-box input").fill("Frankfurt");
  await page.locator(".search-box input").fill("");
  await checked(8, { ok: false, status: "timeout", latency_ms: null, checked_at: Date.now(), error: "timed out" });
  await checked(9, { ok: false, status: "auth_failed", latency_ms: null, checked_at: Date.now(), error: "rejected" });
  await expect(panel).toContainText("All proxies checked");
  await expect(panel.locator(".pm-batch-counts")).toHaveText(["Working: 1Unreachable: 1Failed: 1"]);
  await expect(page.locator('.page-header [data-action="test-all"]')).toBeEnabled();
  // Those that did not work can be checked again on their own.
  const retry = panel.locator('[data-action="batch-retry"]');
  await expect(retry).toHaveText("Check the 2 that did not work again");
  await page.evaluate(() => { window.__mock.fixtures["proxy.test"] = { started: [8, 9] }; });
  await retry.click();
  expect(await last(page, "proxy.test")).toEqual({ ids: [8, 9] });
  await expect(panel).toContainText("Checking proxies: 0 of 2");
  await expect(retry).toHaveCount(0);
  await checked(8, { ok: true, status: "ok", latency_ms: 90, checked_at: Date.now(), error: null });
  await checked(9, { ok: true, status: "ok", latency_ms: 95, checked_at: Date.now(), error: null });
  await expect(panel.locator(".pm-batch-counts")).toHaveText(["Working: 2Unreachable: 0Failed: 0"]);
  await expect(retry).toHaveCount(0);
  await panel.locator('[data-action="batch-close"]').click();
  await expect(panel).toHaveCount(0);
});

test("the selected proxy offers no Use button, and a failing one says so", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  // The selected proxy (Frankfurt 1) fails; Amsterdam stands in.
  Object.assign(state, { failed_over: true, current_id: 8 });
  state.proxies[0].down = true;
  await open(page, { "proxy.state": state });
  const selected = page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" });
  await expect(selected.getByRole("button", { name: "Use" })).toHaveCount(0);
  await expect(selected.locator(".badge.warn")).toHaveText("Selected, not responding");
  // One badge says it: no second "Not responding".
  await expect(selected.locator(".badge.danger")).toHaveCount(0);
  await expect(page.locator(".proxy-table tbody tr", { hasText: "Backup" }).getByRole("button", { name: "Use" })).toHaveCount(1);
  // The backup standing in can be made the selected proxy.
  await expect(page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByRole("button", { name: "Use" })).toHaveCount(1);
});

test("the host's own error text never reaches the page", async ({ page }) => {
  const errors = await open(page, {
    "proxy.test_draft": {
      checked_at: 1, ok: false, status: "refused", connect_ms: null, tunnel_ms: null, latency_ms: null, total_ms: 10,
      external_ip: null, country: null, source: "www.cloudflare.com", error: "connection refused (os error 10061)",
    },
  });
  // The failing row and its tooltip say what failed in the page's words.
  const failing = page.locator(".proxy-table tbody tr", { hasText: "Backup" });
  await expect(failing.locator(".probe.bad")).toHaveAttribute("title", /^Wrong user name or password/);
  await expect(failing.locator(".badge.danger")).toHaveAttribute("title", "Wrong user name or password");
  expect(await page.content()).not.toContain("the proxy rejected");

  await page.getByRole("button", { name: "Add proxy" }).click();
  const dialog = page.locator(".dialog");
  // A new HTTP proxy starts with the usual port.
  await expect(dialog.locator('input[type="number"]')).toHaveValue("8080");
  // The password hint says how it is kept, not which Windows API does it.
  await expect(dialog.locator(".form > .hint")).toHaveText("The password is stored encrypted and never shown again. Websites never receive it.");
  await expect(dialog).not.toContainText("DPAPI");
  await dialog.getByRole("button", { name: "Check" }).click();
  await expect(dialog.locator(".test-result")).toHaveText("Connection refused");
  await expect(dialog).not.toContainText("os error");

  // A failed call is reported by its code.
  await page.evaluate(() => {
    window.__mock.fixtures["proxy.test_draft"] = { __error: { code: "empty_host", message: "the host is empty" } };
  });
  await dialog.getByRole("button", { name: "Check" }).click();
  await expect(dialog.locator(".test-result")).toHaveText("Enter the proxy address.");
  expect(errors).toEqual([]);
});

test("rejected import lines are explained in the page's words", async ({ page }) => {
  const report = {
    accepted: 0, duplicates: 0, truncated: 0, rejected_count: 3,
    rejected: [
      { line: 2, code: "bad_port", message: "the port is not a number between 1 and 65535" },
      { line: 4, code: "unknown_scheme", message: "unknown proxy type 'xyz'" },
      { line: 6, code: "something_new", message: "a message of the host" },
    ],
    sample: [],
  };
  await open(page, { "proxy.import_preview": report });
  await fromMenu(page, "import");
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("a\nb\nc");
  const lines = dialog.locator(".import-preview .rejected > div");
  await expect(lines).toHaveText([
    "Line 2: the port must be between 1 and 65535",
    "Line 4: unknown proxy type",
    "Line 6: the line was not recognized",
  ]);
});

test("a direct check shows no proxy timings", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  state.kill_switch = false;
  await open(page, {
    "proxy.state": state,
    "proxy.check_direct": {
      checked_at: 1, ok: true, status: "ok", connect_ms: 9, tunnel_ms: 9, latency_ms: 40, total_ms: 70,
      external_ip: "192.0.2.1", country: null, source: "www.cloudflare.com", error: null,
    },
  });
  await page.locator(".nav-item", { hasText: "Diagnostics" }).click();
  await page.getByRole("button", { name: "Check directly" }).click();
  const result = page.locator(".test-result");
  await expect(result).toContainText("Response time");
  await expect(result).not.toContainText("through the proxy");
  await expect(result).not.toContainText("Connection to the proxy");
});

test("a route by a rule of many domains names the first one", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  state.rules[1].pattern = "youtube.com\nwww.youtube.com\nyoutu.be";
  await open(page, {
    "proxy.state": state,
    "proxy.explain": { host: "youtu.be", route: "block", proxy: null, why: "blocked_by_rule", rule_id: 2, effective: true },
  });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  await page.locator('input[placeholder="www.example.com"]').fill("youtu.be");
  await page.getByRole("button", { name: "Show route" }).click();
  await expect(page.locator(".explain-output")).toContainText("Blocking rule: youtube.com and 2 more");
});

test("a proxy is not offered as its own backup", async ({ page }) => {
  await open(page);
  await page.locator(".nav-item", { hasText: "Failover & safety" }).click();
  const backups = page.locator(".row.stack", { hasText: "Backup proxies" }).locator(".check-row");
  // Frankfurt 1 is the selected proxy.
  await expect(backups).toHaveCount(2);
  await expect(backups.first()).toContainText("Amsterdam SOCKS");
  await expect(backups.first().locator("input")).toBeChecked();
});

test("with no proxies the empty list offers what to do", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  Object.assign(state, { proxies: [], rules: [], active_id: null, current_id: null, pool: [], blocked: true, status: "blocked" });
  await open(page, { "proxy.state": state });
  const empty = page.locator(".empty-state");
  await expect(empty.getByRole("button", { name: "Add proxy" })).toBeVisible();
  await expect(empty.getByRole("button", { name: "Import…" })).toBeVisible();
  // Nothing to choose, so no "choose a proxy" notice; the blocked one stays.
  await expect(page.locator(".notice", { hasText: "Choose one in the list" })).toHaveCount(0);
  await expect(page.locator(".notice.danger")).toContainText("nothing is sent directly");
});

test("in Russian, numbers carry Russian units and the table fits a narrow window", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 700 });
  const errors = await open(page, {}, "theme=dark&lang=ru");
  await expect(page.locator(".proxy-table tbody tr").first().locator(".probe.good")).toContainText("84 мс");
  // Nothing is cut off and nothing scrolls sideways.
  const overflow = await page.evaluate(() => {
    const wrap = document.querySelector(".table-wrap");
    const main = document.querySelector(".main");
    return { table: wrap.scrollWidth - wrap.clientWidth, page: main.scrollWidth - main.clientWidth };
  });
  expect(overflow).toEqual({ table: 0, page: 0 });
  // The title and its buttons share one line.
  const header = await page.locator(".page-header").boundingBox();
  expect(header.height).toBeLessThan(40);
  expect(errors).toEqual([]);
});

test("the result of a check opens the proxy's check history", async ({ page }) => {
  const now = Date.now();
  const errors = await open(page, {
    "proxy.history": { ok: 2, average: 100, checks: [
      { checked_at: now - 60000, ok: true, status: "ok", latency_ms: 80, external_ip: "203.0.113.10", country: "DE", error: null },
      { checked_at: now - 3600000, ok: false, status: "auth_failed", latency_ms: null, external_ip: null, country: null, error: "rejected" },
      { checked_at: now - 7200000, ok: true, status: "ok", latency_ms: 120, external_ip: "203.0.113.10", country: null, error: null },
    ] },
  });
  const row = page.locator("tbody tr", { hasText: "Frankfurt 1" });
  await row.locator('[data-action="history"]').first().click();
  expect(await page.evaluate(() => window.__mock.last("proxy.history"))).toEqual({ id: 7, summary: true });
  const box = page.locator(".dialog");
  await expect(box).toContainText("Check history — Frankfurt 1");
  await expect(box).toContainText("Succeeded: 2 of 3, average latency 100 ms");
  await expect(box.locator(".history-table tbody tr")).toHaveCount(3);
  await expect(box.locator(".history-table tbody tr.bad")).toHaveCount(1);
  await expect(box).toContainText("203.0.113.10 · DE");
  expect(errors).toEqual([]);
});

test("proxies are moved by dragging or Alt+arrows, favorites stay first, and not while filtered", async ({ page }) => {
  const errors = await open(page, { "proxy.move": null });
  const row = (id) => page.locator(`.proxy-table tbody tr[data-id="${id}"]`);
  await expect(row(8)).toHaveAttribute("draggable", "true");
  await row(9).dragTo(row(8), { targetPosition: { x: 200, y: 4 } });
  await expect.poll(() => page.evaluate(() => window.__mock.last("proxy.move"))).toEqual({ id: 9, index: 1 });
  await row(8).focus();
  await page.keyboard.press("Alt+ArrowDown");
  await expect.poll(() => page.evaluate(() => window.__mock.last("proxy.move"))).toEqual({ id: 8, index: 2 });
  // Not among the favorites.
  const before = await page.evaluate(() => window.__mock.count("proxy.move"));
  await row(9).dragTo(row(7), { targetPosition: { x: 200, y: 4 } });
  expect(await page.evaluate(() => window.__mock.count("proxy.move"))).toBe(before);
  // A filtered list is not in the list's own order.
  await page.locator(".tools input[type=search], .toolbar input[type=search], input[type=search]").first().fill("Backup");
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(1);
  await expect(page.locator(".proxy-table tbody tr").first()).not.toHaveAttribute("draggable", "true");
  expect(errors).toEqual([]);
});

test("proxies and rules have a context menu of their own, fields and selected text keep the engine's", async ({ page }) => {
  const errors = await open(page, { "proxy.activate": { restart: false } });
  const amsterdam = page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" });
  await amsterdam.locator(".cell-sub").click({ button: "right" });
  const menu = page.locator(".page-menu");
  await expect(menu).toBeVisible();
  await expect(menu.locator(".page-menu-item")).toHaveText(["Use", "Check", "Switch off", "Add to favorites", "Edit", "Copy address", "Delete"]);
  await expect(menu.locator(".page-menu-sep")).toHaveCount(2);
  await menu.locator('[data-action="row-use"]').click();
  expect(await last(page, "proxy.activate")).toEqual({ id: 8 });
  await expect(menu).toBeHidden();

  // Escape closes it; nothing is chosen.
  await amsterdam.locator(".cell-sub").click({ button: "right" });
  await page.keyboard.press("Escape");
  await expect(page.locator(".page-menu")).toBeHidden();

  // Over the search field the page's own menu does not take over.
  const search = page.getByPlaceholder("Search proxies");
  const prevented = await search.evaluate((node) => {
    const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 5, clientY: 5 });
    node.dispatchEvent(event);
    return event.defaultPrevented;
  });
  expect(prevented).toBe(false);
  await expect(page.locator(".page-menu")).toBeHidden();

  // Rules: the route, on/off, order, edit and delete.
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  const rule = page.locator(".list-item.rule").first();
  await rule.locator(".rule-index").click({ button: "right" });
  await expect(page.locator(".page-menu .page-menu-item")).toHaveText([
    "Change proxy or route…",
    "Switch the rule off",
    "Move up",
    "Move down",
    "Edit",
    "Delete",
  ]);
  await expect(page.locator('.page-menu [data-action="rule-up"]')).toBeDisabled();
  await page.locator('.page-menu [data-action="rule-switch"]').click();
  // The quick switch of the rule opens in its place.
  await expect(page.locator('.page-menu [data-action="current"]')).toContainText("Amsterdam SOCKS");
  expect(errors).toEqual([]);
});

function subscriptionState({ expireIn = 2 * 86_400_000 + 5 * 3_600_000 + 600_000, lastError = null, missing = false } = {}) {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  state.mode = "direct";
  state.proxies.push(
    { id: 12, enabled: true, name: "Germany", kind: "vless", host: "de.example", port: 443, username: "", has_password: true, favorite: false, group: "", notes: "", position: 4, created_at: 1, updated_at: 1, last_check: null, reliability: { ok: 0, total: 0 }, reliability_percent: null, down: false, error: null, password_unreadable: false, checking: false, detail: "REALITY + Vision", subscription_id: 1, subscription_missing: false, traffic: { connections: 0, failures: 0, bytes_up: 0, bytes_down: 0 } },
    { id: 13, enabled: true, name: "Netherlands", kind: "vless", host: "nl.example", port: 443, username: "", has_password: true, favorite: false, group: "", notes: "", position: 5, created_at: 1, updated_at: 1, last_check: null, reliability: { ok: 0, total: 0 }, reliability_percent: null, down: false, error: null, password_unreadable: false, checking: false, detail: "REALITY + Vision", subscription_id: 1, subscription_missing: missing, traffic: { connections: 0, failures: 0, bytes_up: 0, bytes_down: 0 } }
  );
  state.replacements = { ids: [7, 8, 12, 13, 9], usable: missing ? 3 : 4, recommended: 7 };
  state.subscriptions = [
    {
      id: 1, title: "3ALUPA VPN", host: "subs.example", group: "", auto_update: true, interval_hours: 1,
      upload: 0, download: 271_795_136, total: 0, expire: Math.floor((Date.now() + expireIn) / 1000),
      updated_at: Date.now() - 300_000, attempted_at: Date.now() - 300_000, last_error: lastError, created_at: 1,
      keys: 2, missing: missing ? 1 : 0, refreshing: false, key_ids: [12, 13], missing_ids: missing ? [13] : [],
    },
  ];
  return state;
}

test("a VPN subscription says how long it has left, beside each of its keys too, and updates on request", async ({ page }) => {
  const errors = await open(page, {
    "proxy.state": subscriptionState(),
    "proxy.subscription_refresh": { added: 1, updated: 2, existing: 0, missing: 0, rejected: 0, dropped: 0, ids: [12] },
    "proxy.subscription_auto": { changed: true },
  });
  const card = page.locator(".sub-card");
  await expect(card).toHaveCount(1);
  await expect(card.locator(".sub-name")).toHaveText("3ALUPA VPN");
  // Time left, its date, the traffic (0: unlimited) and the keys.
  await expect(card.locator(".sub-facts")).toContainText(/^2\sd\s5\sh left \(until .+\) · 259\sMB of ∞ · 2 keys$/);
  await expect(card.locator(".sub-status")).toContainText("Updated 5 min ago · updates itself every 1 hour");
  // Small, under each of its keys.
  const key = page.locator(".proxy-table tbody tr", { hasText: "Germany" });
  await expect(key.locator(".key-sub-line")).toContainText(/2\sd\s5\sh left/);
  await expect(key.locator(".key-sub-line")).toContainText(/259\sMB of ∞/);
  await expect(page.locator(".proxy-table tbody tr", { hasText: "Frankfurt 1" }).locator(".key-sub-line")).toHaveCount(0);

  await card.locator('[data-action="sub-refresh"]').click();
  expect(await last(page, "proxy.subscription_refresh")).toEqual({ id: 1 });
  await expect(page.locator(".page-toast")).toContainText("Subscription updated: 1 new, 2 changed, 0 no longer listed");

  await card.locator('[data-action="more"]').click();
  await page.locator('.page-menu [data-action="sub-auto"]').click();
  expect(await last(page, "proxy.subscription_auto")).toEqual({ id: 1, enabled: false });
  expect(errors).toEqual([]);
});

test("a subscription about to run out, one that failed, and keys it no longer lists are said plainly", async ({ page }) => {
  await open(page, {
    "proxy.state": subscriptionState({ expireIn: 3 * 3_600_000 + 120_000, lastError: "timeout", missing: true }),
    "proxy.delete": { deleted: 1 },
  });
  const card = page.locator(".sub-card");
  await expect(card).toHaveClass(/danger/);
  await expect(card.locator(".sub-facts")).toContainText(/^3\sh\s\d+\smin left/);
  await expect(card.locator(".sub-error")).toHaveText("Last update failed: the subscription server does not respond");
  // A key that is gone from the list is kept and marked, not deleted.
  await expect(page.locator(".proxy-table tbody tr", { hasText: "Netherlands" }).locator(".badge.warn")).toHaveText("Not in subscription");
  await expect(card.locator(".notice")).toContainText("1 key is no longer in the subscription");
  await card.locator('[data-action="sub-remove-missing"]').click();
  await page.locator(".dialog").getByRole("button", { name: "Delete" }).click();
  expect(await last(page, "proxy.delete")).toEqual({ ids: [13] });

  // Expired.
  await open(page, { "proxy.state": subscriptionState({ expireIn: -60_000 }) });
  await expect(page.locator(".sub-card .sub-facts")).toContainText("Expired");
  await expect(page.locator(".proxy-table tbody tr", { hasText: "Germany" }).locator(".key-sub-line.danger")).toContainText("Expired");
});

test("a subscription is forgotten keeping its keys, or deleted with them", async ({ page }) => {
  await open(page, { "proxy.state": subscriptionState(), "proxy.subscription_delete": { deleted: true }, "proxy.delete": { deleted: 2 } });
  const card = page.locator(".sub-card");
  await card.locator('[data-action="more"]').click();
  await page.locator('.page-menu [data-action="sub-delete"]').click();
  await expect(page.locator(".dialog")).toContainText("Its keys stay in the list");
  await page.locator(".dialog").getByRole("button", { name: "Delete subscription" }).click();
  expect(await last(page, "proxy.subscription_delete")).toEqual({ id: 1 });
  expect(await count(page, "proxy.delete")).toBe(0);
});

test("a change during a slow proxy refresh is not lost and a burst needs one follow-up", async ({ page }) => {
  const errors = await open(page);
  const initial = await count(page, "proxy.state");
  await page.evaluate(() => {
    const state = window.__mock.fixtures["proxy.state"];
    window.__mock.fixtures["proxy.state"] = { __delay: 300, __data: state };
    window.__mock.emit("proxy.changed");
    window.__mock.fixtures["proxy.state"] = { ...state, proxies: state.proxies.map(p => p.id === 7 ? { ...p, name: "Latest server" } : p) };
    for (let i = 0; i < 10; i++) window.__mock.emit("proxy.changed");
  });
  await expect(page.locator("tbody")).toContainText("Latest server");
  expect(await count(page, "proxy.state")).toBe(initial + 2);
  expect(errors).toEqual([]);
});

test("check all keeps results received before the list of started checks", async ({ page }) => {
  const errors = await open(page, { "proxy.test": { __delay: 350, __data: { started: [7, 8] } } });
  await page.locator('[data-action="test-all"]').click();
  await page.evaluate(() => {
    for (const id of [9, 7, 7, 8]) {
      window.__mock.emit("proxy.checked", { id, result: { ok: true, status: "ok", checked_at: Date.now(), latency_ms: 5 } });
    }
  });
  await expect(page.locator(".pm-batch")).toContainText("All proxies checked");
  await expect(page.locator(".pm-batch-counts")).toHaveText("Working: 2Unreachable: 0Failed: 0");
  expect(errors).toEqual([]);
});

test("removing a subscription with its keys waits for confirmed deletion and reassigns site rules", async ({ page }) => {
  const state = subscriptionState();
  state.mode = "fixed";
  state.active_id = 12;
  state.rules[0].proxy_id = 13;
  const errors = await open(page, {
    "proxy.state": state, "proxy.delete": { deleted: 2 }, "proxy.activate": { restart: false },
    "proxy.subscription_delete": { deleted: true },
  });
  const remove = async () => {
    await page.locator('.sub-card [data-action="more"]').click();
    await page.locator('.page-menu [data-action="sub-delete-keys"]').click();
  };
  await remove();
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  expect(await count(page, "proxy.delete")).toBe(0);
  expect(await count(page, "proxy.subscription_delete")).toBe(0);
  await remove();
  await page.locator('.dialog select').first().selectOption("proxy:7");
  await page.locator('.dialog label.field', { hasText: "Connection for all sites instead" }).locator("select").selectOption("proxy:7");
  await page.getByRole("button", { name: "Apply and delete" }).click();
  await expect.poll(() => last(page, "proxy.subscription_delete")).toEqual({ id: 1 });
  expect(await last(page, "proxy.delete")).toEqual({ ids: [12, 13], resolutions: [{ rule_id: 1, action: "proxy", proxy_id: 7 }] });
  expect(await last(page, "proxy.activate")).toEqual({ id: 7 });
  expect(errors).toEqual([]);
});

test("site rules keep a candidate when only the check service refused a request", async ({ page }) => {
  const state = JSON.parse(JSON.stringify(defaults["proxy.state"]));
  const candidate = state.proxies.find(p => p.id === 7);
  candidate.last_check = { ok: false, status: "bad_response", error: "HTTP 429", checked_at: Date.now() };
  const failed = state.proxies.find(p => p.id === 9);
  failed.down = true;
  failed.checking = true;
  await open(page, { "proxy.state": state });
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  await expect(page.locator(".dialog select").first()).toHaveValue("proxy:7");
  await expect(page.locator(".replacement-row").first()).toContainText("check service");
});

test("site rule replacements respect the host order and do not recommend missing keys", async ({ page }) => {
  const state = subscriptionState({ missing: true });
  const missing = state.proxies.find(p => p.id === 13);
  missing.last_check = { ok: true, status: "ok", checked_at: Date.now(), latency_ms: 1 };
  await open(page, { "proxy.state": state });
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  await expect(page.locator(".dialog select").first()).toHaveValue("proxy:7");
  await expect(page.locator(".replacement-row .replacement-name")).toHaveText(["Frankfurt 1", "Germany", "Netherlands", "Backup"]);
});

test("the rule editor never preselects the only missing key, but keeps it available", async ({ page }) => {
  const state = subscriptionState({ missing: true });
  state.proxies = state.proxies.filter(p => p.id === 13);
  state.replacements = { ids: [13], usable: 0, recommended: null };
  state.rules = [];
  await open(page, { "proxy.state": state });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  await page.getByRole("button", { name: "Add rule" }).click();
  const picker = page.locator('[data-action="rule-proxy"]');
  await expect(picker).toContainText("Choose");
  await picker.click();
  const missing = page.locator('.rule-choice-option[data-value="13"]');
  await expect(missing).toContainText("Not in subscription");
  await missing.click();
  await expect(picker).toContainText("Not in subscription");
  await expect(picker).toHaveAttribute("aria-expanded", "false");
});

test("a device refusal can be retried with consent without pasting the subscription again", async ({ page }) => {
  await open(page, {
    "proxy.key_preview": { subscription: true, total: 0, usable: 0, needs_consent: 0, keys: [] },
    "proxy.key_fetch": { __error: { code: "device_not_accepted", message: "HWID required" } },
  });
  await page.getByRole("button", { name: "VPN key" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("https://sub.example/x");
  const device = dialog.locator("label.check-row", { hasText: "identifier" }).locator("input");
  await device.uncheck();
  const fetchButton = dialog.locator('[data-action="fetch"]');
  await fetchButton.click();
  await expect(dialog.locator(".notice.danger")).toContainText("HWID required");
  await expect(device).not.toBeChecked();
  await expect(fetchButton).toBeVisible();
  await device.check();
  await page.evaluate(() => {
    window.__mock.fixtures["proxy.key_fetch"] = { __delay: 600, __data: { text: "FETCHED-KEYS" } };
  });
  await fetchButton.click();
  await expect(device).toBeDisabled();
  expect(await last(page, "proxy.key_fetch")).toEqual({ url: "https://sub.example/x", device: true });
  await expect(device).toBeEnabled();
});

test("country picker displays local flag images and leaves unknown codes readable", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  const codes = ["KZ", "KR", "SG", "US", "TR", "ZZ"];
  state.countries = codes.map((code, index) => ({ id: 8, country: [1, code, 100], ids: [8], count: 1, ms: index + 10, selected: false }));
  await open(page, { "proxy.state": state });
  for (const code of codes) {
    const emblem = page.locator(`.country-emblem[data-code="${code}"]`);
    const background = await emblem.evaluate(async node => {
      const style = getComputedStyle(node, "::before").backgroundImage;
      const url = style.match(/^url\("(.*)"\)$/)?.[1];
      if (!url) return { style };
      const image = new Image();
      image.src = url;
      await image.decode();
      return { file: new URL(url).pathname, width: image.naturalWidth };
    });
    if (code === "ZZ") {
      expect(background.style).toBe("none");
      await expect(emblem).toHaveText("ZZ");
    } else {
      expect(background.file).toBe(`/img/flags/${code.toLowerCase()}.svg`);
      expect(background.width).toBeGreaterThan(0);
    }
  }
});

test("site rules select a provider pool without changing the browser-wide profile", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.countries = [
    { id: 8, country: [1, "pool:ai", 100], provider_pool: true, pool_name: "Server for AI", count: 2, suffix: "First subscription" },
    { id: 9, country: [3, "pool:f327e91b", 200], provider_pool: true, pool_name: "Server for AI", count: 1, suffix: "Second subscription" },
  ];
  await open(page, { "proxy.state": state, "proxy.rule_add": { id: 11 } });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("ai.example");
  await dialog.locator('[data-action="rule-proxy"]').click();
  await dialog.getByRole("button", { name: /Server for AI.*Second subscription/ }).click();
  await dialog.getByRole("button", { name: "Save" }).click();
  expect(await last(page, "proxy.rule_add")).toMatchObject({
    rule: { pattern: "ai.example", action: "proxy", proxy_id: null, proxy_pool: { subscription_id: 3, code: "pool:f327e91b" }, enabled: true },
  });
  expect(await count(page, "proxy.activate")).toBe(0);
});

test("a late route inspection cannot overwrite the newest host", async ({ page }) => {
  await open(page, {
    "proxy.explain": { host: "new.invalid", route: "direct", why: "direct_mode", rule_id: null, effective: true },
  });
  await page.evaluate(() => {
    const original = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const request = JSON.parse(text);
      if (request.cmd !== "proxy.explain" || request.args.host !== "old.invalid") return original(text);
      window.__releaseOldInspection = () => window["__vb_" + request.t]({
        id: request.id, ok: true, data: {
          host: "old.invalid", route: "block", why: "rule", rule_id: null, effective: true,
        },
      });
    };
  });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  const host = page.locator('input[placeholder="www.example.com"]');
  const show = page.getByRole("button", { name: "Show route" });
  await host.fill("old.invalid");
  await show.click();
  await expect.poll(() => page.evaluate(() => typeof window.__releaseOldInspection)).toBe("function");
  await host.fill("new.invalid");
  await show.click();
  await expect(page.locator(".explain-output")).toContainText("new.invalid");
  await page.evaluate(() => window.__releaseOldInspection());
  await expect(page.locator(".explain-output")).toContainText("new.invalid");
  await expect(page.locator(".explain-output")).not.toContainText("old.invalid");
});

test("the route inspector separates the automatic profile from its selected server", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.rules = [
    { id: 11, pattern: "service.invalid", action: "proxy", proxy_id: null,
      proxy_pool: { subscription_id: 1, code: "pool:ai" }, enabled: true, note: "" },
  ];
  await open(page, {
    "proxy.state": state,
    "proxy.explain": {
      host: "service.invalid", route: "proxy", proxy: { id: 8, name: "Server 8" },
      proxy_pool: { label: "Server for AI" }, why: "rule", rule_id: 11, effective: true,
    },
  });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  await page.locator('input[placeholder="www.example.com"]').fill("service.invalid");
  await page.getByRole("button", { name: "Show route" }).click();
  await expect(page.getByText('through "Server 8"', { exact: true })).toBeVisible();
  await expect(page.getByText('Automatic profile: "Server for AI"', { exact: true })).toBeVisible();
});

test("site rules retain a missing pool unless the user changes its route", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  const target = { subscription_id: 1, code: "pool:ai" };
  state.rules = [
    { id: 1, pattern: "ai.example", action: "proxy", proxy_id: null, proxy_pool: target, enabled: true, note: "" },
  ];
  await open(page, { "proxy.state": state, "proxy.rule_update": { id: 1 } });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  const row = page.locator(".list-item.rule");
  await expect(row.locator(".rule-target")).toContainText("Profile unavailable");
  await row.locator(".switch").click();
  expect(await last(page, "proxy.rule_update")).toMatchObject({ rule: { proxy_id: null, proxy_pool: target, enabled: false } });

  await row.getByTitle("Edit").click();
  const dialog = page.locator(".dialog");
  await expect(dialog.locator('[data-action="rule-proxy"]')).toContainText("Automatic profile missing");
  await dialog.getByRole("button", { name: "Save" }).click();
  expect(await last(page, "proxy.rule_update")).toMatchObject({ rule: { proxy_id: null, proxy_pool: target } });

  await row.locator(".rule-target").click();
  await page.locator('.page-menu [data-action="use-direct"]').click();
  expect(await last(page, "proxy.rule_update")).toMatchObject({ rule: { action: "direct", proxy_id: null, proxy_pool: null } });
});

test("provider auto profiles choose their own keys while manual members remain available", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.countries = [
    { id: 8, country: [1, "pool:ai", 100], ids: [8, 7], provider_pool: true, pool_name: "Server for AI", count: 2, selected: true },
    { id: 9, country: [1, "pool:eu", 100], ids: [9], provider_pool: true, pool_name: "EU Auto", count: 1, selected: false },
  ];
  await open(page, { "proxy.state": state, "proxy.activate": { restart: false } });
  const rows = page.locator(".country-row[data-provider-pool]");
  await expect(rows).toHaveCount(2);
  await expect(page.getByRole("button", { name: /Server for AI/ })).toHaveAttribute("aria-pressed", "true");
  await page.getByRole("button", { name: /EU Auto/ }).click();
  await expect.poll(() => last(page, "proxy.activate")).toEqual({ id: 9, country: [1, "pool:eu", 100] });
  await page.locator('[data-action="countries-toggle"]').click();
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(3);
});

for (const [theme, lang, label] of [
  ["dark", "ru", "Сервер для ИИ с автоматическим переключением между резервными узлами"],
  ["light", "en", "AI profile with automatic switching across several backup servers"],
]) {
  test(`country cards fit long profile names and latency in a narrow ${theme} window`, async ({ page }) => {
    await page.setViewportSize({ width: 440, height: 800 });
    const state = structuredClone(defaults["proxy.state"]);
    state.countries = [
      { id: 8, country: [1, "pool:ai", 100], ids: [8, 7], provider_pool: true, pool_name: label, count: 12, selected: true, ms: 1024 },
    ];
    await open(page, {
      "proxy.state": state,
      "proxy.activate": { restart: false },
      "page.init": { ...defaults["page.init"], ui: { ...defaults["page.init"].ui, theme, lang } },
    }, `theme=${theme}&lang=${lang}`);
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    const card = page.getByRole("button", { name: new RegExp(label) });
    await expect(card).toHaveAttribute("aria-pressed", "true");
    const sizes = await card.evaluate(row => {
      const name = row.querySelector(".country-name");
      const time = row.querySelector(".country-time");
      const bounds = row.getBoundingClientRect();
      return {
        fullName: name.scrollWidth <= name.clientWidth + 1 && name.scrollHeight <= name.clientHeight + 1,
        fullTime: time.getBoundingClientRect().right <= bounds.right,
      };
    });
    expect(sizes).toEqual({ fullName: true, fullTime: true });
    await page.locator('[data-action="countries-toggle"]').focus();
    await page.keyboard.press("Tab");
    await expect(card).toBeFocused();
    expect(await card.evaluate(node => getComputedStyle(node).outlineStyle)).not.toBe("none");
    await page.keyboard.press("Enter");
    await expect.poll(() => last(page, "proxy.activate")).toEqual({ id: 8, country: [1, "pool:ai", 100] });
  });
}

test("country picker collapses subscription servers and retains manual selection", async ({page}) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.countries = [{id:8, country:[1,"DE",100], ids:[8,7], count:2, ms:26, selected:true}];
  const errors = await open(page, {"proxy.state":state,"proxy.activate":{restart:false}});
  const country=page.locator(".country-row");
  await expect(country).toHaveCount(1);
  await expect(country).toContainText("Germany");
  await expect(country).toContainText("26 ms");
  await expect(country).toHaveAttribute("aria-pressed","true");
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(1);
  await country.click();
  await expect.poll(()=>last(page,"proxy.activate")).toEqual({id:8,country:[1,"DE",100]});
  await page.locator('[data-action="countries-toggle"]').click();
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(3);
  await page.locator(".proxy-table tbody tr").first().locator("button.use").click();
  await expect.poll(()=>last(page,"proxy.activate")).toEqual({id:7});
  expect(errors).toEqual([]);
});

test("Escape dismisses the themed replacement list before the delete dialog", async ({ page }) => {
  await page.setViewportSize({width: 720, height: 740});
  await open(page, {}, "theme=light&lang=en");
  await page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" }).getByTitle("Delete").click();
  const choice = page.locator(".dialog select").first();
  await choice.click();
  await expect(page.locator("select:open")).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(page.locator("select:open")).toHaveCount(0);
  await expect(choice).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(choice).toBeHidden();
  expect(await count(page, "proxy.delete")).toBe(0);
});

test("protected export requires opt-in, confirmation and never requests cached VPN profiles", async ({ page }) => {
  const state = subscriptionState();
  const errors = await open(page, { "proxy.state": state, "proxy.archive_export": { confirm: true } });
  await fromMenu(page, "export");
  const dialog = page.getByRole("dialog");
  await dialog.locator("select").selectOption("protected");
  await expect(dialog.getByRole("button", { name: "Copy" })).toBeDisabled();
  await expect(dialog.getByText("Include passwords")).toBeHidden();
  const save = dialog.getByRole("button", { name: "Save to file" });
  await save.click();
  await expect(dialog.getByRole("alert")).toContainText("Select proxies");
  await dialog.getByText("3ALUPA VPN", { exact: false }).click();
  await dialog.getByText("Proxies with usernames").click();
  const fields = dialog.locator('input[type="password"]');
  await fields.first().fill("example passphrase");
  await fields.last().fill("different passphrase");
  await save.click();
  await expect(dialog.getByRole("alert")).toContainText("do not match");
  expect(await count(page, "proxy.archive_export")).toBe(0);
  await fields.last().fill("example passphrase");
  await save.click();
  expect(await last(page, "proxy.archive_export")).toEqual({
    ids: state.proxies.slice(0, 3).map((p) => p.id), subscriptions: [{ id: 1, countries: null }], password: "example passphrase",
  });
  expect(await count(page, "proxy.export")).toBe(0);
  await expect(page.locator(".page-toast")).toContainText("Confirm the export");
  expect(errors).toEqual([]);
});

test("protected files skip plain preview and use local device consent only on explicit import", async ({ page }) => {
  const errors = await open(page, { "proxy.archive_import": { proxies: 0, subscriptions: 1, existing: 0 } });
  await fromMenu(page, "import");
  const dialog = page.getByRole("dialog");
  const picker = page.waitForEvent("filechooser");
  await dialog.getByText("Load from file…").click();
  await (await picker).setFiles({ name: "new.vproxy", mimeType: "text/plain", buffer: Buffer.from("VELOCITY-PROXY-1:example") });
  await expect(dialog.locator("textarea")).toBeHidden();
  await expect(dialog.getByRole("checkbox")).not.toBeChecked();
  await dialog.locator('input[type="password"]').fill("example passphrase");
  await dialog.getByRole("checkbox").check();
  await dialog.getByRole("button", { name: "Import", exact: true }).click();
  expect(await last(page, "proxy.archive_import")).toEqual({ text: "VELOCITY-PROXY-1:example", password: "example passphrase", local_device: true });
  for (const cmd of ["proxy.import_preview", "proxy.import", "proxy.subscription_refresh"]) expect(await count(page, cmd)).toBe(0);
  expect(errors).toEqual([]);
});

test("protected export supports a paused subscription without any proxies", async ({ page }) => {
  const state = subscriptionState();
  state.proxies = [];
  Object.assign(state.subscriptions[0], { keys: 0, key_ids: [], updated_at: null, auto_update: false });
  await open(page, { "proxy.state": state, "proxy.archive_export": { confirm: true } });
  await fromMenu(page, "export");
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("button", { name: "Copy" })).toBeDisabled();
  await dialog.locator("select").selectOption("protected");
  await dialog.getByRole("checkbox").check();
  for (const field of await dialog.locator('input[type="password"]').all()) await field.fill("example passphrase");
  await dialog.getByRole("button", { name: "Save to file" }).click();
  expect(await last(page, "proxy.archive_export")).toMatchObject({ ids: [], subscriptions: [{ id: 1, countries: null }] });
});

test("protected import allows a password retry and never previews the ciphertext", async ({ page }) => {
  await page.setViewportSize({ width: 420, height: 640 });
  const errors = await open(page, { "proxy.archive_import": { __error: { code: "archive_invalid", message: "do not echo private details" } } });
  await fromMenu(page, "import");
  const dialog = page.getByRole("dialog");
  const picker = page.waitForEvent("filechooser");
  await dialog.getByText("Load from file…").click();
  await (await picker).setFiles({ name: "renamed.txt", mimeType: "text/plain", buffer: Buffer.from("VELOCITY-PROXY-1:example") });
  const password = dialog.locator('input[type="password"]');
  await password.fill("wrong test password");
  const submit = dialog.getByRole("button", { name: "Import", exact: true });
  await submit.click();
  await expect(dialog.getByRole("alert")).toContainText("Check the password");
  await expect(dialog).not.toContainText("do not echo");
  await expect(submit).toBeEnabled();
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await page.evaluate(() => { window.__mock.fixtures["proxy.archive_import"] = { proxies: 1, subscriptions: 0, existing: 0 }; });
  await password.fill("correct test password");
  await submit.click();
  await expect(dialog).toHaveCount(0);
  expect(await last(page, "proxy.archive_import")).toMatchObject({ local_device: false });
  expect(await count(page, "proxy.import_preview")).toBe(0);
  expect(errors).toEqual([]);
});

function regionalState() {
  const state = subscriptionState();
  state.subscriptions.push({ ...state.subscriptions[0], id: 2, title: "Another VPN", host: "other.example", key_ids: [14,15] });
  state.proxies.push({ ...state.proxies.at(-1), id: 14, name: "DE-2", subscription_id: 2 },
    { ...state.proxies.at(-1), id: 15, name: "Japan", kind: "hysteria2", subscription_id: 2 });
  state.countries = [[1, "DE", 12], [1, "NL", 13], [2, "DE", 14], [2, "JP", 15]].map(([sub, code, id]) => ({
    country: [sub, code, 1], ids: [id], id, count: 1, title: "Test", ms: 14,
  }));
  state.countries.push({ ...state.countries[0], country: [1, "pool:auto", 1], provider_pool: true, pool_name: "Auto" });
  return state;
}

for (const theme of ["light", "dark"]) test("VLESS country transfer keeps providers separate in a narrow " + theme + " window", async ({ page }) => {
  await page.setViewportSize({ width: 420, height: 670 });
  const errors = await open(page, { "proxy.state": regionalState(), "proxy.archive_export": { confirm: true } }, "theme=" + theme + "&lang=en");
  await fromMenu(page, "export");
  const dialog = page.getByRole("dialog");
  await expect(dialog.locator("select")).toHaveValue("plain");
  await expect(dialog.locator('input[type="password"]:visible')).toHaveCount(0);
  await expect(dialog).toContainText("Unencrypted");
  const first = dialog.locator('[data-source="1"]');
  const second = dialog.locator('[data-source="2"]');
  await expect(first.locator(".transfer-region")).toHaveCount(2);
  await expect(second.locator(".transfer-region")).toHaveCount(1);
  await first.locator('[data-region="DE"]').check();
  await first.getByRole("searchbox").fill("nether");
  await expect(first.locator('[data-region="DE"]')).toBeHidden();
  await first.locator('[data-region="NL"]').check();
  await expect(first).toContainText("Countries 2 · servers 2");
  await expect(second.locator('[data-region="DE"]')).not.toBeChecked();
  await second.locator('[data-entire]').check();
  await second.locator('[data-region="DE"]').check();
  await expect(second.locator('[data-entire]')).not.toBeChecked();
  await second.locator('[data-region="DE"]').uncheck();
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await dialog.getByRole("button", { name: "Save to file" }).click();
  expect(await last(page, "proxy.archive_export")).toEqual({
    ids: [], subscriptions: [{ id: 1, countries: ["DE", "NL"] }], password: null,
  });
  expect(errors).toEqual([]);
});

test("filtering the manager's country grid does not switch the active server", async ({ page }) => {
  const state = regionalState();
  state.countries.push(...["BR", "AU", "PL"].map((code) => ({ ...state.countries[0], country: [1, code, 1] })));
  const errors = await open(page, { "proxy.state": state });
  const query = page.locator(".country-picker input[type=search]");
  await query.fill("Poland");
  await expect(page.locator(".country-row:visible")).toHaveCount(1);
  await expect(page.locator(".country-row:visible")).toHaveAttribute("data-country", "PL");
  await query.fill("");
  await expect(page.locator(".country-row:visible")).toHaveCount(8);
  expect(await count(page, "proxy.activate")).toBe(0);
  expect(errors).toEqual([]);
});

test("plain transfer files open without a password or a visible secret preview", async ({ page }) => {
  const errors = await open(page, { "proxy.archive_import": { proxies: 0, subscriptions: 1, existing: 0 } });
  await fromMenu(page, "import");
  const dialog = page.getByRole("dialog");
  const picker = page.waitForEvent("filechooser");
  await dialog.getByText("Load from file…").click();
  const text = 'VELOCITY-PROXY-PLAIN-1:{"proxies":[],"subscriptions":[{"url":"https://vpn.example/private-token","group":"work"}]}';
  await (await picker).setFiles({ name: "shared.vproxy", mimeType: "text/plain", buffer: Buffer.from(text) });
  await expect(dialog).toContainText("Unencrypted");
  await expect(dialog).not.toContainText("private-token");
  await expect(dialog.locator('input[type="password"]:visible')).toHaveCount(0);
  await dialog.getByRole("button", { name: "Import", exact: true }).click();
  expect(await last(page, "proxy.archive_import")).toEqual({ text, password: null, local_device: false });
  expect(await count(page, "proxy.import_preview")).toBe(0);
  expect(errors).toEqual([]);
});

test("partial subscription refresh warns instead of claiming all keys are current", async ({ page }) => {
  const errors = await open(page, {
    "proxy.state": subscriptionState(),
    "proxy.subscription_refresh": { added: 0, updated: 0, missing: 0, truncated: true },
  });
  await page.locator('.sub-card [data-action="sub-refresh"]').click();
  await expect(page.locator(".page-toast")).toContainText("Only part of the list was read");
  expect(errors).toEqual([]);
});

test("IP check presets are opt-in and do not probe directly or overwrite a custom endpoint on open", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.check_url = "https://check.example/ip";
  const errors = await open(page, { "proxy.state": state, "settings.set": { restart_required: false } });
  await page.locator(".nav-item", { hasText: "Failover & safety" }).click();
  const field = page.locator('[data-keep="check-url"]');
  await expect(field).toHaveValue(state.check_url);
  await page.getByRole("button", { name: "ipify", exact: true }).click();
  await expect(field).toHaveValue("https://api64.ipify.org?format=json");
  await page.getByRole("button", { name: "Cloudflare", exact: true }).click();
  await expect(field).toHaveValue("https://www.cloudflare.com/cdn-cgi/trace");
  expect(await count(page,"settings.set")).toBe(0);
  await page.getByRole("button", { name: "ipify", exact: true }).click();
  await page.locator(".row.stack").filter({has:field}).getByRole("button", {name:"Save",exact:true}).click();
  expect(await last(page,"settings.set")).toEqual({key:"proxy_check_url",value:"https://api64.ipify.org?format=json"});
  expect(await count(page,"proxy.check_direct")).toBe(0);
  expect(await count(page,"proxy.test")).toBe(0);
  expect(errors).toEqual([]);
});

test("failed IP service offers settings without switching to a direct connection", async ({ page }) => {
  const errors = await open(page, { "proxy.test": { started: [7] } });
  await page.locator('.page-header [data-action="test-all"]').click();
  await page.evaluate(() => window.__mock.emit("proxy.checked", {
    id: 7, result: { ok: false, status: "bad_response", checked_at: Date.now() },
  }));
  await page.locator('[data-action="change-check-service"]').click();
  await expect(page.locator('[data-keep="check-url"]')).toBeFocused();
  expect(await count(page, "settings.set")).toBe(0);
  expect(await count(page, "proxy.check_direct")).toBe(0);
  expect(errors).toEqual([]);
});

test("everyday mode shows the current proxy and reveals advanced routing without changing it", async ({ page }) => {
  const errors = await open(page, {}, "theme=light&lang=ru");
  const card = page.locator(".mode-card");
  await expect(card.locator(".mode-current")).toHaveText("Frankfurt 1");
  await expect(card.locator(".segmented button")).toHaveCount(2);
  const more = card.locator('[data-action="mode-options"]');
  await more.click();
  await expect(card.locator(".segmented button")).toHaveCount(5);
  await expect(more).toHaveAttribute("aria-expanded", "true");
  await more.click();
  await expect(card.locator(".segmented button")).toHaveCount(2);
  expect(await count(page, "proxy.set_mode")).toBe(0);
  expect(await count(page, "proxy.activate")).toBe(0);
  expect(errors).toEqual([]);
});

test("advanced mode stays visible and restart or fallback never advertises an active server", async ({ page }) => {
  const state = structuredClone(defaults["proxy.state"]);
  state.mode = "system";
  await open(page, { "proxy.state": state });
  const card = page.locator(".mode-card");
  await expect(card.locator(".segmented button.active")).toContainText("System");
  await expect(card.locator(".mode-current")).toHaveCount(0);
  for (const patch of [{ restart_pending:true }, { direct_fallback:true }, { blocked:true }]) {
    const next = { ...defaults["proxy.state"], ...patch };
    await page.evaluate(next => {
      window.__mock.fixtures["proxy.state"] = next;
      window.__mock.emit("proxy.changed", null);
    }, next);
    await expect(card.locator(".notice")).toBeVisible();
    await expect(card.locator(".mode-current")).toHaveCount(0);
  }
});

test("one check patches only its row without requesting the manager snapshot", async ({ page }) => {
  const errors = await open(page, { "proxy.test": { started: [7], check_deltas: true } });
  const rows = page.locator(".proxy-table tbody tr");
  await rows.nth(1).evaluate(row => { window.unchangedRow = row; });
  const before = await count(page, "proxy.state");
  await rows.first().locator("button[title='Check']").click();
  await page.evaluate(() => window.__mock.emit("proxy.checked", {
    id: 7, result: { ok: true, status: "ok", checked_at: Date.now(), latency_ms: 37 },
    patch: { checking: false, down: false, reliability_percent: 100, reliability: { ok: 1, total: 1 } },
  }));
  await expect(rows.first().locator(".probe")).toContainText("37 ms");
  await expect(rows.first().locator(".reliability")).toContainText("100%");
  await page.waitForTimeout(250);
  expect(await count(page, "proxy.state")).toBe(before);
  expect(await rows.nth(1).evaluate(row => row === window.unchangedRow)).toBe(true);
  expect(errors).toEqual([]);
});

test("indexed manager consumes ordered IDs and ignores late filter results", async ({ page }) => {
  const snapshot = { ...defaults["proxy.state"], filter_rev: 5, display_ids: [8, 7, 9] };
  const errors = await open(page, { "proxy.state": snapshot, "proxy.filter": { __delay: 450, __data: { ids: [7] } } });
  const rows = page.locator(".proxy-table tbody tr");
  await expect(rows.first()).toContainText("Amsterdam SOCKS");
  const input = page.getByPlaceholder("Search proxies");
  await input.fill("old");
  await expect.poll(() => count(page, "proxy.filter")).toBe(1);
  await page.evaluate(() => { window.__mock.fixtures["proxy.filter"] = { ids: [8] }; });
  await input.fill("new");
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("Amsterdam SOCKS");
  await page.waitForTimeout(500);
  await expect(rows.first()).toContainText("Amsterdam SOCKS");
  expect(await last(page, "proxy.filter")).toEqual({ revision: 5, text: "new", favorites: false, group: "" });
  await input.fill("");
  await expect(rows).toHaveCount(3);
  expect(await count(page, "proxy.state")).toBe(1);
  expect(errors).toEqual([]);
});

test("group summaries patch the measured winner without a full reload", async ({ page }) => {
  const snapshot = { ...defaults["proxy.state"], filter_rev: 5, display_ids: [7, 8, 9],
    countries: [{ country: [1, "DE", 3], count: 2, ids: [7, 8], id: 7, ms: 73 }] };
  const errors = await open(page, { "proxy.state": snapshot,
    "proxy.group_status": { updates: [{ at: 0, id: 8, ms: 17, checking: false }] } });
  const row = page.locator(".country-row");
  await expect(row).toContainText("73 ms");
  await page.evaluate(() => {
    for (const id of [8, 7, 8]) window.__mock.emit("proxy.checked", { id, result: { ok: true }, patch: { checking: false } });
  });
  await expect(row).toContainText("17 ms");
  expect(await last(page, "proxy.group_status")).toEqual({ revision: 5, ids: [8, 7] });
  expect(await count(page, "proxy.state")).toBe(1);
  expect(errors).toEqual([]);
});

test("bulk progress uses host counts and only retries failed IDs", async ({ page }) => {
  const snapshot = { ...defaults["proxy.state"], filter_rev: 5, display_ids: [7, 8, 9] };
  const errors = await open(page, { "proxy.state": snapshot, "proxy.test": { started: [7, 8], batch: 9 } });
  await page.locator('[data-action="test-all"]').click();
  await expect(page.locator(".pm-batch")).toBeVisible();
  const reads = await count(page, "proxy.state");
  expect(reads).toBe(1);
  await page.evaluate(() => window.__mock.emit("proxy.checked", {
    id: 8, result: { ok: true, checked_at: Date.now(), latency_ms: 10 }, patch: { checking: false },
    progress: { token: 9, done: 2, total: 2, ok: 1, unreachable: 1, failed: 0, retry: [7], service_error: true },
  }));
  await expect(page.locator(".pm-batch.done")).toBeVisible();
  expect(await count(page, "proxy.state")).toBe(reads);
  await page.locator('[data-action="batch-retry"]').click();
  expect(await last(page, "proxy.test")).toEqual({ ids: [7], batch: true });
  expect(errors).toEqual([]);
});

test("compact manager state keeps editable fields and shows only active traffic", async ({ page }) => {
  const snapshot = structuredClone(defaults["proxy.state"]);
  Object.assign(snapshot, { filter_rev: 1, display_ids: [7, 8, 9], traffic_ids: [7, 9] });
  for (const proxy of snapshot.proxies) {
    for (const key of ["created_at", "updated_at", "position", "error", "is_key", "safety"]) delete proxy[key];
    if (proxy.id === 8) delete proxy.traffic;
  }
  const errors = await open(page, { "proxy.state": snapshot });
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(3);
  await page.locator(".nav-item", { hasText: "Diagnostics" }).click();
  const table = page.locator(".content table");
  await expect(table).toContainText("Frankfurt 1");
  await expect(table).toContainText("Backup");
  await expect(table).not.toContainText("Amsterdam SOCKS");
  expect(errors).toEqual([]);
});

test("chunked proxy list renders 120 rows, expands deterministically, keeps bulk select exact, and resets on filter change", async ({ page }) => {
  const base = defaults["proxy.state"].proxies[1];
  const proxies = Array.from({ length: 265 }, (_, i) => ({
    ...base,
    id: 100 + i,
    name: `Node ${i}`,
    host: `198.51.100.${(i % 250) + 1}`,
    group: i < 150 ? "EU" : "APAC",
    favorite: false,
    position: i + 1,
  }));
  const snapshot = {
    ...structuredClone(defaults["proxy.state"]),
    groups: ["EU", "APAC"],
    active_id: 100,
    current_id: 100,
    pool: [],
    rules: [],
    proxies,
    filter_rev: 1,
    display_ids: proxies.map((proxy) => proxy.id),
    traffic_ids: [],
  };
  const euIds = proxies.slice(0, 150).map((proxy) => proxy.id);
  const errors = await open(page, {
    "proxy.state": snapshot,
    "proxy.filter": { ids: euIds },
  });
  const rows = page.locator(".proxy-table tbody tr");
  const headerCheck = page.locator(".proxy-table thead input.check");
  const more = page.locator(".proxy-table-more button");
  const counter = page.locator(".proxy-more-count");

  await expect(rows).toHaveCount(120);
  await expect(counter).toHaveText("120 / 265");
  await expect(page.locator(".tools .muted")).toHaveText("265 proxies");
  await expect(headerCheck).toHaveJSProperty("indeterminate", false);
  await expect(headerCheck).not.toBeChecked();

  // Selecting one rendered row puts header checkbox into indeterminate state.
  await rows.first().locator("input.check").check();
  await expect(page.locator(".bulk-bar")).toContainText("1 selected");
  await expect(headerCheck).toHaveJSProperty("indeterminate", true);

  // Header select-all selects all 265 filtered proxies, not just the 120 rendered rows.
  await headerCheck.check();
  await expect(page.locator(".bulk-bar")).toContainText("265 selected");
  await expect(headerCheck).toHaveJSProperty("indeterminate", false);
  await expect(headerCheck).toBeChecked();
  await expect(page.locator(".proxy-table tbody input.check:checked")).toHaveCount(120);

  // Unchecking one rendered row flips header back to indeterminate (not checked).
  await rows.first().locator("input.check").uncheck();
  await expect(page.locator(".bulk-bar")).toContainText("264 selected");
  await expect(headerCheck).toHaveJSProperty("indeterminate", true);

  // Trigger Show earlier without scrolling so IntersectionObserver does not double-step.
  await more.evaluate((el) => el.click());
  await expect(rows).toHaveCount(240);
  await expect(counter).toHaveText("240 / 265");
  await expect(rows.nth(120).locator("input.check")).toBeChecked();

  await more.evaluate((el) => el.click());
  await expect(rows).toHaveCount(265);
  await expect(page.locator(".proxy-table-more")).toHaveCount(0);

  // Changing filter resets the visible limit back to 120 rows.
  await page.locator(".tools select").selectOption("EU");
  await expect.poll(() => count(page, "proxy.filter")).toBe(1);
  await expect(rows).toHaveCount(120);
  await expect(counter).toHaveText("120 / 150");
  await expect(page.locator(".tools .muted")).toHaveText("150 proxies");
  expect(errors).toEqual([]);
});

test("wire v1 delta patchOnly skips missing IDs and tolerates omitted upsert", async ({ page }) => {
  const baseState = structuredClone(defaults["proxy.state"]);
  const initial = {
    ...baseState,
    wire: 1,
    token: "t1",
    base: null,
    filter_rev: 1,
    display_ids: [7, 8, 9],
    countries: [],
  };
  const errors = await open(page, { "proxy.state": initial });
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(3);

  await page.evaluate((base) => {
    const original = window.ipc.postMessage.bind(window.ipc);
    const replies = [
      // Missing ID 999 is absent from profilesById: patchOnly must fall back instead of throwing.
      {
        wire: 1,
        token: "t2",
        base: "t1",
        upsert: [{ ...base.proxies[0], id: 999, name: "Ghost" }],
        replacements: base.replacements,
      },
      // Delta without upsert: decodeManager must treat omitted upsert as empty and apply flags.
      {
        wire: 1,
        token: "t3",
        base: "t2",
        flags: [[8, 1 | 2]],
        replacements: base.replacements,
      },
    ];
    window.ipc.postMessage = (text) => {
      const msg = JSON.parse(text);
      if (msg.cmd === "proxy.state" && replies.length) {
        window.__mock.token = msg.t;
        window.__mock.calls.push({ cmd: msg.cmd, args: msg.args });
        const data = replies.shift();
        setTimeout(() => window["__vb_" + msg.t]({ id: msg.id, ok: true, data }), 0);
        return;
      }
      original(text);
    };
  }, baseState);

  await page.evaluate(() => window.__mock.emit("proxy.changed", {}));
  await expect.poll(() => count(page, "proxy.state")).toBe(2);
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(3);

  await page.evaluate(() => window.__mock.emit("proxy.changed", {}));
  await expect.poll(() => count(page, "proxy.state")).toBe(3);
  const amsterdam = page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" });
  await expect(amsterdam.getByLabel("Remove from favorites")).toHaveAttribute("aria-pressed", "true");
  expect(errors).toEqual([]);
});

test("virtualized wire v1 proxy table skips stale display_ids and reloads on missing paged ID", async ({ page }) => {
  const base = defaults["proxy.state"].proxies[1];
  const proxies = Array.from({ length: 400 }, (_, i) => ({
    ...base,
    id: 100 + i,
    name: `VNode ${i}`,
    host: `198.51.100.${(i % 250) + 1}`,
    group: i < 150 ? "EU" : "APAC",
    favorite: false,
    position: i + 1,
  }));
  const euIds = proxies.slice(0, 150).map((proxy) => proxy.id);
  const snapshot = {
    ...structuredClone(defaults["proxy.state"]),
    wire: 1,
    token: "v1",
    base: null,
    groups: ["EU", "APAC"],
    active_id: 100,
    current_id: 100,
    pool: [],
    rules: [],
    countries: [],
    proxies,
    filter_rev: 1,
    // Include one ID missing from proxies to verify unfiltered rendering skips it safely.
    display_ids: [...proxies.map((proxy) => proxy.id), 99999],
    traffic_ids: [],
  };
  const errors = await open(page, { "proxy.state": snapshot });
  const rows = page.locator(".proxy-table tbody tr");
  const counter = page.locator(".proxy-more-count");
  const more = page.locator(".proxy-table-more button");

  await expect(page.locator(".proxy-table tbody")).toHaveCount(3);
  await expect(counter).toHaveText("120 / 400");
  await expect(rows.first()).toHaveAttribute("aria-rowindex", "2");
  // Virtualized offscreen 40-row blocks park into single spacer rows (< 120 live DOM rows).
  await expect.poll(() => rows.count()).toBeGreaterThanOrEqual(42);
  await expect.poll(() => rows.count()).toBeLessThan(120);

  // Expand all chunks deterministically (total > 3 * 120 enables 40-row virtual blocks).
  await more.evaluate((el) => el.click());
  await expect(page.locator(".proxy-table tbody")).toHaveCount(6);
  await expect(counter).toHaveText("240 / 400");
  await more.evaluate((el) => el.click());
  await expect(page.locator(".proxy-table tbody")).toHaveCount(9);
  await expect(counter).toHaveText("360 / 400");
  await more.evaluate((el) => el.click());
  await expect(page.locator(".proxy-table tbody")).toHaveCount(10);
  await expect(page.locator(".proxy-table-more")).toHaveCount(0);
  expect(await rows.count()).toBeLessThan(400);

  // When a paged filter reply returns an ID missing locally, appendMore triggers reload().
  await page.evaluate((firstPage) => {
    const original = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = (text) => {
      const msg = JSON.parse(text);
      if (msg.cmd === "proxy.filter") {
        window.__mock.token = msg.t;
        window.__mock.calls.push({ cmd: msg.cmd, args: msg.args });
        const data = msg.args.offset
          ? { ids: [99998], total: 150, offset: msg.args.offset }
          : { ids: firstPage, total: 150, offset: 0 };
        setTimeout(() => window["__vb_" + msg.t]({ id: msg.id, ok: true, data }), 0);
        return;
      }
      original(text);
    };
  }, euIds.slice(0, 120));

  const stateBefore = await count(page, "proxy.state");
  await page.locator(".tools select").selectOption("EU");
  await expect.poll(() => count(page, "proxy.filter")).toBe(1);
  await expect(rows).toHaveCount(120);
  await page.locator(".proxy-table-more button").evaluate((el) => el.click());
  await expect.poll(() => count(page, "proxy.state")).toBeGreaterThan(stateBefore);
  expect(errors).toEqual([]);
});

test("legacy proxy.state without wire or display_ids filters locally without calling proxy.filter", async ({ page }) => {
  const legacy = structuredClone(defaults["proxy.state"]);
  delete legacy.wire;
  delete legacy.display_ids;
  delete legacy.filter_rev;
  const errors = await open(page, { "proxy.state": legacy });
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(3);
  await page.locator('.tools input[type="search"]').fill("Amsterdam");
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(1);
  await expect(page.locator(".proxy-table tbody tr")).toContainText("Amsterdam SOCKS");
  expect(await count(page, "proxy.filter")).toBe(0);
  await page.locator(".proxy-table thead input.check").check();
  await expect(page.locator(".bulk-bar")).toContainText("1 selected");
  expect(errors).toEqual([]);
});

test("narrow proxy rows keep their name, last check and every action reachable", async ({ page }) => {
  const errors = await open(page, {}, "theme=dark&lang=ru&font=large");
  const row = page.locator(".proxy-table tbody tr", { hasText: "Amsterdam SOCKS" });
  await expect(row.locator(".actions button")).toHaveCount(5);
  for (const width of [320, 360, 480, 658, 768, 900, 1280]) {
    await page.setViewportSize({ width, height: 720 });
    const overlap = await row.evaluate(el => {
      const area = el.closest(".table-wrap");
      const targets = [...el.querySelectorAll(".star, .cell-name, .history-open, .actions button")]
        .map(button => button.getBoundingClientRect()).filter(box => box.width);
      return area.scrollWidth > area.clientWidth || targets.some((a, i) => targets.slice(i + 1).some(b =>
        a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
      ));
    });
    expect(overlap, width + "px").toBe(false);
    await expect(row.locator(".cell-name")).toBeVisible();
    await expect(row.locator(".probe-cell")).toBeVisible();
    await expect(row.locator(".actions button").last()).toBeVisible();
  }
  expect(errors).toEqual([]);
});

test("clear filters restores all rows and keyboard focus without changing a proxy", async ({ page }) => {
  const errors = await open(page);
  const search = page.getByPlaceholder("Search proxies");
  await page.locator(".tools select").selectOption("EU");
  await page.getByText("Favorites only").click();
  await search.fill("missing proxy");
  const clear = page.getByRole("button", { name: "Clear filters" });
  await clear.focus();
  await page.keyboard.press("Enter");
  await expect(page.locator(".proxy-table tbody tr")).toHaveCount(3);
  await expect(search).toHaveValue("");
  await expect(search).toBeFocused();
  await expect(page.locator(".tools select")).toHaveValue("");
  await expect(page.locator(".tools .check")).not.toBeChecked();
  expect(await count(page, "proxy.activate")).toBe(0);
  expect(errors).toEqual([]);
});

test("site rule editor offers one country and keeps manual members behind an explicit choice", async ({ page }) => {
  const state = subscriptionState();
  state.countries = [{ id: 12, country: [1, "DE", 100], ids: [12, 13], count: 2, ms: 22 }];
  state.replacements.recommended = 12;
  const errors = await open(page, { "proxy.state": state, "proxy.rule_add": { id: 34 } });
  await page.locator(".nav-item", { hasText: "Site rules" }).click();
  await page.getByRole("button", { name: "Add rule" }).click();
  const dialog = page.locator(".dialog");
  await dialog.locator("textarea").fill("example.com");
  await dialog.locator('[data-action="rule-proxy"]').click();
  const group = dialog.locator('.rule-choice-option[data-value="1:DE"]');
  const member = dialog.locator('.rule-choice-option[data-value="12"]');
  await expect(group).toHaveAttribute("aria-pressed", "true");
  await expect(member).toHaveCount(0);
  await dialog.getByRole("button", { name: "Choose a server manually" }).click();
  await expect(member).toBeVisible();
  await dialog.getByRole("button", { name: "Countries and automatic profiles" }).click();
  await group.click();
  await dialog.getByRole("button", { name: "Save" }).click();
  expect(await last(page, "proxy.rule_add")).toMatchObject({
    rule: { proxy_id: null, proxy_pool: { subscription_id: 1, code: "DE" } },
  });
  expect(errors).toEqual([]);
});

test("rejected keys during subscription refresh explain why previous servers were kept", async ({ page }) => {
  const errors = await open(page, {
    "proxy.state": subscriptionState(),
    "proxy.subscription_refresh": { added: 0, updated: 1, missing: 0, rejected: 2, truncated: false },
  });
  await page.locator('.sub-card [data-action="sub-refresh"]').click();
  await expect(page.locator(".page-toast")).toContainText("Previous servers were kept");
  expect(errors).toEqual([]);
});
