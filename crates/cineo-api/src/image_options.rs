//! `/api/image/export/options`: the static picture-export capabilities.

use axum::Json;
use serde_json::{json, Value};

pub async fn export_options() -> Json<Value> {
    Json(json!({
        "schema": "studio.image-export-options/1",
        "request_schema": "studio.image-export-request/1",
        "formats": [
            {"id": "png", "extension": "png", "bit_depths": [8, 16], "quality": false, "default_bit_depth": 8},
            {"id": "jpeg", "extension": "jpg", "bit_depths": [8], "quality": true, "default_bit_depth": 8},
            {"id": "webp", "extension": "webp", "bit_depths": [8], "quality": true, "default_bit_depth": 8, "lossless": true},
            {"id": "tiff", "extension": "tif", "bit_depths": [8, 16], "quality": false, "default_bit_depth": 16}
        ],
        "quality": {"min": 1, "max": 100, "default": 92},
        "size_modes": ["original", "long_edge", "percent"],
        "long_edge": {"min": 16, "max": 16384},
        "percent": {"min": 1, "max": 400},
        "color_profiles": [
            {"id": "srgb", "available": true},
            {"id": "display_p3", "available": false, "reason": "Display P3 needs a P3 profile and a colour conversion; Pillow's colour engine here builds sRGB only"}
        ],
        "metadata": {
            "default": true,
            "recipe_schema": "studio.image-recipe/1",
            "where": {"png": "iTXt studio.image-recipe", "jpeg": "XMP", "webp": "XMP", "tiff": "XMP"}
        },
        "folder": "exports/images",
        "needs_project": true
    }))
}
