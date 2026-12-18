//! ECMA-426 conformance runner over tc39/source-map-tests (contract §2, `rastro ecma426`, and the
//! ECMA426 row of §9).
//!
//! Each test of `source-map-spec-tests.json` loads its source map and base file from the suite's
//! `resources/` directory. A test with `sourceMapIsValid: false` passes when the decoder reports
//! any error, thrown or optional. A valid test passes when the decoder reports none and every
//! action passes: `checkMapping`, `checkMappingTransitive` (through `intermediateMaps`, in order)
//! and `checkIgnoreList`. Lines and columns of the suite are base 0.
//!
//! `originalSource` is compared with the decoded source URL as a string (`sourceRoot` prefix plus
//! the `sources` entry, see [`crate::sourcemap`]), which is what the suite's expectations hold for
//! a map read from the same directory as its sources.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::sourcemap::{self, Decoded, SourceMap};

/// Test list file at the root of the suite checkout.
pub const SUITE_FILE: &str = "source-map-spec-tests.json";
/// Directory of the suite's maps and base files.
pub const RESOURCES_DIR: &str = "resources";
/// Label of the summary line.
pub const LABEL: &str = "ECMA426";

#[derive(Debug, thiserror::Error)]
pub enum ConformanceError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{what} is not valid: {message}")]
    Invalid { what: String, message: String },
}

/// Where a test's files come from: the suite's `resources/` directory, or memory in tests.
pub trait Resources {
    fn read(&self, name: &str) -> Result<Vec<u8>, String>;
}

/// The `resources/` directory of a suite checkout.
#[derive(Debug, Clone)]
pub struct DirResources(pub PathBuf);

impl Resources for DirResources {
    fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        let path = self.0.join(name);
        std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))
    }
}

impl Resources for HashMap<String, String> {
    fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        self.get(name)
            .map(|text| text.clone().into_bytes())
            .ok_or_else(|| format!("missing resource {name}"))
    }
}

#[derive(Debug, Deserialize)]
struct SuiteFile {
    tests: Vec<SuiteTest>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuiteTest {
    pub name: String,
    pub base_file: String,
    pub source_map_file: String,
    pub source_map_is_valid: bool,
    #[serde(default)]
    pub test_actions: Vec<TestAction>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "actionType", rename_all = "camelCase")]
pub enum TestAction {
    CheckMapping(MappingCheck),
    CheckMappingTransitive(MappingCheck),
    CheckIgnoreList(IgnoreListCheck),
    /// An action this runner does not know; the test fails.
    #[serde(other)]
    Unknown,
}

/// Expected original position of a generated one; `None` fields expect no value.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MappingCheck {
    pub generated_line: u32,
    pub generated_column: u32,
    pub original_source: Option<String>,
    pub original_line: Option<u32>,
    pub original_column: Option<u32>,
    pub mapped_name: Option<String>,
    /// Only in `checkMappingTransitive`: maps applied after the test's map, in order.
    #[serde(default)]
    pub intermediate_maps: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IgnoreListCheck {
    /// Sources that must be in the ignore list.
    pub present: Vec<String>,
}

/// `fixtures/ecma426/exclusions.json`: `[{"name","reason"}]`.
#[derive(Debug, Default, Clone)]
pub struct Exclusions(HashMap<String, String>);

#[derive(Debug, Deserialize)]
struct Exclusion {
    name: String,
    #[serde(default)]
    reason: String,
}

impl Exclusions {
    pub fn from_json(input: &[u8]) -> Result<Self, ConformanceError> {
        let list: Vec<Exclusion> =
            serde_json::from_slice(input).map_err(|e| ConformanceError::Invalid {
                what: "exclusions".to_owned(),
                message: e.to_string(),
            })?;
        Ok(Exclusions(
            list.into_iter().map(|e| (e.name, e.reason)).collect(),
        ))
    }

    /// Whether `name` is excluded with a non-empty reason.
    pub fn excuses(&self, name: &str) -> bool {
        self.0.get(name).is_some_and(|r| !r.trim().is_empty())
    }
}

