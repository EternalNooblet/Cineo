//! A picture clip's own framing in the film (lane w46-d, issue #4): fit, zoom, position and one move.
//!
//! Port of `dashboard/timeline_export/frame_chain.py`: the clip's `frame {fit?, zoom, x, y, move?}`
//! (timeline/ops_frame.py, [`cineo_timeline::frame_math`]) becomes one ffmpeg chain:
//!
//! 1. `pre`: the source is scaled to its fitted size at the sequence format (fit = inside the frame,
//!    fill = covering it, stretch = the frame exactly), centred on a canvas that holds both the frame
//!    and the fitted picture, with a black border of `BORDER` pixels;
//! 2. `post`: ffmpeg `perspective` (sense destination, evaluated per frame) sends the canvas's corners
//!    to the canvas scaled by the zoom about its centre and shifted by x/y, so the picture moves by
//!    fractions of a pixel (no stepping); outside the picture the black border is repeated; then the
//!    frame is cut from the canvas's centre.
//!
//! Record frame `k` of the clip (counted over the clip's whole length, `offset` included, see
//! PlanClip) shows the move's share `progress(ease, k, duration)`: frames before the first or after
//! the last hold. A split clip's `move.part {at, of}` (lane w47-p3) is read by model as offset `at`
//! into a move of `of` frames, so each part draws exactly the frames of the original move it shows.
//! A frame with zoom 1000, x 0, y 0 and no move is only a fit, rendered by the cut's own fit chain
//! with the clip's fit; a clip without `frame` is not touched at all.

use serde_json::Value;

const BORDER: i64 = 4;
const RANGE: &str = "out_range=tv";

/// `read_frame`: the clip's frame from the document (None when absent); the Err is the refusal
/// message the model raises via `invalid(why)`.
pub fn read_frame(raw: Option<&Value>, item_id: &str) -> Result<Option<Value>, String> {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let path = format!("{item_id}.frame");
    if let Some(why) = cineo_timeline::frame_math::check_frame(raw, &path, None) {
        let mut chars = why.chars();
        let message = match chars.next() {
            Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
            None => ".".to_string(),
        };
        return Err(message);
    }
    Ok(Some(raw.clone()))
}

/// `moves`: True when the frame needs the per-frame chain (zoom, position or a move), not only a fit.
pub fn moves(frame: Option<&Value>) -> bool {
    let Some(frame) = frame else {
        return false;
    };
    if frame.as_object().is_none_or(serde_json::Map::is_empty) {
        return false;
    }
    if frame.get("move").is_some_and(|move_| !move_.is_null()) {
        return true;
    }
    let zoom = frame.get("zoom").and_then(Value::as_i64).unwrap_or(0);
    let x = frame.get("x").and_then(Value::as_i64).unwrap_or(0);
    let y = frame.get("y").and_then(Value::as_i64).unwrap_or(0);
    (zoom, x, y) != (1000, 0, 0)
}

/// `fitted_size`: the picture's size at the sequence format (even pixels, as the cut-wide fit scales it).
pub fn fitted_size(width: i64, height: i64, src_w: i64, src_h: i64, fit: &str) -> (i64, i64) {
    if fit == "stretch" {
        return (width, height);
    }
    let (w, h) = if fit == "fill" {
        // compare width/src_w with height/src_h exactly
        let scale_w = width * src_h;
        let scale_h = height * src_w;
        if scale_w >= scale_h {
            (width, (src_h * width + src_w - 1) / src_w)
        } else {
            ((src_w * height + src_h - 1) / src_h, height)
        }
    } else if width * src_h <= height * src_w {
        (width, src_h * width / src_w)
    } else {
        (src_w * height / src_h, height)
    };
    (w + w % 2, h + h % 2)
}

/// `canvas`: holding the frame and the fitted picture, plus the black border on every side.
pub fn canvas(width: i64, height: i64, fitted: (i64, i64)) -> (i64, i64) {
    (width.max(fitted.0) + 2 * BORDER, height.max(fitted.1) + 2 * BORDER)
}

/// `pre_chain`: scale to the fitted size and centre on the bordered canvas; returns the chain and
/// the canvas size.
pub fn pre_chain(width: i64, height: i64, src_w: i64, src_h: i64, fit: &str) -> (String, (i64, i64)) {
    let (fw, fh) = fitted_size(width, height, src_w, src_h, fit);
    let (cw, ch) = canvas(width, height, (fw, fh));
    let chain = format!(
        "scale={fw}:{fh}:flags=lanczos:{RANGE},setsar=1,pad={cw}:{ch}:{}:{}:color=black",
        (cw - fw) / 2,
        (ch - fh) / 2
    );
    (chain, (cw, ch))
}

