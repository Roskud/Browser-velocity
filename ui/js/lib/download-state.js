// A download's state in words, as the downloads page puts it: shared by
// the downloads popup.

import { t, has } from "./i18n.js";
import { formatBytes, formatDuration, relativeTime } from "./format.js";
import { h, icon } from "./dom.js";

// Why the engine stopped a download (COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON,
// sent as "interrupt_reason_<n>"), in a few plain words.
const INTERRUPT_REASONS = {
  1: "file",
  2: "access_denied",
  3: "disk_full",
  4: "name_too_long",
  5: "too_large",
  6: "virus",
  7: "file",
  8: "policy",
  9: "security_check",
  10: "file",
  11: "file",
  12: "network",
  13: "timeout",
  14: "network",
  15: "server",
  16: "network",
  17: "server",
  18: "server_file",
  19: "server_file",
  20: "no_permission",
  21: "certificate",
  22: "no_permission",
  23: "server",
  24: "server",
  25: "server_file",
  27: "browser_closed",
  29: "crashed",
};

/** Why a download failed, in words; "" when the reason is not known. */
export function failureReason(error) {
  if (!error) return "";
  const number = /^interrupt_reason_(\d+)$/.exec(error);
  const reason = number ? INTERRUPT_REASONS[number[1]] : error;
  return reason && has(`dl.error.${reason}`) ? t(`dl.error.${reason}`) : "";
}

// Use the same whole percentage in both download views. A partial final
// percent is still in progress, even when only one byte remains.
export function transferPercent(item) {
  if (!(item.total_bytes > 0)) return 0;
  if (item.received_bytes >= item.total_bytes) return 100;
  const received = Math.max(0, item.received_bytes || 0);
  return Math.min(99, Math.floor(100 * received / item.total_bytes));
}

// CEF may report all bytes before it confirms the final file is ready.
export function finalizing(item) {
  return item.state === "in_progress" && item.total_bytes > 0 && item.received_bytes >= item.total_bytes;
}

// Keep unaffected controls attached during another transfer's state change.
// Replacing every child would lose keyboard focus and pointer presses.
export function reconcileDownloads(list, nodes) {
  const wanted = nodes.flat();
  const keep = new Set(wanted);
  for (const child of Array.from(list.children)) if (!keep.has(child)) child.remove();
  let at = list.firstChild;
  for (const node of wanted) {
    if (node === at) at = at.nextSibling;
    else list.insertBefore(node, at);
  }
}

// A progress event never changes a terminal or paused transfer back into
// a running one. State changes always arrive as a fresh list.
export function patchBytes(item, progress) {
  if (item?.state !== "in_progress" || !progress || !Number.isFinite(progress.received_bytes)) return false;
  item.received_bytes = Math.max(0, progress.received_bytes);
  item.bytes_per_second = Number.isFinite(progress.bytes_per_second) && progress.bytes_per_second > 0 ? progress.bytes_per_second : 0;
  item.seconds_left = Number.isFinite(progress.seconds_left) && progress.seconds_left > 0 ? progress.seconds_left : 0;
  if (Number.isFinite(progress.total_bytes) && progress.total_bytes > 0) item.total_bytes = progress.total_bytes;
  return true;
}

// One timer per visible list. A stalled stream may stop producing events,
// so remove its last estimate even if another transfer is still moving.
export function rateExpiry(expire) {
  const deadlines = new Map();
  let timer = 0;
  function tick() {
    timer = 0;
    const now = performance.now();
    let next = Infinity;
    for (const [id, at] of deadlines) {
      if (at <= now) {
        deadlines.delete(id);
        expire(id);
      } else next = Math.min(next, at);
    }
    if (Number.isFinite(next)) timer = setTimeout(tick, Math.max(1, next - now));
  }
  return {
    track(item) {
      if (item.bytes_per_second > 0) {
        deadlines.set(item.id, performance.now() + 6000);
        if (!timer) timer = setTimeout(tick, 6000);
      } else deadlines.delete(item.id);
    },
    clear() {
      deadlines.clear();
      clearTimeout(timer);
      timer = 0;
    },
  };
}

