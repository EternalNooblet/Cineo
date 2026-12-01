//! `/api/generation/h3/controls`: the H3 Video inspector controls (sampling,
//! LoRAs, performance) with live engine availability, proof, and the
//! scheduler's own noise curve.
//!
//! Ported from `core/dashboard/routes/generation/h3_controls_1.py` and the
//! descriptor/curve rules in `core/dashboard/generation/h3_controls.py`.

use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

pub const TARGET_IDS: [&str; 2] = ["minimax-h3-frames-v1", "minimax-h3-references-v1"];
const H3_FAMILY: &str = "MiniMax H3";
const PINNED_TURBO_LORA: &str = "minimax_h3_turbo_v4_step600_ema_pruned_comfyui.safetensors";
const CURVE_DECIMALS: i32 = 6;
const LATENT_UPSCALER: &str = "minimax_h3_latent_upscaler_3d_fp16.safetensors";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlsBody {
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    steps: Option<i64>,
    #[serde(default)]
    scheduler: Option<String>,
    #[serde(default)]
    sigma_shift_video: Option<f64>,
}

#[derive(Clone, Copy)]
struct Need {
    class_type: &'static str,
    field: Option<&'static str>,
    option: Option<&'static str>,
}

const fn need(
    class_type: &'static str,
    field: Option<&'static str>,
    option: Option<&'static str>,
) -> Need {
    Need {
        class_type,
        field,
        option,
    }
}

