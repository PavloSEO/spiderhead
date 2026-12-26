//! Named values of one page.
//!
//! An audit holds every page of the scan at once. A JSON map keeps its own copy of
//! each field name, which came to 55 KB for a page that takes 9 KB on disk. Here all
//! pages share the names, and the values that most pages repeat: null, "", 0, "text/html".

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value};

/// Values by field name, in insertion order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields(Vec<(&'static str, Arc<Value>)>);

/// The one shared copy of `name`. Field names are columns and metrics, a fixed set of
/// about a hundred, so keeping them for the life of the process costs nothing.
pub(super) fn shared(name: &str) -> &'static str {
    static NAMES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut names = NAMES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    match names.get(name) {
        Some(known) => known,
        None => {
            let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
            names.insert(name);
            name
        }
    }
}

/// Texts longer than this are taken as unique to their page.
const REPEATED_TEXT: usize = 40;
/// Shared values kept; past this a value simply gets its own copy.
const SHARED_VALUES: usize = 4096;

/// `value`, shared with every page that has the same one.
fn shared_value(value: Value) -> Arc<Value> {
    static VALUES: OnceLock<Mutex<HashSet<Arc<Value>>>> = OnceLock::new();
    let repeats = match &value {
        Value::Null | Value::Bool(_) => true,
        Value::Number(n) => n.as_i64().is_some_and(|n| (-1..1000).contains(&n)),
        Value::String(s) => s.len() <= REPEATED_TEXT,
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
    };
    if !repeats {
        return Arc::new(value);
    }
    let mut values = VALUES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some(known) = values.get(&value) {
        return known.clone();
    }
    let value = Arc::new(value);
    if values.len() < SHARED_VALUES {
        values.insert(value.clone());
    }
    value
}

impl Fields {
    /// Room for `count` fields.
    pub fn with_capacity(count: usize) -> Self {
        Self(Vec::with_capacity(count))
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.0.iter().position(|(known, _)| *known == name)
    }

    /// The value of `name`.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.position(name).map(|i| &*self.0[i].1)
    }

    /// Whether the field exists, null included.
    pub fn contains_key(&self, name: &str) -> bool {
        self.position(name).is_some()
    }

    /// Set `name`; an existing field keeps its place.
    pub fn insert(&mut self, name: impl AsRef<str>, value: Value) {
        self.insert_shared(name.as_ref(), shared_value(value));
    }

    fn insert_shared(&mut self, name: &str, value: Arc<Value>) {
        match self.position(name) {
            Some(i) => self.0[i].1 = value,
            None => self.0.push((shared(name), value)),
        }
    }

    /// Take `name` from `other` without a second copy, when it has one.
    pub fn insert_from(&mut self, name: &str, other: &Self) {
        if let Some(i) = other.position(name) {
            self.insert_shared(name, other.0[i].1.clone());
        }
    }

    /// Fields in order.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &Value)> {
        self.0.iter().map(|(name, value)| (*name, &**value))
    }

    /// Give back the room kept for more fields.
    pub fn shrink(&mut self) {
        self.0.shrink_to_fit();
    }

    /// The fields as a JSON object.
    pub fn to_map(&self) -> Map<String, Value> {
        self.iter()
            .map(|(name, value)| (name.to_owned(), value.clone()))
            .collect()
    }
}

impl<K: AsRef<str>> FromIterator<(K, Value)> for Fields {
    fn from_iter<I: IntoIterator<Item = (K, Value)>>(fields: I) -> Self {
        let mut all = Self::default();
        for (name, value) in fields {
            all.insert(name, value);
        }
        all
    }
}

impl From<Map<String, Value>> for Fields {
    fn from(map: Map<String, Value>) -> Self {
        Self(
            map.into_iter()
                .map(|(name, value)| (shared(&name), shared_value(value)))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_field_keeps_its_place_when_it_changes() {
        let mut fields: Fields = [("title", json!("A")), ("h1", Value::Null)]
            .into_iter()
            .collect();
        fields.insert("title", json!("B"));
        fields.insert("words", json!(3));
        assert_eq!(fields.get("title"), Some(&json!("B")));
        assert!(fields.contains_key("h1") && !fields.contains_key("h2"));
        assert_eq!(
            Value::Object(fields.to_map()).to_string(),
            r#"{"title":"B","h1":null,"words":3}"#
        );
    }
}
