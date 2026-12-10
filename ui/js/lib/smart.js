// Smart Selection: what the bar of a selection can make of its text.
//
//  - evaluate(text): the value of an arithmetic expression ("125 * 4 + 10",
//    "2^10", "15% of 80", "sqrt(2)") - read by a parser of its own, never by
//    eval or Function: a selection is text from a web page;
//  - convert(text): a quantity with a unit ("5 km", "100 °F", "2,5 кг",
//    "1.5 GB", "90 min") in the units it is most often wanted in.
//
// Pure functions, without a page around: the interface tests check them.

// ------------------------------------------------------------- numbers --

/** A number as typed: "1 234,5", "1,234.5", "1.5", "2,5" (a decimal comma). */
export function parseNumber(text) {
  let value = String(text).trim().replace(/[\u00a0\u202f\s']/g, "");
  if (!/^[+-]?(\d[\d.,]*|[.,]\d+)$/.test(value)) return null;
  const dots = (value.match(/\./g) || []).length;
  const commas = (value.match(/,/g) || []).length;
  if (dots && commas) {
    // The last of the two is the decimal point: "1,234.5", "1.234,5".
    if (value.lastIndexOf(".") > value.lastIndexOf(",")) value = value.replace(/,/g, "");
    else value = value.replace(/\./g, "").replace(",", ".");
  } else if (commas) {
    // "2,5" is two and a half; "1,234" and "1,234,567" are thousands.
    value = commas === 1 && !/,\d{3}$/.test(value) ? value.replace(",", ".") : value.replace(/,/g, "");
  } else if (dots > 1) {
    value = value.replace(/\./g, "");
  }
  const number = Number(value);
  return Number.isFinite(number) ? number : null;
}

/** A value as the bar shows it: at most 10 significant digits, no "1e-7" for small sums. */
export function formatNumber(value, locale) {
  if (!Number.isFinite(value)) return "";
  // "-0" (of "-0 * 5") is shown as nought.
  if (Object.is(value, -0)) value = 0;
  const abs = Math.abs(value);
  if (abs !== 0 && (abs >= 1e15 || abs < 1e-6)) return value.toPrecision(6).replace(/\.?0+e/, "e");
  const rounded = Number(value.toPrecision(10));
  try {
    return new Intl.NumberFormat(locale || "en", { maximumFractionDigits: 10, useGrouping: abs >= 10000 }).format(rounded);
  } catch {
    return String(rounded);
  }
}

// ---------------------------------------------------------- expressions --

const FUNCTIONS = {
  sqrt: Math.sqrt,
  cbrt: Math.cbrt,
  abs: Math.abs,
  round: Math.round,
  floor: Math.floor,
  ceil: Math.ceil,
  sin: Math.sin,
  cos: Math.cos,
  tan: Math.tan,
  asin: Math.asin,
  acos: Math.acos,
  atan: Math.atan,
  ln: Math.log,
  log: Math.log10,
  lg: Math.log10,
  log2: Math.log2,
  exp: Math.exp,
};
const CONSTANTS = { pi: Math.PI, "π": Math.PI, e: Math.E };
const MAX_EXPRESSION = 200;
const MAX_DEPTH = 32;

/** The tokens of an expression, or null for a character it has no use for. */
function tokenize(text) {
  const tokens = [];
  let at = 0;
  while (at < text.length) {
    const rest = text.slice(at);
    const space = /^[\s\u00a0\u202f]+/.exec(rest);
    if (space) {
      at += space[0].length;
      continue;
    }
    // A number: digits with a decimal point or comma (a comma between two
    // numbers with a space after it is a separator, never in an expression).
    const number = /^(\d+(?:[.,]\d+)?|[.,]\d+)(?:e[+-]?\d+)?/i.exec(rest);
    if (number) {
      const value = Number(number[0].replace(",", "."));
      if (!Number.isFinite(value)) return null;
      tokens.push({ type: "num", value });
      at += number[0].length;
      continue;
    }
    const word = /^[a-zа-яё_π][a-zа-яё_0-9]*/i.exec(rest);
    if (word) {
      const name = word[0].toLowerCase();
      if (name === "of" || name === "от") tokens.push({ type: "op", value: "*" });
      else if (name in FUNCTIONS) tokens.push({ type: "fn", value: name });
      else if (name in CONSTANTS) tokens.push({ type: "num", value: CONSTANTS[name], constant: true });
      else return null;
      at += word[0].length;
      continue;
    }
    const symbol = { "×": "*", "·": "*", "∙": "*", "÷": "/", "−": "-", "–": "-" };
    if (rest.startsWith("**")) {
      tokens.push({ type: "op", value: "^" });
      at += 2;
      continue;
    }
    const char = rest[0];
    if ("+-*/^%()".includes(char)) tokens.push({ type: char === "(" || char === ")" ? char : "op", value: char });
    else if (symbol[char]) tokens.push({ type: "op", value: symbol[char] });
    else return null;
    at += 1;
  }
  return tokens;
}

/**
 * Text written with digits and minus signs that is not a sum: a date
 * ("2024-01-15", "15/01/2024"), a telephone number ("+7 (999) 123-45-67",
 * "123-45-67"), a range of pages or years ("1990-2000", "10-20").
 */
function notMath(source) {
  if (/^\d{1,4}([-/.])\d{1,2}\1\d{1,4}$/.test(source)) return true;
  if (/^\+?[\d\s()\-–]+$/.test(source) && (/^\+/.test(source) || /\(\d{3,}\)/.test(source) || /\d[-–]\d+[-–]\d/.test(source))) return true;
  if (/^\d+(\s*[-–]\s*\d+)+$/.test(source)) return true;
  return false;
}

/**
 * The value of an arithmetic expression, or null when the text is not one
 * (or is only a number: there is nothing to compute then). Grammar:
 *   sum     = product (("+" | "-") product)*
 *   product = power (("*" | "/") power | power)*     (2(3) and 2pi multiply)
 *   power   = unary ("^" power)?
 *   unary   = ("-" | "+") unary | postfix
 *   postfix = atom "%"*
 *   atom    = number | constant | fn atom | "(" sum ")"
 * "a + b%" and "a - b%" add or take b percent of a, as calculators do.
 */
export function evaluate(text) {
  const source = String(text ?? "").trim().replace(/=\s*$/, "");
  if (!source || source.length > MAX_EXPRESSION || notMath(source)) return null;
  const tokens = tokenize(source);
  if (!tokens || !tokens.length) return null;
  const operators = tokens.filter((token) => token.type === "op" || token.type === "fn").length;
  const numbers = tokens.filter((token) => token.type === "num").length;
  // Something to compute: an operator, a function or a constant ("2π"),
  // and a number.
  if ((!operators && !tokens.some((token) => token.constant)) || !numbers) return null;
  let at = 0;
  let depth = 0;
  const peek = () => tokens[at];
  const fail = () => {
    throw new Error("not an expression");
  };
  const deeper = (fn) => {
    if (++depth > MAX_DEPTH) fail();
    try {
      return fn();
    } finally {
      depth -= 1;
    }
  };
  const atom = () =>
    deeper(() => {
      const token = tokens[at++];
      if (!token) fail();
      if (token.type === "num") return token.value;
      if (token.type === "fn") {
        const arg = peek() && peek().type === "(" ? atom() : unary();
        return FUNCTIONS[token.value](arg);
      }
      if (token.type === "(") {
        const value = sum();
        if (!peek() || peek().type !== ")") fail();
        at += 1;
        return value;
      }
      fail();
    });
  // Whether the last operand read ended in "%" (see `sum`).
  let lastPercent = false;
  const postfix = () => {
    let value = atom();
    while (peek() && peek().type === "op" && peek().value === "%") {
      at += 1;
      value /= 100;
      lastPercent = true;
    }
    return value;
  };
  const unary = () =>
    deeper(() => {
      const token = peek();
      if (token && token.type === "op" && (token.value === "-" || token.value === "+")) {
        at += 1;
        const value = unary();
        return token.value === "-" ? -value : value;
      }
      return power();
    });
  const power = () => {
    const base = postfix();
    if (peek() && peek().type === "op" && peek().value === "^") {
      at += 1;
      return deeper(() => Math.pow(base, unary()));
    }
    return base;
  };
  // "2(3)", "2pi", "2 sqrt(9)", "(1+2)(3+4)" multiply; "(999) 123" (a
  // telephone number) and two numbers side by side do not.
  const implicitProduct = (before, token) =>
    !!before &&
    !!token &&
    ((before.type === "num" && !before.constant && (token.type === "(" || token.type === "fn" || (token.type === "num" && token.constant))) ||
      (before.type === ")" && token.type === "("));
  const product = () => {
    let value = unary();
    for (;;) {
      const token = peek();
      if (token && token.type === "op" && (token.value === "*" || token.value === "/")) {
        at += 1;
        const right = unary();
        value = token.value === "*" ? value * right : value / right;
      } else if (implicitProduct(tokens[at - 1], token)) {
        value *= unary();
      } else {
        return value;
      }
    }
  };
  const sum = () =>
    deeper(() => {
      let value = product();
      for (;;) {
        const token = peek();
        if (!token || token.type !== "op" || (token.value !== "+" && token.value !== "-")) return value;
        at += 1;
        lastPercent = false;
        const right = product();
        // "200 + 15%": fifteen percent of two hundred, added.
        const amount = lastPercent ? value * right : right;
        lastPercent = false;
        value = token.value === "+" ? value + amount : value - amount;
      }
    });
  try {
    const value = sum();
    if (at !== tokens.length) return null;
    return Number.isFinite(value) ? value : null;
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------- units --

// Each unit: its kind, its factor to the kind's base unit (for temperature,
// a pair of functions), its names, and the units it is shown in.
const UNITS = [
  // length (base: metre)
  { id: "mm", kind: "length", factor: 0.001, names: ["mm", "мм", "millimeter", "millimeters", "millimetre", "millimetres", "миллиметр", "миллиметра", "миллиметров"], to: ["in"] },
  { id: "cm", kind: "length", factor: 0.01, names: ["cm", "см", "centimeter", "centimeters", "centimetre", "centimetres", "сантиметр", "сантиметра", "сантиметров"], to: ["in", "ft"] },
  { id: "m", kind: "length", factor: 1, names: ["m", "м", "meter", "meters", "metre", "metres", "метр", "метра", "метров"], to: ["ft", "yd"] },
  { id: "km", kind: "length", factor: 1000, names: ["km", "км", "kilometer", "kilometers", "kilometre", "kilometres", "километр", "километра", "километров"], to: ["mi"] },
  { id: "in", kind: "length", factor: 0.0254, names: ["in", "inch", "inches", "″", "\"", "дюйм", "дюйма", "дюймов"], to: ["cm"] },
  { id: "ft", kind: "length", factor: 0.3048, names: ["ft", "foot", "feet", "′", "'", "фут", "фута", "футов"], to: ["m", "cm"] },
  { id: "yd", kind: "length", factor: 0.9144, names: ["yd", "yard", "yards", "ярд", "ярда", "ярдов"], to: ["m"] },
  { id: "mi", kind: "length", factor: 1609.344, names: ["mi", "mile", "miles", "миля", "мили", "миль"], to: ["km"] },
  { id: "nmi", kind: "length", factor: 1852, names: ["nmi", "nautical mile", "nautical miles", "морская миля", "морских миль"], to: ["km"] },
  // mass (base: kilogram)
  { id: "mg", kind: "mass", factor: 1e-6, names: ["mg", "мг", "milligram", "milligrams", "миллиграмм", "миллиграмма", "миллиграммов"], to: ["g"] },
  { id: "g", kind: "mass", factor: 0.001, names: ["g", "г", "gram", "grams", "грамм", "грамма", "граммов"], to: ["oz"] },
  { id: "kg", kind: "mass", factor: 1, names: ["kg", "кг", "kilogram", "kilograms", "килограмм", "килограмма", "килограммов"], to: ["lb"] },
  { id: "t", kind: "mass", factor: 1000, names: ["t", "т", "tonne", "tonnes", "тонна", "тонны", "тонн"], to: ["lb"] },
  { id: "oz", kind: "mass", factor: 0.028349523125, names: ["oz", "ounce", "ounces", "унция", "унции", "унций"], to: ["g"] },
  { id: "lb", kind: "mass", factor: 0.45359237, names: ["lb", "lbs", "pound", "pounds", "фунт", "фунта", "фунтов"], to: ["kg"] },
  { id: "st", kind: "mass", factor: 6.35029318, names: ["st", "stone", "stones"], to: ["kg"] },
  // temperature (base: kelvin)
  { id: "C", kind: "temperature", toBase: (v) => v + 273.15, fromBase: (v) => v - 273.15, names: ["°c", "℃", "°с", "celsius", "градус цельсия", "градусов цельсия", "градуса цельсия", "градусов по цельсию", "градуса по цельсию"], to: ["F"] },
  { id: "F", kind: "temperature", toBase: (v) => ((v - 32) * 5) / 9 + 273.15, fromBase: (v) => ((v - 273.15) * 9) / 5 + 32, names: ["°f", "℉", "fahrenheit", "градусов по фаренгейту", "градуса по фаренгейту"], to: ["C"] },
  { id: "K", kind: "temperature", toBase: (v) => v, fromBase: (v) => v, names: ["kelvin", "kelvins", "кельвин", "кельвинов", "кельвина"], to: ["C"] },
  // digital data (base: byte; KB = 1024 bytes, as systems count files)
  { id: "B", kind: "data", factor: 1, names: ["b", "byte", "bytes", "байт", "байта", "байтов", "б"], to: ["KB"] },
  { id: "KB", kind: "data", factor: 1024, names: ["kb", "kib", "кб", "кбайт", "килобайт", "килобайта", "килобайтов"], to: ["B", "MB"] },
  { id: "MB", kind: "data", factor: 1024 ** 2, names: ["mb", "mib", "мб", "мбайт", "мегабайт", "мегабайта", "мегабайтов"], to: ["KB", "GB"] },
  { id: "GB", kind: "data", factor: 1024 ** 3, names: ["gb", "gib", "гб", "гбайт", "гигабайт", "гигабайта", "гигабайтов"], to: ["MB", "TB"] },
  { id: "TB", kind: "data", factor: 1024 ** 4, names: ["tb", "tib", "тб", "тбайт", "терабайт", "терабайта", "терабайтов"], to: ["GB"] },
  // time (base: second)
  { id: "ms", kind: "time", factor: 0.001, names: ["ms", "мс", "millisecond", "milliseconds", "миллисекунда", "миллисекунды", "миллисекунд"], to: ["s"] },
  { id: "s", kind: "time", factor: 1, names: ["s", "sec", "secs", "second", "seconds", "с", "сек", "секунда", "секунды", "секунд"], to: ["min", "ms"] },
  { id: "min", kind: "time", factor: 60, names: ["min", "mins", "minute", "minutes", "мин", "минута", "минуты", "минут"], to: ["h", "s"] },
  { id: "h", kind: "time", factor: 3600, names: ["h", "hr", "hrs", "hour", "hours", "ч", "час", "часа", "часов"], to: ["min", "d"] },
  { id: "d", kind: "time", factor: 86400, names: ["d", "day", "days", "дн", "день", "дня", "дней", "сутки", "суток"], to: ["h", "wk"] },
  { id: "wk", kind: "time", factor: 604800, names: ["wk", "week", "weeks", "нед", "неделя", "недели", "недель"], to: ["d"] },
  // speed (base: metre per second)
  { id: "km/h", kind: "speed", factor: 1 / 3.6, names: ["km/h", "kmh", "kph", "км/ч"], to: ["mph", "m/s"] },
  { id: "mph", kind: "speed", factor: 0.44704, names: ["mph", "mi/h", "миль/ч"], to: ["km/h"] },
  { id: "m/s", kind: "speed", factor: 1, names: ["m/s", "м/с"], to: ["km/h"] },
  { id: "kn", kind: "speed", factor: 1852 / 3600, names: ["kn", "kt", "knot", "knots", "узел", "узла", "узлов"], to: ["km/h"] },
  // volume (base: litre)
  { id: "ml", kind: "volume", factor: 0.001, names: ["ml", "мл", "milliliter", "milliliters", "millilitre", "millilitres", "миллилитр", "миллилитра", "миллилитров"], to: ["floz"] },
  { id: "l", kind: "volume", factor: 1, names: ["l", "л", "liter", "liters", "litre", "litres", "литр", "литра", "литров"], to: ["gal"] },
  { id: "gal", kind: "volume", factor: 3.785411784, names: ["gal", "gallon", "gallons", "галлон", "галлона", "галлонов"], to: ["l"] },
  { id: "floz", kind: "volume", factor: 0.0295735295625, names: ["fl oz", "floz", "fluid ounce", "fluid ounces"], to: ["ml"] },
  // area (base: square metre)
  { id: "m2", kind: "area", factor: 1, names: ["m2", "m²", "м2", "м²", "sq m", "кв. м", "кв.м", "кв м"], to: ["ft2"] },
  { id: "ft2", kind: "area", factor: 0.09290304, names: ["ft2", "ft²", "sq ft", "square feet", "кв. фут", "кв. футов"], to: ["m2"] },
  { id: "ha", kind: "area", factor: 10000, names: ["ha", "га", "hectare", "hectares", "гектар", "гектара", "гектаров"], to: ["ac"] },
  { id: "ac", kind: "area", factor: 4046.8564224, names: ["ac", "acre", "acres", "акр", "акра", "акров"], to: ["ha"] },
];

/** How a unit is written in a result. */
const SYMBOL = { C: "°C", F: "°F", K: "K", m2: "m²", ft2: "ft²", floz: "fl oz" };
const BY_ID = new Map(UNITS.map((unit) => [unit.id, unit]));
const BY_NAME = new Map();
for (const unit of UNITS) for (const name of unit.names) if (!BY_NAME.has(name)) BY_NAME.set(name, unit);

/** The unit a name stands for (case does not matter but for b/B: bits are not bytes). */
function unitNamed(name) {
  const raw = name.trim().replace(/\.$/, "").replace(/\s+/g, " ");
  if (!raw) return null;
  // "b" is a byte only as "B": "Mb", "kb" written small are most often
  // bits on the web, which this does not count - they are left alone.
  if (/^[kmgt]?b$/.test(raw) && raw !== "b") return null;
  if (raw === "b") return null;
  // "K" written large is kelvin; "k" alone is most often a thousand.
  if (raw === "K") return BY_ID.get("K");
  return BY_NAME.get(raw.toLowerCase()) || null;
}

/** "5 km", "-40°F", "2,5 кг", "1.5GB" as `{ value, unit }`, or null. */
export function parseQuantity(text) {
  const source = String(text ?? "").trim();
  if (!source || source.length > 60) return null;
  const match = /^([-+\u2212]?\s*\d[\d\s\u00a0\u202f.,']*)\s*(.+)$/.exec(source);
  if (!match) return null;
  const value = parseNumber(match[1].replace("\u2212", "-").replace(/\s+/g, ""));
  if (value === null) return null;
  const sign = /^[-\u2212]/.test(match[1].trim()) ? -1 : 1;
  const unit = unitNamed(match[2]);
  if (!unit) return null;
  return { value: sign * Math.abs(value), unit };
}

/** `value` of `from` in `to` (units of one kind). */
function convertValue(value, from, to) {
  const base = from.toBase ? from.toBase(value) : value * from.factor;
  return to.fromBase ? to.fromBase(base) : base / to.factor;
}

/**
 * The quantity in `text` in the units it is most often wanted in:
 * `[{ value, unit, text }]` (`text`: the value with its unit, as shown), or
 * an empty list when the text is not a quantity.
 */
export function convert(text, locale) {
  const quantity = parseQuantity(text);
  if (!quantity) return [];
  const results = quantity.unit.to
    .map((id) => BY_ID.get(id))
    .filter(Boolean)
    .map((unit) => {
      const value = convertValue(quantity.value, quantity.unit, unit);
      const symbol = SYMBOL[unit.id] || unit.id;
      return { value, unit: unit.id, text: `${formatNumber(Number(value.toPrecision(6)), locale)} ${symbol}` };
    });
  // "90 min" is "1.5 h", not "0.0625 d": units that give a value under one
  // are left out, unless every one does (a temperature may be anything).
  if (quantity.unit.kind === "temperature" || quantity.value === 0) return results;
  const readable = results.filter((result) => Math.abs(result.value) >= 1);
  return readable.length ? readable : results;
}

// ---------------------------------------------------------------- links --

/**
 * The web address a selection is, if it is one: "https://a.example/x",
 * "www.example.com", "example.com/path?q=1" (with https:// added). Text
 * around it, spaces inside it, or a name without a dot is not an address.
 */
export function linkOf(text) {
  const value = String(text ?? "").trim().replace(/[.,;:!?)\]»"']+$/, "");
  if (!value || value.length > 2048 || /\s/.test(value)) return null;
  const withScheme = /^https?:\/\//i.test(value) ? value : /^[a-z][a-z0-9+.-]*:/i.test(value) ? null : `https://${value}`;
  if (!withScheme) return null;
  let url;
  try {
    url = new URL(withScheme);
  } catch {
    return null;
  }
  const host = url.hostname;
  // A name with a dot and a top-level domain of letters (not "1.5" or "v2.0").
  if (!/^([a-z0-9-]+\.)+([a-z]{2,}|xn--[a-z0-9-]+)$/i.test(host)) return null;
  if (/^\d+(\.\d+)*$/.test(host)) return null;
  // A bare "word.word" with no path and no www is too often not an address
  // ("e.g", "file.txt"): only known endings then.
  const bare = !/^https?:\/\//i.test(value) && !/^www\./i.test(value) && url.pathname === "/" && !url.search;
  if (bare && !/\.(com|org|net|ru|рф|ua|by|kz|io|dev|app|ai|me|co|uk|de|fr|info|edu|gov|tv|xn--p1ai|xn--p1acf)$/i.test(host)) return null;
  return url.href;
}

// ---------------------------------------------------------------- money --

/** The currencies a sum can be converted from (those the rates service gives). */
const MONEY = {
  USD: ["$", "us$", "usd", "доллар", "доллара", "долларов", "dollar", "dollars", "бакс", "баксов"],
  EUR: ["€", "eur", "euro", "euros", "евро"],
  GBP: ["£", "gbp", "pound", "pounds", "фунт стерлингов", "фунтов стерлингов"],
  RUB: ["₽", "rub", "руб", "руб.", "рубль", "рубля", "рублей", "р.", "rouble", "roubles", "ruble", "rubles"],
  UAH: ["₴", "uah", "грн", "грн.", "гривна", "гривны", "гривен", "гривня", "гривні", "гривень", "hryvnia"],
  KZT: ["₸", "kzt", "тенге", "tenge"],
  BYN: ["byn", "бел. руб.", "бел. руб", "белорусских рублей"],
  CNY: ["¥", "cny", "rmb", "yuan", "юань", "юаня", "юаней"],
  TRY: ["₺", "try", "лира", "лиры", "лир", "lira"],
  PLN: ["zł", "pln", "злотый", "злотых", "zloty"],
};
const MONEY_BY_NAME = new Map();
for (const [code, names] of Object.entries(MONEY)) for (const name of names) MONEY_BY_NAME.set(name, code);

/**
 * A sum of money: "$100", "100 USD", "50 €", "€ 1,234.50", "1 000 руб.",
 * as `{ amount, currency }`, or null.
 */
export function parseMoney(text) {
  const source = String(text ?? "").trim();
  if (!source || source.length > 60) return null;
  const NUMBER = "(\\d[\\d\\s\\u00a0\\u202f.,']*)";
  const before = new RegExp(`^([^\\d\\s][^\\d]{0,4}?)\\s*${NUMBER}$`).exec(source);
  const after = new RegExp(`^${NUMBER}\\s*([^\\d].{0,24})$`).exec(source);
  const tries = [];
  if (before) tries.push([before[1], before[2]]);
  if (after) tries.push([after[2], after[1]]);
  for (const [name, number] of tries) {
    const code = MONEY_BY_NAME.get(name.trim().toLowerCase());
    const amount = parseNumber(number.replace(/\s+/g, ""));
    if (code && amount !== null && amount > 0) return { amount, currency: code };
  }
  return null;
}
