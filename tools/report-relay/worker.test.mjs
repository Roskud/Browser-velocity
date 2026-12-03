// The relay's checks and its issue, run with Node's own test runner:
// node --test tools/report-relay/worker.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import relay, { checked, render, fenced } from "./worker.mjs";

const report = {
  kind: "crash",
  version: "0.1.53",
  os: "Windows 11 (build 26100)",
  engine: "157.0.4341.60",
  crash: "PANIC unix_ms=1 thread=main at src/browser/window.rs:1234:5: index out of bounds (the browser stops here)",
  log: ["2026-12-03T08:00:00Z  WARN velocity_browser::proxy: check failed host=<host>:443"],
  comment: "Нажал «Проверить»\nи всё",
};

test("a report as the browser sends it becomes an issue like the one the user saw", () => {
  const issue = render(checked(report));
  assert.equal(issue.title, "Сбой Velocity 0.1.53: index out of bounds");
  assert.match(issue.body, /\| Версия \| 0\.1\.53 \|/);
  assert.match(issue.body, /```text\nPANIC unix_ms=1 thread=main at src\/browser\/window\.rs:1234:5/);
  assert.match(issue.body, /\*\*Что делал пользователь\*\*\n\n```text\nНажал «Проверить»\nи всё\n```/);
  assert.match(issue.body, /check failed host=<host>:443/);
});

test("anything else is turned away, with the reason", () => {
  const bad = [
    [null, /object/],
    [[], /object/],
    [{ ...report, kind: "spam" }, /kind/],
    [{ ...report, version: "1.2" }, /version/],
    [{ ...report, version: "1.2.3; rm" }, /version/],
    [{ ...report, os: 42 }, /os is not text/],
    [{ ...report, engine: "x".repeat(201) }, /engine is too long/],
    [{ ...report, os: "Windows\nInjected: yes" }, /control/],
    [{ ...report, log: "one line" }, /log is a list/],
    [{ ...report, log: Array(61).fill("line") }, /log is a list/],
    [{ ...report, log: ["a\u0000b"] }, /log line 1 has control/],
    [{ ...report, comment: "x".repeat(2001) }, /comment is too long/],
  ];
  for (const [value, reason] of bad) assert.throws(() => checked(value), reason, JSON.stringify(value)?.slice(0, 60));
});

test("what a sender wrote cannot ping, link or break out of its block", () => {
  const issue = render(
    checked({
      ...report,
      crash: "PANIC x at a.rs:1:1: @owner see #1 ![img](https://tracker.example/p.png) (the browser stops here)",
      comment: "```\n</details> @everyone #2 [link](https://evil.example)\n````",
      os: "Windows | @team",
    })
  );
  assert.equal(issue.title, "Сбой Velocity 0.1.53: @​owner see #​1 ![img](https://tracker.example/p.png)");
  // The comment's own backticks are outrun by the fence around it.
  assert.match(issue.body, /`````text\n```\n<\/details> @everyone #2 \[link\]\(https:\/\/evil\.example\)\n````\n`````/);
  assert.match(issue.body, /\| Система \| Windows \/ @​team \|/);
  assert.equal(fenced("a ``` b"), "````text\na ``` b\n````\n");
});

test("the relay files a checked report with its token, and refuses the rest", async () => {
  const sent = [];
  const original = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    sent.push({ url, init });
    return new Response(JSON.stringify({ html_url: "https://github.com/Roskud/Browser-velocity/issues/9" }), { status: 201 });
  };
  try {
    const env = { GITHUB_TOKEN: "test-token", LABEL: "crash-report" };
    const post = (body, headers = {}) =>
      relay.fetch(
        new Request("https://relay.example/report", {
          method: "POST",
          headers: { "content-type": "application/json", "content-length": String(body.length), "cf-connecting-ip": "198.51.100.1", ...headers },
          body,
        }),
        env
      );
    const created = await post(JSON.stringify(report));
    assert.equal(created.status, 201);
    assert.deepEqual(await created.json(), { issue: "https://github.com/Roskud/Browser-velocity/issues/9" });
    assert.equal(sent.length, 1);
    assert.equal(sent[0].url, "https://api.github.com/repos/Roskud/Browser-velocity/issues");
    assert.equal(sent[0].init.headers.authorization, "Bearer test-token");
    const filed = JSON.parse(sent[0].init.body);
    assert.equal(filed.title, "Сбой Velocity 0.1.53: index out of bounds");
    assert.deepEqual(filed.labels, ["crash-report"]);

    assert.equal((await post(JSON.stringify({ ...report, kind: "spam" }))).status, 400);
    assert.equal((await post("not json")).status, 400);
    assert.equal((await post(JSON.stringify(report), { "content-type": "text/plain" })).status, 415);
    assert.equal((await relay.fetch(new Request("https://relay.example/report"), env)).status, 405);
    assert.equal((await relay.fetch(new Request("https://relay.example/other", { method: "POST" }), env)).status, 404);
    assert.equal(sent.length, 1, "nothing else reached GitHub");
  } finally {
    globalThis.fetch = original;
  }
});
