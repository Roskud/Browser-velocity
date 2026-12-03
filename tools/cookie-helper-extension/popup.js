"use strict";

const RU = (navigator.language || "").toLowerCase().startsWith("ru");

const TEXT = RU
  ? {
      subtitle:
        "Экспорт открытых cookie из Chrome/Edge (включая сессии, защищённые v20) в формат JSON для Velocity Browser.",
      scopeAll: "Все сайты профиля",
      scopeCurrent: "Только текущий сайт",
      copyBtn: "Скопировать JSON для Velocity",
      saveBtn: "Сохранить файл velocity-cookies.json",
      noTab: "Не удалось определить домен активной вкладки.",
      empty: "Подходящих cookie для переноса не найдено.",
      copied: (n, stats) =>
        `Скопировано cookie: ${n}.\n${stats}\nОткройте Velocity → Настройки → Перенос данных и нажмите «Вставить из буфера».`,
      saved: (n, stats) =>
        `Файл сохранён (cookie: ${n}).\n${stats}\nОткройте Velocity → Настройки → Перенос данных и выберите этот файл.`,
      stats: (total, expired, partitioned, localhost) =>
        `Найдено в браузере: ${total}. Отсеяно: истёкшие (${expired}), изолированные CHIPS (${partitioned}), localhost (${localhost}).`,
      copyFail: (msg) => `Не удалось скопировать в буфер обмена: ${msg}`,
      saveFail: (msg) => `Не удалось сохранить файл: ${msg}`,
    }
  : {
      subtitle:
        "Exports unlocked cookies from Chrome/Edge (including active v20 sessions) into Velocity Browser JSON format.",
      scopeAll: "All websites in this profile",
      scopeCurrent: "Current website only",
      copyBtn: "Copy JSON for Velocity",
      saveBtn: "Save velocity-cookies.json",
      noTab: "Could not determine the active tab's site.",
      empty: "No eligible cookies found to export.",
      copied: (n, stats) =>
        `Copied ${n} cookies to clipboard.\n${stats}\nOpen Velocity → Settings → Import data and click \"Paste from clipboard\".`,
      saved: (n, stats) =>
        `Saved ${n} cookies to JSON.\n${stats}\nOpen Velocity → Settings → Import data and choose the saved file.`,
      stats: (total, expired, partitioned, localhost) =>
        `Found in browser: ${total}. Filtered: expired (${expired}), partitioned CHIPS (${partitioned}), localhost (${localhost}).`,
      copyFail: (msg) => `Clipboard write failed: ${msg}`,
      saveFail: (msg) => `File save failed: ${msg}`,
    };

let activeHost = null;

function setStatus(text) {
  document.getElementById("status").textContent = text || "";
}

function selectedScope() {
  const checked = document.querySelector('input[name="scope"]:checked');
  return checked ? checked.value : "all";
}

function isLocalhost(domain) {
  const clean = (domain || "").replace(/^\.+/, "").toLowerCase();
  return clean === "localhost" || clean.endsWith(".localhost");
}

function normalizeCookie(cookie) {
  const session = !!cookie.session || !cookie.expirationDate;
  return {
    domain: cookie.domain,
    name: cookie.name,
    value: cookie.value,
    path: cookie.path || "/",
    secure: !!cookie.secure,
    httpOnly: !!cookie.httpOnly,
    hostOnly: !!cookie.hostOnly,
    sameSite: cookie.sameSite || "unspecified",
    session,
    expirationDate: session ? null : cookie.expirationDate,
  };
}

async function gatherCookies() {
  const scope = selectedScope();
  const details = {};
  if (scope === "current") {
    if (!activeHost) throw new Error(TEXT.noTab);
    details.domain = activeHost;
  }
  const raw = await chrome.cookies.getAll(details);
  const now = Date.now() / 1000;
  let expired = 0;
  let partitioned = 0;
  let localhost = 0;
  const exported = [];

  for (const cookie of raw) {
    if (cookie.partitionKey && cookie.partitionKey.topLevelSite) {
      partitioned += 1;
      continue;
    }
    if (isLocalhost(cookie.domain)) {
      localhost += 1;
      continue;
    }
    if (!cookie.session && typeof cookie.expirationDate === "number" && cookie.expirationDate <= now) {
      expired += 1;
      continue;
    }
    if (!cookie.domain || !cookie.name) continue;
    exported.push(normalizeCookie(cookie));
  }
  return {
    exported,
    stats: TEXT.stats(raw.length, expired, partitioned, localhost),
  };
}

async function init() {
  document.getElementById("subtitle").textContent = TEXT.subtitle;
  document.getElementById("scope-all").textContent = TEXT.scopeAll;
  document.getElementById("scope-current").textContent = TEXT.scopeCurrent;
  document.getElementById("copy-btn").textContent = TEXT.copyBtn;
  document.getElementById("save-btn").textContent = TEXT.saveBtn;

  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (tab && tab.url && /^https?:/i.test(tab.url)) {
      activeHost = new URL(tab.url).hostname;
      document.getElementById("scope-current").textContent = `${TEXT.scopeCurrent} (${activeHost})`;
    }
  } catch {
    // Ignore when active tab URL cannot be read.
  }
  if (!activeHost) {
    const currentInput = document.querySelector('input[name="scope"][value="current"]');
    if (currentInput) currentInput.disabled = true;
  }

  document.getElementById("copy-btn").addEventListener("click", async () => {
    try {
      const { exported, stats } = await gatherCookies();
      if (!exported.length) {
        setStatus(`${TEXT.empty}\n${stats}`);
        return;
      }
      await navigator.clipboard.writeText(JSON.stringify(exported));
      setStatus(TEXT.copied(exported.length, stats));
    } catch (err) {
      setStatus(TEXT.copyFail(err && err.message ? err.message : String(err)));
    }
  });

  document.getElementById("save-btn").addEventListener("click", async () => {
    try {
      const { exported, stats } = await gatherCookies();
      if (!exported.length) {
        setStatus(`${TEXT.empty}\n${stats}`);
        return;
      }
      const blob = new Blob([JSON.stringify(exported, null, 2)], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      try {
        await chrome.downloads.download({
          url,
          filename: "velocity-cookies.json",
          saveAs: true,
        });
        setStatus(TEXT.saved(exported.length, stats));
      } finally {
        setTimeout(() => URL.revokeObjectURL(url), 10_000);
      }
    } catch (err) {
      setStatus(TEXT.saveFail(err && err.message ? err.message : String(err)));
    }
  });
}

init();
