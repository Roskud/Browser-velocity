// Velocity Browser - the relay for error reports.
//
// The browser sends a report here (POST /report, JSON) after the user has
// seen it and pressed Send; the relay checks it and files it as an issue of
// the project's repository with a token that only the relay holds - there
// is no secret in the browser. Runs on Cloudflare Workers (see
// docs/CRASH_REPORTS.md for how to set it up).
//
// Anyone can send to it, so it believes nothing: every field is checked
// against what the browser sends, and the issue is written here from the
// fields - the text a sender chose only ever lands inside code blocks, where
// it cannot ping anybody, link anywhere or show an image. Reports from one
// address are limited to a few an hour.

export const REPO = "Roskud/Browser-velocity";
const MAX_BODY = 96 * 1024;
const PER_HOUR = 5;
const LOG_LINES = 60;
const LINE_CHARS = 500;
const COMMENT_CHARS = 2000;
const CRASH_CHARS = 2000;
const FACT_CHARS = 200;

/** A report as the browser sends it, or an Error that says what is wrong. */
export function checked(report) {
  if (!report || typeof report !== "object" || Array.isArray(report)) throw new Error("a report is an object");
  const text = (value, limit, name, { lines = false, optional = false } = {}) => {
    if (optional && (value === null || value === undefined)) return null;
    if (typeof value !== "string") throw new Error(`${name} is not text`);
    if ([...value].length > limit) throw new Error(`${name} is too long`);
    // Control characters other than line breaks (and tabs) have no business
    // in a report; line breaks only where the browser sends them.
    const control = lines ? /[\u0000-\u0008\u000b-\u001f\u007f]/ : /[\u0000-\u001f\u007f]/;
    if (control.test(value)) throw new Error(`${name} has control characters`);
    return value;
  };
  if (report.kind !== "crash" && report.kind !== "manual") throw new Error("kind is crash or manual");
  if (typeof report.version !== "string" || !/^\d{1,3}\.\d{1,3}\.\d{1,4}$/.test(report.version)) throw new Error("version is x.y.z");
  if (!Array.isArray(report.log) || report.log.length > LOG_LINES) throw new Error(`log is a list of at most ${LOG_LINES} lines`);
  return {
    kind: report.kind,
    version: report.version,
    os: text(report.os, FACT_CHARS, "os"),
    engine: text(report.engine, FACT_CHARS, "engine"),
    crash: text(report.crash, CRASH_CHARS, "crash", { optional: true }),
    log: report.log.map((line, index) => text(line, LINE_CHARS, `log line ${index + 1}`)),
    comment: text(report.comment || "", COMMENT_CHARS, "comment", { lines: true }),
  };
}

/** Text that notifies nobody and links nowhere when GitHub shows it. */
export function defuse(text) {
  return text.replaceAll("@", "@​").replaceAll("#", "#​");
}

