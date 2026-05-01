/*
Copyright 2026 Adobe. All rights reserved.
This file is licensed to you under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License. You may obtain a copy
of the License at http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software distributed under
the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR REPRESENTATIONS
OF ANY KIND, either express or implied. See the License for the specific language
governing permissions and limitations under the License.
*/

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use handlebars::{Handlebars, no_escape};
use json_formula_rs::JsonFormula;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EvaluatorError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("yaml parse error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("json parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid profile: {0}")]
    InvalidProfile(String),
}

#[derive(Debug, Clone, Copy)]
pub enum OutputFormat {
    Json,
    Yaml,
}

#[derive(Debug, Clone)]
pub struct CompiledProfile {
    info: Value,
    sections: Vec<Vec<ProfileItem>>,
}

#[derive(Debug, Clone)]
enum ProfileItem {
    Block(BlockEntry),
    Statement(StatementEntry),
}

#[derive(Debug, Clone, Deserialize)]
struct BlockEntry {
    name: String,
    value: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct StatementEntry {
    id: String,
    #[allow(dead_code)]
    description: Option<Value>,
    title: Option<Value>,
    expression: Option<String>,
    /// Profile-style `report_text` (snake_case).
    report_text: Option<Value>,
    /// Rubric-style `reportText` (camelCase).
    #[serde(rename = "reportText")]
    report_text_alt: Option<Value>,
    #[serde(default)]
    #[serde(rename = "failIfMatched")]
    fail_if_matched: bool,
}

impl StatementEntry {
    /// Returns the effective report text value, preferring `reportText`
    /// (camelCase, used by rubrics) over `report_text` (snake_case, used
    /// by profiles). Falls back to an empty object if neither is present.
    fn effective_report_text(&self) -> &Value {
        static EMPTY: Value = Value::Null;
        self.report_text_alt
            .as_ref()
            .or(self.report_text.as_ref())
            .unwrap_or(&EMPTY)
    }
}

#[derive(Debug, Deserialize)]
struct BlockWrapper {
    block: BlockEntry,
}

pub fn load_profile(path: impl AsRef<Path>) -> Result<CompiledProfile, EvaluatorError> {
    let mut visiting = HashSet::new();
    load_profile_internal(path.as_ref(), &mut visiting)
}

fn load_profile_internal(
    path: &Path,
    visiting: &mut HashSet<PathBuf>,
) -> Result<CompiledProfile, EvaluatorError> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !visiting.insert(canonical.clone()) {
        return Err(EvaluatorError::InvalidProfile(format!(
            "include cycle detected at {}",
            path.display()
        )));
    }

    let text = fs::read_to_string(path)?;
    let docs: Vec<Value> = serde_yaml::Deserializer::from_str(&text)
        .map(Value::deserialize)
        .collect::<Result<Vec<_>, _>>()?;

    if docs.is_empty() {
        visiting.remove(&canonical);
        return Err(EvaluatorError::InvalidProfile(format!(
            "profile {} has no YAML documents",
            path.display()
        )));
    }

    let mut info = docs[0].clone();
    if !info.is_object() {
        visiting.remove(&canonical);
        return Err(EvaluatorError::InvalidProfile(
            "first profile document must be a mapping".to_string(),
        ));
    }

    let include_list = extract_include_list(&mut info)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));

    let mut included_info = Value::Object(Map::new());
    let mut included_sections = Vec::new();

    for include in include_list {
        let include_path = if Path::new(&include).is_absolute() {
            PathBuf::from(&include)
        } else {
            parent.join(&include)
        };
        let included = load_profile_internal(&include_path, visiting)?;
        deep_merge(&mut included_info, included.info);
        included_sections.extend(included.sections);
    }

    let mut current_sections = Vec::new();
    for doc in docs.into_iter().skip(1) {
        let section = parse_section(doc)?;
        current_sections.push(section);
    }

    deep_merge(&mut included_info, info);
    current_sections.extend(included_sections);

    visiting.remove(&canonical);
    Ok(CompiledProfile {
        info: included_info,
        sections: current_sections,
    })
}

