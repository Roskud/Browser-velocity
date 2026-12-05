// Which kind of contact or address field an element is (src/autofill/mod.rs):
// shared by the page script and the filling script. Never a password,
// payment card or hidden field, nor one marked autocomplete="off".
const KINDS = __KINDS__;
const GUESS = [
  [/e-?mail|почт/i, "email"],
  [/phone|mobile|^tel$|tel(ephone)?[-_ ]?(number)?$|телефон/i, "tel"],
  [/first[-_ ]?name|given[-_ ]?name|fname|^имя$/i, "given-name"],
  [/last[-_ ]?name|sur[-_ ]?name|family[-_ ]?name|lname|фамилия/i, "family-name"],
  [/full[-_ ]?name|^name$|your[-_ ]?name|^фио$/i, "name"],
  [/company|organi[sz]ation|организация/i, "organization"],
  [/zip|postal|post[-_ ]?code|индекс/i, "postal-code"],
  [/city|town|город/i, "address-level2"],
  [/state|province|region|область|регион/i, "address-level1"],
  [/country|страна/i, "country-name"],
  [/address[-_ ]?(line)?[-_ ]?2|apartment|suite|квартира/i, "address-line2"],
  [/street|address|адрес|улица/i, "address-line1"],
];
const NEVER = /pass|card|cc-|cvc|cvv|iban|ssn|passport|captcha|search|otp|coupon|promo/i;
const shown = (el) => !!el && !el.disabled && (el.offsetWidth > 0 || el.offsetHeight > 0 || el.getClientRects().length > 0);
const kindOf = (el) => {
  if (!el || (el.tagName !== "INPUT" && el.tagName !== "SELECT" && el.tagName !== "TEXTAREA")) return null;
  const type = (el.getAttribute("type") || "").toLowerCase();
  if (["password", "hidden", "checkbox", "radio", "file", "submit", "button", "image", "reset", "number", "date", "search"].indexOf(type) >= 0) return null;
  const auto = (el.getAttribute("autocomplete") || "").toLowerCase().trim();
  if (auto === "off" || auto.indexOf("cc-") >= 0 || auto.indexOf("password") >= 0) return null;
  const tokens = auto.split(/\s+/);
  const named = tokens[tokens.length - 1];
  if (KINDS.indexOf(named) >= 0) return named;
  if (type === "email") return "email";
  if (type === "tel") return "tel";
  const hint = [el.name, el.id, el.getAttribute("placeholder"), el.getAttribute("aria-label")].filter(Boolean).join(" ").slice(0, 200);
  if (!hint || NEVER.test(hint)) return null;
  for (const [pattern, kind] of GUESS) if (pattern.test(hint)) return kind;
  return null;
};
