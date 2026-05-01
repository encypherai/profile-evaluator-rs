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

use std::fs;
use std::path::Path;

use profile_evaluator_rs::{evaluate_rubric_signals, load_profile};
use serde_json::Value;

const RUBRICS_DIR: &str = "../../testfiles/rubrics";
const GOLDENS_DIR: &str = "../../testfiles/rubrics/goldens";

/// Helper: load signals rubric + crJSON, evaluate signals, compare to golden.
fn run_signals_golden(scenario_name: &str) {
    let rubric_path = Path::new(RUBRICS_DIR).join("asset-rubric-signals-local.yml");
    let crjson_path = Path::new(GOLDENS_DIR).join(format!("{}.json", scenario_name));
    let golden_path = Path::new(GOLDENS_DIR).join(format!("{}.signals.json", scenario_name));

    if !crjson_path.exists() || !golden_path.exists() {
        panic!(
            "Missing test fixture: crjson={} golden={}",
            crjson_path.display(),
            golden_path.display()
        );
    }

    let profile = load_profile(&rubric_path).expect("signals rubric should load");
    let crjson: Value =
        serde_json::from_str(&fs::read_to_string(&crjson_path).expect("read crjson"))
            .expect("parse crjson");

    let result =
        evaluate_rubric_signals(&profile, &crjson).expect("signals evaluation should work");

    let golden: Value =
        serde_json::from_str(&fs::read_to_string(&golden_path).expect("read golden"))
            .expect("parse golden");

    // Compare rubricName and rubricVersion.
    assert_eq!(
        result.get("rubricName"),
        golden.get("rubricName"),
        "rubricName mismatch for {scenario_name}"
    );
    assert_eq!(
        result.get("rubricVersion"),
        golden.get("rubricVersion"),
        "rubricVersion mismatch for {scenario_name}"
    );

    // Compare manifests array length.
    let result_manifests = result.get("manifests").and_then(Value::as_array);
    let golden_manifests = golden.get("manifests").and_then(Value::as_array);
    assert_eq!(
        result_manifests.map(|a| a.len()),
        golden_manifests.map(|a| a.len()),
        "manifests count mismatch for {scenario_name}"
    );

    let result_manifests = result_manifests.unwrap();
    let golden_manifests = golden_manifests.unwrap();

    for (i, (rm, gm)) in result_manifests
        .iter()
        .zip(golden_manifests.iter())
        .enumerate()
    {
        // Compare assertedBy.
        assert_eq!(
            rm.get("assertedBy"),
            gm.get("assertedBy"),
            "assertedBy mismatch for {scenario_name} manifest[{i}]"
        );

        // Compare mimeType.
        assert_eq!(
            rm.get("mimeType"),
            gm.get("mimeType"),
            "mimeType mismatch for {scenario_name} manifest[{i}]"
        );

        // Compare allActionsIncluded.
        assert_eq!(
            rm.get("allActionsIncluded"),
            gm.get("allActionsIncluded"),
            "allActionsIncluded mismatch for {scenario_name} manifest[{i}]"
        );

        // Compare ingredients (order matters).
        assert_eq!(
            rm.get("ingredients"),
            gm.get("ingredients"),
            "ingredients mismatch for {scenario_name} manifest[{i}]"
        );

        // Compare trait sets (order-independent).
        let result_inceptions = extract_trait_set(rm, "localInceptions");
        let golden_inceptions = extract_trait_set(gm, "localInceptions");
        assert_eq!(
            result_inceptions, golden_inceptions,
            "localInceptions mismatch for {scenario_name} manifest[{i}]\n  result: {result_inceptions:?}\n  golden: {golden_inceptions:?}"
        );

        let result_transformations = extract_trait_set(rm, "localTransformations");
        let golden_transformations = extract_trait_set(gm, "localTransformations");
        assert_eq!(
            result_transformations, golden_transformations,
            "localTransformations mismatch for {scenario_name} manifest[{i}]\n  result: {result_transformations:?}\n  golden: {golden_transformations:?}"
        );
    }
}

/// Extracts sorted trait names from a signals manifest's inception/transformation array.
fn extract_trait_set(manifest_result: &Value, field: &str) -> Vec<String> {
    let mut traits: Vec<String> = manifest_result
        .get(field)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|entry| entry.get("trait").and_then(Value::as_str).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    traits.sort();
    traits
}

// One test per golden scenario for clear failure attribution.

#[test]
fn signals_golden_audio_mixed_with_genai() {
    run_signals_golden("audio-mixed-with-genai");
}

#[test]
fn signals_golden_capture() {
    run_signals_golden("capture");
}

#[test]
fn signals_golden_capture_ai_and_non_ai_edits() {
    run_signals_golden("capture-ai-and-non-ai-edits");
}

#[test]
fn signals_golden_capture_crop() {
    run_signals_golden("capture-crop");
}

#[test]
fn signals_golden_capture_non_ai_then_ai_edits() {
    run_signals_golden("capture-non-ai-then-ai-edits");
}

#[test]
fn signals_golden_capture_panorama() {
    run_signals_golden("capture-panorama");
}

#[test]
fn signals_golden_capture_portrait() {
    run_signals_golden("capture-portrait");
}

#[test]
fn signals_golden_capture_pro_res_zoom() {
    run_signals_golden("capture-proResZoom");
}

#[test]
fn signals_golden_capture2genai() {
    run_signals_golden("capture2genai");
}

#[test]
fn signals_golden_capture2genai2v() {
    run_signals_golden("capture2genai2v");
}

#[test]
fn signals_golden_gathered_assertions_test() {
    run_signals_golden("gathered-assertions-test");
}

#[test]
fn signals_golden_i2v() {
    run_signals_golden("i2v");
}

#[test]
fn signals_golden_ii2i() {
    run_signals_golden("ii2i");
}

#[test]
fn signals_golden_r2i_unknown_provenance() {
    run_signals_golden("r2i-unknownProvenance");
}

#[test]
fn signals_golden_t2i_gemini() {
    run_signals_golden("t2i-gemini");
}

#[test]
fn signals_golden_t2i_openai() {
    run_signals_golden("t2i-openai");
}

#[test]
fn signals_golden_t2i_plus() {
    run_signals_golden("t2i-plus");
}

#[test]
fn signals_golden_t2i2v() {
    run_signals_golden("t2i2v");
}
