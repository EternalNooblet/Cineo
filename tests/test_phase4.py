from __future__ import annotations

CHANGE_HEADERS = {"X-Cineo-CSRF": "1", "Origin": "http://testserver"}


def _sample(signed_in, tmp_path) -> str:
    created = signed_in.post(
        "/api/projects/sample/open",
        json={"parent": str(tmp_path)},
        headers=CHANGE_HEADERS,
    )
    assert created.status_code == 200, created.text
    return created.json()["project"]["project_id"]


def test_fountain_editor_roundtrip(signed_in, tmp_path):
    pid = _sample(signed_in, tmp_path)
    read = signed_in.post(
        "/api/projects/script/read",
        json={"project_ref": {"project_id": pid}, "view": "both"},
        headers=CHANGE_HEADERS,
    )
    assert read.status_code == 200, read.text
    body = read.json()
    assert body["exists"] is True
    assert "EXT. HARBOUR" in body["fountain"]
    revision = body["revision"]

    edited = body["fountain"] + "\n\nA gull crosses the frame.\n"
    written = signed_in.post(
        "/api/projects/script/write",
        json={
            "project_ref": {"project_id": pid},
            "expected_revision": revision,
            "fountain": edited,
            "by": "artist",
        },
        headers=CHANGE_HEADERS,
    )
    assert written.status_code == 200, written.text
    assert written.json()["saved"] is True
    assert written.json()["revision"] == revision + 1

    reread = signed_in.post(
        "/api/projects/script/read",
        json={"project_ref": {"project_id": pid}, "view": "fountain"},
        headers=CHANGE_HEADERS,
    )
    assert "A gull crosses the frame." in reread.json()["fountain"]
    assert reread.json()["revision"] == revision + 1


def test_timeline_canvas_ops_and_audio_mix(signed_in, tmp_path):
    pid = _sample(signed_in, tmp_path)
    read = signed_in.post(
        "/api/projects/timeline/read",
        json={"project_ref": {"project_id": pid}, "detail": "full"},
        headers=CHANGE_HEADERS,
    )
    assert read.status_code == 200, read.text
    data = read.json()
    # Lane p12-cutb: the read names the sample's music track's ducking switch;
    # the sample has no dialogue under it, so there is no notice.
    assert data["ducking"]["tracks"]["A1"]["on"] is True
    assert "notice" not in data["ducking"]
    cut = data["state"]["timelines"][0]
    audio = next(track for track in cut["tracks"] if track["id"] == "A1")
    clip = audio["items"][0]
    revision = data["revision"]

    mixed = signed_in.post(
        "/api/projects/timeline/apply",
        json={
            "project_ref": {"project_id": pid},
            "expected_revision": revision,
            "ops": [
                {"op": "set_gain", "clip": clip["id"], "gain_db": -6},
                {"op": "set_fades", "clip": clip["id"], "fade_in_frames": 12, "fade_out_frames": 18},
                {"op": "add_marker", "frame": 48, "name": "Review"},
            ],
            "label": "Mix the harbour pad",
            "by": "artist",
            "request_id": "test_phase4_mix",
        },
        headers=CHANGE_HEADERS,
    )
    assert mixed.status_code == 200, mixed.text
    assert mixed.json().get("error") is None, mixed.text
    assert mixed.json()["revision"] > revision

    reread = signed_in.post(
        "/api/projects/timeline/read",
        json={"project_ref": {"project_id": pid}, "detail": "full"},
        headers=CHANGE_HEADERS,
    ).json()
    cut = reread["state"]["timelines"][0]
    audio = next(track for track in cut["tracks"] if track["id"] == "A1")
    changed = audio["items"][0]
    assert changed["gain_db"] == -6
    assert changed["fade_in_frames"] == 12
    assert changed["fade_out_frames"] == 18
    assert any(marker["frame"] == 48 for marker in cut["markers"])

    trimmed = signed_in.post(
        "/api/projects/timeline/apply",
        json={
            "project_ref": {"project_id": pid},
            "expected_revision": reread["revision"],
            "ops": [{"op": "trim", "clip": clip["id"], "edge": "out", "delta": -24}],
            "label": "Trim the harbour pad",
            "by": "artist",
            "request_id": "test_phase4_trim",
        },
        headers=CHANGE_HEADERS,
    )
    assert trimmed.status_code == 200, trimmed.text
    assert trimmed.json().get("error") is None, trimmed.text
    # Lane p12-cutb: trimming the music changes the duck inputs, so the
    # re-duck runs; the sample has no dialogue, so no key lands and the
    # answer names the track it re-keyed.
    assert trimmed.json()["ducking"] == {"tracks": ["A1"], "changed": []}
    after_trim = signed_in.post(
        "/api/projects/timeline/read",
        json={"project_ref": {"project_id": pid}, "detail": "full"},
        headers=CHANGE_HEADERS,
    ).json()
    audio = next(track for track in after_trim["state"]["timelines"][0]["tracks"] if track["id"] == "A1")
    assert audio["items"][0]["duration_frames"] == clip["duration_frames"] - 24

    split = signed_in.post(
        "/api/projects/timeline/apply",
        json={
            "project_ref": {"project_id": pid},
            "expected_revision": after_trim["revision"],
            "ops": [{"op": "split", "at_frame": 48}],
            "label": "Split at the review frame",
            "by": "artist",
            "request_id": "test_phase4_split",
        },
        headers=CHANGE_HEADERS,
    )
    assert split.status_code == 200, split.text
    assert split.json().get("error") is None, split.text
    after_split = signed_in.post(
        "/api/projects/timeline/read",
        json={"project_ref": {"project_id": pid}, "detail": "full"},
        headers=CHANGE_HEADERS,
    ).json()
    storyline = next(track for track in after_split["state"]["timelines"][0]["tracks"] if track["id"] == "V1")
    assert len(storyline["items"]) == len(cut["tracks"][0]["items"]) + 1

    peaks = signed_in.post(
        "/api/projects/timeline/peaks",
        json={
            "project_ref": {"project_id": pid},
            "ref": clip["source"]["ref"],
            "buckets_per_second": 40,
        },
        headers=CHANGE_HEADERS,
    )
    assert peaks.status_code == 200, peaks.text
    assert peaks.json().get("error") is None, peaks.text
    assert len(peaks.json()["peaks"]) > 10