// Full byte counts by default, true for the compact percentage line,
// "popup" when a separate label already displays progress.
export function stateLine(item, compact = false) {
  if (item.state === "cancelled") return t("dl.state.cancelled");
  if (item.state === "completed") {
    const size = item.total_bytes > 0 ? formatBytes(item.total_bytes) : "";
    return [size, relativeTime(item.ended_at || item.started_at)].filter(Boolean).join(" · ");
  }
  if (item.state !== "in_progress" && item.state !== "paused") {
    const reason = failureReason(item.error);
    return reason ? t("dl.state.failed_reason", { reason }) : t("dl.state.failed");
  }
  if (item.state === "in_progress" && !(item.received_bytes > 0)) return t("downloads.starting");
  const size = item.total_bytes > 0 ? formatBytes(item.total_bytes) : "";
  if (finalizing(item)) return t("dl.state.finalizing", { total: size });
  const done = formatBytes(Math.max(0, item.received_bytes || 0));
  if (item.state === "paused") {
    if (item.error) {
      // Stopped by the engine - a network or server failure it can go on
      // from - not paused by the user: said so, with the reason.
      const reason = failureReason(item.error);
      const head = reason ? t("dl.state.interrupted_reason", { reason }) : t("dl.state.interrupted");
      const progress = size ? t("dl.state.progress", { done, total: size }) : t("dl.state.progress_unknown", { done });
      return `${head} · ${progress}`;
    }
    return size ? t("dl.state.paused", { done, total: size }) : t("dl.state.paused_unknown", { done });
  }
  const parts = [size ? t("dl.state.progress", { done, total: size }) : t("dl.state.progress_unknown", { done })];
  if (Number.isFinite(item.bytes_per_second) && item.bytes_per_second > 0) {
    parts.push(t("dl.rate", { speed: formatBytes(item.bytes_per_second) }));
    if (size && Number.isFinite(item.seconds_left) && item.seconds_left > 0) {
      parts.push(t("dl.time_left", { time: formatDuration(item.seconds_left) }));
    }
  }
  // The popup already shows the percentage by the filename. Keep rate
  // and ETA on the second line, with full byte counts in the tooltip.
  if (compact && parts.length > 1) {
    if (size && compact !== "popup") parts[0] = transferPercent(item) + "%";
    else parts.shift();
  }
  return parts.join(" · ");
}

/** File kinds by the extension of the name, for the colour of a file's
 * badge in the lists of downloads. */
const KINDS = {
  program: ["exe", "msi", "msix", "appx", "bat", "cmd", "ps1", "com", "scr", "dmg", "pkg", "deb", "rpm", "apk", "appimage", "jar"],
  archive: ["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "cab"],
  image: ["png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "svg", "ico", "heic", "tif", "tiff"],
  video: ["mp4", "mkv", "webm", "avi", "mov", "wmv", "m4v", "flv"],
  audio: ["mp3", "flac", "wav", "ogg", "m4a", "aac", "opus", "wma"],
  document: ["pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp", "epub", "fb2", "djvu"],
};

/** The extension of a file's name, in lower case ("" without one). */
export function extensionOf(path) {
  const name = String(path || "").split(/[\\/]/).pop();
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
}

const EXT_TO_KIND = new Map();
for (const [kind, list] of Object.entries(KINDS)) {
  for (const ext of list) EXT_TO_KIND.set(ext, kind);
}

/** The kind of a file by its name: program, archive, image, video, audio,
 * document or other. */
export function fileKind(path) {
  return EXT_TO_KIND.get(extensionOf(path)) || "other";
}

/** The few letters a file's badge shows: its extension, at most four. */
export function badgeText(path) {
  const extension = extensionOf(path);
  return extension && extension.length <= 4 ? extension.toUpperCase() : "";
}

/** A file's badge: a tile coloured by its kind, with its extension (or a
 * file's glyph when it has none to show). */
export function fileBadge(path, badge) {
  const [kind, text] = badge || [fileKind(path), badgeText(path)];
  return h("span.file-badge", { dataset: { kind }, attrs: { "aria-hidden": "true" } }, text ? h("span", { text }) : icon("file"));
}

// Retrying creates a new download. A second click must not start another
// copy while the first request is pending, even if the row is redrawn.
const retries = new Set();
export function retryHandler(id, run) {
  return async event => {
    if (event.detail > 1 || retries.has(id)) return;
    const button = event.currentTarget;
    retries.add(id);
    button.disabled = true;
    try {
      await run();
    } finally {
      retries.delete(id);
      button.disabled = false;
    }
  };
}