fn extract_include_list(info: &mut Value) -> Result<Vec<String>, EvaluatorError> {
    let Some(map) = info.as_object_mut() else {
        return Ok(Vec::new());
    };

    let Some(include_value) = map.remove("include") else {
        return Ok(Vec::new());
    };

    let Some(items) = include_value.as_array() else {
        return Err(EvaluatorError::InvalidProfile(
            "include must be a YAML array".to_string(),
        ));
    };

    let mut paths = Vec::new();
    for item in items {
        let Some(path) = item.as_str() else {
            return Err(EvaluatorError::InvalidProfile(
                "include entries must be string file paths".to_string(),
            ));
        };
        paths.push(path.to_string());
    }

    Ok(paths)
}

fn parse_section(doc: Value) -> Result<Vec<ProfileItem>, EvaluatorError> {
    let Some(items) = doc.as_array() else {
        return Err(EvaluatorError::InvalidProfile(
            "section document must be a YAML array".to_string(),
        ));
    };

    let mut out = Vec::new();
    for item in items {
        let map = item.as_object().ok_or_else(|| {
            EvaluatorError::InvalidProfile("section item must be a mapping".to_string())
        })?;

        if map.contains_key("block") {
            let wrapper: BlockWrapper = serde_json::from_value(item.clone())?;
            out.push(ProfileItem::Block(wrapper.block));
        } else {
            let statement: StatementEntry = serde_json::from_value(item.clone())?;
            out.push(ProfileItem::Statement(statement));
        }
    }

    Ok(out)
}

