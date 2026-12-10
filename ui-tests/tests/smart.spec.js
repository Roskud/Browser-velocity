// Smart Selection's parsers (ui/js/lib/smart.js): sums and quantities.
const { test, expect } = require("@playwright/test");

/** Runs `fn(lib)` with lib/smart.js imported in the page. */
function smart(page, fn) {
  return page.evaluate(`(async () => { const lib = await import("/js/lib/smart.js"); return (${fn})(lib); })()`);
}

test.beforeEach(async ({ page }) => {
  await page.goto("/overlay.html?lang=en");
});

test("arithmetic is computed with precedence, brackets, powers, percents and functions", async ({ page }) => {
  const cases = {
    "125 * 4 + 10": 510,
    "125 × 4 + 10 =": 510,
    "2 + 3 * 4": 14,
    "(2 + 3) * 4": 20,
    "2^10": 1024,
    "2 ** 8": 256,
    "2^3^2": 512,
    "-2^2": -4,
    "10 / 4": 2.5,
    "7 ÷ 2": 3.5,
    "1,5 * 2": 3,
    "-(3 - 5)": 2,
    "15% of 80": 12,
    "15% от 80": 12,
    "200 + 15%": 230,
    "200 - 10%": 180,
    "50 * 10%": 5,
    "sqrt(16) + abs(-2)": 6,
    "2(3+4)": 14,
    "(1+2)(3+4)": 21,
    "2π": 2 * Math.PI,
    "round(2.5)": 3,
    "log(1000)": 3,
    "1e3 * 2": 2000,
  };
  const results = await smart(page, `(lib) => Object.fromEntries(${JSON.stringify(Object.keys(cases))}.map((text) => [text, lib.evaluate(text)]))`);
  for (const [text, expected] of Object.entries(cases)) expect(results[text], text).toBeCloseTo(expected, 9);
});

test("text that is not a sum is not computed", async ({ page }) => {
  const texts = [
    "",
    "42",
    "hello world",
    "3 apples + 2",
    "2024-01-15",
    "15/01/2024",
    "+7 (999) 123-45-67",
    "123-45-67",
    "1990-2000",
    "10:30",
    "1/0",
    "sqrt(-1)",
    "2 3",
    "(1 + 2",
    "1 + 2)",
    "alert(1)",
    "constructor",
    "__proto__",
    "1 +",
    "*",
    "9".repeat(400) + " + 1",
    "(".repeat(100) + "1" + ")".repeat(100),
  ];
  const results = await smart(page, `(lib) => ${JSON.stringify(texts)}.map(lib.evaluate)`);
  expect(results).toEqual(texts.map(() => null));
});