fn needs_table() -> Vec<((&'static str, Value), Vec<Need>)> {
    use serde_json::json as j;
    vec![
        (
            ("recipe", j!("sandwich")),
            vec![
                need("SplitSigmas", None, None),
                need("DisableNoise", None, None),
                need(
                    "KSamplerSelect",
                    Some("sampler_name"),
                    Some("dpmpp_3m_sde_gpu"),
                ),
                need("SamplerCustomAdvanced", None, None),
            ],
        ),
        (
            ("recipe", j!("custom")),
            vec![
                need("SplitSigmas", None, None),
                need("DisableNoise", None, None),
                need("SamplerCustomAdvanced", None, None),
            ],
        ),
        (
            ("recipe", j!("fast_0903")),
            vec![
                need("SplitSigmas", None, None),
                need("DisableNoise", None, None),
                need(
                    "KSamplerSelect",
                    Some("sampler_name"),
                    Some("dpmpp_3m_sde_gpu"),
                ),
                need("SamplerCustomAdvanced", None, None),
                need("LTXVSeparateAVLatent", None, None),
                need("LTXVConcatAVLatent", None, None),
                need("ManualSigmas", None, None),
                need(
                    "MinimaxH3LatentUpscaler3D",
                    Some("model_name"),
                    Some(LATENT_UPSCALER),
                ),
            ],
        ),
        (("sigmas", j!(true)), vec![need("ManualSigmas", None, None)]),
        (
            ("loras", j!(true)),
            vec![
                need("LoraLoaderModelOnly", None, None),
                need("H3AdaLNLoRAFix", Some("mode"), Some("port")),
            ],
        ),
        (
            ("attention", j!("comfy_kitchen")),
            vec![need(
                "ModelAttentionBackend",
                Some("attention"),
                Some("comfy kitchen attention"),
            )],
        ),
        (
            ("attention", j!("pytorch")),
            vec![need(
                "ModelAttentionBackend",
                Some("attention"),
                Some("pytorch attention"),
            )],
        ),
        (
            ("attention", j!("sage")),
            vec![
                need(
                    "PathchSageAttentionKJ",
                    Some("sage_attention"),
                    Some("auto"),
                ),
                need("MiniMaxH3MemoryEfficientSageAttentionPatch", None, None),
            ],
        ),
        (
            ("sparse", j!("sla")),
            vec![need(
                "H3SLAAttention",
                Some("dense_backend"),
                Some("comfy_kitchen"),
            )],
        ),
        (
            ("sparse", j!("native")),
            vec![need("BlockSparseAttention", None, None)],
        ),
        (
            ("cache", j!("t8")),
            vec![need("MiniMaxH3BlockCacheT8", None, None)],
        ),
        (
            ("cache", j!("spectrum")),
            vec![need("SpectrumApplyMiniMaxH3", None, None)],
        ),
        (
            ("engine", j!("shark")),
            vec![
                need(
                    "ClownsharKSampler_Beta",
                    Some("sampler_name"),
                    Some("exponential/etdrk2_2s"),
                ),
                need(
                    "ClownsharkChainsampler_Beta",
                    Some("sampler_name"),
                    Some("multistep/res_3m"),
                ),
                need("ClownOptions_ExtraOptions_Beta", None, None),
                need("ConditioningZeroOut", None, None),
            ],
        ),
    ]
}

fn evidence(key: &str, value: &Value) -> Value {
    let rendered = |prompt_id: &str, seconds: f64, note: &str| {
        json!({
            "state": "rendered",
            "prompt_id": prompt_id,
            "date": "2026-10-22",
            "seconds": seconds,
            "output": "960x544 107 frames 24/1 fps, aac 32000 Hz",
            "note": note
        })
    };
    match (key, value.as_str()) {
        ("turbo", _) if value == &json!(true) => rendered(
            "698ca948-07e9-4809-a814-07f3e61ed2a9",
            32.6,
            "turbo off: node 6 removed; mean frame difference to the default take 15.8 (0-255)",
        ),
        ("recipe", Some("sandwich")) => rendered(
            "9c43db86-7078-40cc-9e3e-209c2bc92039",
            32.6,
            "3 SamplerCustomAdvanced (A 3 | B 2 | C 3 of 8 steps); mean frame difference to the default 44.3",
        ),
        ("loras", _) if value == &json!(true) => rendered(
            "95a142d6-d573-4b29-9ee0-6c1e48a7fb41",
            32.5,
            "H3_Motion_BoosterV2 at 0.8 + H3AdaLNLoRAFix port; mean frame difference to the default 8.9",
        ),
        ("attention", Some("sage")) => rendered(
            "60784c87-d95a-432e-822c-ffd071d974d1",
            24.6,
            "PathchSageAttentionKJ auto + MiniMaxH3MemoryEfficientSageAttentionPatch; 21.0 s engine time vs 21.1 s comfy_kitchen",
        ),
        ("attention", Some("comfy_kitchen")) => rendered(
            "d3c73614-f902-4023-b1a2-715301c8c87f",
            24.5,
            "ModelAttentionBackend comfy kitchen attention; mean frame difference to sage 8.2",
        ),
        ("cache", Some("t8")) => rendered(
            "740b7d78-62b7-4236-a601-c8242deac6da",
            32.6,
            "ran, but the cache took 0 of 8 forwards (also 0 of 12 at 12 steps): the take is identical to the default; no speed-up measured at this size",
        ),
        ("count", _) if value == &json!(true) => rendered(
            "f2d206d8-14ae-4fe3-9637-237f6d126f98",
            32.6,
            "count 2: two takes, seeds 4242 and 4243, one batch id; take 2 submitted when take 1 ended",
        ),
        _ => json!({"state": "untested"}),
    }
}

fn defaults(id: &str) -> Value {
    match id {
        "turbo" => json!(true),
        "turbo_strength" => json!(0.8),
        "recipe" => json!("native"),
        "sigmas" | "sparsity" | "attention" => Value::Null,
        "passes" | "loras" => json!([]),
        "sigma_shift_video" => json!(12.0),
        "sigma_shift_audio" => json!(3.0),
        "engine" => json!("native"),
        "sparse" => json!("off"),
        "cache" => json!("none"),
        _ => Value::Null,
    }
}

fn problems_lookup<'a>(
    problems: Option<&'a Map<String, Value>>,
    control: &str,
    value: &Value,
) -> Option<&'a str> {
    let problems = problems?;
    let key = format!(
        "{control}={}",
        serde_json::to_string(value).unwrap_or_default()
    );
    problems.get(&key).and_then(Value::as_str)
}