/// `_num`: a float as Python's `f"{value:.9f}"` with the trailing zeros stripped ("0" for zero).
fn num(value: f64) -> String {
    let text = format!("{value:.9}");
    let text = text.trim_end_matches('0');
    let text = text.trim_end_matches('.');
    if text.is_empty() || text == "-0" {
        "0".to_string()
    } else {
        text.to_string()
    }
}

/// Python's `%g` for the canvas halves (always whole or a half): plain notation, no trailing zeros.
fn g(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{:.1}", value)
    }
}

/// `post_chain`: per-frame zoom and shift on the canvas, then the frame cut from its centre
/// (record frame k = offset + in - 1).
pub fn post_chain(
    width: i64,
    height: i64,
    size: (i64, i64),
    frame: &Value,
    offset: i64,
    duration: i64,
) -> String {
    let (cw, ch) = size;
    let move_ = frame.get("move").filter(|move_| !move_.is_null());
    let z0 = frame.get("zoom").and_then(Value::as_i64).unwrap_or(1000) as f64 / 1000.0;
    let x0 = frame.get("x").and_then(Value::as_i64).unwrap_or(0) as f64 * width as f64 / 1000.0;
    let y0 = frame.get("y").and_then(Value::as_i64).unwrap_or(0) as f64 * height as f64 / 1000.0;
    let (z, ox, oy, evaluate);
    match move_ {
        Some(move_) if duration > 1 => {
            let z1 = move_.get("zoom").and_then(Value::as_i64).unwrap_or(1000) as f64 / 1000.0;
            let x1 = move_.get("x").and_then(Value::as_i64).unwrap_or(0) as f64 * width as f64 / 1000.0;
            let y1 = move_.get("y").and_then(Value::as_i64).unwrap_or(0) as f64 * height as f64 / 1000.0;
            // perspective counts in from 1 (measured, ffmpeg 7.1.1)
            let t = format!(
                "clip((in-1+{offset})/{}\\,0\\,1)",
                duration - 1
            );
            let ease = move_.get("ease").and_then(Value::as_str).unwrap_or("smooth");
            let p = if ease == "smooth" {
                format!("({t}*{t}*(3-2*{t}))")
            } else {
                format!("({t})")
            };
            z = format!("({}+{}*{p})", num(z0), num(z1 - z0));
            ox = format!("({}+{}*{p})", num(x0), num(x1 - x0));
            oy = format!("({}+{}*{p})", num(y0), num(y1 - y0));
            evaluate = "frame";
        }
        _ => {
            z = num(z0);
            ox = num(x0);
            oy = num(y0);
            evaluate = "init";
        }
    }
    let half_w = g(cw as f64 / 2.0);
    let half_h = g(ch as f64 / 2.0);
    let left = format!("{half_w}+{ox}-{half_w}*{z}");
    let right = format!("{half_w}+{ox}+{half_w}*{z}");
    let top = format!("{half_h}+{oy}-{half_h}*{z}");
    let bottom = format!("{half_h}+{oy}+{half_h}*{z}");
    let spec = format!(
        "x0='{left}':y0='{top}':x1='{right}':y1='{top}':x2='{left}':y2='{bottom}':x3='{right}':y3='{bottom}'"
    );
    format!(
        "perspective={spec}:sense=destination:eval={evaluate}:interpolation=cubic,crop={width}:{height}:{}:{},setsar=1,format=yuv420p",
        (cw - width) / 2,
        (ch - height) / 2
    )
}

/// `clip_fit`: the clip's own fit, or the cut's.
pub fn clip_fit(frame: Option<&Value>, plan_fit: &str) -> String {
    frame
        .and_then(|frame| frame.get("fit"))
        .and_then(Value::as_str)
        .filter(|fit| !fit.is_empty())
        .unwrap_or(plan_fit)
        .to_string()
}

/// `chain_for`: the whole per-clip chain (pre + post) for a clip that [`moves`].
pub fn chain_for(
    width: i64,
    height: i64,
    src_w: i64,
    src_h: i64,
    frame: &Value,
    plan_fit: &str,
    offset: i64,
    duration: i64,
) -> String {
    let (pre, size) = pre_chain(width, height, src_w, src_h, &clip_fit(Some(frame), plan_fit));
    format!("{},{}", pre, post_chain(width, height, size, frame, offset, duration))
}