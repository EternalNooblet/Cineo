//! Gap-6 numerical cross-check against the Python reference. Set
//! `CINEO_SKY_CHECK_DIR` (e.g. `/tmp/opencode/sky_check`) and run
//! `cargo test -p cineo-media --test sky_cross`; the test writes the Rust
//! side of every staged case into `<dir>/rust_out` and
//! `/tmp/opencode/sky_compare.py` checks the two sides agree byte for byte.
//! Without the variable the test is a no-op (the cases are synthetic).

use std::path::Path;

use image::GenericImageView;

#[test]
fn sky_reference_cross_check() {
    let dir = match std::env::var("CINEO_SKY_CHECK_DIR") {
        Ok(dir) => dir,
        Err(_) => return,
    };
    let cases = Path::new(&dir).join("cases");
    let out = Path::new(&dir).join("rust_out");
    std::fs::create_dir_all(&out).expect("rust_out directory");
    let mut stems: Vec<String> = std::fs::read_dir(&cases)
        .expect("cases directory")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?.to_string();
            name.strip_suffix(".mask.png").map(str::to_string)
        })
        .collect();
    stems.sort();
    assert!(!stems.is_empty(), "no staged cases in {}", cases.display());
    for stem in &stems {
        let mask_png = std::fs::read(cases.join(format!("{stem}.mask.png"))).expect("mask png");
        let picture_png =
            std::fs::read(cases.join(format!("{stem}.picture.png"))).expect("picture png");
        // Raw level: decode exactly like the mask job does (an L-mode mask and
        // an RGB picture at the same size) and refine.
        let mask_image = image::load_from_memory(&mask_png).expect("decode mask");
        let (width, height) = mask_image.dimensions();
        let mask = mask_image.to_luma8();
        let picture = image::load_from_memory(&picture_png).expect("decode picture").to_rgb8();
        assert_eq!(
            picture.dimensions(),
            (width, height),
            "{stem}: the picture and the mask differ in size"
        );
        let (raw, added, lines) = cineo_media::sky::refine_sky(
            picture.as_raw(),
            width as usize,
            height as usize,
            mask.as_raw(),
        );
        std::fs::write(out.join(format!("{stem}.raw")), &raw).expect("raw");
        std::fs::write(out.join(format!("{stem}.facts")), format!("{added} {lines}\n")).expect("facts");
        // PNG level: the mask job's `refine_sky_png` (decode, resize when the
        // sizes differ, refine, re-encode, bbox + coverage).
        let (png, bbox, coverage) =
            cineo_media::sky::refine_sky_png(&mask_png, &picture_png).expect("refine_sky_png");
        std::fs::write(out.join(format!("{stem}.refined.png")), &png).expect("refined png");
        let bbox_text = match bbox {
            Some([x, y, width, height]) => format!("{x},{y},{width},{height}"),
            None => "none".to_string(),
        };
        std::fs::write(out.join(format!("{stem}.meta")), format!("{bbox_text}\n{coverage}\n"))
            .expect("meta");
    }
    eprintln!("wrote rust_out for {} cases", stems.len());
}