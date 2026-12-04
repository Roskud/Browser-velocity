// A download's state in words, as the downloads page puts it: shared by
// the downloads popup.

import { t, has } from "./i18n.js";
import { formatBytes, relativeTime } from "./format.js";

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

/**
 * The line under a download's name: "18 MB of 50 MB", "Paused · 512 KB",
 * "Interrupted: network error · 512 KB of 2 MB" (the engine stopped it and
 * it can be resumed), "Failed: network error"… A running download that has
 * received nothing yet is "Starting…".
 */
/** How long every byte has to be there, the download not ended, for it to
 * be shown as waiting for the user's decision: a download that just ends
 * passes through that state for an instant, and must not flash it. */
const AWAITING_AFTER_MS = 1500;
/** When each download was first seen with every byte there and not ended. */
const fullSince = new Map();

function hasAllBytes(item) {
  return item.state === "in_progress" && item.total_bytes > 0 && item.received_bytes >= item.total_bytes;
}

/**
 * Every byte is there and the download has not ended, for a while now: the
 * engine holds it for the user's decision (a program, by SmartScreen or by
 * its type), which is made in its own downloads window.
 */
export function awaitingDecision(item, now = Date.now()) {
  if (!hasAllBytes(item)) {
    fullSince.delete(item.id);
    return false;
  }
  if (!fullSince.has(item.id)) fullSince.set(item.id, now);
  return now - fullSince.get(item.id) >= AWAITING_AFTER_MS;
}

/** In how many ms one of `items` comes to be shown as waiting for a
 * decision (to draw it again then), or null if none will. */
export function awaitingIn(items, now = Date.now()) {
  let soonest = null;
  for (const item of items) {
    if (!hasAllBytes(item) || awaitingDecision(item, now)) continue;
    const left = Math.max(0, fullSince.get(item.id) + AWAITING_AFTER_MS - now);
    soonest = soonest === null ? left : Math.min(soonest, left);
  }
  return soonest;
}

export function stateLine(item) {
  const size = item.total_bytes > 0 ? formatBytes(item.total_bytes) : "";
  const done = formatBytes(Math.max(0, item.received_bytes || 0));
  switch (item.state) {
    case "in_progress":
      if (!(item.received_bytes > 0)) return t("downloads.starting");
      if (awaitingDecision(item)) return t("dl.state.awaiting", { total: size });
      return size ? t("dl.state.progress", { done, total: size }) : t("dl.state.progress_unknown", { done });
    case "paused": {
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
    case "completed":
      return [size, relativeTime(item.ended_at || item.started_at)].filter(Boolean).join(" · ");
    case "cancelled":
      return t("dl.state.cancelled");
    default: {
      const reason = failureReason(item.error);
      return reason ? t("dl.state.failed_reason", { reason }) : t("dl.state.failed");
    }
  }
}