pub fn evaluate(profile: &CompiledProfile, indicators: &Value) -> Result<Value, EvaluatorError> {
    let language = profile
        .info
        .get("profile_metadata")
        .and_then(|v| v.get("language"))
        .and_then(Value::as_str)
        .unwrap_or("en")
        .to_string();

    let globals = profile
        .info
        .get("variables")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    let expression_map = profile
        .info
        .get("expressions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?.to_string())))
        .collect::<BTreeMap<_, _>>();

    let mut context = indicators.clone();
    deep_merge(&mut context, profile.info.clone());
    ensure_profile_object(&mut context);

    let mut hb = Handlebars::new();
    hb.set_strict_mode(true);
    hb.register_escape_fn(no_escape);

    let mut state = EvalState {
        context,
        globals,
        expressions: expression_map,
        language,
        jf: JsonFormula::new(),
        hb,
    };

    for (name, body) in &state.expressions {
        state.jf.register_expression(name, body).map_err(|e| {
            EvaluatorError::InvalidProfile(format!("invalid expression \"{}\": {}", name, e))
        })?;
    }

    let resolved_info = state.render_value(&profile.info);
    if let Some(ctx) = state.context.as_object_mut() {
        ctx.extend(resolved_info.as_object().cloned().unwrap_or_default());
    }

    let mut report = Map::new();
    let mut statements_out = Vec::new();

    for section in &profile.sections {
        let mut section_entries = Vec::new();

        for item in section {
            match item {
                ProfileItem::Block(block) => {
                    let rendered = state.render_value(&block.value);
                    report.insert(block.name.clone(), rendered.clone());
                    if let Some(profile_obj) = state
                        .context
                        .get_mut("profile")
                        .and_then(Value::as_object_mut)
                    {
                        profile_obj.insert(block.name.clone(), rendered);
                    }
                }
                ProfileItem::Statement(statement) => {
                    let mut out = Map::new();
                    out.insert("id".to_string(), Value::String(statement.id.clone()));

                    if let Some(title) = &statement.title {
                        let selected = select_text_value(title, None, &state.language);
                        let rendered = state.render_value(&selected);
                        if let Some(s) = rendered.as_str() {
                            out.insert("title".to_string(), Value::String(s.to_string()));
                        }
                    }

                    let expr_value = statement
                        .expression
                        .as_ref()
                        .map(|expr| state.eval_expression(expr));

                    if let Some(value) = &expr_value {
                        out.insert("value".to_string(), value.clone());
                        if let Some(profile_obj) = state
                            .context
                            .get_mut("profile")
                            .and_then(Value::as_object_mut)
                        {
                            profile_obj.insert(statement.id.clone(), value.clone());
                        }
                    }

                    let rt = statement.effective_report_text();
                    let include_report_text = statement.expression.is_none() || rt.is_object();
                    if include_report_text {
                        let report_text_source =
                            select_text_value(rt, expr_value.as_ref(), &state.language);
                        let rendered_text = state.render_value(&report_text_source);
                        if let Some(s) = rendered_text.as_str() {
                            out.insert("report_text".to_string(), Value::String(s.to_string()));
                        }
                    }

                    section_entries.push(Value::Object(out));
                }
            }
        }

        if !section_entries.is_empty() {
            statements_out.push(Value::Array(section_entries));
        }
    }

    if !statements_out.is_empty() {
        report.insert("statements".to_string(), Value::Array(statements_out));
    }

    Ok(Value::Object(report))
}

pub fn evaluate_files(
    profile_path: impl AsRef<Path>,
    indicators_path: impl AsRef<Path>,
) -> Result<Value, EvaluatorError> {
    let profile = load_profile(profile_path)?;
    let indicators: Value = serde_json::from_str(&fs::read_to_string(indicators_path)?)?;
    evaluate(&profile, &indicators)
}

pub fn load_profile_from_yaml_str(
    yaml_text: &str,
    include_base_dir: Option<&Path>,
) -> Result<CompiledProfile, EvaluatorError> {
    let docs: Vec<Value> = serde_yaml::Deserializer::from_str(yaml_text)
        .map(Value::deserialize)
        .collect::<Result<Vec<_>, _>>()?;

    if docs.is_empty() {
        return Err(EvaluatorError::InvalidProfile(
            "profile has no YAML documents".to_string(),
        ));
    }

    let mut info = docs[0].clone();
    if !info.is_object() {
        return Err(EvaluatorError::InvalidProfile(
            "first profile document must be a mapping".to_string(),
        ));
    }

    let include_list = extract_include_list(&mut info)?;
    let mut visiting = HashSet::new();
    let mut included_info = Value::Object(Map::new());
    let mut included_sections = Vec::new();

    for include in include_list {
        let include_path = if Path::new(&include).is_absolute() {
            PathBuf::from(&include)
        } else if let Some(base) = include_base_dir {
            base.join(&include)
        } else {
            PathBuf::from(&include)
        };

        let included = load_profile_internal(&include_path, &mut visiting)?;
        deep_merge(&mut included_info, included.info);
        included_sections.extend(included.sections);
    }

    let mut current_sections = Vec::new();
    for doc in docs.into_iter().skip(1) {
        let section = parse_section(doc)?;
        current_sections.push(section);
    }

    deep_merge(&mut included_info, info);
    current_sections.extend(included_sections);

    Ok(CompiledProfile {
        info: included_info,
        sections: current_sections,
    })
}

pub fn evaluate_texts(
    profile_yaml: &str,
    indicators_json: &str,
    include_base_dir: Option<&Path>,
) -> Result<Value, EvaluatorError> {
    let profile = load_profile_from_yaml_str(profile_yaml, include_base_dir)?;
    let indicators: Value = serde_json::from_str(indicators_json)?;
    evaluate(&profile, &indicators)
}

/// Evaluates a conformance rubric against a crJSON document.
///
/// The output groups evaluated traits into `true.validation` (passing) and
/// `false.validation` (failing) arrays. Each entry contains `trait` (the
/// portion of the statement id after the first colon), `reportText`, and
/// `report_text` (both identical, for compatibility with both naming
/// conventions used by the conformance program).
///
/// For statements with `failIfMatched: true`, the expression is expected to
/// return an array of matches. An empty array means the trait passes; a
/// non-empty array means it fails. For all other statements, a truthy
/// expression result means the trait passes.
pub fn evaluate_rubric_conformance(
    profile: &CompiledProfile,
    crjson: &Value,
) -> Result<Value, EvaluatorError> {
    let mut state = build_eval_state(profile, crjson)?;

    let rubric_name = profile
        .info
        .get("rubric_metadata")
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Unknown Rubric")
        .to_string();

    let rubric_version = profile
        .info
        .get("rubric_metadata")
        .and_then(|v| v.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("0.0.0")
        .to_string();

    let mut true_validations: Vec<Value> = Vec::new();
    let mut false_validations: Vec<Value> = Vec::new();

    for section in &profile.sections {
        for item in section {
            if let ProfileItem::Statement(statement) = item {
                let Some(expr) = &statement.expression else {
                    continue;
                };

                let trait_name = extract_trait_name(&statement.id);
                let expr_value = state.eval_expression(expr);
                let passes = determine_pass(statement.fail_if_matched, &expr_value);

                let text = select_conformance_report_text(
                    statement.effective_report_text(),
                    passes,
                    &state.language,
                );
                let rendered_text = state.render_value(&text);
                let text_str = match &rendered_text {
                    Value::String(s) => s.clone(),
                    other => json_to_inline_string(other),
                };

                let entry = json!({
                    "trait": trait_name,
                    "reportText": text_str,
                    "report_text": text_str,
                });

                if passes {
                    true_validations.push(entry);
                } else {
                    false_validations.push(entry);
                }
            }
        }
    }

    Ok(json!({
        "rubricName": rubric_name,
        "rubricVersion": rubric_version,
        "true": { "validation": true_validations },
        "false": { "validation": false_validations },
    }))
}

/// Evaluates a signals rubric against a crJSON document, producing
/// per-manifest results.
///
/// Each manifest in the crJSON is evaluated independently. Traits are
/// grouped by their id prefix: `inception:` traits go into
/// `localInceptions`, `transformation:` traits into `localTransformations`.
/// Only traits whose expression evaluates to true are included.
pub fn evaluate_rubric_signals(
    profile: &CompiledProfile,
    crjson: &Value,
) -> Result<Value, EvaluatorError> {
    let rubric_name = profile
        .info
        .get("rubric_metadata")
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Unknown Rubric")
        .to_string();

    let rubric_version = profile
        .info
        .get("rubric_metadata")
        .and_then(|v| v.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("0.0.0")
        .to_string();

    let manifests = crjson
        .get("manifests")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // Build label-to-index map for resolving ingredient references.
    let label_to_index: BTreeMap<String, usize> = manifests
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            m.get("label")
                .and_then(Value::as_str)
                .map(|l| (l.to_string(), i))
        })
        .collect();

    // Build reverse lookup: for each manifest index, the dc:format declared by
    // the parent that references it via an ingredient assertion. The mimeType of
    // manifest N is determined by the ingredient assertion in the manifest that
    // includes N as an ingredient.
    let mut mime_type_by_index: BTreeMap<usize, Value> = BTreeMap::new();
    for manifest in &manifests {
        let assertions = match manifest.get("assertions").and_then(Value::as_object) {
            Some(a) => a,
            None => continue,
        };
        for (key, val) in assertions {
            if !key.starts_with("c2pa.ingredient") {
                continue;
            }
            // Each ingredient assertion is a single object.
            if let Some(target_idx) = resolve_ingredient_target(val, &label_to_index)
                && let Some(fmt) = val.get("dc:format")
            {
                mime_type_by_index
                    .entry(target_idx)
                    .or_insert_with(|| fmt.clone());
            }
        }
    }

    let mut manifest_results: Vec<Value> = Vec::new();

    for (idx, manifest) in manifests.iter().enumerate() {
        let mut state = build_eval_state_with_context(profile, manifest, crjson)?;

        let asserted_by = extract_asserted_by(manifest);
        // mimeType: prefer the dc:format declared by the parent manifest's
        // ingredient assertion. Fall back to the thumbnail assertion's format.
        let mime_type = mime_type_by_index
            .get(&idx)
            .cloned()
            .unwrap_or_else(|| extract_thumbnail_format(manifest));

        let mut local_inceptions: Vec<Value> = Vec::new();
        let mut local_transformations: Vec<Value> = Vec::new();

        for section in &profile.sections {
            for item in section {
                if let ProfileItem::Statement(statement) = item {
                    let Some(expr) = &statement.expression else {
                        continue;
                    };

                    let expr_value = state.eval_expression(expr);
                    let passes = is_truthy(&expr_value);

                    if passes {
                        let trait_name = &statement.id;
                        let text = select_conformance_report_text(
                            statement.effective_report_text(),
                            true,
                            &state.language,
                        );
                        let rendered_text = state.render_value(&text);
                        let text_str = match &rendered_text {
                            Value::String(s) => s.clone(),
                            other => json_to_inline_string(other),
                        };

                        let entry = json!({
                            "trait": trait_name,
                            "reportText": text_str,
                            "multiple": false,
                        });

                        if trait_name.starts_with("inception:") {
                            local_inceptions.push(entry);
                        } else if trait_name.starts_with("transformation:") {
                            local_transformations.push(entry);
                        }
                    }
                }
            }
        }

        // Extract ingredients: iterate over c2pa.ingredient.v3* assertions,
        // resolve each to a manifest index using the activeManifest URL.
        let ingredients = extract_ingredients(manifest, &label_to_index);

        manifest_results.push(json!({
            "assertedBy": asserted_by,
            "mimeType": mime_type,
            "localInceptions": local_inceptions,
            "localTransformations": local_transformations,
            "allActionsIncluded": false,
            "ingredients": ingredients,
        }));
    }

    Ok(json!({
        "rubricName": rubric_name,
        "rubricVersion": rubric_version,
        "manifests": manifest_results,
    }))
}

/// Resolves an ingredient assertion's activeManifest URL to a manifest index.
fn resolve_ingredient_target(
    ingredient: &Value,
    label_to_index: &BTreeMap<String, usize>,
) -> Option<usize> {
    let url = ingredient
        .get("activeManifest")
        .and_then(|am| am.get("url"))
        .and_then(Value::as_str)?;
    // URL format: self#jumbf=/c2pa/<manifest-label>/...
    // Extract the manifest label between /c2pa/ and the next /
    let c2pa_prefix = "/c2pa/";
    let start = url.find(c2pa_prefix)? + c2pa_prefix.len();
    let rest = &url[start..];
    let label = match rest.find('/') {
        Some(end) => &rest[..end],
        None => rest,
    };
    label_to_index.get(label).copied()
}

/// Extracts the format from a manifest's thumbnail ingredient assertion,
/// used as a fallback mimeType when no parent manifest references this one.
fn extract_thumbnail_format(manifest: &Value) -> Value {
    manifest
        .get("assertions")
        .and_then(Value::as_object)
        .and_then(|assertions| {
            assertions
                .iter()
                .find(|(k, _)| k.contains("thumbnail"))
                .and_then(|(_, v)| v.get("format"))
                .cloned()
        })
        .unwrap_or(Value::Null)
}

/// Extracts ingredient references from a manifest's assertions, returning
/// an array of `{index, relationship}` objects.
fn extract_ingredients(manifest: &Value, label_to_index: &BTreeMap<String, usize>) -> Vec<Value> {
    let assertions = match manifest.get("assertions").and_then(Value::as_object) {
        Some(a) => a,
        None => return Vec::new(),
    };

    // Collect ingredient keys sorted to ensure deterministic ordering.
    // Keys like c2pa.ingredient.v3, c2pa.ingredient.v3__1, etc.
    let mut ingredient_keys: Vec<&String> = assertions
        .keys()
        .filter(|k| k.starts_with("c2pa.ingredient") && !k.contains("thumbnail"))
        .collect();
    ingredient_keys.sort();

    let mut results: Vec<(usize, Value)> = Vec::new();
    for key in ingredient_keys {
        let val = &assertions[key];
        if let Some(target_idx) = resolve_ingredient_target(val, label_to_index) {
            let relationship = val
                .get("relationship")
                .and_then(Value::as_str)
                .unwrap_or("parentOf");
            results.push((
                target_idx,
                json!({
                    "index": target_idx,
                    "relationship": relationship,
                }),
            ));
        }
    }
    // Sort by manifest index to match the Conformulator output order.
    results.sort_by_key(|(idx, _)| *idx);
    results.into_iter().map(|(_, v)| v).collect()
}

/// Builds the shared evaluation state from a profile and crJSON context.
fn build_eval_state(
    profile: &CompiledProfile,
    crjson: &Value,
) -> Result<EvalState, EvaluatorError> {
    build_eval_state_with_context(profile, crjson, crjson)
}

/// Builds evaluation state with a specific data context and separate globals source.
fn build_eval_state_with_context(
    profile: &CompiledProfile,
    data_context: &Value,
    _globals_source: &Value,
) -> Result<EvalState, EvaluatorError> {
    let language = profile
        .info
        .get("rubric_metadata")
        .and_then(|v| v.get("language"))
        .or_else(|| {
            profile
                .info
                .get("profile_metadata")
                .and_then(|v| v.get("language"))
        })
        .and_then(Value::as_str)
        .unwrap_or("en")
        .to_string();

    let globals = profile
        .info
        .get("variables")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    let expression_map = profile
        .info
        .get("expressions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?.to_string())))
        .collect::<BTreeMap<_, _>>();

    let mut context = data_context.clone();
    // Merge profile info into context for template rendering.
    deep_merge(&mut context, profile.info.clone());
    ensure_profile_object(&mut context);

    let mut hb = Handlebars::new();
    hb.set_strict_mode(true);
    hb.register_escape_fn(no_escape);

    let mut state = EvalState {
        context,
        globals,
        expressions: expression_map.clone(),
        language,
        jf: JsonFormula::new(),
        hb,
    };

    for (name, body) in &expression_map {
        state.jf.register_expression(name, body).map_err(|e| {
            EvaluatorError::InvalidProfile(format!("invalid expression \"{}\": {}", name, e))
        })?;
    }

    Ok(state)
}

/// Extracts the trait name from a statement id. If the id contains a colon,
/// returns the portion after the first colon; otherwise returns the full id.
fn extract_trait_name(id: &str) -> String {
    match id.find(':') {
        Some(pos) => id[pos + 1..].to_string(),
        None => id.to_string(),
    }
}

/// Determines whether a rubric statement passes.
///
/// For `failIfMatched` statements, the expression returns an array of matches.
/// The trait passes if and only if the array is empty. For normal statements,
/// the trait passes when the expression result is truthy.
fn determine_pass(fail_if_matched: bool, value: &Value) -> bool {
    if fail_if_matched {
        // failIfMatched: expression returns an array; empty = pass.
        match value {
            Value::Array(arr) => arr.is_empty(),
            Value::Null => true,
            _ => false,
        }
    } else {
        is_truthy(value)
    }
}

/// Returns whether a JSON value is truthy in the JMESPath / json-formula
/// sense: null, false, empty string, empty array, and empty object are falsy.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(_) => true,
    }
}

