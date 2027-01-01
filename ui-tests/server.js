// Static server for the UI tests.
//
// Serves `ui/` the way the browser's custom-protocol handler does: same MIME
// types, and every HTML document carries the Content-Security-Policy from
// `ui/csp.txt` (the very text the Rust side embeds). A UI change that would
// violate the policy in the real browser therefore fails here too.

const http = require("http");
const fs = require("fs");
const path = require("path");

const root = path.resolve(__dirname, "..", "ui");
const cspTemplate = fs.readFileSync(path.join(root, "csp.txt"), "utf8").trim();

const types = {
  ".html": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".webp": "image/webp",
  ".woff2": "font/woff2",
};

// What the browser's protocol handler serves (src/ui/protocol.rs): the
// shared directories, and the documents. Anything else is "not found" there,
// and so here - a file the real browser would not serve must not seem to
// load in the tests.
const SHARED_DIRS = ["css/", "js/", "i18n/", "icons/", "img/"];
const DOCUMENTS = ["chrome.html", "overlay.html"];
function served(relative) {
  return (
    SHARED_DIRS.some((dir) => relative.startsWith(dir)) ||
    DOCUMENTS.includes(relative) ||
    (relative.startsWith("pages/") && relative.endsWith(".html"))
  );
}

function start(port) {
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, "http://localhost");
    const relative = decodeURIComponent(url.pathname).replace(/^\/+/, "");
    const file = path.join(root, relative);
    if (!served(relative) || !file.startsWith(root + path.sep) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) {
      response.writeHead(404, { "Content-Type": "text/plain" });
      response.end("not found");
      return;
    }
    const headers = {
      "Content-Type": types[path.extname(file)] || "application/octet-stream",
      "X-Content-Type-Options": "nosniff",
      "Cache-Control": "no-store",
    };
    if (file.endsWith(".html")) {
      const connect = relative === "pages/privacy.html" ? "https:" : "'none'";
      headers["Content-Security-Policy"] = cspTemplate.replace("{connect}", connect);
      headers["X-Frame-Options"] = "DENY";
    }
    response.writeHead(200, headers);
    fs.createReadStream(file).pipe(response);
  });
  return new Promise((resolve) => server.listen(port, "127.0.0.1", () => resolve(server)));
}

module.exports = { start };

if (require.main === module) {
  const port = Number(process.env.PORT || 4173);
  start(port).then(() => console.log(`serving ui/ on http://127.0.0.1:${port}`));
}
