// A proxy written as one line (ui/js/lib/proxy-line.js), and its paste into
// the address of the "Add proxy" dialog.
const { test, expect } = require("@playwright/test");
const { installMockHost, collectErrors } = require("../mock-host");

/** parseProxyLine of each of `lines`, in the page (an ES module of the UI). */
function parse(page, lines) {
  return page.evaluate(
    `(async () => { const lib = await import("/js/lib/proxy-line.js"); return ${JSON.stringify(lines)}.map(lib.parseProxyLine); })()`
  );
}

const proxy = (fields) => ({ scheme: null, kind: null, username: null, password: null, ...fields });

test.describe("parseProxyLine", () => {
  test.beforeEach(async ({ page }) => {
    await page.goto("/overlay.html?lang=en");
  });

  test("login:password@host:port", async ({ page }) => {
    const [line] = await parse(page, ["user:pass@dc03.steelproxy.com:3072"]);
    expect(line).toEqual(proxy({ host: "dc03.steelproxy.com", port: 3072, username: "user", password: "pass" }));
  });

  test("a scheme chooses the type", async ({ page }) => {
    const lines = await parse(page, [
      "http://u:p@203.0.113.5:8080",
      "https://u:p@proxy.example:443",
      "SOCKS5://u:p@198.51.100.4:1080",
      "socks5h://u:p@198.51.100.4:1080",
      "socks://198.51.100.4:1080",
      "socks4://u:p@198.51.100.4:1080",
    ]);
    expect(lines.map((line) => [line.scheme, line.kind])).toEqual([
      ["http", "http"],
      ["https", "https"],
      ["socks5", "socks5"],
      ["socks5h", "socks5"],
      ["socks", "socks5"],
      // The browser has no SOCKS4: the line is read, the type is not chosen.
      ["socks4", null],
    ]);
    expect(lines[5]).toMatchObject({ host: "198.51.100.4", port: 1080, username: "u", password: "p" });
  });

  test("host:port:login:password", async ({ page }) => {
    const lines = await parse(page, ["dc03.steelproxy.com:3072:user:pass", "203.0.113.5:8080:user:pa:ss", "user:pass:203.0.113.5:8080"]);
    expect(lines[0]).toEqual(proxy({ host: "dc03.steelproxy.com", port: 3072, username: "user", password: "pass" }));
    // The password keeps its ":".
    expect(lines[1]).toEqual(proxy({ host: "203.0.113.5", port: 8080, username: "user", password: "pa:ss" }));
    expect(lines[2]).toEqual(proxy({ host: "203.0.113.5", port: 8080, username: "user", password: "pass" }));
  });

  test("a / in the password", async ({ page }) => {
    const lines = await parse(page, ["user:pa/ss@proxy.example:3128", "socks5://user:a/b@[::1]:1080", "proxy.example:3128:user:x/y"]);
    expect(lines.map((line) => line && line.password)).toEqual(["pa/ss", "a/b", "x/y"]);
  });

  test("an @ in the password of host:port:login:password", async ({ page }) => {
    const [line] = await parse(page, ["203.0.113.5:8080:user:p@ss"]);
    expect(line).toEqual(proxy({ host: "203.0.113.5", port: 8080, username: "user", password: "p@ss" }));
  });

  test("a password of digits is not taken for a port", async ({ page }) => {
    const lines = await parse(page, ["203.0.113.5:8080:user:12345", "user:12345:203.0.113.5:8080", "user:12345@proxy.example:3128", "proxy.example:3128@user:12345"]);
    for (const line of lines) expect(line).toMatchObject({ username: "user", password: "12345", port: expect.any(Number) });
    expect(lines.map((line) => line.host)).toEqual(["203.0.113.5", "203.0.113.5", "proxy.example", "proxy.example"]);
  });

  test("host:port and scheme://host:port, with no login", async ({ page }) => {
    const lines = await parse(page, ["proxy.example:3128", "http://proxy.example:3128", "  proxy.example:3128/  \n", "localhost:8888"]);
    expect(lines[0]).toEqual(proxy({ host: "proxy.example", port: 3128 }));
    expect(lines[1]).toEqual(proxy({ scheme: "http", kind: "http", host: "proxy.example", port: 3128 }));
    expect(lines[2]).toEqual(proxy({ host: "proxy.example", port: 3128 }));
    expect(lines[3]).toEqual(proxy({ host: "localhost", port: 8888 }));
  });

  test("IPv6 in brackets", async ({ page }) => {
    const lines = await parse(page, ["[::1]:8080", "socks5://u:p@[2001:db8::7]:1080", "[2001:db8::7]:1080:u:p"]);
    expect(lines[0]).toEqual(proxy({ host: "::1", port: 8080 }));
    expect(lines[1]).toEqual(proxy({ scheme: "socks5", kind: "socks5", host: "2001:db8::7", port: 1080, username: "u", password: "p" }));
    expect(lines[2]).toEqual(proxy({ host: "2001:db8::7", port: 1080, username: "u", password: "p" }));
  });

  test("special characters in the password: @ and : by position, percent-encoding decoded", async ({ page }) => {
    const lines = await parse(page, [
      "user:p@ss:w0rd!@proxy.example:3128",
      "http://us%40er:p%3Ass%20x@proxy.example:3128",
      "user:100%@proxy.example:3128",
      "user:#$&*()=+[]{}~^@proxy.example:3128",
      "user:@proxy.example:3128",
      "user@proxy.example:3128",
    ]);
    expect(lines[0]).toMatchObject({ username: "user", password: "p@ss:w0rd!" });
    expect(lines[1]).toMatchObject({ username: "us@er", password: "p:ss x" });
    // Not a valid encoding: kept as written.
    expect(lines[2]).toMatchObject({ username: "user", password: "100%" });
    expect(lines[3]).toMatchObject({ username: "user", password: "#$&*()=+[]{}~^" });
    expect(lines[4]).toMatchObject({ username: "user", password: "" });
    expect(lines[5]).toMatchObject({ username: "user", password: "" });
  });

  test("what is not one proxy is not read as one", async ({ page }) => {
    const lines = await parse(page, [
      "",
      "   ",
      "proxy.example",
      "proxy.example:",
      "proxy.example:0",
      "proxy.example:65536",
      "proxy.example:80a",
      "ftp://proxy.example:21",
      "vless://uuid@host.example:443",
      "user:pass@proxy.example",
      ":pass@proxy.example:3128",
      "a.example:1\nb.example:2",
      "proxy example:3128",
      "https://example.com/path:80",
      "[::1]8080",
      "[nothost]:8080",
      "::1:8080",
      "bad_host!.example:80",
      null,
    ]);
    expect(lines).toEqual(lines.map(() => null));
  });

  test("surrounding spaces and line breaks are dropped", async ({ page }) => {
    const [line] = await parse(page, ["\r\n  socks5://u:p@198.51.100.4:1080  \r\n\r\n"]);
    expect(line).toMatchObject({ kind: "socks5", host: "198.51.100.4", port: 1080, username: "u", password: "p" });
  });
});

