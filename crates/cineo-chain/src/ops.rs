//! The apply verbs of `studio.shot-chain/1`, ported from
//! `core/dashboard/chain/ops.py`. Pure: every effect comes in through `Env`.

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use crate::document as D;

pub const VERBS: &[&str] = &[
    "create",
    "set_guide",
    "clear_guide",
    "add_mark",
    "move_mark",
    "rename_mark",
    "remove_mark",
    "bind_picture",
    "unbind_picture",
    "set_step",
];

/// The four effects a route supplies.
pub trait Env {
    fn probe_guide(&self, path: &str, approved_roots: &[String]) -> Result<Value, D::ChainError>;
    fn pull_still(&self, guide: &Value, frame: i64) -> Result<Value, D::ChainError>;
    fn kept_picture(&self, image_job_id: &str) -> Result<Value, D::ChainError>;
    fn check_step(&self, target_id: &str, args: &Value) -> Result<Value, D::ChainError>;
}

fn bad(index: usize, message: &str) -> D::ChainError {
    D::ChainError::at("invalid_op", &format!("ops[{index}]: {message}"), index)
}

fn bad_code(index: usize, message: &str, code: &str) -> D::ChainError {
    D::ChainError::at(code, &format!("ops[{index}]: {message}"), index)
}

fn required(op: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match op {
        "create" => (&["label"], &["shot_id"]),
        "set_guide" => (&["path", "approved_roots"], &[]),
        "clear_guide" => (&[], &[]),
        "add_mark" => (&["frame", "label"], &[]),
        "move_mark" => (&["mark_id", "frame"], &[]),
        "rename_mark" => (&["mark_id", "label"], &[]),
        "remove_mark" => (&["mark_id"], &[]),
        "bind_picture" => (&["mark_id", "image_job_id"], &[]),
        "unbind_picture" => (&["mark_id"], &[]),
        "set_step" => (&["target_id", "args"], &[]),
        _ => (&[], &[]),
    }
}

pub fn check_ops(ops: &[Value], creating: bool) -> Result<(), D::ChainError> {
    if ops.is_empty() {
        return Err(D::ChainError::new(
            "invalid_op",
            "ops must be a non-empty list",
        ));
    }
    if creating
        && ops
            .first()
            .and_then(|op| op.get("op"))
            .and_then(Value::as_str)
            != Some("create")
    {
        return Err(D::ChainError::at(
            "invalid_op",
            "an apply without chain_id starts with create",
            0,
        ));
    }
    for (index, op) in ops.iter().enumerate() {
        let Some(name) = op
            .get("op")
            .and_then(Value::as_str)
            .filter(|name| VERBS.contains(name))
        else {
            return Err(bad(
                index,
                &format!("op must be one of {}", VERBS.join(", ")),
            ));
        };
        let (need, may) = required(name);
        let Some(object) = op.as_object() else {
            return Err(bad(
                index,
                &format!("op must be one of {}", VERBS.join(", ")),
            ));
        };
        let names: BTreeSet<&str> = object
            .keys()
            .map(String::as_str)
            .filter(|key| *key != "op")
            .collect();
        let missing: Vec<&str> = need
            .iter()
            .copied()
            .filter(|key| !names.contains(key))
            .collect();
        if !missing.is_empty() {
            return Err(bad(index, &format!("{name} needs {}", missing.join(", "))));
        }
        let extra: Vec<&str> = names
            .iter()
            .copied()
            .filter(|key| !need.contains(key) && !may.contains(key))
            .collect();
        if !extra.is_empty() {
            return Err(bad(
                index,
                &format!("{name} does not take {}", extra.join(", ")),
            ));
        }
        if name == "create" && (index != 0 || !creating) {
            return Err(bad(
                index,
                "create must be the first op of an apply without chain_id",
            ));
        }
    }
    Ok(())
}

fn mark_position(
    chain: &Value,
    mark_id: Option<&str>,
    index: usize,
) -> Result<usize, D::ChainError> {
    let marks = chain.get("marks").and_then(Value::as_array);
    marks
        .and_then(|marks| {
            marks
                .iter()
                .position(|mark| mark.get("mark_id").and_then(Value::as_str) == mark_id)
        })
        .ok_or_else(|| {
            bad_code(
                index,
                &format!("no mark {mark_id:?} in this chain"),
                "mark_unknown",
            )
        })
}

fn label(value: Option<&Value>, index: usize, field: &str) -> Result<String, D::ChainError> {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() && text.len() <= D::LABEL_MAX => {
            Ok(text.trim().to_string())
        }
        _ => Err(bad(
            index,
            &format!("{field} must be text of 1 to {} characters", D::LABEL_MAX),
        )),
    }
}