/// Verdict of one test, as written to the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub name: String,
    pub pass: bool,
    pub detail: String,
}

/// Verdicts of a whole run and the failures not covered by the exclusions.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub results: Vec<TestResult>,
    pub unexcused: Vec<String>,
}

impl Outcome {
    pub fn total(&self) -> usize {
        self.results.len()
    }

    pub fn passed(&self) -> usize {
        self.results.iter().filter(|r| r.pass).count()
    }

    pub fn failed(&self) -> usize {
        self.total() - self.passed()
    }

    /// `ECMA426 total=N pass=P fail=F`.
    pub fn summary_line(&self) -> String {
        format!(
            "{LABEL} total={} pass={} fail={}",
            self.total(),
            self.passed(),
            self.failed()
        )
    }

    /// 0 when every failure is excluded with a reason, 1 otherwise.
    pub fn exit_code(&self) -> i32 {
        if self.unexcused.is_empty() { 0 } else { 1 }
    }

    /// The §9 report: printed lines, exit code, timestamp and one result per test.
    pub fn report(&self, generated_at: &str) -> Value {
        json!({
            "lines": [self.summary_line()],
            "exit_code": self.exit_code(),
            "generated_at": generated_at,
            "results": self.results.iter().map(|r| json!({
                "name": r.name,
                "pass": r.pass,
                "detail": r.detail,
            })).collect::<Vec<_>>(),
            "unexcused": self.unexcused,
        })
    }
}

/// Runs the suite checked out at `suite` against the exclusions file.
pub fn run_dir(suite: &Path, exclusions: &Path) -> Result<Outcome, ConformanceError> {
    let read = |path: PathBuf| {
        std::fs::read(&path).map_err(|source| ConformanceError::Io { path, source })
    };
    let tests = read(suite.join(SUITE_FILE))?;
    let exclusions = Exclusions::from_json(&read(exclusions.to_path_buf())?)?;
    run(
        &tests,
        &DirResources(suite.join(RESOURCES_DIR)),
        &exclusions,
    )
}

/// Runs every test of a `source-map-spec-tests.json` document.
pub fn run(
    suite_json: &[u8],
    resources: &dyn Resources,
    exclusions: &Exclusions,
) -> Result<Outcome, ConformanceError> {
    let suite: SuiteFile =
        serde_json::from_slice(suite_json).map_err(|e| ConformanceError::Invalid {
            what: SUITE_FILE.to_owned(),
            message: e.to_string(),
        })?;
    let results: Vec<TestResult> = suite
        .tests
        .iter()
        .map(|test| run_test(test, resources))
        .collect();
    let unexcused = results
        .iter()
        .filter(|r| !r.pass && !exclusions.excuses(&r.name))
        .map(|r| r.name.clone())
        .collect();
    Ok(Outcome { results, unexcused })
}

/// Runs one test.
pub fn run_test(test: &SuiteTest, resources: &dyn Resources) -> TestResult {
    let verdict = check_test(test, resources);
    TestResult {
        name: test.name.clone(),
        pass: verdict.is_ok(),
        detail: verdict.unwrap_or_else(|failure| failure),
    }
}

/// `Ok(detail)` when the test passes, `Err(detail)` when it fails.
fn check_test(test: &SuiteTest, resources: &dyn Resources) -> Result<String, String> {
    resources.read(&test.base_file)?;
    let map_bytes = resources.read(&test.source_map_file)?;
    let decoded = sourcemap::decode(&map_bytes);
    if !test.source_map_is_valid {
        return match decoded {
            Err(error) => Ok(format!("error reported: {error}")),
            Ok(decoded) => match decoded.errors.first() {
                Some(error) => Ok(format!("optional error reported: {error}")),
                None => Err("invalid map decoded without any error".to_owned()),
            },
        };
    }
    let map = clean(decoded, &test.source_map_file)?;
    let mut intermediate = HashMap::new();
    for (index, action) in test.test_actions.iter().enumerate() {
        let result = match action {
            TestAction::CheckMapping(check) => check_mapping(&[&map], check),
            TestAction::CheckMappingTransitive(check) => {
                load_intermediate(&check.intermediate_maps, resources, &mut intermediate)?;
                let mut chain = vec![&map];
                chain.extend(check.intermediate_maps.iter().map(|f| &intermediate[f]));
                check_mapping(&chain, check)
            }
            TestAction::CheckIgnoreList(check) => check_ignore_list(&map, check),
            TestAction::Unknown => Err("unknown actionType".to_owned()),
        };
        result.map_err(|failure| format!("action {index}: {failure}"))?;
    }
    Ok(format!("{} actions ok", test.test_actions.len()))
}

