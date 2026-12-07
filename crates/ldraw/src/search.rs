//! Fast pre-lowercased part search index over part numbers, descriptions, categories, and keywords (issue #30).

use crate::library::{PartEntry, PartIndex};
use std::collections::BTreeMap;

/// Category entry with part count for palette grouping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryCount {
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone)]
struct SearchRecord {
    /// Index into the source `PartIndex::entries()`.
    entry_idx: usize,
    id_lower: String,
    stem_lower: String,
    category_lower: String,
    /// Concatenated lowercase haystack (`id + description + category + keywords`) for fast single-pass scanning.
    haystack: String,
}

/// Pre-lowercased, category-indexed search structure over top-level LDraw parts.
#[derive(Debug, Clone)]
pub struct PartSearchIndex {
    records: Vec<SearchRecord>,
    categories: Vec<CategoryCount>,
}

impl PartSearchIndex {
    /// Build a [`PartSearchIndex`] from a [`PartIndex`] (indexes top-level `PartKind::Part` entries).
    pub fn from_part_index(index: &PartIndex) -> Self {
        let mut records = Vec::new();
        let mut cat_counts: BTreeMap<String, usize> = BTreeMap::new();

        for (entry_idx, entry) in index.entries().iter().enumerate() {
            if entry.kind != crate::library::PartKind::Part {
                continue;
            }
            let id_lower = entry.id.as_str().to_ascii_lowercase();
            let stem_lower = id_lower.strip_suffix(".dat").unwrap_or(&id_lower).to_owned();
            let cat_name = entry.category.as_deref().unwrap_or("Uncategorized").to_owned();
            *cat_counts.entry(cat_name.clone()).or_insert(0) += 1;
            let category_lower = cat_name.to_ascii_lowercase();

            let desc_lower = entry.description.to_ascii_lowercase();
            let desc_compact = normalize_dimensions(&desc_lower);
            let mut haystack = String::with_capacity(
                id_lower.len() + desc_lower.len() + desc_compact.len() + category_lower.len() + 32,
            );
            haystack.push_str(&id_lower);
            haystack.push(' ');
            haystack.push_str(&desc_lower);
            if desc_compact != desc_lower {
                haystack.push(' ');
                haystack.push_str(&desc_compact);
            }
            haystack.push(' ');
            haystack.push_str(&category_lower);
            for kw in &entry.keywords {
                haystack.push(' ');
                haystack.push_str(&kw.to_ascii_lowercase());
            }

            records.push(SearchRecord {
                entry_idx,
                id_lower,
                stem_lower,
                category_lower,
                haystack,
            });
        }

        let categories = cat_counts
            .into_iter()
            .map(|(name, count)| CategoryCount { name, count })
            .collect();

        Self { records, categories }
    }

    /// Number of indexed top-level parts.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Sorted list of all part categories with part counts.
    pub fn categories(&self) -> &[CategoryCount] {
        &self.categories
    }

    /// Search parts matching all whitespace-separated terms in `query` (and optional `category`),
    /// returning up to `limit` matching [`PartEntry`] references ordered by relevance.
    pub fn search<'a>(
        &self,
        index: &'a PartIndex,
        query: &str,
        category: Option<&str>,
        limit: usize,
    ) -> Vec<&'a PartEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let cat_filter = category.map(str::to_ascii_lowercase);
        let normalized_query = normalize_dimensions(&query.to_ascii_lowercase());
        let terms: Vec<String> = normalized_query.split_whitespace().map(str::to_owned).collect();

        let entries = index.entries();

        if terms.is_empty() {
            return self
                .records
                .iter()
                .filter(|r| cat_filter.as_deref().is_none_or(|c| r.category_lower == c))
                .take(limit)
                .map(|r| &entries[r.entry_idx])
                .collect();
        }

        let single_term = (terms.len() == 1).then(|| terms[0].as_str());
        let mut ranked: Vec<(u8, &SearchRecord)> = Vec::new();

        for rec in &self.records {
            if let Some(cat) = cat_filter.as_deref()
                && rec.category_lower != cat
            {
                continue;
            }
            if !terms.iter().all(|t| rec.haystack.contains(t.as_str())) {
                continue;
            }

            let rank = if let Some(t) = single_term
                && (rec.stem_lower == t || rec.id_lower == t)
            {
                0
            } else if rec.stem_lower.starts_with(terms[0].as_str()) {
                1
            } else if terms.iter().all(|t| contains_word_prefix(&rec.haystack, t.as_str())) {
                2
            } else {
                3
            };
            ranked.push((rank, rec));
        }

        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id_lower.cmp(&b.1.id_lower)));

        ranked
            .into_iter()
            .take(limit)
            .map(|(_, r)| &entries[r.entry_idx])
            .collect()
    }
}

