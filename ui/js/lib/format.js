// Formatting helpers shared by the UI documents.

import { lang, t } from "./i18n.js";

const locale = { ru: "ru-RU", uk: "uk-UA", en: "en-US" }[lang];
const byteUnits = ["unit.b", "unit.kb", "unit.mb", "unit.gb", "unit.tb"];
// Reuse the locale's formatting rules across rows and progress updates.
// Create only the precisions this document actually uses.
const byteFormats = [];
let secondsFormat = null;
let percentFormat = null;
let integerFormat = null;

/** 1536 -> "1.5 KB" ("1,5 КБ"); the number and the unit never part. */
export function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes < 0) return "";
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < byteUnits.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const digits = unit === 0 || value >= 100 ? 0 : value >= 10 ? 1 : 2;
  const format = (byteFormats[digits] ??= new Intl.NumberFormat(locale, { maximumFractionDigits: digits }));
  return withUnit(format.format(value), byteUnits[unit]);
}

/** A number and its unit, which never part at a line break. */
function withUnit(value, unitKey) {
  return `${value}\u00a0${t(unitKey)}`;
}

/** Milliseconds as a compact latency: "42 ms", "1.3 s" ("42 мс", "1,3 с"). */
export function formatMs(ms) {
  if (!Number.isFinite(ms)) return "";
  if (ms < 1000) return withUnit(Math.round(ms), "unit.ms");
  return withUnit((secondsFormat ??= new Intl.NumberFormat(locale, { maximumFractionDigits: 1 })).format(ms / 1000), "unit.s");
}

/** Seconds as a duration: "45 s", "3 min", "2 h 5 min". */
export function formatDuration(seconds) {
  if (!Number.isFinite(seconds) || seconds < 0) return "";
  if (seconds < 60) return withUnit(Math.round(seconds), "unit.s");
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return withUnit(minutes, "unit.min");
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest ? `${withUnit(hours, "unit.h")} ${withUnit(rest, "unit.min")}` : withUnit(hours, "unit.h");
}

const timeFormat = new Intl.DateTimeFormat(locale, { hour: "2-digit", minute: "2-digit" });
const dateFormat = new Intl.DateTimeFormat(locale, { day: "numeric", month: "long", year: "numeric" });
const dayFormat = new Intl.DateTimeFormat(locale, { weekday: "long", day: "numeric", month: "long" });
const dateTimeFormat = new Intl.DateTimeFormat(locale, {
  day: "numeric",
  month: "short",
  hour: "2-digit",
  minute: "2-digit",
});

export function formatTime(ms) {
  if (!Number.isFinite(ms)) return "";
  return timeFormat.format(new Date(ms));
}

export function formatDate(ms) {
  if (!Number.isFinite(ms)) return "";
  return dateFormat.format(new Date(ms));
}

export function formatDateTime(ms) {
  if (!Number.isFinite(ms)) return "";
  return dateTimeFormat.format(new Date(ms));
}

function startOfDay(date) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/** "Today", "Yesterday" or a date ("Thursday, November 26"), for grouping lists by day. */
export function dayLabel(ms) {
  if (!Number.isFinite(ms)) return "";
  const date = new Date(ms);
  const today = startOfDay(new Date());
  const day = startOfDay(date);
  const diff = Math.round((today - day) / 86400000);
  if (diff === 0) return t("time.today");
  if (diff === 1) return t("time.yesterday");
  const text = diff < 7 ? dayFormat.format(date) : dateFormat.format(date);
  // Russian weekdays come in lower case; a heading starts with a capital.
  return text.charAt(0).toLocaleUpperCase(locale) + text.slice(1);
}

/** Identifier of the local day a timestamp falls on (for grouping). */
export function dayKey(ms) {
  if (!Number.isFinite(ms)) return 0;
  return startOfDay(new Date(ms));
}

/** "just now", "5 min ago", "3 h ago", or a date. */
export function relativeTime(ms) {
  if (!Number.isFinite(ms)) return "";
  const seconds = Math.max(0, (Date.now() - ms) / 1000);
  if (seconds < 45) return t("time.just_now");
  // Compared against the already-rounded minute, not the raw seconds: 59
  // minutes 45 seconds would otherwise round to the "60" this branch was
  // meant to hand off at, and read "60 min ago" instead of "1 h ago".
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return t("time.minutes_ago", { n: Math.max(1, minutes) });
  if (seconds < 86400) return t("time.hours_ago", { n: Math.round(seconds / 3600) });
  return formatDateTime(ms);
}

/** Percentage 0..100 with at most one decimal. */
export function formatPercent(value) {
  if (!Number.isFinite(value)) return "";
  return `${(percentFormat ??= new Intl.NumberFormat(locale, { maximumFractionDigits: 1 })).format(value)}%`;
}

export function formatNumber(value) {
  const number = Number(value);
  if (!Number.isFinite(number)) return "";
  return (integerFormat ??= new Intl.NumberFormat(locale)).format(number);
}
