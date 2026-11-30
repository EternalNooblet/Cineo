---
name: cineo
description: "Use when the artist works on a film, script, shot, cut or song in Cineo."
---

# Cineo

Cineo is the artist's film workstation: Script, Image, Video (Shoot), Audio, Cut and Deliver.
Its tools all start with `cineo_`. Use this skill only for work in Cineo, not for films or music in general.

## First: read the project

Call `cineo_projects_list` to find the project, then `cineo_brief` with its `project_id`. It returns project state,
script summary, open jobs and recent media. There is no page bridge in this build: use the route tools directly.

## Intent → tools

| Intent | Tools |
|---|---|
| Projects: list, open, create, rename, settings; is an engine still being prepared | `cineo_projects_list`, `cineo_project_*`, `cineo_dependencies` |
| Screenplay: read, write scenes, move, acts, numbers, export | `cineo_script_*`, `cineo_hermes_changes` |
| Pictures: prompt, generate, keep, edit, develop | `cineo_image_*`, `cineo_image_workflow_*`, `cineo_styles_*` |
| Pictures as files and jobs: submit, poll, keep, import, export, upscale, masks, LoRAs, styles | `cineo_image_*`, `cineo_styles_*`, `cineo_style_categories_*`, `cineo_recipe_read` |
| A picture as a video keyframe or Film image | `cineo_use_in_shoot`, `cineo_film_image_*` |
| Video takes: targets, submit, poll, continue, finish, chains | `cineo_targets_catalog`, `cineo_target_health`, `cineo_models_*`, `cineo_video_*`, `cineo_h3_*`, `cineo_take_*`, `cineo_chain_*` |
| A song: open, analyse, beats, sections, map, stems | `cineo_music_*`, `cineo_song_map_*`, `cineo_audio_stems_*` |
| Make music | `cineo_music_gen_*` |
| Voices and spoken lines | `cineo_voice_*` |
| The Cut: read, edit verbs, sound tracks, footage; a song or its IN-OUT into the cut (Use in Cut) | `cineo_timeline_*`, `cineo_use_in_cut` |
| Deliver: check, export, show the package | `cineo_timeline_export*` |
| Media: list, probe, marks, references, control layers, shot analysis | `cineo_media_*`, `cineo_references_read`, `cineo_reference_use`, `cineo_control_*`, `cineo_scene_*` |
| Shots, elements and Previz: shot record (size, framing, lens, camera), characters/places/props with versions, a scene's previz set, shot cameras, figures, block a scene as an undoable proposal | `cineo_shot_plan_*`, `cineo_elements_*`, `cineo_previz_*` |
| Jobs and the GPU line | `cineo_jobs_*`, `cineo_gpu_status` |
| Where ComfyUI runs: read, test or set the address (this machine only) | `cineo_settings_*` |
| Review notes and decisions | `cineo_review_*` |
| Subtitles of the cut (ST1): read, edit lines and style (same verbs as the hand), create from audio, SRT / WebVTT | `cineo_subtitles_*` |

Call `cineo_help {name}` for a tool's full documentation and schema; the compact description names its payload and refusals.

Before writing a prompt, load the matching skill: `cineo:video-prompts` for a video take, `cineo:image-prompts`
for a picture or an edit, `cineo:voice-prompts` for a spoken line or a voice description, `cineo:music-prompts`
for a music take. Each model reads its own prompt format.

## Pictures

- A batch shows as one job in `cineo_jobs_list`; `cineo_media_feed` (kind image) lists every picture of it with
  its id and seed.
- To look at a picture, write a small copy with `cineo_image_export` (jpeg, size long_edge 768; the answer names
  the folder) and open that file; `cineo_image_picture` returns the full picture as base64, megabytes per call.

## Previz (block a scene)

1. `cineo_script_read`: the scene id (`s-...`) and its shot ids. 2. `cineo_previz_block_scene {scene}`: the
heading's place from the set kit, a figure per person posed by the action, a camera per shot. 3. Read the answer
(`scenes[scene]`, `cameras`) and fix only what the artist asked for: set pieces with `cineo_previz_write` (the
full `boxes` list; a kit piece is a box named with a kit word: pier, water, ferry, hull, lighthouse, rocks, shore,
cabin, lamp, console, bench, table, chair, crate, suitcase, bollard, rope), a figure with `cineo_previz_figure`
(pos [x, z], yaw 0 faces the camera side +z, pose stand|sit|walk|coil|lean), a camera with `cineo_previz_camera`
(`expected_revision` = the read's `shot_plan_revision`). Metres, y up, the floor is y = 0. Each write is one
proposal the artist can undo.

## Budget: read once, change once, check once

- Read the state you need once (suite state, then the one read of that family, e.g. `cineo_timeline_read` detail
  `summary`). Do not re-read to be sure.
- Change with one call that carries the whole change (`cineo_timeline_apply` takes many verbs at once; script
  writes take the revision you read). Pass `label` to `cineo_timeline_apply`: one short sentence in the artist's
  words saying what the change does; the artist reads it next to Undo and in History.
- Check once: the change's own answer is the check. Read again only when the answer says pending or asks you to.
- A refusal names a reason code and usually the fix: apply the fix once; after two refusals of the same kind stop and
  tell the artist what was refused.

## Never report done without the receipt

Never say an action is done unless the tool's answer is its receipt: `ok: true` with `status: acknowledged` (page
actions), a new `revision` (script, cut, marks), a `job_id` whose poll reached a finished state, or the written file.
`pending`, `withdrawn`, `queued`, `running`, a missing answer or a timeout are not done: say what is still open.
Generation (video, image, music, voice) runs on the artist's local GPU: submit only when the artist asked for it.

## Consent

The ComfyUI address is a Cineo setting (Cineo Settings › Plugins › Cineo). You may read it, test an address on
this machine and set or clear one on this machine (`cineo_settings_test`, then `cineo_settings_write`). An address
on another machine is refused for you: that machine would receive the artist's prompts and pictures, so the artist sets
it on the settings page. The ComfyUI folder and the models folder (`comfy_root`, `comfy_models`) are settings there too:
you may read them (`cineo_settings_read`), never set or clear them, because a folder is always the artist's to
approve.

The artist picks folders, files, ratings, keeps and names. Never approve a folder, choose a file, rate or keep on the
artist's behalf, and never claim an export was imported into another program. The one exception: when the artist asks
you to pick ("keep the best one"), do it: look at the pictures, keep one under a short name that describes it, and
say which one and why, so the artist can change it.

A folder is always the artist's to approve. A file the artist names in chat is the artist's choice: copy that one file
with your own file tools into the project's media folder (`project_folder` from `cineo_project_state`, then
`media/`), add it with the matching tool (`cineo_image_import`, `cineo_timeline_footage_add`,
`cineo_timeline_audio_add`, `cineo_music_open`) and say where you put it. Never ask the artist to move files by
hand, never pick a file the artist did not name, and never copy a whole folder.