async function openAdd(page) {
  const errors = collectErrors(page);
  await installMockHost(page, { "proxy.add": { id: 20 } });
  await page.goto("/pages/proxy.html?theme=dark&lang=en");
  await expect(page.locator(".page-header h1")).toHaveText("Proxies");
  await page.locator(".page-header").getByRole("button", { name: "Add proxy" }).click();
  const dialog = page.locator(".dialog");
  await expect(dialog).toBeVisible();
  return { errors, dialog };
}

/** Pastes `text` into `field` as the clipboard would. */
function paste(field, text) {
  return field.evaluate((node, text) => {
    const data = new DataTransfer();
    data.setData("text/plain", text);
    node.focus();
    const event = new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true });
    if (node.dispatchEvent(event)) node.setRangeText(text, node.selectionStart, node.selectionEnd, "end");
  }, text);
}

const fields = (dialog) => ({
  kind: dialog.locator("select.select").first(),
  host: dialog.locator('input[placeholder="proxy.example.com"]'),
  port: dialog.locator('input[type="number"]'),
  username: dialog.locator('input[autocomplete="off"]').first(),
  password: dialog.locator('input[type="password"]'),
});

test("a whole proxy pasted into the address fills type, address, port, login and password", async ({ page }) => {
  const { errors, dialog } = await openAdd(page);
  const f = fields(dialog);
  await expect(dialog.locator(".paste-hint")).toContainText("login:password@host:port");
  await paste(f.host, "socks5://user:p@ss@dc03.steelproxy.com:3072");
  await expect(f.kind).toHaveValue("socks5");
  await expect(f.host).toHaveValue("dc03.steelproxy.com");
  await expect(f.port).toHaveValue("3072");
  await expect(f.username).toHaveValue("user");
  await expect(f.password).toHaveValue("p@ss");
  await expect(dialog.locator(".paste-note")).toContainText("user name and password were filled in");
  await dialog.getByRole("button", { name: "Save" }).click();
  const added = await page.evaluate(() => window.__mock.last("proxy.add"));
  expect(added.proxy).toMatchObject({ kind: "socks5", host: "dc03.steelproxy.com", port: 3072, username: "user", password: "p@ss" });
  expect(errors).toEqual([]);
});