fn frame(
    chain: &Value,
    value: Option<&Value>,
    index: usize,
    ignore: Option<&str>,
) -> Result<i64, D::ChainError> {
    let Some(Value::Number(number)) = value else {
        return Err(bad(index, "frame must be a whole number from 0"));
    };
    let Some(value) = number.as_i64().filter(|value| *value >= 0) else {
        return Err(bad(index, "frame must be a whole number from 0"));
    };
    let Some(guide) = chain.get("guide").filter(|guide| !guide.is_null()) else {
        return Err(bad_code(
            index,
            "the chain has no guide clip (set_guide)",
            "no_guide",
        ));
    };
    let frames = guide.get("frames").and_then(Value::as_i64).unwrap_or(0);
    if value > frames - 1 {
        return Err(bad_code(
            index,
            &format!(
                "frame {value} is outside the guide (frames 0 to {})",
                frames - 1
            ),
            "frame_outside_guide",
        ));
    }
    if let Some(marks) = chain.get("marks").and_then(Value::as_array) {
        for mark in marks {
            if mark.get("frame").and_then(Value::as_i64) == Some(value)
                && mark.get("mark_id").and_then(Value::as_str) != ignore
            {
                return Err(bad_code(
                    index,
                    &format!(
                        "mark {} is already at frame {value}",
                        mark.get("label").and_then(Value::as_str).unwrap_or("")
                    ),
                    "mark_frame_taken",
                ));
            }
        }
    }
    Ok(value)
}

fn still(env: &dyn Env, guide: &Value, frame: i64, index: usize) -> Result<Value, D::ChainError> {
    let pulled = env
        .pull_still(guide, frame)
        .map_err(|error| bad_code(index, &error.message, &error.code))?;
    Ok(json!({
        "image_job_id": pulled.get("image_job_id").cloned().unwrap_or(Value::Null),
        "path": pulled.get("path").cloned().unwrap_or(Value::Null),
        "sha256": pulled.get("sha256").cloned().unwrap_or(Value::Null),
        "guide_sha256": guide.get("sha256").cloned().unwrap_or(Value::Null),
        "frame": frame
    }))
}

fn picture_of_still(still: &Value) -> Value {
    json!({
        "image_job_id": still.get("image_job_id").cloned().unwrap_or(Value::Null),
        "path": still.get("path").cloned().unwrap_or(Value::Null),
        "sha256": still.get("sha256").cloned().unwrap_or(Value::Null),
        "kind": "still"
    })
}

fn mark_bindings(bindings: &Value) -> Map<String, Value> {
    bindings.as_object().cloned().unwrap_or_default()
}