test("the parser never runs the page's code (no eval)", async () => {
  const source = require("fs").readFileSync(require("path").resolve(__dirname, "..", "..", "ui", "js", "lib", "smart.js"), "utf8");
  expect(source).not.toMatch(/\beval\s*\(|new Function|Function\s*\(/);
});

test("numbers are read as typed, in both conventions", async ({ page }) => {
  const results = await smart(page, `(lib) => ["1 234,5", "1,234.5", "1.234,5", "2,5", "1,234", "1.5", "1.234.567", "abc", "1,2,3.4.5"].map(lib.parseNumber)`);
  expect(results).toEqual([1234.5, 1234.5, 1234.5, 2.5, 1234, 1.5, 1234567, null, null]);
});

test("quantities are converted into the units they are wanted in", async ({ page }) => {
  const texts = ["5 km", "100 °F", "-40°F", "0 °C", "2,5 кг", "1.5 GB", "90 min", "5 сек", "6 ft", "1 000 км", "3 kn", "12 m²", "5 miles", "10 л", "160 lbs", "300 K", "72 mph"];
  const results = await smart(page, `(lib) => ${JSON.stringify(texts)}.map((text) => lib.convert(text, "en").map((r) => [r.unit, Number(r.value.toFixed(3))]))`);
  const by = Object.fromEntries(texts.map((text, index) => [text, results[index]]));
  expect(by["5 km"]).toEqual([["mi", 3.107]]);
  expect(by["100 °F"]).toEqual([["C", 37.778]]);
  expect(by["-40°F"]).toEqual([["C", -40]]);
  expect(by["0 °C"]).toEqual([["F", 32]]);
  expect(by["2,5 кг"]).toEqual([["lb", 5.512]]);
  expect(by["1.5 GB"]).toEqual([["MB", 1536]]);
  expect(by["90 min"]).toEqual([["h", 1.5], ["s", 5400]]);
  expect(by["5 сек"]).toEqual([["ms", 5000]]);
  expect(by["6 ft"]).toEqual([["m", 1.829], ["cm", 182.88]]);
  expect(by["1 000 км"]).toEqual([["mi", 621.371]]);
  expect(by["3 kn"]).toEqual([["km/h", 5.556]]);
  expect(by["12 m²"]).toEqual([["ft2", 129.167]]);
  expect(by["5 miles"]).toEqual([["km", 8.047]]);
  expect(by["10 л"]).toEqual([["gal", 2.642]]);
  expect(by["160 lbs"]).toEqual([["kg", 72.575]]);
  expect(by["300 K"]).toEqual([["C", 26.85]]);
  expect(by["72 mph"]).toEqual([["km/h", 115.873]]);
});

test("text that is not a quantity converts to nothing", async ({ page }) => {
  const texts = ["", "km", "5", "5 apples", "500 mb", "5 с", "chapter 5 m and more", "5 k", "5 c"];
  const results = await smart(page, `(lib) => ${JSON.stringify(texts)}.map((text) => lib.convert(text, "en"))`);
  // "5 с" (Cyrillic) is seconds: converted - but not to Celsius.
  expect(results[5].map((r) => r.unit)).toEqual(["ms"]);
  results.splice(5, 1);
  expect(results).toEqual(results.map(() => []));
});

test("values are shown readably", async ({ page }) => {
  const results = await smart(page, `(lib) => [lib.formatNumber(0.1 + 0.2, "en"), lib.formatNumber(12345.5, "en"), lib.formatNumber(12345.5, "ru"), lib.formatNumber(1/3, "en"), lib.formatNumber(1e20, "en"), lib.formatNumber(NaN, "en"), lib.formatNumber(-0, "en")]`);
  expect(results[0]).toBe("0.3");
  expect(results[1]).toBe("12,345.5");
  expect(results[2].replace(/\s/g, " ")).toBe("12 345,5");
  expect(results[3]).toBe("0.3333333333");
  expect(results[4]).toBe("1.00000e+20".replace(/\.?0+e/, "e"));
  expect(results[5]).toBe("");
  expect(results[6]).toBe("0");
});

test("a selection that is a web address is opened as one; other text is not", async ({ page }) => {
  const texts = ["https://a.example/x", "www.example.com", "example.com/path?q=1", "github.com", "пример.рф", "example.com.", "e.g", "file.txt", "1.5", "v2.0", "hello world", "javascript:alert(1)", "mailto:a@b.c", "(see example.com)", ""];
  const results = await smart(page, `(lib) => ${JSON.stringify(texts)}.map(lib.linkOf)`);
  expect(results).toEqual([
    "https://a.example/x",
    "https://www.example.com/",
    "https://example.com/path?q=1",
    "https://github.com/",
    "https://xn--e1afmkfd.xn--p1ai/",
    "https://example.com/",
    null, null, null, null, null, null, null, null, null,
  ]);
});

test("sums of money are read with their currency, before or after the number", async ({ page }) => {
  const texts = ["$100", "100 USD", "50 €", "€ 1,234.50", "1 000 руб.", "1 000 ₽", "200 грн", "¥3000", "12.5 Euro", "5 km", "100", "$", "USD", "100 XYZ", "-5 $"];
  const results = await smart(page, `(lib) => ${JSON.stringify(texts)}.map(lib.parseMoney)`);
  expect(results).toEqual([
    { amount: 100, currency: "USD" },
    { amount: 100, currency: "USD" },
    { amount: 50, currency: "EUR" },
    { amount: 1234.5, currency: "EUR" },
    { amount: 1000, currency: "RUB" },
    { amount: 1000, currency: "RUB" },
    { amount: 200, currency: "UAH" },
    { amount: 3000, currency: "CNY" },
    { amount: 12.5, currency: "EUR" },
    null, null, null, null, null, null,
  ]);
});
