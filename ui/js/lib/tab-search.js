// Match the history index's case folding, including Russian ё/е.
function fold(text) {
  return (text || "").toLowerCase().replaceAll("ё", "е");
}

export function searchWords(query) {
  return fold(query).split(/\s+/).filter(Boolean);
}

// Exact matches beat abbreviations. Within each tier prefer the beginning
// of a field and fewer gaps. Never join a title to a URL mid-word.
function matchCost(text, word) {
  const exact = text.indexOf(word);
  if (exact >= 0) return exact === 0 ? 0 : 1;
  // Long pasted addresses still match literally without a quadratic scan.
  if (word.length < 3 || word.length > 64 || word.length > text.length) return Infinity;
  let best = Infinity;
  for (let start = text.indexOf(word[0]); start >= 0; start = text.indexOf(word[0], start + 1)) {
    let cursor = start + 1;
    let i = 1;
    for (; i < word.length; i++) {
      const end = Math.min(text.length, cursor + 4);
      while (cursor < end && text[cursor] !== word[i]) cursor++;
      if (cursor === end) break;
      cursor++;
    }
    if (i === word.length) best = Math.min(best, 2 + cursor - start - word.length);
  }
  return best;
}

export function rankEntries(entries, words, fields = new WeakMap()) {
  if (!words.length) return entries;
  const hits = [];
  for (const entry of entries) {
    if (!fields.has(entry)) {
      const item = entry.tab || entry.item;
      fields.set(entry, { title: fold(item.title), url: fold(item.url) });
    }
    const { title, url } = fields.get(entry);
    let cost = 0;
    let fuzzy = false;
    for (const word of words) {
      const score = Math.min(matchCost(title, word), matchCost(url, word));
      if (!Number.isFinite(score)) {
        cost = Infinity;
        break;
      }
      if (score > 1) fuzzy = true;
      cost += score;
    }
    if (Number.isFinite(cost)) hits.push({ entry, cost, fuzzy });
  }
  hits.sort((a, b) => Number(a.fuzzy) - Number(b.fuzzy) || a.cost - b.cost);
  return hits.map(hit => hit.entry);
}
