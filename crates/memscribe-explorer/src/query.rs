//! What a list request asks for: the search text, the filters, and the page.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::HashMap;

/// The most items one page returns.
pub const MAX_PAGE_SIZE: usize = 200;
/// The page size when a request names none.
pub const DEFAULT_PAGE_SIZE: usize = 50;

/// A request's query string, decoded.
#[derive(Debug, Default)]
pub struct Params(HashMap<String, String>);

impl Params {
    /// Decode an `application/x-www-form-urlencoded` query string.
    #[must_use]
    pub fn parse(query: &str) -> Params {
        let pairs = form_urlencoded::parse(query.as_bytes()).into_owned();
        Params(pairs.collect())
    }

    /// Parameters from name/value pairs.
    #[must_use]
    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Params {
        Params(
            pairs
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    /// A parameter's value; an empty value counts as absent.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// A parameter naming one of a serde enum's snake_case variants.
    #[must_use]
    pub fn choice<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let name = serde_json::Value::String(self.get(key)?.to_string());
        serde_json::from_value(name).ok()
    }

    /// Whether a flag parameter is on (`1` or `true`).
    #[must_use]
    pub fn flag(&self, key: &str) -> bool {
        matches!(self.get(key), Some("1" | "true"))
    }

    /// The `q` search text.
    #[must_use]
    pub fn text(&self) -> TextQuery {
        TextQuery::new(self.get("q").unwrap_or_default())
    }

    /// The `offset` / `limit` page, clamped to [`MAX_PAGE_SIZE`].
    #[must_use]
    pub fn paging(&self) -> Paging {
        Paging {
            offset: self.number("offset").unwrap_or(0),
            limit: self
                .number("limit")
                .unwrap_or(DEFAULT_PAGE_SIZE)
                .clamp(1, MAX_PAGE_SIZE),
        }
    }

    fn number(&self, key: &str) -> Option<usize> {
        self.get(key)?.parse().ok()
    }
}

/// Search text: every word must appear somewhere in an item, in any case.
#[derive(Debug, Default)]
pub struct TextQuery {
    words: Vec<String>,
}

impl TextQuery {
    /// Split search text into words.
    #[must_use]
    pub fn new(text: &str) -> TextQuery {
        let words = text.split_whitespace().map(str::to_lowercase).collect();
        TextQuery { words }
    }

    /// Whether there is no search text at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Whether every word appears in at least one of `fields`.
    #[must_use]
    pub fn matches<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        if self.words.is_empty() {
            return true;
        }
        let haystack: String = fields
            .into_iter()
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
            .join("\n");
        self.words
            .iter()
            .all(|word| haystack.contains(word.as_str()))
    }
}

/// A window onto a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paging {
    /// How many items to skip.
    pub offset: usize,
    /// How many items to return.
    pub limit: usize,
}

/// One page of a list, with the size of the whole list.
#[derive(Debug, Serialize)]
pub struct Page<T> {
    /// How many items the whole list holds.
    pub total: usize,
    /// Where this page starts.
    pub offset: usize,
    /// This page's items.
    pub items: Vec<T>,
}

impl<T> Page<T> {
    /// The same page with each item turned into another.
    #[must_use]
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Page<U> {
        Page {
            total: self.total,
            offset: self.offset,
            items: self.items.into_iter().map(f).collect(),
        }
    }
}

impl Paging {
    /// Cut this window out of `items`.
    #[must_use]
    pub fn page<T>(&self, items: Vec<T>) -> Page<T> {
        let total = items.len();
        let items = items
            .into_iter()
            .skip(self.offset)
            .take(self.limit)
            .collect();
        Page {
            total,
            offset: self.offset,
            items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memscribe_core::DecisionOrigin;

    #[test]
    fn decodes_plus_and_percent_escapes() {
        let params = Params::parse("q=use+postgres&id=decision%3Agit%3Aabc%3A1000");

        assert_eq!(params.get("q"), Some("use postgres"));
        assert_eq!(params.get("id"), Some("decision:git:abc:1000"));
    }

    #[test]
    fn an_empty_value_counts_as_absent() {
        assert_eq!(Params::parse("q=&origin=").get("q"), None);
    }

    #[test]
    fn a_choice_reads_serde_snake_case_names() {
        let params = Params::parse("origin=git_commit&bad=nonsense");

        assert_eq!(
            params.choice::<DecisionOrigin>("origin"),
            Some(DecisionOrigin::GitCommit)
        );
        assert_eq!(params.choice::<DecisionOrigin>("bad"), None);
        assert_eq!(params.choice::<DecisionOrigin>("absent"), None);
    }

    #[test]
    fn a_flag_is_on_for_one_or_true() {
        let params = Params::parse("a=1&b=true&c=0");

        assert!(params.flag("a") && params.flag("b"));
        assert!(!params.flag("c") && !params.flag("d"));
    }

    #[test]
    fn every_search_word_must_appear_in_some_field_in_any_case() {
        let query = TextQuery::new("  Postgres   ORDERS ");

        assert!(query.matches(["Use postgres", "for the orders service"]));
        assert!(!query.matches(["Use postgres", "for the billing service"]));
    }

    #[test]
    fn empty_search_text_matches_everything() {
        assert!(TextQuery::new("").matches(std::iter::empty()));
    }

    #[test]
    fn paging_defaults_and_clamps_its_limit() {
        assert_eq!(
            Params::parse("").paging(),
            Paging {
                offset: 0,
                limit: DEFAULT_PAGE_SIZE
            }
        );
        assert_eq!(
            Params::parse("offset=10&limit=5000").paging(),
            Paging {
                offset: 10,
                limit: MAX_PAGE_SIZE
            }
        );
        assert_eq!(Params::parse("limit=0").paging().limit, 1);
    }

    #[test]
    fn a_page_cuts_its_window_and_reports_the_whole_size() {
        let page = Paging {
            offset: 2,
            limit: 2,
        }
        .page((0..5).collect());

        assert_eq!((page.total, page.offset, page.items), (5, 2, vec![2, 3]));
    }

    #[test]
    fn a_page_past_the_end_is_empty() {
        let page = Paging {
            offset: 9,
            limit: 2,
        }
        .page(vec![1, 2, 3]);

        assert_eq!((page.total, page.items), (3, Vec::<i32>::new()));
    }
}
