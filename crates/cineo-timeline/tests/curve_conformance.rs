//! Speed-curve core conformance: the Python reference (`dashboard/timeline/speed_curve.py`)
//! is the ground truth. `rust/fixtures/curve-cases.json` stages, for each case, the inputs and
//! the reference's exact results. This test re-runs `cineo_timeline::speed_curve` and requires
//! byte-exact agreement on every value (positions, speeds, source frames, durations, source maps,
//! key rows, key-shape refusals, average speeds, constant keys).

use std::str::FromStr;

use cineo_timeline::speed_curve::{
    average_speed, check_keys, constant_keys, duration_for, fraction_text, key_rows, offsets,
    position, source_frames, source_map, speed_at, Fract, Key,
};
use num_bigint::BigInt;
use num_rational::Ratio;
use serde_json::Value;

fn parse_fract(text: &str) -> Fract {
    if let Some((num, den)) = text.split_once('/') {
        Ratio::new(BigInt::from_str(num).expect("num"), BigInt::from_str(den).expect("den"))
    } else {
        Ratio::from_integer(BigInt::from_str(text).expect("int"))
    }
}

fn fract_of(value: &Value) -> Fract {
    match value {
        Value::String(text) => parse_fract(text),
        Value::Number(number) => Ratio::from_integer(BigInt::from(number.as_i64().expect("int"))),
        other => Ratio::new(
            BigInt::from(other.get("num").and_then(Value::as_i64).expect("num")),
            BigInt::from(other.get("den").and_then(Value::as_i64).expect("den")),
        ),
    }
}

fn keys_from(values: &[Value]) -> Vec<Key> {
    values
        .iter()
        .map(|key| Key {
            frame: key.get("frame").and_then(Value::as_i64).expect("frame"),
            percent: fract_of(key.get("percent").expect("percent")),
            ease: key.get("ease").and_then(Value::as_str).unwrap_or("linear").to_string(),
        })
        .collect()
}

fn q_of(value: &Value) -> Fract {
    Ratio::new(
        BigInt::from(value.get("num").and_then(Value::as_i64).expect("num")),
        BigInt::from(value.get("den").and_then(Value::as_i64).expect("den")),
    )
}

#[test]
fn speed_curve_core_matches_the_python_reference() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rust/fixtures/curve-cases.json");
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let cases: Vec<Value> = serde_json::from_str(&raw).expect("fixture parses");
    assert_eq!(cases.len(), 106, "fixture has 106 cases");

    for case in &cases {
        let name = case["name"].as_str().unwrap_or("?");
        let kind = case["kind"].as_str().unwrap_or("?");
        let expected = &case["expected"];

        match kind {
            "curve_math" => {
                let keys = keys_from(case["keys"].as_array().expect("keys"));
                let q = q_of(&case["q"]);
                let queries = case["queries"].as_array().expect("queries");
                let positions = expected["positions"].as_array().expect("positions");
                let speeds = expected["speeds"].as_array().expect("speeds");
                for (index, query) in queries.iter().enumerate() {
                    let x = Fract::from_integer(BigInt::from(query.as_i64().expect("query")));
                    let got = fraction_text(&position(&keys, &q, x.clone()));
                    assert_eq!(got, positions[index].as_str().unwrap(), "{name}: position at {query}");
                    let got = fraction_text(&speed_at(&keys, x));
                    assert_eq!(got, speeds[index].as_str().unwrap(), "{name}: speed at {query}");
                }
                let duration = 40_i64;
                assert_eq!(
                    source_frames(&keys, &q, duration) as i64,
                    expected["source_frames"].as_i64().expect("source_frames"),
                    "{name}: source_frames"
                );
                let got = offsets(&keys, &q, 0, 31);
                let want = expected["offsets"].as_array().expect("offsets");
                assert_eq!(got.len(), want.len(), "{name}: offsets length");
                for (index, want) in want.iter().enumerate() {
                    assert_eq!(got[index], want.as_i64().expect("offset"), "{name}: offset {index}");
                }
            }
            "duration_for" => {
                let keys = keys_from(case["keys"].as_array().expect("keys"));
                let q = q_of(&case["q"]);
                let frames = case["frames"].as_i64().expect("frames");
                let got = duration_for(&keys, &q, frames);
                match &expected["duration"] {
                    Value::String(text) => {
                        assert!(text.starts_with("error"), "{name}: unexpected {text}");
                        assert!(got.is_none(), "{name}: expected the hold refusal");
                    }
                    other => {
                        assert_eq!(got, Some(other.as_i64().expect("duration")), "{name}: duration_for");
                    }
                }
            }
            "source_map" | "source_map_slice" => {
                let item = &case["item"];
                let rate = &case["rate"];
                let got = if kind == "source_map" {
                    source_map(item, rate, 0, None)
                } else {
                    source_map(item, rate, case["first"].as_i64().expect("first"), Some(case["count"].as_i64().expect("count")))
                };
                let want = expected["source_map"].as_array().expect("source_map");
                assert_eq!(got.len(), want.len(), "{name}: source_map length");
                for (index, want) in want.iter().enumerate() {
                    assert_eq!(got[index], want.as_i64().expect("source frame"), "{name}: source_map {index}");
                }
            }
            "key_rows" => {
                let item = &case["item"];
                let rate = &case["rate"];
                let got = key_rows(item, rate);
                let want = expected["key_rows"].as_array().expect("key_rows");
                assert_eq!(&got, want, "{name}: key_rows");
            }
            "check_keys" => {
                let got = check_keys(&case["keys"], "keys");
                match &expected["reason"] {
                    Value::Null => assert!(got.is_none(), "{name}: expected valid, got {got:?}"),
                    other => assert_eq!(got.as_deref(), Some(other.as_str().expect("reason")), "{name}: refusal"),
                }
            }
            "average_speed" => {
                let keys = keys_from(case["keys"].as_array().expect("keys"));
                let q = q_of(&case["q"]);
                let duration = case["duration"].as_i64().expect("duration");
                let got = average_speed(&keys, &q, duration);
                assert_eq!(got, expected["average"], "{name}: average_speed");
            }
            "constant_keys" => {
                let got = constant_keys(&case["speed"]);
                let want = expected["keys"].as_array().expect("keys");
                assert_eq!(got.len(), want.len(), "{name}: constant_keys length");
                for (index, want) in want.iter().enumerate() {
                    assert_eq!(got[index].frame, want.get("frame").and_then(Value::as_i64).expect("frame"), "{name}: key {index} frame");
                    assert_eq!(fraction_text(&got[index].percent), want.get("percent").and_then(Value::as_str).expect("percent"), "{name}: key {index} percent");
                    assert_eq!(got[index].ease, want.get("ease").and_then(Value::as_str).expect("ease"), "{name}: key {index} ease");
                }
            }
            other => panic!("{name}: unknown kind {other}"),
        }
    }
}