def test_previz_block_and_shot_camera(signed_in, tmp_path):
    pid = _sample(signed_in, tmp_path)
    script = signed_in.post(
        "/api/projects/script/read",
        json={"project_ref": {"project_id": pid}, "view": "structured"},
        headers=CHANGE_HEADERS,
    ).json()
    scene = next(iter(script["state"]["scenes"]))
    shot = next(item for item in script["derived"]["shots"] if item["scene"] == scene)

    blocked = signed_in.post(
        "/api/projects/previz/block",
        json={"project_ref": {"project_id": pid}, "scene": scene},
        headers=CHANGE_HEADERS,
    )
    assert blocked.status_code == 200, blocked.text
    assert blocked.json()["ok"] is True, blocked.text
    assert len(blocked.json()["scenes"][scene]["figures"]) >= 1
    assert len(blocked.json()["scenes"][scene]["boxes"]) >= 1

    previz = signed_in.post(
        "/api/projects/previz/read",
        json={"project_ref": {"project_id": pid}, "scene": scene},
        headers=CHANGE_HEADERS,
    ).json()
    assert shot["id"] in previz["cameras"]

    camera = {
        "lens_mm": 50,
        "start": {"pos": [4.0, 1.6, 5.0], "at": [0.0, 1.2, 0.0]},
    }
    written = signed_in.post(
        "/api/projects/previz/camera",
        json={
            "project_ref": {"project_id": pid},
            "shot": shot["id"],
            "camera": camera,
            "expected_revision": previz["shot_plan_revision"],
        },
        headers=CHANGE_HEADERS,
    )
    assert written.status_code == 200, written.text
    assert written.json()["ok"] is True, written.text
    assert written.json()["cameras"][shot["id"]]["lens_mm"] == 50
    assert written.json()["cameras"][shot["id"]]["height_m"] == 1.6