/// Selects the report text for a conformance result. Rubric report_text
/// values are objects keyed by the string representation of the expression
/// result (`"true"` or `"false"`), each containing language-keyed text.
fn select_conformance_report_text(value: &Value, passes: bool, language: &str) -> Value {
    let key = if passes { "true" } else { "false" };
    if let Some(obj) = value.as_object() {
        if let Some(branch) = obj.get(key) {
            return select_language(branch, language);
        }
        // Fall back: try the value itself as language-keyed text.
        return select_language(value, language);
    }
    value.clone()
}

/// Extracts signer identity from a manifest's claim signature certificate.
/// The signals output includes only identity-relevant X.509 subject fields
/// (CN, O, OU), matching the Conformulator reference implementation.
const ASSERTED_BY_FIELDS: &[&str] = &["CN", "O", "OU"];

fn extract_asserted_by(manifest: &Value) -> Value {
    // crJSON stores certificate subject at signature.certificateInfo.subject.
    if let Some(subject) = manifest
        .get("signature")
        .and_then(|s| s.get("certificateInfo"))
        .and_then(|ci| ci.get("subject"))
    {
        return filter_subject_fields(subject);
    }
    // Legacy paths for older crJSON formats.
    if let Some(issuer) = manifest
        .get("claimSignature")
        .and_then(|cs| cs.get("issuer"))
    {
        return filter_subject_fields(issuer);
    }
    if let Some(subject) = manifest
        .get("claimSignature")
        .and_then(|cs| cs.get("cert"))
        .and_then(Value::as_array)
        .and_then(|chain| chain.first())
        .and_then(|cert| cert.get("subject"))
    {
        return filter_subject_fields(subject);
    }
    manifest.get("assertedBy").cloned().unwrap_or(Value::Null)
}