fn contains_word_prefix(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        if idx == 0 || !haystack.as_bytes()[idx - 1].is_ascii_alphanumeric() {
            return true;
        }
        // Advance past the matched needle's first char (not one byte) to stay on a char boundary.
        start = idx + haystack[idx..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Collapse spaced LDraw dimensions (`"2 x 4"`, `"2 x 6 x 2"`) into compact tokens (`"2x4"`, `"2x6x2"`).
fn normalize_dimensions(lower: &str) -> String {
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    let mut out = String::with_capacity(lower.len());
    let mut i = 0;
    while i < tokens.len() {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut combined = tokens[i].to_owned();
        if starts_with_digit(&combined) {
            while i + 2 < tokens.len() && tokens[i + 1] == "x" && starts_with_digit(tokens[i + 2]) {
                combined.push('x');
                combined.push_str(tokens[i + 2]);
                i += 2;
            }
        }
        out.push_str(&combined);
        i += 1;
    }
    out
}

fn starts_with_digit(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::LibrarySource;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn word_prefix_handles_non_ascii_text() {
        assert!(!contains_word_prefix("slope 45°", "°"));
        assert!(contains_word_prefix("théoden king", "king"));
        assert!(!contains_word_prefix("théoden", "é"));
        assert!(contains_word_prefix("a é", "é"));
    }

    #[test]
    fn searches_by_number_name_category_and_keywords_with_ranking() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("quickbrick_search_{nanos}"));
        fs::create_dir_all(dir.join("parts")).unwrap();
        fs::write(
            dir.join("parts/3001.dat"),
            "0 Brick  2 x  4\n0 !CATEGORY Brick\n0 !KEYWORDS classic, basic\n",
        )
        .unwrap();
        fs::write(
            dir.join("parts/30010.dat"),
            "0 Slope 45 2 x 4\n0 !CATEGORY Slope\n0 !KEYWORDS roof\n",
        )
        .unwrap();
        fs::write(
            dir.join("parts/3020.dat"),
            "0 Plate  2 x  4\n0 !CATEGORY Plate\n0 !KEYWORDS flat, basic\n",
        )
        .unwrap();

        let part_index = PartIndex::build(LibrarySource::Folder(dir.clone())).unwrap();
        let search = PartSearchIndex::from_part_index(&part_index);
        assert_eq!(search.len(), 3);
        assert_eq!(search.categories().len(), 3);

        // Exact number ranks ahead of prefix match (3001 before 30010).
        let by_num = search.search(&part_index, "3001", None, 10);
        assert_eq!(by_num.len(), 2);
        assert_eq!(by_num[0].id.as_str(), "3001.dat");
        assert_eq!(by_num[1].id.as_str(), "30010.dat");

        // Multi-term description search (both spaced `2 x 4` and compact `2x4`).
        let by_desc = search.search(&part_index, "brick 2 x 4", None, 10);
        assert_eq!(by_desc.len(), 1);
        assert_eq!(by_desc[0].id.as_str(), "3001.dat");

        let by_compact = search.search(&part_index, "brick 2x4", None, 10);
        assert_eq!(by_compact.len(), 1);
        assert_eq!(by_compact[0].id.as_str(), "3001.dat");

        // Keyword + category filter.
        let by_kw = search.search(&part_index, "basic", Some("Plate"), 10);
        assert_eq!(by_kw.len(), 1);
        assert_eq!(by_kw[0].id.as_str(), "3020.dat");

        let _ = fs::remove_dir_all(&dir);
    }
}