/** A block GitHub shows as it is: fenced with more backticks than inside. */
export function fenced(text) {
  const longest = Math.max(0, ...(text.match(/`+/g) || []).map((run) => run.length));
  const fence = "`".repeat(Math.max(3, longest + 1));
  return `${fence}text\n${text}\n${fence}\n`;
}

function cell(value) {
  return defuse((value || "—").replace(/[\r\n]+/g, " ").replaceAll("|", "/"));
}

/** The issue for a checked report - the same as the browser shows. */
export function render(report) {
  let title;
  if (report.crash) {
    const message = report.crash
      // Everything up to the first ": " (after the source location), as the
      // browser does.
      .replace(/^.*?: /, "")
      .replace(/ \(the browser stops here\)$/, "")
      .trim();
    title = `Сбой Velocity ${report.version}: ${defuse([...message].slice(0, 90).join(""))}`;
  } else if (report.kind === "crash") {
    title = `Сбой Velocity ${report.version}: браузер завершился неожиданно`;
  } else {
    title = `Отчёт Velocity ${report.version}`;
  }
  let body = "Отчёт об ошибке из Velocity Browser.\n\n| | |\n| --- | --- |\n";
  body += `| Версия | ${cell(report.version)} |\n`;
  body += `| Система | ${cell(report.os)} |\n`;
  body += `| Движок | ${cell(report.engine)} |\n`;
  body += `| Что случилось | ${report.kind === "crash" ? "браузер в прошлый раз завершился неожиданно" : "отчёт отправлен из настроек"} |\n`;
  if (report.crash) body += `\n**Сбой**\n\n${fenced(report.crash)}`;
  if (report.comment.trim()) body += `\n**Что делал пользователь**\n\n${fenced(report.comment.trim())}`;
  body += "\n**Журнал: предупреждения и ошибки**\n\n";
  body += report.log.length ? fenced(report.log.join("\n")) : "Ничего.\n";
  return { title, body };
}

const answer = (status, value) =>
  new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json; charset=utf-8" } });

/**
 * At most PER_HOUR reports an hour from one address. With a Workers rate
 * limit bound as RATE_LIMIT it is used; otherwise a count is kept in the
 * cache of the data centre that serves the address (close enough to stop a
 * flood).
 */
async function allowed(env, address) {
  if (env.RATE_LIMIT && typeof env.RATE_LIMIT.limit === "function") {
    const { success } = await env.RATE_LIMIT.limit({ key: address });
    return success;
  }
  if (typeof caches === "undefined") return true;
  const hour = Math.floor(Date.now() / 3_600_000);
  const key = new Request(`https://relay.invalid/count/${encodeURIComponent(address)}/${hour}`);
  const cached = await caches.default.match(key);
  const count = cached ? Number(await cached.text()) || 0 : 0;
  if (count >= PER_HOUR) return false;
  await caches.default.put(key, new Response(String(count + 1), { headers: { "cache-control": "max-age=3600" } }));
  return true;
}

const encoder = new TextEncoder();

async function readBodyLimited(request, limit) {
  const header = request.headers.get("content-length");
  if (header !== null) {
    const length = Number(header);
    if (!Number.isFinite(length) || length < 0 || length > limit) return null;
    if (length === 0) return "";
  }
  if (!request.body) return "";
  const reader = request.body.getReader();
  const chunks = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > limit) {
        await reader.cancel().catch(() => {});
        return null;
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return new TextDecoder("utf-8", { fatal: true }).decode(merged);
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.pathname !== "/report") return answer(404, { error: "not found" });
    if (request.method !== "POST") return answer(405, { error: "POST only" });
    if (!(request.headers.get("content-type") || "").toLowerCase().startsWith("application/json")) {
      return answer(415, { error: "JSON only" });
    }
    const address = request.headers.get("cf-connecting-ip") || "unknown";
    if (!(await allowed(env, address))) return answer(429, { error: "too many reports, try later" });
    let report;
    try {
      const raw = await readBodyLimited(request, MAX_BODY);
      if (raw === null) return answer(413, { error: "too large" });
      if (!raw || encoder.encode(raw).byteLength > MAX_BODY) return answer(413, { error: "too large" });
      report = checked(JSON.parse(raw));
    } catch (error) {
      return answer(400, { error: String((error && error.message) || error) });
    }
    if (!env.GITHUB_TOKEN) return answer(503, { error: "the relay has no token" });
    const issue = render(report);
    const created = await fetch(`https://api.github.com/repos/${env.REPO || REPO}/issues`, {
      method: "POST",
      headers: {
        authorization: `Bearer ${env.GITHUB_TOKEN}`,
        accept: "application/vnd.github+json",
        "content-type": "application/json",
        "user-agent": "velocity-report-relay",
        "x-github-api-version": "2022-11-28",
      },
      body: JSON.stringify({ title: issue.title, body: issue.body, labels: env.LABEL ? [env.LABEL] : [] }),
    });
    if (!created.ok) return answer(502, { error: `GitHub answered ${created.status}` });
    const { html_url: issueUrl } = await created.json();
    return answer(201, { issue: issueUrl });
  },
};
