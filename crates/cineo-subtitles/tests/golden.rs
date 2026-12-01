use serde_json::json;

fn rate() -> serde_json::Value {
    json!({"num": 24, "den": 1})
}

#[test]
fn golden_layout_srt_and_vtt_match_the_python_reference() {
    let track = cineo_subtitles::default_track("classic");
    let rules = &track["rules"];
    let layout = cineo_subtitles::layout_lines(
        "Now is the winter of our discontent made glorious summer by this sun",
        rules,
    );
    assert_eq!(
        layout,
        vec![
            "Now is the winter of our discontent",
            "made glorious summer by this sun"
        ]
    );
    let cue = json!({
        "id": "st-00000001", "start": 24, "end": 72, "text": "A & B",
        "words": [
            {"w": "A", "start": 24, "end": 40},
            {"w": "&", "start": 40, "end": 48},
            {"w": "B", "start": 48, "end": 72}
        ],
        "edited": false, "by": "transcription"
    });
    assert_eq!(
        cineo_subtitles::vtt(&[cue], &rate(), rules, Some(&track["style"])),
        "WEBVTT\n\nst-00000001\n00:00:01.000 --> 00:00:03.000 line:92% position:50% align:center\nA &amp; B\n"
    );
}

#[test]
fn golden_build_cues_matches_the_python_reference() {
    let track = cineo_subtitles::default_track("classic");
    let words = vec![
        json!({"w": "Hello", "start": 0, "end": 8}),
        json!({"w": "there", "start": 8, "end": 16}),
        json!({"w": "Again", "start": 40, "end": 48}),
    ];
    let cues = cineo_subtitles::build_cues(&words, &rate(), &track["rules"], &[], None, &[]);
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0]["text"], "Hello there");
    assert_eq!(cues[0]["start"], 0);
    assert_eq!(cues[0]["end"], 38);
    assert_eq!(cues[1]["text"], "Again");
    assert_eq!(cues[1]["start"], 40);
    assert_eq!(cues[1]["end"], 64);
}

#[test]
fn golden_apply_ops_sequence_matches_the_python_reference() {
    let rate = rate();
    let mut track = cineo_subtitles::default_track("classic");
    track["rules"]["max_chars"] = serde_json::json!(80);
    let entry = serde_json::json!({"track": track, "cues": []});
    let (entry, _) = cineo_subtitles::apply_ops(
        &entry,
        &[serde_json::json!({"op": "add", "start": 0, "end": 48, "text": "one two three four"})],
        "artist",
        &rate,
        &[],
        Some(100),
    )
    .unwrap();
    let id = entry["cues"][0]["id"].as_str().unwrap().to_string();
    let (entry, results) = cineo_subtitles::apply_ops(
        &entry,
        &[
            serde_json::json!({"op": "set_text", "id": id, "text": "one 2 three"}),
            serde_json::json!({"op": "set_times", "id": id, "start": 6, "end": 60}),
            serde_json::json!({"op": "move", "id": id, "delta": -6}),
            serde_json::json!({"op": "split", "id": id, "at_frame": 24}),
        ],
        "artist",
        &rate,
        &[],
        Some(100),
    )
    .unwrap();
    assert_eq!(results.len(), 4);
    assert!(results[3]["created"].is_string());
    let cues = entry["cues"].as_array().unwrap();
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0]["start"], 0);
    assert_eq!(cues[0]["end"], 24);
    assert_eq!(cues[0]["text"], "one 2");
    assert_eq!(
        cues[0]["words"][0],
        serde_json::json!({"w": "one", "start": 0, "end": 4})
    );
    assert_eq!(
        cues[0]["words"][1],
        serde_json::json!({"w": "2", "start": 4, "end": 14})
    );
    assert_eq!(cues[1]["start"], 24);
    assert_eq!(cues[1]["end"], 54);
    assert_eq!(cues[1]["text"], "three");
    assert_eq!(
        cues[1]["words"][0],
        serde_json::json!({"w": "three", "start": 24, "end": 29})
    );
}