fn problem_key(control: &str, value: &Value) -> String {
    format!(
        "{control}={}",
        serde_json::to_string(value).unwrap_or_default()
    )
}

fn control_row(
    id: &str,
    section: &str,
    kind: &str,
    label: &str,
    spec: Option<Value>,
    options: Option<Vec<Value>>,
    problems: Option<&Map<String, Value>>,
) -> Value {
    let mut row = json!({
        "id": id,
        "section": section,
        "kind": kind,
        "label": label,
        "default": defaults(id)
    });
    if let Some(values) = options {
        let rows: Vec<Value> = values
            .into_iter()
            .map(|value| {
                let problem = problems_lookup(problems, id, &value);
                let state = if problems.is_none() {
                    "unchecked"
                } else if problem.is_some() {
                    "unavailable"
                } else {
                    "available"
                };
                let mut option = {
                    let evidence_row = evidence(id, &value);
                    json!({
                        "value": value,
                        "state": state,
                        "evidence": evidence_row
                    })
                };
                if let Some(problem) = problem {
                    option["reason"] = Value::String(problem.to_string());
                }
                option
            })
            .collect();
        row["options"] = Value::Array(rows);
    } else if let Some(spec) = spec {
        if let Some(object) = spec.as_object() {
            for (key, value) in object {
                row[key.clone()] = value.clone();
            }
        }
    }
    match id {
        "loras" => {
            let problem = problems_lookup(problems, "loras", &json!(true));
            row["state"] = Value::String(if problems.is_none() {
                "unchecked".to_string()
            } else if problem.is_some() {
                "unavailable".to_string()
            } else {
                "available".to_string()
            });
            if let Some(problem) = problem {
                row["reason"] = Value::String(problem.to_string());
            }
            row["evidence"] = evidence("loras", &json!(true));
        }
        "sigmas" => {
            let problem = problems_lookup(problems, "sigmas", &json!(true));
            row["state"] = Value::String(if problems.is_none() {
                "unchecked".to_string()
            } else if problem.is_some() {
                "unavailable".to_string()
            } else {
                "available".to_string()
            });
            if let Some(problem) = problem {
                row["reason"] = Value::String(problem.to_string());
            }
            row["evidence"] = evidence("sigmas", &json!(true));
        }
        "passes" => {
            row["state"] = Value::String(if problems.is_some() {
                "available".to_string()
            } else {
                "unchecked".to_string()
            });
            row["evidence"] = evidence("passes", &json!(true));
        }
        "turbo" | "turbo_strength" | "sigma_shift_video" | "sigma_shift_audio" | "sparsity" => {
            row["state"] = Value::String(if problems.is_some() {
                "available".to_string()
            } else {
                "unchecked".to_string()
            });
            row["evidence"] = evidence(id, &json!(true));
        }
        _ => {}
    }
    let rendered_option = row
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|rows| {
            rows.iter().any(|option| {
                option.get("evidence").and_then(|value| value.get("state"))
                    == Some(&json!("rendered"))
                    && option.get("value") != Some(&defaults(id))
            })
        });
    let rendered_self =
        row.get("evidence").and_then(|value| value.get("state")) == Some(&json!("rendered"));
    row["proof"] = Value::String(if rendered_option || rendered_self {
        "rendered".to_string()
    } else {
        "untested".to_string()
    });
    row
}