/// Filters a certificate subject object to only the identity-relevant fields.
fn filter_subject_fields(subject: &Value) -> Value {
    match subject.as_object() {
        Some(obj) => {
            let filtered: Map<String, Value> = ASSERTED_BY_FIELDS
                .iter()
                .filter_map(|&field| obj.get(field).map(|v| (field.to_string(), v.clone())))
                .collect();
            if filtered.is_empty() {
                Value::Null
            } else {
                Value::Object(filtered)
            }
        }
        None => subject.clone(),
    }
}

pub fn serialize_report(report: &Value, format: OutputFormat) -> Result<String, EvaluatorError> {
    match format {
        OutputFormat::Json => Ok(serde_json::to_string_pretty(report)?),
        OutputFormat::Yaml => Ok(serde_yaml::to_string(report)?),
    }
}

struct EvalState {
    context: Value,
    globals: Value,
    expressions: BTreeMap<String, String>,
    language: String,
    jf: JsonFormula,
    hb: Handlebars<'static>,
}

impl EvalState {
    /// Evaluates a JSON Formula expression string against the current context and globals.
    ///
    /// For no-arg custom functions (`_Name()`), chooses the evaluation context: if the
    /// function body contains `$`, the full context is used; otherwise only `profile` is
    /// used so formulas can reference profile fields directly. Panics during evaluation
    /// are caught and yield `false`; formula errors yield `Null`.
    fn eval_expression(&mut self, expr: &str) -> Value {
        let no_arg_global = Regex::new(r"^\s*(_[A-Za-z0-9_]+)\(\)\s*$").expect("valid regex");
        let eval_context = if let Some(caps) = no_arg_global.captures(expr) {
            let name = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            if let Some(body) = self.expressions.get(name) {
                if body.contains('$') {
                    &self.context
                } else {
                    self.context.get("profile").unwrap_or(&self.context)
                }
            } else {
                &self.context
            }
        } else {
            &self.context
        };

        match catch_unwind(AssertUnwindSafe(|| {
            self.jf
                .search(expr, eval_context, Some(&self.globals), Some("en-US"))
        })) {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => Value::Null,
            Err(_) => Value::Bool(false),
        }
    }

