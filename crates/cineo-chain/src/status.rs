//! What needs redoing: the computed `status` of a chain (`spec §3`), ported
//! from `core/dashboard/chain/status.py`. Never stored.
//!
//! `compute(chain, bindings, take_inputs, shot_fps, readiness)` answers
//! `ready` / `reasons` (why Shoot is not possible now; the route passes the
//! support reasons in `readiness`), `stale` (per take whose `inputs_sha256`
//! differs from now, every difference in plain words) and `marks` (per mark
//! whether the picture it uses no longer matches the mark).

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::document as D;

pub fn base_reasons(chain: &Value) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    if chain.get("guide").is_none_or(Value::is_null) {
        reasons.push("The shot has no guide clip.".to_string());
    }
    let marks: &[Value] = chain
        .get("marks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if marks.is_empty() {
        reasons.push("The shot has no marks.".to_string());
    }
    if chain.get("step").is_none_or(Value::is_null) {
        reasons.push("No video step is set.".to_string());
    }
    for mark in marks {
        if mark.get("picture").is_none_or(Value::is_null) {
            reasons.push(format!(
                "Mark {} has no picture.",
                mark.get("label").and_then(Value::as_str).unwrap_or("")
            ));
        }
    }
    reasons
}

pub fn mark_status(chain: &Value, bindings: &Value, mark: &Value) -> Value {
    let guide = chain.get("guide").filter(|guide| !guide.is_null());
    let picture = mark.get("picture").filter(|value| !value.is_null());
    let base = match guide {
        None => {
            if mark.get("still").is_some_and(|value| !value.is_null()) {
                Some("the guide was removed".to_string())
            } else {
                None
            }
        }
        Some(guide) => {
            if picture
                .and_then(|picture| picture.get("kind"))
                .and_then(Value::as_str)
                == Some("refined")
            {
                let empty = serde_json::Map::new();
                let bound = bindings
                    .as_object()
                    .and_then(|bindings| {
                        bindings.get(mark.get("mark_id").and_then(Value::as_str).unwrap_or(""))
                    })
                    .and_then(Value::as_object)
                    .unwrap_or(&empty);
                let guide_sha = guide.get("sha256").and_then(Value::as_str);
                let bound_guide = bound.get("guide_sha256").filter(|value| !value.is_null());
                if bound_guide
                    .and_then(Value::as_str)
                    .is_some_and(|value| Some(value) != guide_sha)
                {
                    Some("the picture was refined from a still of another guide".to_string())
                } else if let Some(bound_frame) = bound.get("frame").and_then(Value::as_i64) {
                    if bound_frame != mark.get("frame").and_then(Value::as_i64).unwrap_or(0) {
                        Some(format!(
                            "the still was pulled at frame {bound_frame}; the mark is at {}",
                            mark.get("frame").and_then(Value::as_i64).unwrap_or(0)
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else if let Some(still) = mark.get("still").filter(|value| !value.is_null()) {
                let still_guide = still.get("guide_sha256").and_then(Value::as_str);
                let guide_sha = guide.get("sha256").and_then(Value::as_str);
                if still_guide != guide_sha {
                    Some("the still was pulled from another guide".to_string())
                } else if still.get("frame").and_then(Value::as_i64)
                    != mark.get("frame").and_then(Value::as_i64)
                {
                    Some(format!(
                        "the still was pulled at frame {}; the mark is at {}",
                        still.get("frame").and_then(Value::as_i64).unwrap_or(0),
                        mark.get("frame").and_then(Value::as_i64).unwrap_or(0)
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        }
    };
    let mut why = base;
    if why.is_none() {
        if let Some(guide) = guide {
            let frames = guide.get("frames").and_then(Value::as_i64).unwrap_or(0);
            if mark.get("frame").and_then(Value::as_i64).unwrap_or(0) > frames - 1 {
                why = Some(format!(
                    "the mark is past the guide's last frame {}",
                    frames - 1
                ));
            }
        }
    }
    json!({
        "mark_id": mark.get("mark_id").cloned().unwrap_or(Value::Null),
        "picture_stale": why.is_some(),
        "why": why
    })
}

/// Every difference between the inputs a take was shot from and the chain now.
pub fn take_why(before: Option<&Value>, chain: &Value) -> Vec<String> {
    let Some(before) = before else {
        return vec!["the take's inputs were not recorded".to_string()];
    };
    let mut why: Vec<String> = Vec::new();
    let guide_sha = chain.get("guide").and_then(|guide| guide.get("sha256"));
    if before.get("guide_sha256") != guide_sha {
        why.push("guide changed".to_string());
    }
    let then: BTreeMap<String, &Value> = before
        .get("marks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|mark| {
            mark.get("mark_id")
                .and_then(Value::as_str)
                .map(|mark_id| (mark_id.to_string(), mark))
        })
        .collect();
    let marks: &[Value] = chain
        .get("marks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let now: BTreeMap<String, &Value> = marks
        .iter()
        .filter_map(|mark| {
            mark.get("mark_id")
                .and_then(Value::as_str)
                .map(|mark_id| (mark_id.to_string(), mark))
        })
        .collect();
    for mark in marks {
        let label = mark.get("label").and_then(Value::as_str).unwrap_or("");
        let Some(old) = mark
            .get("mark_id")
            .and_then(Value::as_str)
            .and_then(|mark_id| then.get(mark_id))
        else {
            why.push(format!("mark {label} added"));
            continue;
        };
        if old.get("frame") != mark.get("frame") {
            why.push(format!(
                "mark {label} moved {} → {}",
                old.get("frame").and_then(Value::as_i64).unwrap_or(0),
                mark.get("frame").and_then(Value::as_i64).unwrap_or(0)
            ));
        } else if old.get("picture_sha256")
            != mark
                .get("picture")
                .and_then(|picture| picture.get("sha256"))
        {
            let kind = mark
                .get("picture")
                .and_then(|picture| picture.get("kind"))
                .and_then(Value::as_str);
            why.push(if kind == Some("refined") {
                format!("picture of {label} refined")
            } else {
                format!("picture of {label} changed")
            });
        }
    }
    for (mark_id, old) in &then {
        if !now.contains_key(mark_id) {
            why.push(format!(
                "mark {} removed",
                old.get("label").and_then(Value::as_str).unwrap_or("")
            ));
        }
    }
    if before.get("step") != chain.get("step") {
        why.push("step changed".to_string());
    }
    why
}

pub fn compute(
    chain: &Value,
    bindings: &Value,
    take_inputs: &Value,
    shot_fps: i64,
    readiness: &[String],
) -> Value {
    let current = D::inputs_sha256(chain, shot_fps);
    let mut stale = Vec::new();
    for take in chain
        .get("takes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let job_id = take
            .get("studio_job_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if take.get("inputs_sha256").and_then(Value::as_str) != Some(current.as_str()) {
            let before = take_inputs.get(job_id);
            let mut why = take_why(before, chain);
            if why.is_empty() {
                why.push("inputs changed".to_string());
            }
            stale.push(json!({"studio_job_id": job_id, "why": why}));
        }
    }
    let reasons: Vec<String> = readiness.to_vec();
    let marks: Vec<Value> = chain
        .get("marks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|mark| mark_status(chain, bindings, mark))
        .collect();
    json!({
        "ready": reasons.is_empty(),
        "reasons": reasons,
        "stale": stale,
        "marks": marks
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain() -> Value {
        let mut chain = D::new_chain("ch-00000001", "prj_x", "Shot", None, "t", "artist");
        chain["guide"] = json!({"sha256": "a".repeat(64), "frames": 24, "fps": 24.0});
        chain["marks"] = json!([{
            "mark_id": "mk-00000001", "frame": 4, "label": "A",
            "still": {"image_job_id": "imgjob_x", "path": "/tmp/a.png", "sha256": "b".repeat(64),
                      "guide_sha256": "a".repeat(64), "frame": 4},
            "picture": {"image_job_id": "imgjob_x", "path": "/tmp/a.png", "sha256": "b".repeat(64), "kind": "still"}
        }]);
        chain["step"] = json!({"target_id": "minimax-h3-frames-v1", "args": {"prompt": "x"}});
        chain
    }

    #[test]
    fn a_complete_chain_is_ready_and_its_take_is_stale_after_a_move() {
        let mut chain = chain();
        let job = "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        chain["takes"] = json!([{
            "studio_job_id": job,
            "inputs_sha256": D::inputs_sha256(&chain, 24),
            "made_at": "2026-01-01T00:00:00Z",
            "camera": null
        }]);
        let recorded = D::take_record(&chain, 24);
        let take_inputs = json!({
            "studio:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa": recorded
        });
        let status = compute(&chain, &json!({}), &take_inputs, 24, &[]);
        assert_eq!(status["ready"], true);
        assert!(status["stale"].as_array().unwrap().is_empty());
        chain["marks"][0]["frame"] = json!(8);
        let status = compute(&chain, &json!({}), &take_inputs, 24, &[]);
        assert_eq!(status["stale"][0]["studio_job_id"], job);
        assert_eq!(status["stale"][0]["why"][0], "mark A moved 4 → 8");
        assert_eq!(status["marks"][0]["picture_stale"], true);
    }

    #[test]
    fn missing_parts_are_named_plainly() {
        let chain = D::new_chain("ch-00000001", "prj_x", "Shot", None, "t", "artist");
        assert_eq!(
            base_reasons(&chain),
            vec![
                "The shot has no guide clip.",
                "The shot has no marks.",
                "No video step is set."
            ]
        );
    }
}
