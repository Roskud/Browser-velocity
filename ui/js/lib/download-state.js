// A download's state in words, as the downloads page puts it: shared by
// the downloads popup.

import { t, has } from "./i18n.js";
import { formatBytes, relativeTime } from "./format.js";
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
  if (Number.isFinite(progress.total_bytes) && progress.total_bytes > 0) item.total_bytes = progress.total_bytes;
  return true;
}

export function stateLine(item) {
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
  return size ? t("dl.state.progress", { done, total: size }) : t("dl.state.progress_unknown", { done });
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
export function fileBadge(path) {
  const text = badgeText(path);
  return h("span.file-badge", { dataset: { kind: fileKind(path) }, attrs: { "aria-hidden": "true" } }, text ? h("span", { text }) : icon("file"));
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
