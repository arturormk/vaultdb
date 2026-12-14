//! Text analysis shared by the custom FTS5 tokenizer and the fuzzy fallback.
//!
//! Each word yields its folded form (lowercase, diacritics removed) plus its
//! English and Spanish Snowball stems, so one index serves a multilingual vault
//! without knowing each note's language. The stemmers are `frostem` (current
//! Snowball), the same ones Tantivy uses.

use frostem::{Algorithm, Stemmer};
use unicode_normalization::UnicodeNormalization;

pub fn fold(s: &str) -> String {
    s.nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

/// Words with their byte ranges: runs of alphanumeric characters.
pub fn words(text: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        if c.is_alphanumeric() {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            out.push((s, i, &text[s..i]));
        }
    }
    if let Some(s) = start {
        out.push((s, text.len(), &text[s..]));
    }
    out.into_iter()
}

pub struct Analyzer {
    stemmers: Vec<Stemmer>,
}

impl Analyzer {
    /// `langs`: e.g. `["en", "es"]`. Unknown names are ignored.
    pub fn new(langs: &[&str]) -> Self {
        let stemmers = langs
            .iter()
            .filter_map(|l| match *l {
                "en" => Some(Algorithm::English),
                "es" => Some(Algorithm::Spanish),
                _ => None,
            })
            .map(Stemmer::new)
            .collect();
        Analyzer { stemmers }
    }

    /// Folded word followed by its distinct stems (stemmed before folding, since
    /// Snowball's Spanish rules use accented vowels).
    pub fn forms(&self, word: &str) -> Vec<String> {
        let lower = word.to_lowercase();
        let folded = fold(&lower);
        let mut out = vec![folded.clone()];
        for st in &self.stemmers {
            let s = fold(&st.stem(&lower));
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }
}

/// Optimal-string-alignment distance (Damerau–Levenshtein with adjacent
/// transpositions), giving up once it exceeds `max`.
pub fn osa_distance(a: &str, b: &str, max: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let w = b.len() + 1;
    let mut d = vec![0usize; (a.len() + 1) * w];
    for i in 0..=a.len() {
        d[i * w] = i;
    }
    for (j, x) in d.iter_mut().enumerate().take(w) {
        *x = j;
    }
    for i in 1..=a.len() {
        let mut row_min = usize::MAX;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[(i - 1) * w + j] + 1)
                .min(d[i * w + j - 1] + 1)
                .min(d[(i - 1) * w + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[(i - 2) * w + j - 2] + 1);
            }
            d[i * w + j] = v;
            row_min = row_min.min(v);
        }
        if row_min > max {
            return None;
        }
    }
    let v = d[a.len() * w + b.len()];
    (v <= max).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_fold_and_stem() {
        let a = Analyzer::new(&["en", "es"]);
        assert_eq!(a.forms("Niño")[0], "nino");
        assert!(a.forms("curating").contains(&"curat".to_string()));
        assert!(a.forms("bombillas").contains(&"bombill".to_string()));
        assert_eq!(a.forms("Contratación")[0], "contratacion");
    }

    #[test]
    fn distance() {
        assert_eq!(osa_distance("curatorhsip", "curatorship", 2), Some(1));
        assert_eq!(osa_distance("propoganda", "propaganda", 2), Some(1));
        assert_eq!(osa_distance("abc", "xyz", 1), None);
    }
}
