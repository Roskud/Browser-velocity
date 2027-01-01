//! One localized catalog per window. Positions refer to DOM rows, never
//! to values that the settings writer should trust.
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct Section {
    name: String,
    groups: Vec<(String, Vec<String>)>,
}

#[derive(Deserialize)]
pub struct Request {
    pub revision: u64,
    pub query: String,
    pub catalog: Option<Vec<Section>>,
    #[serde(default)]
    pub elsewhere: Vec<String>,
}

type Words = Vec<String>;
struct Group {
    title: Words,
    rows: Vec<Words>,
}

struct Indexed {
    name: Words,
    groups: Vec<Group>,
}

pub struct Index {
    sections: Vec<Indexed>,
    elsewhere: Vec<Words>,
}

fn words(text: &str) -> Words {
    text.to_lowercase()
        .replace('ё', "е")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn stem(word: &str) -> &str {
    const ENDINGS: &[&str] = &[
        "ами", "ями", "ого", "его", "ому", "ему", "ыми", "ими", "ая", "яя", "ое", "ее", "ые", "ие",
        "ой", "ей", "ий", "ый", "ую", "юю", "ом", "ем", "ам", "ям", "ах", "ях", "ов", "ев", "ым",
        "им", "ых", "их", "ок", "ек", "а", "я", "о", "е", "ы", "и", "у", "ю", "ь", "й",
    ];
    if word.chars().count() < 5 || !word.chars().any(|c| ('а'..='я').contains(&c)) {
        return word;
    }
    let base = ENDINGS
        .iter()
        .find_map(|suffix| word.strip_suffix(suffix).filter(|s| s.chars().count() >= 3))
        .unwrap_or(word);
    if let Some(prefix) = base.strip_suffix('к') {
        if prefix.chars().count() >= 4 && prefix.ends_with(|c| !"аеиоуыэюя".contains(c)) {
            return prefix;
        }
    }
    base
}

impl Index {
    pub fn build(sections: Vec<Section>, elsewhere: Vec<String>) -> Option<Self> {
        if sections.len() > 32 || elsewhere.len() > 64 {
            return None;
        }
        let mut budget = 256 * 1024usize;
        let mut parse = |text: String| {
            budget = budget.checked_sub(text.len() + 32)?;
            Some(words(&text))
        };
        let mut indexed = Vec::new();
        for section in sections {
            let name = parse(section.name)?;
            let mut groups = Vec::new();
            for (title, rows) in section.groups {
                groups.push(Group {
                    title: parse(title)?,
                    rows: rows.into_iter().map(&mut parse).collect::<Option<_>>()?,
                });
            }
            indexed.push(Indexed { name, groups });
        }
        Some(Self {
            sections: indexed,
            elsewhere: elsewhere.into_iter().map(parse).collect::<Option<_>>()?,
        })
    }

    pub fn search(&self, query: &str, revision: u64) -> Option<Value> {
        if query.len() > 2048 {
            return None;
        }
        let terms = words(query);
        if terms.len() > 32 {
            return None;
        }
        let stems: Vec<_> = terms.iter().map(|s| stem(s)).collect();
        let mask = |words: &Words| {
            stems.iter().enumerate().fold(0u64, |bits, (i, prefix)| {
                if words.iter().any(|s| s.starts_with(prefix)) {
                    bits | (1 << i)
                } else {
                    bits
                }
            })
        };
        let all = (1u64 << stems.len()) - 1;
        let mut named = Vec::new();
        let mut other = Vec::new();
        for (i, section) in self.sections.iter().enumerate().filter(|_| all != 0) {
            let name = mask(&section.name);
            let mut groups = Vec::new();
            for (j, group) in section.groups.iter().enumerate() {
                let common = name | mask(&group.title);
                let rows: Vec<_> = group
                    .rows
                    .iter()
                    .enumerate()
                    .filter_map(|(k, row)| {
                        (common == all || common | mask(row) == all).then_some(k)
                    })
                    .collect();
                if !rows.is_empty() {
                    groups.push((j, rows));
                }
            }
            if !groups.is_empty() {
                if name == all {
                    named.push((i, groups));
                } else {
                    other.push((i, groups));
                }
            }
        }
        named.extend(other);
        let links: Vec<_> = self
            .elsewhere
            .iter()
            .enumerate()
            .filter_map(|(i, words)| (all != 0 && mask(words) == all).then_some(i))
            .collect();
        let terms: Vec<_> = terms
            .iter()
            .zip(stems)
            .map(|(word, stem)| json!({"word":word,"stem":stem}))
            .collect();
        Some(json!({"revision":revision,"sections":named,"links":links,"terms":terms}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranking_combines_headings_and_rows_with_stable_named_sections_first() {
        let catalog = json!([
            {"name":"Общие","groups":[["Браузер",["Вкладки", "Загрузки"]]]},
            {"name":"Вкладки","groups":[["Сон",["Время","Исключения"]]]}
        ]);
        let index = Index::build(
            serde_json::from_value(catalog).unwrap(),
            vec!["Настройки закладок".into()],
        )
        .unwrap();
        let query = |q| index.search(q, 4).unwrap();
        assert_eq!(
            query("вкладок")["sections"],
            json!([[1, [[0, [0, 1]]]], [0, [[0, [0]]]]])
        );
        assert_eq!(
            query("вкладки сон время")["sections"],
            json!([[1, [[0, [0]]]]])
        );
        assert_eq!(query("закладки")["links"], json!([0]));
        assert_eq!(query("...")["sections"], json!([]));
        assert!(index.search(&"x ".repeat(33), 0).is_none());
        assert!(Index::build(vec![], vec!["x".repeat(262144)]).is_none());
    }
    #[test]
    fn repeated_queries_do_not_resend_the_catalog() {
        let rows: Vec<_> = (0..500)
            .map(|i| format!("Browser preference key{i}"))
            .collect();
        let catalog = json!([{"name":"General","groups":[["Preferences",rows]]}]);
        let index = Index::build(serde_json::from_value(catalog.clone()).unwrap(), vec![]).unwrap();
        let patch = json!({"query":"key499","revision":1});
        let answer = index.search("key499", 1).unwrap();
        assert_eq!(answer["sections"], json!([[0, [[0, [499]]]]]));
        eprintln!(
            "settings catalog={} query={} answer={}",
            catalog.to_string().len(),
            patch.to_string().len(),
            answer.to_string().len()
        );
        assert!(patch.to_string().len() * 100 < catalog.to_string().len());
    }
}