/// The map of a decode that reported no error at all.
fn clean(
    decoded: Result<Decoded, sourcemap::SourceMapError>,
    file: &str,
) -> Result<SourceMap, String> {
    let decoded = decoded.map_err(|e| format!("{file}: unexpected error: {e}"))?;
    if let Some(error) = decoded.errors.first() {
        return Err(format!("{file}: unexpected optional error: {error}"));
    }
    if decoded.omitted_errors > 0 {
        return Err(format!("{file}: unexpected optional errors"));
    }
    Ok(decoded.map)
}

fn load_intermediate(
    files: &[String],
    resources: &dyn Resources,
    loaded: &mut HashMap<String, SourceMap>,
) -> Result<(), String> {
    for file in files {
        if !loaded.contains_key(file) {
            let map = clean(sourcemap::decode(&resources.read(file)?), file)?;
            loaded.insert(file.clone(), map);
        }
    }
    Ok(())
}

/// What a lookup resolved to, in the shape of the suite's expectations.
#[derive(Debug, PartialEq, Eq)]
struct Resolved {
    source: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    name: Option<String>,
}

/// Looks the generated position up in `chain[0]`, feeds each original position to the next map,
/// and compares the last result. The name is the one of the last map's mapping.
fn check_mapping(chain: &[&SourceMap], check: &MappingCheck) -> Result<(), String> {
    let mut position = (check.generated_line, check.generated_column);
    let mut resolved = Resolved {
        source: None,
        line: None,
        column: None,
        name: None,
    };
    for map in chain {
        let mapping = map.lookup(position.0, position.1);
        let original = mapping.and_then(|m| m.original);
        resolved = Resolved {
            source: original.and_then(|o| o.source.url.clone()),
            line: original.map(|o| o.line),
            column: original.map(|o| o.column),
            name: mapping.and_then(|m| m.name).map(str::to_owned),
        };
        match original {
            Some(o) => position = (o.line, o.column),
            None => break,
        }
    }
    let expected = Resolved {
        source: check.original_source.clone(),
        line: check.original_line,
        column: check.original_column,
        name: check.mapped_name.clone(),
    };
    if resolved == expected {
        return Ok(());
    }
    let mut message = format!("at {}:{}", check.generated_line, check.generated_column);
    if !check.intermediate_maps.is_empty() {
        let _ = write!(message, " via {}", check.intermediate_maps.join(" -> "));
    }
    let _ = write!(message, " expected {expected:?}, got {resolved:?}");
    Err(message)
}