    /// Recursively renders a value for report output. Strings are processed by
    /// `render_string_value` (Handlebars plus `{{ expr "..." }}` evaluation); arrays
    /// and objects are traversed so each element/field is rendered; other types are
    /// returned unchanged.
    fn render_value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(s) => self.render_string_value(s),
            Value::Array(arr) => Value::Array(arr.iter().map(|v| self.render_value(v)).collect()),
            Value::Object(obj) => {
                let mut out = Map::new();
                for (k, v) in obj {
                    out.insert(k.clone(), self.render_value(v));
                }
                Value::Object(out)
            }
            _ => value.clone(),
        }
    }

    /// Renders a single string: evaluates full-string `{{ expr "..." }}` as an expression
    /// (returning the result as-is), then replaces any inline `{{ expr "..." }}` segments
    /// with their evaluated string form, and finally runs the result through Handlebars
    /// with the current context. On Handlebars failure, falls back to `fallback_render`.
    fn render_string_value(&mut self, input: &str) -> Value {
        let full_expr_re =
            Regex::new(r#"(?s)^\s*\{\{\s*expr\s+"(.+?)"\s*\}\}\s*$"#).expect("valid regex");
        if let Some(caps) = full_expr_re.captures(input)
            && let Some(expr) = caps.get(1).map(|m| m.as_str())
        {
            return self.eval_expression(expr);
        }

        let mut rendered = input.to_string();
        let expr_re = Regex::new(r#"\{\{\s*expr\s+"(.+?)"\s*\}\}"#).expect("valid regex");
        rendered = expr_re
            .replace_all(&rendered, |caps: &regex::Captures| {
                let expr = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
                let value = self.eval_expression(expr);
                json_to_inline_string(&value)
            })
            .to_string();

        match self.hb.render_template(&rendered, &self.context) {
            Ok(value) => Value::String(value),
            Err(_) => Value::String(self.fallback_render(&rendered)),
        }
    }

    /// Simple template fallback when Handlebars rendering fails. Replaces `{{ path }}`
    /// tokens by looking up the dot-separated path in the context; missing keys are
    /// shown as `🔴 Missing: path()`. Leaves `{{ expr "..." }}` blocks unchanged so
    /// they can be handled elsewhere or surface as raw text.
    fn fallback_render(&mut self, input: &str) -> String {
        let token_re = Regex::new(r"\{\{\s*([^{}]+?)\s*\}\}").expect("valid regex");
        token_re
            .replace_all(input, |caps: &regex::Captures| {
                let token = caps
                    .get(1)
                    .map(|m| m.as_str().trim())
                    .unwrap_or_default()
                    .to_string();

                if token.starts_with("expr ") {
                    return caps
                        .get(0)
                        .map(|m| m.as_str())
                        .unwrap_or_default()
                        .to_string();
                }

                match lookup_path(&self.context, &token) {
                    Some(v) => json_to_inline_string(v),
                    None => format!("🔴 Missing: {token}()"),
                }
            })
            .to_string()
    }
}

fn select_text_value(value: &Value, expr_value: Option<&Value>, language: &str) -> Value {
    if let Some(obj) = value.as_object() {
        if let Some(selected) = expr_value {
            let key = match selected {
                Value::Bool(b) => b.to_string(),
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Null => "null".to_string(),
                _ => json_to_inline_string(selected),
            };

            if let Some(found) = obj.get(&key) {
                return select_language(found, language);
            }
        }

        return select_language(value, language);
    }

    value.clone()
}

fn select_language(value: &Value, language: &str) -> Value {
    let Some(obj) = value.as_object() else {
        return value.clone();
    };

    if let Some(v) = obj.get(language) {
        return v.clone();
    }
    if let Some(v) = obj.get("en") {
        return v.clone();
    }
    obj.values().next().cloned().unwrap_or(Value::Null)
}

fn lookup_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for segment in path.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

fn json_to_inline_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
        }
    }
}