/// Apply the ops to one chain, atomically: a refusal returns no changes.
pub fn apply(
    chain: &Value,
    bindings: &Value,
    ops: &[Value],
    env: &dyn Env,
) -> Result<(Value, Value, Vec<Value>), D::ChainError> {
    let mut chain = chain.clone();
    let mut bindings = mark_bindings(bindings);
    let mut results: Vec<Value> = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        let name = op
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut result = json!({"op": name});
        match name.as_str() {
            "create" => {
                let value = label(op.get("label"), index, "label")?;
                chain["label"] = Value::String(value);
                if let Some(shot) = op.get("shot_id").filter(|value| !value.is_null()) {
                    let Some(shot) = shot.as_str().filter(|shot| D::valid_shot_id(shot)) else {
                        return Err(bad(index, "shot_id must be sh- and 8 hex digits"));
                    };
                    chain["shot_id"] = Value::String(shot.to_string());
                } else {
                    chain["shot_id"] = Value::Null;
                }
                result["chain_id"] = chain.get("chain_id").cloned().unwrap_or(Value::Null);
            }
            "set_guide" => {
                let path = op.get("path").and_then(Value::as_str);
                let roots = op.get("approved_roots").and_then(Value::as_array);
                let roots_valid =
                    roots.is_some_and(|roots| roots.iter().all(|root| root.is_string()));
                if path.is_none_or(|path| path.trim().is_empty()) || !roots_valid {
                    return Err(bad(
                        index,
                        "set_guide needs path (text) and approved_roots (list of folders)",
                    ));
                }
                let roots: Vec<String> = roots
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect();
                let guide = env
                    .probe_guide(path.unwrap_or_default(), &roots)
                    .map_err(|error| bad_code(index, &error.message, &error.code))?;
                chain["guide"] = guide;
                result["guide"] = json!({
                    "media_id": chain["guide"].get("media_id").cloned().unwrap_or(Value::Null),
                    "fps": chain["guide"].get("fps").cloned().unwrap_or(Value::Null),
                    "frames": chain["guide"].get("frames").cloned().unwrap_or(Value::Null)
                });
            }
            "clear_guide" => {
                chain["guide"] = Value::Null;
            }
            "add_mark" => {
                let at = frame(&chain, op.get("frame"), index, None)?;
                let taken: BTreeSet<String> = chain
                    .get("marks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|mark| mark.get("mark_id").and_then(Value::as_str))
                    .map(ToString::to_string)
                    .collect();
                let mark_id = D::new_mark_id(&taken);
                let count = chain
                    .get("marks")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                if count >= D::MAX_MARKS {
                    return Err(bad(
                        index,
                        &format!("a chain holds at most {} marks", D::MAX_MARKS),
                    ));
                }
                let guide = chain.get("guide").cloned().unwrap_or(Value::Null);
                let pulled = still(env, &guide, at, index)?;
                let mut marks = chain
                    .get("marks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                marks.push(json!({
                    "mark_id": mark_id,
                    "frame": at,
                    "label": label(op.get("label"), index, "label")?,
                    "still": pulled.clone(),
                    "picture": picture_of_still(&pulled)
                }));
                marks.sort_by_key(|mark| mark.get("frame").and_then(Value::as_i64).unwrap_or(0));
                chain["marks"] = Value::Array(marks);
                result["mark_id"] = Value::String(mark_id);
                result["still"] = pulled.get("image_job_id").cloned().unwrap_or(Value::Null);
            }
            "move_mark" => {
                let position =
                    mark_position(&chain, op.get("mark_id").and_then(Value::as_str), index)?;
                let mark_id = chain["marks"][position]
                    .get("mark_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let at = frame(&chain, op.get("frame"), index, Some(&mark_id))?;
                chain["marks"][position]["frame"] = Value::from(at);
                let guide = chain.get("guide").cloned().unwrap_or(Value::Null);
                let pulled = still(env, &guide, at, index)?;
                chain["marks"][position]["still"] = pulled.clone();
                let picture_null = chain["marks"][position]
                    .get("picture")
                    .is_none_or(Value::is_null);
                let picture_still = chain["marks"][position]
                    .get("picture")
                    .and_then(|picture| picture.get("kind"))
                    .and_then(Value::as_str)
                    == Some("still");
                if picture_null || picture_still {
                    chain["marks"][position]["picture"] = picture_of_still(&pulled);
                }
                let mut marks = chain
                    .get("marks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                marks.sort_by_key(|mark| mark.get("frame").and_then(Value::as_i64).unwrap_or(0));
                chain["marks"] = Value::Array(marks);
                result["mark_id"] = Value::String(mark_id);
                result["still"] = pulled.get("image_job_id").cloned().unwrap_or(Value::Null);
            }
            "rename_mark" => {
                let position =
                    mark_position(&chain, op.get("mark_id").and_then(Value::as_str), index)?;
                chain["marks"][position]["label"] =
                    Value::String(label(op.get("label"), index, "label")?);
            }
            "remove_mark" => {
                let position =
                    mark_position(&chain, op.get("mark_id").and_then(Value::as_str), index)?;
                let mark_id = chain["marks"][position]
                    .get("mark_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(marks) = chain.get_mut("marks").and_then(Value::as_array_mut) {
                    marks.remove(position);
                }
                bindings.remove(&mark_id);
            }
            "bind_picture" => {
                let position =
                    mark_position(&chain, op.get("mark_id").and_then(Value::as_str), index)?;
                let job = op
                    .get("image_job_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !D::valid_image_job_id(job) {
                    return Err(bad(index, "image_job_id must be imgjob_ and 32 hex digits"));
                }
                let picture = env
                    .kept_picture(job)
                    .map_err(|error| bad_code(index, &error.message, &error.code))?;
                let mark_id = chain["marks"][position]
                    .get("mark_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                chain["marks"][position]["picture"] = json!({
                    "image_job_id": picture.get("image_job_id").cloned().unwrap_or(Value::Null),
                    "path": picture.get("path").cloned().unwrap_or(Value::Null),
                    "sha256": picture.get("sha256").cloned().unwrap_or(Value::Null),
                    "kind": "refined"
                });
                let still = chain["marks"][position]
                    .get("still")
                    .cloned()
                    .unwrap_or(Value::Null);
                let still = still.as_object().cloned().unwrap_or_default();
                bindings.insert(
                    mark_id,
                    json!({
                        "frame": chain["marks"][position].get("frame").cloned().unwrap_or(Value::Null),
                        "guide_sha256": still.get("guide_sha256").cloned().unwrap_or(Value::Null),
                        "still_sha256": still.get("sha256").cloned().unwrap_or(Value::Null)
                    }),
                );
            }
            "unbind_picture" => {
                let position =
                    mark_position(&chain, op.get("mark_id").and_then(Value::as_str), index)?;
                let mark_id = chain["marks"][position]
                    .get("mark_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let still = chain["marks"][position]
                    .get("still")
                    .filter(|value| !value.is_null())
                    .cloned();
                chain["marks"][position]["picture"] =
                    still.as_ref().map(picture_of_still).unwrap_or(Value::Null);
                bindings.remove(&mark_id);
            }
            "set_step" => {
                let Some(target_id) = op.get("target_id").and_then(Value::as_str) else {
                    return Err(bad(
                        index,
                        "set_step needs target_id (text) and args (object)",
                    ));
                };
                let Some(args) = op.get("args").filter(|value| value.is_object()) else {
                    return Err(bad(
                        index,
                        "set_step needs target_id (text) and args (object)",
                    ));
                };
                let checked = env
                    .check_step(target_id, args)
                    .map_err(|error| bad_code(index, &error.message, &error.code))?;
                chain["step"] = json!({"target_id": target_id, "args": checked});
            }
            _ => unreachable!("check_ops admits only known verbs"),
        }
        results.push(result);
    }
    Ok((chain, Value::Object(bindings), results))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;

    impl Env for Fake {
        fn probe_guide(&self, path: &str, _roots: &[String]) -> Result<Value, D::ChainError> {
            if path == "missing.mp4" {
                return Err(D::ChainError::new("guide_unreadable", "not a video"));
            }
            Ok(json!({
                "path": path,
                "media_id": format!("file:{}", "a".repeat(64)),
                "sha256": "a".repeat(64),
                "fps": 24.0,
                "frames": 48,
                "width": 640,
                "height": 360,
                "label": "Guide"
            }))
        }

        fn pull_still(&self, _guide: &Value, frame: i64) -> Result<Value, D::ChainError> {
            Ok(json!({
                "image_job_id": format!("imgjob_{}", format!("{:032x}", frame + 1)),
                "path": format!("/tmp/still-{frame}.png"),
                "sha256": "b".repeat(64)
            }))
        }

        fn kept_picture(&self, job: &str) -> Result<Value, D::ChainError> {
            Ok(json!({"image_job_id": job, "path": "/tmp/kept.png", "sha256": "c".repeat(64)}))
        }

        fn check_step(&self, target: &str, args: &Value) -> Result<Value, D::ChainError> {
            if target != "minimax-h3-frames-v1" {
                return Err(D::ChainError::new("step_unknown", "unknown"));
            }
            Ok(args.clone())
        }
    }

    fn fresh() -> Value {
        D::new_chain("ch-00000001", "prj_x", "Shot", None, "t", "artist")
    }

    #[test]
    fn create_guide_mark_apply_keeps_a_clean_document() {
        let ops = vec![
            json!({"op": "create", "label": "Shot"}),
            json!({"op": "set_guide", "path": "guide.mp4", "approved_roots": ["/tmp"]}),
            json!({"op": "add_mark", "frame": 12, "label": "A"}),
            json!({"op": "add_mark", "frame": 0, "label": "B"}),
        ];
        check_ops(&ops, true).unwrap();
        let (chain, _bindings, results) = apply(&fresh(), &json!({}), &ops, &Fake).unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(chain["marks"][0]["frame"], 0);
        assert_eq!(chain["marks"][1]["frame"], 12);
        D::check_chain(&chain, "prj_x").unwrap();
    }

    #[test]
    fn duplicate_frame_is_refused_with_its_op_index() {
        let guide = json!({"frames": 48});
        let mut chain = fresh();
        chain["guide"] = guide;
        chain["marks"] = json!([
            {"mark_id": "mk-00000001", "frame": 4, "label": "A", "still": null, "picture": null}
        ]);
        let ops = vec![json!({"op": "add_mark", "frame": 4, "label": "B"})];
        let error = apply(&chain, &json!({}), &ops, &Fake).unwrap_err();
        assert_eq!(error.code, "mark_frame_taken");
        assert_eq!(error.op_index, Some(0));
    }

    #[test]
    fn create_is_only_valid_without_a_chain_id() {
        let ops = vec![json!({"op": "create", "label": "Shot"})];
        assert!(check_ops(&ops, false).is_err());
        let ops = vec![json!({"op": "rename_mark", "mark_id": "mk-00000001", "label": "x"})];
        assert!(check_ops(&ops, true).is_err());
    }
}
