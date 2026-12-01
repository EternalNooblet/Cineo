use std::path::PathBuf;

use cineo_comfy::{load_workflow, pointer_get};
use serde_json::{json, Map};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../core/dashboard/workflows")
}

#[test]
fn qwen_slot_manifest_compiles_and_keeps_the_image_output() {
    let workflow = load_workflow(&root().join("qwen-image-2.1-create-pe-v3-v2")).unwrap();
    let mut values = Map::new();
    values.insert("seed".into(), json!(7));
    values.insert("steps".into(), json!(8));
    values.insert("cfg".into(), json!(1.0));
    let compiled = workflow.compile(&values).unwrap();
    assert_eq!(compiled.output_key, "image");
    assert_eq!(compiled.output_node, "477");
    assert_eq!(pointer_get(&compiled.graph, "/487/inputs/seed").unwrap(), 7);
    assert_eq!(
        pointer_get(&compiled.graph, "/487/inputs/steps").unwrap(),
        8
    );
    assert_eq!(
        pointer_get(&compiled.graph, "/482/inputs/unet_name").unwrap(),
        "qwen_image_2.1_int8_convrot.safetensors"
    );
}

#[test]
fn legacy_manifest_applies_fixed_assertions_models_and_pointers() {
    let workflow = load_workflow(&root().join("krea2-turbo-t2i-create")).unwrap();
    let mut values = Map::new();
    values.insert("prompt".into(), json!("a harbour at dusk"));
    values.insert("width".into(), json!(1024));
    values.insert("height".into(), json!(768));
    values.insert("seed".into(), json!(11));
    let compiled = workflow.compile(&values).unwrap();
    assert_eq!(compiled.output_node, "167");
    assert_eq!(
        pointer_get(&compiled.graph, "/35/inputs/text").unwrap(),
        "a harbour at dusk"
    );
    assert_eq!(
        pointer_get(&compiled.graph, "/37/inputs/width").unwrap(),
        1024
    );
    assert_eq!(
        pointer_get(&compiled.graph, "/37/inputs/height").unwrap(),
        768
    );
    assert_eq!(pointer_get(&compiled.graph, "/38/inputs/seed").unwrap(), 11);
    assert_eq!(
        pointer_get(&compiled.graph, "/289/inputs/unet_name").unwrap(),
        "krea2_turbo_int8_convrot.safetensors"
    );
}

#[test]
fn unknown_controls_are_refused() {
    let workflow = load_workflow(&root().join("qwen-image-2.1-create-pe-v3-v2")).unwrap();
    let mut values = Map::new();
    values.insert("not_a_control".into(), json!(1));
    assert!(workflow.compile(&values).is_err());
}

#[test]
fn slot_types_are_checked() {
    let workflow = load_workflow(&root().join("qwen-image-2.1-create-pe-v3-v2")).unwrap();
    let mut values = Map::new();
    values.insert("seed".into(), json!("seven"));
    assert!(workflow.compile(&values).is_err());
}
