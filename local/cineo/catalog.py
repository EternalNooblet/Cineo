"""The compact MCP catalog over the ported Continuo route tools."""

from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Any, Iterable

BRIDGE_TOOLS = frozenset({
    "continuo_music_state", "continuo_music_action", "continuo_music_analyze",
    "continuo_music_describe", "continuo_music_events", "continuo_music_spans",
    "continuo_image_state", "continuo_image_catalog", "continuo_image_action",
    "continuo_suite_state", "continuo_suite_action",
})

# OpenCode exposes MCP tools as <server>_<tool>. The wire names are therefore
# unprefixed; the final names the agent sees are cineo_<wire>.
TOOL_NAME_PREFIX = "cineo_"

COMPACT = {
    "continuo_projects_list": "List recent projects with availability, item count, and cover.",
    "continuo_project_create": "Create a project in an existing local folder.",
    "continuo_project_open": "Open a project folder.",
    "continuo_project_open_recent": "Open a recent project by its ID.",
    "continuo_project_state": "Read the project's Video/Shoot state.",
    "continuo_project_state_write": "Save the project state with expected_revision.",
    "continuo_models_catalog": "List image model families, files, controls and submit specs.",
    "continuo_targets_catalog": "List local generation targets and their controls.",
    "continuo_target_health": "Check whether a generation target is ready; no generation.",
    "continuo_image_submit": "Submit one image operation with a render_spec and stable operation_id.",
    "continuo_image_poll": "Poll one image job.",
    "continuo_image_cancel": "Cancel one image job.",
    "continuo_image_keep": "Keep a finished picture under a name.",
    "continuo_image_import": "Import a picture from an approved root.",
    "continuo_image_workflow_submit": "Submit one catalog image workflow with target_id and controls.",
    "continuo_image_workflow_health": "Check whether an image workflow target can run these controls.",
    "continuo_video_submit": "Submit one local video take with a catalog target and stable client_request_id.",
    "continuo_video_poll": "Poll one video take.",
    "continuo_video_cancel": "Cancel one video take.",
    "continuo_jobs_list": "List image/video jobs and Deliver renders for one owner scope.",
    "continuo_jobs_dismiss": "Dismiss failed jobs.",
    "continuo_media_feed": "List finished takes, pictures and sounds for one owner scope.",
    "continuo_media_list": "Browse media under artist-approved roots.",
    "continuo_media_probe": "Probe one local file under approved roots.",
    "continuo_media_marks_read": "Read the artist's marks for one owner scope.",
    "continuo_media_marks_write": "Write ratings, rejected/kept flags and tags.",
    "continuo_timeline_read": "Read the cut: summary, cuts, or the full document.",
    "continuo_timeline_write": "Replace the whole timeline document with expected_revision.",
    "continuo_timeline_apply": "Apply timeline edit verbs atomically with expected_revision.",
    "continuo_timeline_export": "Export the cut as film, FCPXML, FCP7, OTIO or EDL.",
    "continuo_timeline_export_status": "Read one timeline export job.",
    "continuo_settings_read": "Read ComfyUI settings and the address in use.",
    "continuo_dependencies": "Check engine and dependency readiness.",
    "continuo_script_read": "Read the screenplay as structured scenes, Fountain, or both.",
    "continuo_script_write": "Replace the whole screenplay with expected_revision.",
    "continuo_script_scene_add": "Add one Fountain scene.",
    "continuo_script_scene_write": "Replace one scene's text and/or synopsis.",
    "continuo_script_revisions": "List or read screenplay revisions.",
    "continuo_elements_read": "Read characters, places and props with versions.",
    "continuo_elements_write": "Write elements with expected_revision.",
    "continuo_shot_plan_read": "Read the shot plan: size, framing, lens and camera.",
    "continuo_shot_plan_write": "Write the shot plan with expected_revision.",
    "continuo_gpu_status": "Read the local GPU status.",
}

# About 45 high-value tools for small-context agents.
CORE_TOOLS = frozenset({
    "continuo_projects_list", "continuo_project_create", "continuo_project_open",
    "continuo_project_open_recent", "continuo_project_state", "continuo_project_state_write",
    "continuo_script_read", "continuo_script_write", "continuo_script_scene_add",
    "continuo_script_scene_write", "continuo_script_revisions",
    "continuo_elements_read", "continuo_elements_write",
    "continuo_shot_plan_read", "continuo_shot_plan_write",
    "continuo_models_catalog", "continuo_targets_catalog", "continuo_target_health",
    "continuo_image_submit", "continuo_image_poll", "continuo_image_cancel",
    "continuo_image_keep", "continuo_image_import", "continuo_image_workflow_submit",
    "continuo_image_workflow_health",
    "continuo_video_submit", "continuo_video_poll", "continuo_video_cancel",
    "continuo_jobs_list", "continuo_jobs_dismiss",
    "continuo_media_feed", "continuo_media_list", "continuo_media_probe",
    "continuo_media_marks_read", "continuo_media_marks_write",
    "continuo_timeline_read", "continuo_timeline_write", "continuo_timeline_apply",
    "continuo_timeline_export", "continuo_timeline_export_status",
    "continuo_settings_read", "continuo_dependencies", "continuo_gpu_status",
})

