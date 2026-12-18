//! Grouping rules (contract §5): `{"rules":[{"id","filters":{...}}]}`. The filters of a rule are
//! combined with AND; the first rule that matches, in file order, gives the fingerprint
//! `rule:<id>`. An unknown filter makes loading fail.

use std::path::Path;

use regex::Regex;
use serde::Deserialize;

use crate::event::{ExceptionEvent, Stacktrace};

/// Why a rules file cannot be loaded.
#[derive(Debug, thiserror::Error)]
pub enum RulesError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid rules: {0}")]
    Json(#[from] serde_json::Error),
    #[error("rule {id:?}: invalid `exception_values_regex`: {source}")]
    Regex {
        id: String,
        #[source]
        source: regex::Error,
    },
}

#[derive(Debug, Deserialize)]
struct RulesFile {
    rules: Vec<RuleSpec>,
}

#[derive(Debug, Deserialize)]
struct RuleSpec {
    id: String,
    #[serde(default)]
    filters: FilterSpec,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilterSpec {
    exception_types: Option<Vec<String>>,
    exception_values_regex: Option<String>,
    exception_sources_contains: Option<String>,
    exception_level: Option<String>,
    exception_handled: Option<bool>,
}

/// One loaded rule; absent filters always match.
#[derive(Debug, Clone)]
pub struct Rule {
    pub id: String,
    exception_types: Option<Vec<String>>,
    exception_values_regex: Option<Regex>,
    exception_sources_contains: Option<String>,
    exception_level: Option<String>,
    exception_handled: Option<bool>,
}

impl Rule {
    /// Whether every filter of the rule matches `event`.
    ///
    /// `exception_types`: some exception of the chain has one of the types.
    /// `exception_values_regex`: the regex matches some `value` of the chain.
    /// `exception_sources_contains`: some resolved frame (`resolved: true`) of the chain has a
    /// `source` containing the text. `exception_level`: equal to `$exception_level`.
    /// `exception_handled`: equal to `mechanism.handled` of the first exception. An event
    /// without the property never matches a filter on it.
    pub fn matches(&self, event: &ExceptionEvent) -> bool {
        let chain = &event.properties.exception_list;
        if let Some(types) = &self.exception_types
            && !chain.iter().any(|e| types.contains(&e.exception_type))
        {
            return false;
        }
        if let Some(regex) = &self.exception_values_regex
            && !chain.iter().any(|e| regex.is_match(&e.value))
        {
            return false;
        }
        if let Some(needle) = &self.exception_sources_contains {
            let found = chain.iter().any(|e| match &e.stacktrace {
                Some(Stacktrace::Resolved { frames }) => frames
                    .iter()
                    .any(|f| f.resolved && f.source.as_deref().is_some_and(|s| s.contains(needle))),
                _ => false,
            });
            if !found {
                return false;
            }
        }
        if let Some(level) = &self.exception_level
            && event.properties.level.as_ref() != Some(level)
        {
            return false;
        }
        if let Some(handled) = self.exception_handled
            && event.exception_handled() != Some(handled)
        {
            return false;
        }
        true
    }
}

/// The rules of a file, in order.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    rules: Vec<Rule>,
}