fn check_ignore_list(map: &SourceMap, check: &IgnoreListCheck) -> Result<(), String> {
    let missing: Vec<&str> = check
        .present
        .iter()
        .map(String::as_str)
        .filter(|name| {
            !map.sources()
                .iter()
                .any(|s| s.ignored && s.url.as_deref() == Some(name))
        })
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("not in the ignore list: {}", missing.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "function foo(){return 42}foo();";

    /// The base file of each test is a placeholder; the runner only checks it can be read.
    fn resources(files: &[(&str, &str)]) -> HashMap<String, String> {
        let mut out: HashMap<String, String> = files
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect();
        out.insert("base.js".to_owned(), BASE.to_owned());
        out
    }

    /// Valid map with `checkMapping`, an invalid map, an ignore list and a transitive mapping.
    const SUITE: &str = r#"{"tests": [
        {
            "name": "basic",
            "description": "valid map with mappings",
            "baseFile": "base.js",
            "sourceMapFile": "basic.js.map",
            "sourceMapIsValid": true,
            "testActions": [
                {"actionType": "checkMapping", "generatedLine": 0, "generatedColumn": 0,
                 "originalSource": "original.js", "originalLine": 0, "originalColumn": 0,
                 "mappedName": null},
                {"actionType": "checkMapping", "generatedLine": 0, "generatedColumn": 11,
                 "originalSource": "original.js", "originalLine": 0, "originalColumn": 9,
                 "mappedName": "foo"}
            ]
        },
        {
            "name": "versionTooHigh",
            "description": "invalid version",
            "baseFile": "base.js",
            "sourceMapFile": "version.js.map",
            "sourceMapIsValid": false
        },
        {
            "name": "ignoreList",
            "description": "source in the ignore list",
            "baseFile": "base.js",
            "sourceMapFile": "ignore.js.map",
            "sourceMapIsValid": true,
            "testActions": [{"actionType": "checkIgnoreList", "present": ["vendor.js"]}]
        },
        {
            "name": "transitive",
            "description": "two-stage mapping",
            "baseFile": "base.js",
            "sourceMapFile": "min.js.map",
            "sourceMapIsValid": true,
            "testActions": [
                {"actionType": "checkMappingTransitive", "generatedLine": 0, "generatedColumn": 4,
                 "originalSource": "app.ts", "originalLine": 2, "originalColumn": 3,
                 "mappedName": null, "intermediateMaps": ["mid.js.map"]}
            ]
        }
    ]}"#;

    fn suite_resources() -> HashMap<String, String> {
        resources(&[
            (
                "basic.js.map",
                r#"{"version":3,"sources":["original.js"],"names":["foo"],"mappings":"AAAA,WAASA"}"#,
            ),
            (
                "version.js.map",
                r#"{"version":4,"sources":["original.js"],"names":[],"mappings":"AAAA"}"#,
            ),
            (
                "ignore.js.map",
                r#"{"version":3,"sources":["app.js","vendor.js"],"names":[],"mappings":"","ignoreList":[1]}"#,
            ),
            // Generated 0:4 -> mid.js 1:2.
            (
                "min.js.map",
                r#"{"version":3,"sources":["mid.js"],"names":["x"],"mappings":"IACEA"}"#,
            ),
            // Generated 1:2 -> app.ts 2:3.
            (
                "mid.js.map",
                r#"{"version":3,"sources":["app.ts"],"names":[],"mappings":";EAEG"}"#,
            ),
        ])
    }

    fn verdicts(outcome: &Outcome) -> Vec<(&str, bool)> {
        outcome
            .results
            .iter()
            .map(|r| (r.name.as_str(), r.pass))
            .collect()
    }

    #[test]
    fn every_kind_of_test_passes_on_a_conforming_decoder() {
        let outcome = run(
            SUITE.as_bytes(),
            &suite_resources(),
            &Exclusions::default(),
        )
        .unwrap();
        assert_eq!(
            verdicts(&outcome),
            [
                ("basic", true),
                ("versionTooHigh", true),
                ("ignoreList", true),
                ("transitive", true)
            ],
            "{:?}",
            outcome.results
        );
        assert_eq!(outcome.summary_line(), "ECMA426 total=4 pass=4 fail=0");
        assert_eq!(outcome.exit_code(), 0);
    }

    #[test]
    fn wrong_expectations_fail_and_are_counted() {
        let mut files = suite_resources();
        // The invalid test now decodes cleanly, the ignore list is empty and the transitive
        // chain lands on another column.
        files.insert(
            "version.js.map".to_owned(),
            r#"{"version":3,"sources":["original.js"],"names":[],"mappings":"AAAA"}"#.to_owned(),
        );
        files.insert(
            "ignore.js.map".to_owned(),
            r#"{"version":3,"sources":["app.js","vendor.js"],"names":[],"mappings":""}"#.to_owned(),
        );
        files.insert(
            "mid.js.map".to_owned(),
            r#"{"version":3,"sources":["app.ts"],"names":[],"mappings":";EAEE"}"#.to_owned(),
        );
        let outcome = run(SUITE.as_bytes(), &files, &Exclusions::default()).unwrap();
        assert_eq!(
            verdicts(&outcome),
            [
                ("basic", true),
                ("versionTooHigh", false),
                ("ignoreList", false),
                ("transitive", false)
            ]
        );
        assert_eq!(outcome.summary_line(), "ECMA426 total=4 pass=1 fail=3");
        assert_eq!(
            outcome.unexcused,
            ["versionTooHigh", "ignoreList", "transitive"]
        );
        assert_eq!(outcome.exit_code(), 1);
    }

    #[test]
    fn mapping_mismatch_fails_the_valid_test() {
        let suite = SUITE.replace(r#""mappedName": "foo""#, r#""mappedName": "bar""#);
        let outcome = run(
            suite.as_bytes(),
            &suite_resources(),
            &Exclusions::default(),
        )
        .unwrap();
        let basic = &outcome.results[0];
        assert!(!basic.pass);
        assert!(basic.detail.starts_with("action 1: at 0:11"), "{}", basic.detail);
        assert_eq!(outcome.summary_line(), "ECMA426 total=4 pass=3 fail=1");
    }

    #[test]
    fn optional_error_in_a_valid_map_fails_it() {
        let mut files = suite_resources();
        files.insert(
            "ignore.js.map".to_owned(),
            r#"{"version":3,"sources":["app.js","vendor.js"],"names":[],"mappings":"","ignoreList":[1,7]}"#
                .to_owned(),
        );
        let outcome = run(SUITE.as_bytes(), &files, &Exclusions::default()).unwrap();
        assert_eq!(verdicts(&outcome)[2], ("ignoreList", false));
    }

    #[test]
    fn exclusions_with_a_reason_excuse_failures() {
        let mut files = suite_resources();
        files.insert(
            "version.js.map".to_owned(),
            r#"{"version":3,"sources":["original.js"],"names":[],"mappings":"AAAA"}"#.to_owned(),
        );
        let with_reason = Exclusions::from_json(
            br#"[{"name": "versionTooHigh", "reason": "draft section X says so"}]"#,
        )
        .unwrap();
        let outcome = run(SUITE.as_bytes(), &files, &with_reason).unwrap();
        assert_eq!(outcome.summary_line(), "ECMA426 total=4 pass=3 fail=1");
        assert_eq!(outcome.exit_code(), 0);

        let empty_reason =
            Exclusions::from_json(br#"[{"name": "versionTooHigh", "reason": "  "}]"#).unwrap();
        let outcome = run(SUITE.as_bytes(), &files, &empty_reason).unwrap();
        assert_eq!(outcome.exit_code(), 1);
    }

    #[test]
    fn missing_resource_fails_the_test() {
        let mut files = suite_resources();
        files.remove("mid.js.map");
        let outcome = run(SUITE.as_bytes(), &files, &Exclusions::default()).unwrap();
        let transitive = &outcome.results[3];
        assert!(!transitive.pass);
        assert!(transitive.detail.contains("mid.js.map"), "{}", transitive.detail);
    }

    #[test]
    fn report_has_the_contract_fields() {
        let outcome = run(
            SUITE.as_bytes(),
            &suite_resources(),
            &Exclusions::default(),
        )
        .unwrap();
        let report = outcome.report("2026-12-18T00:00:00Z");
        assert_eq!(report["lines"], json!(["ECMA426 total=4 pass=4 fail=0"]));
        assert_eq!(report["exit_code"], 0);
        assert_eq!(report["generated_at"], "2026-12-18T00:00:00Z");
        let results = report["results"].as_array().unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(results[0]["name"], "basic");
        assert_eq!(results[0]["pass"], true);
        assert!(results[0]["detail"].is_string());
    }
}