test("a pasted line without a login keeps the login and password typed", async ({ page }) => {
  const { dialog } = await openAdd(page);
  const f = fields(dialog);
  await f.username.fill("alice");
  await f.password.fill("secret");
  await paste(f.host, "proxy.example:3128");
  await expect(f.host).toHaveValue("proxy.example");
  await expect(f.port).toHaveValue("3128");
  await expect(f.username).toHaveValue("alice");
  await expect(f.password).toHaveValue("secret");
  // No scheme: the type chosen stays.
  await expect(f.kind).toHaveValue("http");
});

test("plain text pasted into the address is pasted as it is; typing is untouched", async ({ page }) => {
  const { dialog } = await openAdd(page);
  const f = fields(dialog);
  await paste(f.host, "proxy.example");
  await expect(f.host).toHaveValue("proxy.example");
  await expect(f.port).toHaveValue("8080");
  await f.host.fill("");
  await f.host.pressSequentially("my.proxy:1234");
  await expect(f.host).toHaveValue("my.proxy:1234");
  await expect(f.port).toHaveValue("8080");
  await expect(dialog.locator(".paste-note")).toHaveText("");
});

test("a SOCKS4 line fills the address and says the type is not supported", async ({ page }) => {
  const { dialog } = await openAdd(page);
  const f = fields(dialog);
  await paste(f.host, "socks4://198.51.100.4:1080");
  await expect(f.host).toHaveValue("198.51.100.4");
  await expect(f.port).toHaveValue("1080");
  await expect(f.kind).toHaveValue("http");
  await expect(dialog.locator(".paste-note.warn")).toContainText("SOCKS4 is not supported");
});

test("changing proxy type keeps provider ports even when another scheme uses that default", async ({ page }) => {
  const { errors, dialog } = await openAdd(page);
  const f = fields(dialog);
  await f.kind.selectOption("https");
  await expect(f.port).toHaveValue("443");
  await expect(dialog.locator(".safety-notes")).toContainText("its certificate is verified");
  await paste(f.host, "https://user:example@proxy.example:443");
  await f.kind.selectOption("socks5");
  await expect(f.port).toHaveValue("443");
  await expect(dialog.locator(".safety-notes")).toContainText("travel to the proxy unencrypted");
  await f.port.fill("1080");
  await f.kind.selectOption("https");
  await expect(f.port).toHaveValue("1080");
  await f.port.clear();
  await f.kind.selectOption("http");
  await expect(f.port).toHaveValue("8080");
  await f.kind.selectOption("https");
  await expect(f.port).toHaveValue("443");
  expect(errors).toEqual([]);
});