pub fn descriptor(
    problems: Option<&Map<String, Value>>,
    lora_names: Option<&[String]>,
    samplers: Option<&[String]>,
) -> Value {
    let mut controls = Vec::new();
    controls.push(control_row(
        "turbo", "sampling", "boolean", "Turbo", None, None, problems,
    ));
    controls.push(control_row(
        "turbo_strength",
        "sampling",
        "number",
        "Turbo LoRA strength",
        Some(json!({"min": 0.0, "max": 2.0, "step": 0.05})),
        None,
        problems,
    ));
    controls.push(control_row(
        "recipe",
        "sampling",
        "select",
        "Recipe",
        None,
        Some(vec![
            json!("native"),
            json!("sandwich"),
            json!("fast_0903"),
            json!("custom"),
        ]),
        problems,
    ));
    controls.push(control_row(
        "sigmas",
        "sampling",
        "sigma_curve",
        "Noise schedule",
        Some(json!({"min": 0.0, "max": 1.0, "decimals": CURVE_DECIMALS, "schedulers": ["simple", "beta"]})),
        None,
        problems,
    ));
    controls.push(control_row(
        "passes",
        "sampling",
        "pass_list",
        "Passes",
        Some(json!({
            "max": 4,
            "noise": {"min": 0.0, "max": 64.0, "default": 1.0},
            "noise_samplers": [
                "er_sde", "lcm", "dpmpp_3m_sde", "dpmpp_3m_sde_gpu", "dpmpp_2m_sde",
                "dpmpp_2m_sde_gpu", "dpmpp_sde", "dpmpp_sde_gpu", "euler_ancestral",
                "dpmpp_2s_ancestral"
            ],
            "noise_end_samplers": ["lcm"]
        })),
        None,
        problems,
    ));
    controls.push(control_row(
        "sigma_shift_video",
        "sampling",
        "number",
        "Sigma shift video",
        Some(json!({"min": 0.01, "max": 100.0, "step": 0.5})),
        None,
        problems,
    ));
    controls.push(control_row(
        "sigma_shift_audio",
        "sampling",
        "number",
        "Sigma shift audio",
        Some(json!({"min": 0.01, "max": 100.0, "step": 0.5})),
        None,
        problems,
    ));
    controls.push(control_row(
        "engine",
        "sampling",
        "select",
        "Engine",
        None,
        Some(vec![json!("native"), json!("shark")]),
        problems,
    ));
    let loras = control_row(
        "loras",
        "loras",
        "lora_list",
        "LoRAs",
        Some(json!({"max": 8, "strength": {"min": 0.0, "max": 2.0}})),
        None,
        problems,
    );
    let mut loras = loras;
    if let Some(names) = lora_names {
        loras["files"] = json!(names);
    }
    controls.push(loras);
    controls.push(control_row(
        "attention",
        "performance",
        "select",
        "Attention",
        None,
        Some(vec![
            json!("comfy_kitchen"),
            json!("sage"),
            json!("pytorch"),
        ]),
        problems,
    ));
    controls.push(control_row(
        "sparse",
        "performance",
        "select",
        "Sparse",
        None,
        Some(vec![json!("off"), json!("sla"), json!("native")]),
        problems,
    ));
    controls.push(control_row(
        "sparsity",
        "performance",
        "number",
        "Sparsity",
        Some(json!({
            "sla": {"min": 0.6, "max": 0.95, "default": 0.85},
            "native": {"min": 0.0, "max": 4.0, "default": 1.3, "meaning": "sol-attn tau"}
        })),
        None,
        problems,
    ));
    controls.push(control_row(
        "cache",
        "performance",
        "select",
        "Cache",
        None,
        Some(vec![json!("none"), json!("t8"), json!("spectrum")]),
        problems,
    ));
    let mut count = json!({
        "min": 1,
        "max": 8,
        "seed": "seed + index",
        "proof": evidence("count", &json!(true))["state"].clone(),
        "evidence": evidence("count", &json!(true))
    });
    if let Some(samplers) = samplers {
        for control in &mut controls {
            if control.get("id").and_then(Value::as_str) == Some("passes") {
                control["samplers"] = json!(samplers);
            }
        }
    }
    count["proof"] = json!(
        if evidence("count", &json!(true))["state"] == json!("rendered") {
            "rendered"
        } else {
            "untested"
        }
    );
    json!({
        "schema": "studio.h3-controls/1",
        "targets": TARGET_IDS,
        "controls": controls,
        "count": count
    })
}