fn ensure_profile_object(context: &mut Value) {
    if !context.is_object() {
        *context = json!({});
    }
    if let Some(obj) = context.as_object_mut() {
        obj.entry("profile")
            .or_insert_with(|| Value::Object(Map::new()));
    }
}

fn deep_merge(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(dst_map), Value::Object(src_map)) => {
            for (k, v) in src_map {
                if let Some(existing) = dst_map.get_mut(&k) {
                    deep_merge(existing, v);
                } else {
                    dst_map.insert(k, v);
                }
            }
        }
        (dst_slot, src_val) => {
            *dst_slot = src_val;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_full_expr_template_to_non_string() {
        let mut hb = Handlebars::new();
        hb.set_strict_mode(true);
        hb.register_escape_fn(no_escape);
        let mut state = EvalState {
            context: json!({"value": 2, "profile": {}}),
            globals: json!({}),
            expressions: BTreeMap::new(),
            language: "en".to_string(),
            jf: JsonFormula::new(),
            hb,
        };

        let rendered = state.render_value(&Value::String("{{ expr \"1+1\" }}".to_string()));
        assert_eq!(rendered, json!(2));
    }

    #[test]
    fn missing_template_token_has_marker() {
        let mut hb = Handlebars::new();
        hb.set_strict_mode(true);
        hb.register_escape_fn(no_escape);
        let mut state = EvalState {
            context: json!({"profile": {}}),
            globals: json!({}),
            expressions: BTreeMap::new(),
            language: "en".to_string(),
            jf: JsonFormula::new(),
            hb,
        };

        let rendered = state.render_value(&Value::String("Foo {{bar}}".to_string()));
        assert_eq!(rendered, Value::String("Foo 🔴 Missing: bar()".to_string()));
    }

    #[test]
    fn deep_merge_overrides_scalars_and_merges_maps() {
        let mut dst = json!({"a": {"x": 1, "y": 2}, "b": 5});
        let src = json!({"a": {"y": 3, "z": 4}, "b": {"nested": true}});

        deep_merge(&mut dst, src);
        assert_eq!(
            dst,
            json!({"a": {"x": 1, "y": 3, "z": 4}, "b": {"nested": true}})
        );
    }
}