impl Rules {
    /// No rules: every event falls through to its client or generated fingerprint.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Reads and compiles the rules file at `path`.
    pub fn load(path: &Path) -> Result<Self, RulesError> {
        let text = std::fs::read_to_string(path).map_err(|source| RulesError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_json(&text)
    }

    /// Parses and compiles rules from their JSON text.
    pub fn from_json(text: &str) -> Result<Self, RulesError> {
        let file: RulesFile = serde_json::from_str(text)?;
        let rules = file
            .rules
            .into_iter()
            .map(|spec| {
                let filters = spec.filters;
                let exception_values_regex = filters
                    .exception_values_regex
                    .map(|pattern| Regex::new(&pattern))
                    .transpose()
                    .map_err(|source| RulesError::Regex {
                        id: spec.id.clone(),
                        source,
                    })?;
                Ok(Rule {
                    id: spec.id,
                    exception_types: filters.exception_types,
                    exception_values_regex,
                    exception_sources_contains: filters.exception_sources_contains,
                    exception_level: filters.exception_level,
                    exception_handled: filters.exception_handled,
                })
            })
            .collect::<Result<_, RulesError>>()?;
        Ok(Self { rules })
    }

    /// The first rule that matches `event`, in file order.
    pub fn first_match(&self, event: &ExceptionEvent) -> Option<&Rule> {
        self.rules.iter().find(|rule| rule.matches(event))
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::parse_event;

    /// A chain `Error: wrapped` → `TypeError: x is undefined` whose inner exception has a
    /// resolved frame in `src/cart.js` and an unresolved one in `vendor.js`.
    fn event(level: Option<&str>, handled: Option<bool>) -> ExceptionEvent {
        let mut json = serde_json::json!({
            "event": "$exception",
            "properties": {
                "$exception_list": [
                    {"type": "Error", "value": "wrapped"},
                    {"type": "TypeError", "value": "x is undefined", "stacktrace": {"type": "resolved", "frames": [
                        {"raw_index": 0, "lang": "javascript", "resolved": false, "resolve_failure": "missing_symbol_set",
                         "in_app": true, "mangled_name": "v", "source": "https://cdn.example/vendor.js", "synthetic": false},
                        {"raw_index": 1, "lang": "javascript", "resolved": true, "in_app": true, "mangled_name": "r",
                         "resolved_name": "addItem", "source": "src/cart.js", "line": 2, "column": 21, "synthetic": false}
                    ]}}
                ]
            }
        });
        if let Some(level) = level {
            json["properties"]["$exception_level"] = level.into();
        }
        if let Some(handled) = handled {
            json["properties"]["$exception_list"][0]["mechanism"] =
                serde_json::json!({"handled": handled});
        }
        parse_event(json.to_string().as_bytes()).expect("valid event")
    }

    fn rule(filters: &str) -> Rules {
        Rules::from_json(&format!(
            r#"{{"rules":[{{"id":"r","filters":{filters}}}]}}"#
        ))
        .expect("valid rules")
    }

    fn matches(filters: &str, event: &ExceptionEvent) -> bool {
        rule(filters).first_match(event).is_some()
    }

    #[test]
    fn exception_types_match_any_exception_of_the_chain() {
        let e = event(None, None);
        assert!(matches(r#"{"exception_types":["TypeError"]}"#, &e));
        assert!(matches(r#"{"exception_types":["RangeError","Error"]}"#, &e));
        assert!(!matches(r#"{"exception_types":["RangeError"]}"#, &e));
    }

    #[test]
    fn exception_values_regex_matches_any_value() {
        let e = event(None, None);
        assert!(matches(r#"{"exception_values_regex":"is undefined$"}"#, &e));
        assert!(matches(r#"{"exception_values_regex":"^wrap"}"#, &e));
        assert!(!matches(r#"{"exception_values_regex":"^x is null"}"#, &e));
    }

    #[test]
    fn exception_sources_contains_only_looks_at_resolved_frames() {
        let e = event(None, None);
        assert!(matches(r#"{"exception_sources_contains":"cart.js"}"#, &e));
        // `vendor.js` is the source of an unresolved frame only.
        assert!(!matches(r#"{"exception_sources_contains":"vendor"}"#, &e));
    }

    #[test]
    fn exception_level_compares_the_property() {
        assert!(matches(
            r#"{"exception_level":"warning"}"#,
            &event(Some("warning"), None)
        ));
        assert!(!matches(
            r#"{"exception_level":"warning"}"#,
            &event(Some("error"), None)
        ));
        assert!(!matches(
            r#"{"exception_level":"warning"}"#,
            &event(None, None)
        ));
    }

    #[test]
    fn exception_handled_compares_the_first_mechanism() {
        assert!(matches(
            r#"{"exception_handled":false}"#,
            &event(None, Some(false))
        ));
        assert!(!matches(
            r#"{"exception_handled":false}"#,
            &event(None, Some(true))
        ));
        assert!(!matches(
            r#"{"exception_handled":true}"#,
            &event(None, None)
        ));
    }

    #[test]
    fn filters_combine_with_and() {
        let e = event(Some("error"), Some(true));
        assert!(matches(
            r#"{"exception_types":["TypeError"],"exception_level":"error","exception_handled":true}"#,
            &e
        ));
        assert!(!matches(
            r#"{"exception_types":["TypeError"],"exception_level":"fatal"}"#,
            &e
        ));
        // A rule without filters matches every event.
        assert!(matches("{}", &e));
    }

    #[test]
    fn the_first_matching_rule_in_file_order_wins() {
        let rules = Rules::from_json(
            r#"{"rules":[
                {"id":"none","filters":{"exception_types":["RangeError"]}},
                {"id":"first","filters":{"exception_types":["TypeError"]}},
                {"id":"second","filters":{"exception_values_regex":"undefined"}}
            ]}"#,
        )
        .expect("valid rules");
        assert_eq!(rules.len(), 3);
        let e = event(None, None);
        assert_eq!(rules.first_match(&e).map(|r| r.id.as_str()), Some("first"));
    }

    #[test]
    fn unknown_filters_and_bad_regexes_fail_to_load() {
        let unknown =
            Rules::from_json(r#"{"rules":[{"id":"a","filters":{"exception_tipes":["X"]}}]}"#);
        assert!(matches!(unknown, Err(RulesError::Json(_))));
        let regex =
            Rules::from_json(r#"{"rules":[{"id":"a","filters":{"exception_values_regex":"("}}]}"#);
        assert!(matches!(regex, Err(RulesError::Regex { id, .. }) if id == "a"));
        assert!(Rules::from_json("{}").is_err());
        assert!(
            Rules::from_json(r#"{"rules":[]}"#)
                .expect("empty")
                .is_empty()
        );
    }
}