fn class_problem(need: Need, info: &Map<String, Value>) -> Option<String> {
    let Some(node) = info.get(need.class_type) else {
        return Some(format!("the engine has no {} node", need.class_type));
    };
    let field = need.field?;
    let option = need.option?;
    let merged = {
        let mut merged = Map::new();
        for part in ["required", "optional"] {
            if let Some(section) = node
                .get("input")
                .and_then(|input| input.get(part))
                .and_then(Value::as_object)
            {
                for (name, spec) in section {
                    merged.insert(name.clone(), spec.clone());
                }
            }
        }
        merged
    };
    let Some(spec) = merged.get(field) else {
        return Some(format!("{} does not offer {option}", need.class_type));
    };
    let options = spec_options(spec);
    if options.iter().any(|value| value.as_str() == Some(option)) {
        None
    } else {
        Some(format!("{} does not offer {option}", need.class_type))
    }
}

fn spec_options(spec: &Value) -> Vec<Value> {
    let Some(rows) = spec.as_array() else {
        return Vec::new();
    };
    if let Some(first) = rows.first().and_then(Value::as_array) {
        return first.clone();
    }
    if let Some(values) = rows.get(1).and_then(Value::as_array) {
        return values.clone();
    }
    rows.get(1)
        .and_then(|value| value.get("options"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn live_samplers(info: &Map<String, Value>) -> Option<Vec<String>> {
    let node = info.get("KSamplerSelect")?;
    let spec = node
        .get("input")
        .and_then(|input| input.get("required"))
        .and_then(|required| required.get("sampler_name"))?;
    Some(
        spec_options(spec)
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect(),
    )
}

fn lora_family(state: &AppState, name: &str) -> String {
    let base = crate::image_catalog::models_root(state)
        .map(|root| root.join("loras"))
        .and_then(|root| crate::lora_library::lora_file(&root, name))
        .map(|path| {
            let library = crate::lora_library::LoraLibrary::open(state);
            library
                .local(&path)
                .get("base_model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default();
    let family = crate::lora_library::base_family(&base);
    if family.is_empty() {
        let file = name.rsplit('/').next().unwrap_or(name);
        crate::lora_library::base_family(file)
    } else {
        family
    }
}

struct Live {
    problems: Option<Map<String, Value>>,
    loras: Option<Vec<String>>,
    samplers: Option<Vec<String>>,
}

async fn live(state: &AppState) -> Live {
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let Ok(client) = cineo_generation::ComfyClient::new(&origin) else {
        return Live {
            problems: None,
            loras: None,
            samplers: None,
        };
    };
    let table = needs_table();
    let mut classes: Vec<&str> = Vec::new();
    for (_, needs) in &table {
        for need in needs {
            if !classes.contains(&need.class_type) {
                classes.push(need.class_type);
            }
        }
    }
    classes.sort_unstable();
    let mut info = Map::new();
    for class_type in classes {
        match client.object_info_optional(class_type).await {
            Ok(Some(body)) => {
                if let Some(node) = body.get(class_type) {
                    info.insert(class_type.to_string(), node.clone());
                }
            }
            Ok(None) => {}
            Err(_) => {
                return Live {
                    problems: None,
                    loras: None,
                    samplers: None,
                }
            }
        }
    }
    let Some(mut live_loras) = crate::image_loras::live_names(state).await else {
        return Live {
            problems: None,
            loras: None,
            samplers: None,
        };
    };
    live_loras.retain(|name| {
        lora_family(state, name) == H3_FAMILY
            && name.rsplit('/').next().unwrap_or(name) != PINNED_TURBO_LORA
    });
    let mut problems = Map::new();
    for ((control, value), needs) in &table {
        let problem = needs.iter().find_map(|need| {
            if info.get(need.class_type).is_none() {
                Some(format!("the engine has no {} node", need.class_type))
            } else {
                class_problem(*need, &info)
            }
        });
        problems.insert(
            problem_key(control, value),
            problem.map(Value::String).unwrap_or(Value::Null),
        );
    }
    for key in ["native", "off", "none"] {
        let control = match key {
            "native" => "recipe",
            "off" => "sparse",
            "none" => "cache",
            _ => "",
        };
        problems.insert(format!("{control}=\"{key}\""), Value::Null);
    }
    problems.insert("engine=\"native\"".to_string(), Value::Null);
    let samplers = live_samplers(&info);
    Live {
        problems: Some(problems),
        loras: Some(live_loras),
        samplers,
    }
}

fn py_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor == 0.5 {
        if (floor / 2.0).fract() == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

fn round_decimals(value: f64, decimals: i32) -> f64 {
    let factor = 10_f64.powi(decimals);
    py_round(value * factor) / factor
}

fn flow_sigmas(shift: f64) -> Vec<f64> {
    (1..=1000)
        .map(|i| {
            let t = i as f64 / 1000.0;
            if shift == 1.0 {
                t
            } else {
                shift * t / (1.0 + (shift - 1.0) * t)
            }
        })
        .collect()
}

fn ln_gamma(x: f64) -> f64 {
    const COEFFICIENTS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if x < 0.5 {
        return (std::f64::consts::PI / (std::f64::consts::PI * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let mut a = COEFFICIENTS[0];
    let t = x + 7.5;
    for (index, coefficient) in COEFFICIENTS.iter().enumerate().skip(1) {
        a += coefficient / (x + index as f64);
    }
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + a.ln()
}

fn betainc(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let front =
        (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    if x > (a + 1.0) / (a + b + 2.0) {
        return 1.0 - betainc(b, a, 1.0 - x);
    }
    let tiny = 1e-300;
    let mut c = 1.0;
    let mut d = 1.0 - (a + b) * x / (a + 1.0);
    d = 1.0 / if d.abs() > tiny { d } else { tiny };
    let mut f = d;
    for m in 1..400 {
        let m2 = 2 * m;
        for numerator in [
            m as f64 * (b - m as f64) * x / ((a + m2 as f64 - 1.0) * (a + m2 as f64)),
            -(a + m as f64) * (a + b + m as f64) * x / ((a + m2 as f64) * (a + m2 as f64 + 1.0)),
        ] {
            d = 1.0 + numerator * d;
            d = 1.0 / if d.abs() > tiny { d } else { tiny };
            c = 1.0 + numerator / c;
            c = if c.abs() > tiny { c } else { tiny };
            f *= c * d;
        }
        if (c * d - 1.0).abs() < 1e-16 {
            break;
        }
    }
    front * f / a
}

fn beta_ppf(q: f64, a: f64, b: f64) -> f64 {
    if q <= 0.0 {
        return 0.0;
    }
    if q >= 1.0 {
        return 1.0;
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..200 {
        let mid = (low + high) / 2.0;
        if mid == low || mid == high {
            break;
        }
        if betainc(a, b, mid) < q {
            low = mid;
        } else {
            high = mid;
        }
    }
    (low + high) / 2.0
}

pub fn sigma_curve(scheduler: &str, steps: i64, shift: f64) -> Result<Vec<f64>, String> {
    if !matches!(scheduler, "simple" | "beta") {
        return Err("scheduler must be one of simple, beta".to_string());
    }
    if !(1..=100).contains(&steps) {
        return Err("steps must be a whole number from 1 to 100".to_string());
    }
    if !(0.01..=100.0).contains(&shift) || !shift.is_finite() {
        return Err("sigma_shift_video must be a number from 0.01 to 100".to_string());
    }
    let sigmas = flow_sigmas(shift);
    let mut out: Vec<f64> = Vec::new();
    if scheduler == "simple" {
        let scale = sigmas.len() as f64 / steps as f64;
        for x in 0..steps {
            let index = -(1 + (x as f64 * scale) as i64);
            let resolved = if index < 0 {
                sigmas.len().saturating_sub((-index) as usize)
            } else {
                index as usize
            };
            out.push(sigmas[resolved.min(sigmas.len() - 1)]);
        }
    } else {
        let mut last = -1_i64;
        for x in 0..steps {
            let t = py_round(
                beta_ppf(1.0 - x as f64 / steps as f64, 0.6, 0.6) * (sigmas.len() - 1) as f64,
            ) as i64;
            if t != last {
                out.push(sigmas[t.clamp(0, sigmas.len() as i64 - 1) as usize]);
            }
            last = t;
        }
    }
    Ok(out
        .into_iter()
        .map(|value| round_decimals(value, CURVE_DECIMALS))
        .chain(std::iter::once(0.0))
        .collect())
}

pub async fn controls(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ControlsBody>,
) -> Json<Value> {
    if let Some(target) = body.target_id.as_deref() {
        if !TARGET_IDS.contains(&target) {
            return Json(json!({
                "error": "Generation request is invalid",
                "reason_code": "invalid_request"
            }));
        }
    }
    if body.steps.is_some() != body.scheduler.is_some() {
        return Json(json!({
            "error": "The curve needs steps and scheduler together",
            "reason_code": "invalid_request",
            "expected": {"steps": "1-100", "scheduler": "simple|beta", "sigma_shift_video": "optional, 0.01-100 (12)"}
        }));
    }
    if let Some(steps) = body.steps {
        if !(1..=100).contains(&steps) {
            return Json(json!({
                "error": "steps must be a whole number from 1 to 100",
                "reason_code": "invalid_request"
            }));
        }
    }
    if let Some(shift) = body.sigma_shift_video {
        if !shift.is_finite() || !(0.01..=100.0).contains(&shift) {
            return Json(json!({
                "error": "sigma_shift_video must be a number from 0.01 to 100",
                "reason_code": "invalid_request"
            }));
        }
    }
    let live = live(&state).await;
    let mut answer = descriptor(
        live.problems.as_ref(),
        live.loras.as_deref(),
        live.samplers.as_deref(),
    );
    answer["engine"] = Value::String(if live.problems.is_none() {
        "unchecked".to_string()
    } else {
        "checked".to_string()
    });
    if let (Some(steps), Some(scheduler)) = (body.steps, body.scheduler.as_deref()) {
        let shift = body.sigma_shift_video.unwrap_or(12.0);
        match sigma_curve(scheduler, steps, shift) {
            Ok(sigmas) => {
                answer["curve"] = json!({
                    "steps": steps,
                    "scheduler": scheduler,
                    "sigma_shift_video": shift,
                    "sigmas": sigmas
                });
            }
            Err(message) => {
                return Json(json!({"error": message, "reason_code": "invalid_request"}));
            }
        }
    }
    Json(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_curve_matches_the_pinned_scheduler() {
        assert_eq!(
            sigma_curve("simple", 8, 12.0).unwrap(),
            vec![1.0, 0.988235, 0.972973, 0.952381, 0.923077, 0.878049, 0.8, 0.631579, 0.0]
        );
    }

    #[test]
    fn beta_curve_matches_the_pinned_scheduler() {
        assert_eq!(
            sigma_curve("beta", 8, 12.0).unwrap(),
            vec![1.0, 0.994988, 0.982512, 0.960745, 0.92336, 0.855292, 0.720733, 0.424908, 0.0]
        );
    }
}