_READ_SUFFIXES = (
    "_list", "_read", "_status", "_poll", "_catalog", "_health", "_inspect",
    "_revisions", "_refs", "_targets", "_capabilities", "_options",
    "_dependencies", "_gpu", "_peaks", "_waveform", "_map", "_detail",
    "_preview_live", "_steps", "_state_read", "_read_all",
)
_READ_EXPLICIT = frozenset({
    "continuo_project_state", "continuo_script_read", "continuo_timeline_read",
    "continuo_settings_read", "continuo_settings_test", "continuo_media_marks_read",
    "continuo_image_poll", "continuo_video_poll", "continuo_image_preview",
    "continuo_image_preview_live", "continuo_image_steps", "continuo_image_picture",
    "continuo_image_edits_read", "continuo_image_edits_read",
    "continuo_review_read", "continuo_voice_state_read", "continuo_voice_takes",
    "continuo_voice_history_read", "continuo_music_range_read",
    "continuo_music_interpretation_read", "continuo_music_evidence_read",
    "continuo_song_map_read", "continuo_scene_read", "continuo_subtitles_read",
    "continuo_video_steps", "continuo_chain_list", "continuo_chain_read",
    "continuo_chain_measure", "continuo_previz_read", "continuo_references_read",
    "continuo_take_lineage", "continuo_take_freeze_check", "continuo_h3_sound_check",
    "continuo_timeline_qc", "continuo_video_step_support",
})
_DESTRUCTIVE_TOKENS = (
    "delete", "remove", "cancel", "clear", "dismiss", "stop", "reset", "omit",
    "_write", "_apply", "overwrite", "trim", "upscale",
)
_OPEN_WORLD = frozenset({
    "continuo_styles_search", "continuo_styles_detail", "continuo_styles_thumbs",
    "continuo_image_lora_info", "continuo_models_missing",
})


def wire_name(upstream: str) -> str:
    """continuo_projects_list -> projects_list (OpenCode adds the cineo_ prefix)."""
    return upstream.removeprefix("continuo_")


def human_title(upstream: str) -> str:
    text = wire_name(upstream).replace("_", " ")
    return text[:1].upper() + text[1:]


def compact_text(upstream: str, description: str) -> str:
    if upstream in COMPACT:
        return COMPACT[upstream]
    text = " ".join((description or "").split())
    if not text:
        return human_title(upstream)
    if len(text) <= 180:
        return text
    window = text[:180]
    for sep in (". ", "; ", " — "):
        at = window.rfind(sep)
        if at >= 70:
            return window[: at + 1].strip()
    return window.rsplit(" ", 1)[0].rstrip(",;:") + "..."


def group_of(upstream: str) -> str:
    name = wire_name(upstream)
    if name.startswith(("project", "script")):
        return "projects"
    if name.startswith("image") or name.startswith("film_image"):
        return "image"
    if name.startswith(("video", "h3", "take", "chain")):
        return "video"
    if name.startswith("job"):
        return "jobs"
    if name.startswith(("media", "reference", "control", "scene")):
        return "media"
    if name.startswith(("timeline", "use_in_cut", "subtitle")):
        return "timeline"
    if name.startswith(("music", "song", "audio")):
        return "audio"
    if name.startswith("voice"):
        return "voice"
    if name.startswith(("style",)):
        return "styles"
    if name.startswith(("settings", "dependencies", "gpu", "models", "targets", "target")):
        return "system"
    if name.startswith("review"):
        return "review"
    if name.startswith(("shot_plan", "elements", "previz")):
        return "planning"
    if name.startswith("recipe"):
        return "image"
    return "other"


def annotations_for(upstream: str, method: str) -> dict[str, bool]:
    name = wire_name(upstream)
    read_only = method == "GET" or upstream in _READ_EXPLICIT or name.endswith(_READ_SUFFIXES)
    destructive = any(token in name for token in _DESTRUCTIVE_TOKENS) and not read_only
    idempotent = bool(read_only or any(token in name for token in ("status", "poll", "list", "read", "catalog")))
    return {
        "readOnlyHint": bool(read_only),
        "destructiveHint": bool(destructive),
        "idempotentHint": bool(idempotent),
        "openWorldHint": upstream in _OPEN_WORLD,
    }


def _compact_schema(value: Any) -> Any:
    """Drop JSON-Schema annotations that only repeat the compact tool text."""
    if isinstance(value, dict):
        return {key: _compact_schema(item) for key, item in value.items()
                if key not in ("title", "description")}
    if isinstance(value, list):
        return [_compact_schema(item) for item in value]
    return value


@dataclass(frozen=True)
class ToolSpec:
    wire: str
    upstream: str
    title: str
    description: str
    full_description: str
    input_schema: dict[str, Any]
    annotations: dict[str, bool]
    group: str

    @property
    def opencode_name(self) -> str:
        return TOOL_NAME_PREFIX + self.wire


def build_catalog(
    route_tools: Iterable[tuple[str, str, str, str]],
    schemas: dict[str, dict[str, Any]],
    *,
    profile: str = "full",
) -> list[ToolSpec]:
    specs: list[ToolSpec] = []
    for upstream, method, path, description in route_tools:
        if upstream in BRIDGE_TOOLS:
            continue
        if profile == "core" and upstream not in CORE_TOOLS:
            continue
        schema = schemas.get(upstream)
        if schema is None:
            continue
        params = schema.get("parameters")
        if not isinstance(params, dict):
            params = {"type": "object", "properties": {}, "additionalProperties": False}
        params = _compact_schema(params)
        specs.append(
            ToolSpec(
                wire=wire_name(upstream),
                upstream=upstream,
                title=human_title(upstream),
                description=compact_text(upstream, description),
                full_description=description,
                input_schema=params,
                annotations=annotations_for(upstream, method),
                group=group_of(upstream),
            )
        )
    return sorted(specs, key=lambda item: (item.group, item.wire))


def profile_names() -> tuple[str, ...]:
    return tuple(sorted(CORE_TOOLS))


def normalize_profile(value: str | None) -> str:
    value = (value or "full").strip().lower()
    return "core" if value == "core" else "full"


def safe_tool_key(name: str) -> str:
    """Accept cineo_x or x; return x when it names a known upstream-style wire."""
    return re.sub(r"^cineo_", "", (name or "").strip())
