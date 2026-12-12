use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, OriginalUri, Path as AxumPath, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST, LOCATION, ORIGIN, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Extension, Json, Router};
use base64::Engine as _;
use bytes::Bytes;
use chrono::Utc;
use cineo_contracts::{
    COMPOSITE_TOOL_COUNT, CORE_PROFILE_TOOL_COUNT, CORE_ROUTE_COUNT, HOST_ROUTE_COUNT,
    MCP_TOOL_COUNT, ROUTE_TOOL_COUNT,
};
use cineo_domain::{now_rfc3339, ErrorBody, UPSTREAM_COMMIT, UPSTREAM_VERSION};
use cineo_store::{atomic_write, Config, Layout};
use futures_util::stream;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use subtle::ConstantTimeEq;
use url::Url;

mod audio_stems;
mod chain;
mod comfy;
mod delivery;
mod film_image;
mod folders;
mod generation_health;
mod h3_controls;
mod h3_finish;
mod image_box;
mod image_bridge;
mod image_catalog;
mod image_compose;
mod image_edit;
mod image_edit_contract;
mod image_edit_service;
mod image_edit_source;
mod image_edit_store;
mod image_export;
mod image_geometry;
mod image_loras;
mod image_mask_caps;
mod image_mask_jobs;
mod image_model_files;
mod image_options;
mod image_preview;
mod image_producer;
mod image_recipe;
mod image_sources;
mod image_state;
mod image_upscale;
mod image_upscale_caps;
mod image_workflows;
mod lora_library;
mod mcp;
mod media_control;
mod media_control_camera;
mod media_control_depth;
mod media_control_engine;
mod media_control_jobs;
mod media_list;
mod media_peaks;
mod media_poster;
mod media_prepare;
mod media_probe;
mod media_thumb;
mod media_trim;
mod misc;
mod models;
mod music;
mod music_bridge;
mod music_cache;
mod music_contracts;
mod music_evidence;
mod music_gen;
mod music_resolver;
mod output_folder;
mod pinned_workflow;
mod project_export;
mod recipe;
mod review;
mod scene;
mod settings;
mod song_map;
mod sound_check;
mod speech;
mod styles;
mod subtitles;
mod suite_bridge;
mod timeline_duck;
mod timeline_export;
mod timeline_refs;
mod timeline_resolve;
mod video_support;
mod video_upscale;
mod voice_runtime;
mod wan;

pub const COOKIE_NAME: &str = "cineo_session";
pub const CSRF_HEADER: &str = "x-cineo-csrf";
pub const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
pub const BOOTSTRAP_TTL: Duration = Duration::from_secs(5 * 60);

const PUBLIC_PATHS: &[&str] = &[
    "/",
    "/login",
    "/login/",
    "/project",
    "/project/",
    "/script",
    "/script/",
    "/previz",
    "/previz/",
    "/jobs",
    "/jobs/",
    "/media",
    "/media/",
    "/settings",
    "/settings/",
    "/timeline",
    "/timeline/",
    "/deliver",
    "/deliver/",
    "/generate",
    "/generate/",
    "/api/health",
    "/api/health/core",
    "/api/runtime",
    "/api/capabilities",
    "/favicon.ico",
    "/favicon.svg",
];
const PUBLIC_PREFIXES: &[&str] = &["/auth/", "/_astro/"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    Cookie,
    Bearer,
}

pub struct Auth {
    token: RwLock<Option<String>>,
    sessions: Mutex<HashMap<String, Instant>>,
    bootstrap: Mutex<HashMap<String, Instant>>,
    session_ttl: Duration,
    bootstrap_ttl: Duration,
}

impl Auth {
    pub fn new() -> Self {
        Self {
            token: RwLock::new(None),
            sessions: Mutex::new(HashMap::new()),
            bootstrap: Mutex::new(HashMap::new()),
            session_ttl: SESSION_TTL,
            bootstrap_ttl: BOOTSTRAP_TTL,
        }
    }

    pub fn token(&self, layout: &Layout) -> std::io::Result<String> {
        if let Some(value) = self.token.read().expect("token lock").clone() {
            return Ok(value);
        }
        let value = cineo_store::ensure_token(layout)?;
        *self.token.write().expect("token lock") = Some(value.clone());
        Ok(value)
    }

    pub fn validate_bearer(&self, layout: &Layout, header: Option<&HeaderValue>) -> bool {
        let Some(header) = header.and_then(|value| value.to_str().ok()) else {
            return false;
        };
        let Some(value) = header.strip_prefix("Bearer ") else {
            return false;
        };
        let Ok(token) = self.token(layout) else {
            return false;
        };
        value.trim().as_bytes().ct_eq(token.as_bytes()).into()
    }

    pub fn new_bootstrap(&self) -> String {
        let token = cineo_store::random_token(24);
        let now = Instant::now();
        let mut values = self.bootstrap.lock().expect("bootstrap lock");
        values.retain(|_, expiry| *expiry > now);
        values.insert(token.clone(), now + self.bootstrap_ttl);
        token
    }

    pub fn consume_bootstrap(&self, token: Option<&str>) -> bool {
        let Some(token) = token else {
            return false;
        };
        let mut values = self.bootstrap.lock().expect("bootstrap lock");
        values
            .remove(token)
            .is_some_and(|expiry| expiry > Instant::now())
    }

    pub fn create_session(&self) -> String {
        let session = cineo_store::random_token(32);
        let now = Instant::now();
        let mut values = self.sessions.lock().expect("session lock");
        values.retain(|_, expiry| *expiry > now);
        values.insert(session.clone(), now + self.session_ttl);
        session
    }

    pub fn validate_session(&self, session: Option<&str>) -> bool {
        let Some(session) = session else {
            return false;
        };
        let mut values = self.sessions.lock().expect("session lock");
        let Some(expiry) = values.get(session).copied() else {
            return false;
        };
        if expiry <= Instant::now() {
            values.remove(session);
            return false;
        }
        true
    }

    pub fn revoke_session(&self, session: Option<&str>) {
        if let Some(session) = session {
            self.sessions.lock().expect("session lock").remove(session);
        }
    }
}

impl Default for Auth {
    fn default() -> Self {
        Self::new()
    }
}

pub struct AppState {
    pub config: Config,
    pub layout: Layout,
    pub auth: Auth,
    pub web_dist: PathBuf,
    pub started: Instant,
    pub started_at: String,
    pub testing: bool,
    pub media_refs: delivery::MediaRefs,
}

impl AppState {
    pub fn new(config: Config, layout: Layout) -> Self {
        Self {
            web_dist: config.web_dist(),
            config,
            layout,
            auth: Auth::new(),
            started: Instant::now(),
            started_at: now_rfc3339(),
            testing: false,
            media_refs: delivery::MediaRefs::new(),
        }
    }

    pub fn version(&self) -> &'static str {
        cineo_domain::version()
    }

    fn mcp_health(&self) -> Value {
        json!({
            "enabled": true,
            "profile": "full",
            "tools": MCP_TOOL_COUNT,
            "route_tools": ROUTE_TOOL_COUNT,
            "composites": COMPOSITE_TOOL_COUNT,
            "endpoint": "/mcp",
            "error": Value::Null
        })
    }

    fn mcp_capabilities(&self) -> Value {
        json!({
            "server": "cineo",
            "version": self.version(),
            "upstream": {"version": UPSTREAM_VERSION, "commit": UPSTREAM_COMMIT},
            "profile": "full",
            "enabled": true,
            "naming": {
                "wire": "unprefixed (for example projects_list)",
                "opencode": "cineo_<wire> (for example cineo_projects_list)"
            },
            "tools": {
                "total": MCP_TOOL_COUNT,
                "route_tools": ROUTE_TOOL_COUNT,
                "composites": ["brief", "wait", "script_apply", "media_import", "export", "artifact_path", "help"],
                "core_profile": CORE_PROFILE_TOOL_COUNT
            },
            "resources": ["cineo://capabilities", "cineo://projects", "cineo://jobs", "cineo://catalog/tools"],
            "resource_templates": [
                "cineo://project/{project_id}/brief",
                "cineo://project/{project_id}/script",
                "cineo://project/{project_id}/timeline",
                "cineo://media/{ref}",
                "cineo://docs/tools/{name}",
                "cineo://skills/{name}"
            ],
            "endpoint": "/mcp"
        })
    }
}

pub fn build_app(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .route("/health/core", get(misc::core_health))
        .route("/dependencies", get(misc::dependencies))
        .route("/events/ping", post(misc::events_ping))
        .route("/capabilities", get(capabilities))
        .route("/runtime", get(runtime))
        .route("/system/gpu", get(system_gpu))
        .route("/wan/catalog", get(wan_catalog))
        .route("/folders", get(folders_list).post(folders_add))
        .route("/folders/{folder_id}", delete(folders_remove))
        .route("/projects/create", post(projects_create))
        .route("/projects/sample/open", post(projects_sample_open))
        .route("/projects/recent", get(projects_recent))
        .route("/projects/open", post(projects_open))
        .route("/projects/open-recent", post(projects_open_recent))
        .route(
            "/projects/state",
            post(projects_state).put(projects_state_write),
        )
        .route("/projects/references/read", post(projects_references_read))
        .route("/projects/references/use", post(projects_references_use))
        .route("/projects/settings/naming", put(projects_settings_naming))
        .route("/projects/settings/output", put(output_folder::write))
        .route("/projects/rename", post(projects_rename))
        .route("/projects/metadata", put(projects_metadata))
        .route(
            "/projects/timeline/revisions",
            post(projects_timeline_revisions),
        )
        .route("/projects/timeline/refs", post(timeline_refs::refs))
        .route("/projects/loose/folders", put(folders::loose))
        .route("/projects/folder-grants", put(folders::grants))
        .route("/projects/review/start", post(review::start))
        .route("/projects/review/read", post(review::read))
        .route("/projects/review/note", post(review::note))
        .route("/projects/review/decide", post(review::decide))
        .route(
            "/projects/{project_id}/export",
            post(project_export::export),
        )
        .route(
            "/projects/{project_id}/exports",
            get(project_export::exports),
        )
        .route(
            "/projects/{project_id}/exports/{job_id}/file/{name}",
            get(project_export::export_file),
        )
        .route(
            "/projects/{project_id}/upload",
            post(delivery::upload)
                .layer(DefaultBodyLimit::max(delivery::UPLOAD_LIMIT + 1024 * 1024)),
        )
        .route("/projects/{project_id}/uploads", get(delivery::uploads))
        .route("/projects/{project_id}/wan", post(wan::submit))
        .route("/projects/{project_id}/wan/jobs", get(wan::jobs))
        .route("/projects/{project_id}/wan/{job_id}", get(wan::job))
        .route("/projects/subtitles/read", post(subtitles::read))
        .route("/projects/subtitles/apply", post(subtitles::apply))
        .route("/projects/subtitles/export", post(subtitles::export))
        .route("/projects/subtitles/frame", post(subtitles::frame))
        .route(
            "/projects/subtitles/transcribe",
            post(subtitles::transcribe),
        )
        .route(
            "/projects/subtitles/transcribe/status",
            post(subtitles::transcribe_status),
        )
        .route("/projects/chain/list", post(chain::list))
        .route("/projects/chain/read", post(chain::read))
        .route("/projects/chain/apply", post(chain::apply))
        .route("/projects/chain/plan", post(chain::plan))
        .route("/projects/chain/shoot", post(chain::shoot))
        .route("/projects/chain/measure", post(chain::measure))
        .route("/projects/film-image/inspect", post(film_image::inspect))
        .route("/projects/film-image/preview", post(film_image::preview))
        .route(
            "/projects/film-image/preview/cancel",
            post(film_image::cancel),
        )
        .route("/projects/film-image/prepare", post(film_image::prepare))
        .route("/projects/film-image/execute", post(film_image::execute))
        .route("/projects/film-image/status", post(film_image::status))
        .route("/projects/script/read", post(projects_script_read))
        .route("/projects/script/write", post(projects_script_write))
        .route("/projects/script/scene/add", post(script_scene_add))
        .route("/projects/script/scene/write", post(script_scene_write))
        .route("/projects/script/scene/omit", post(script_scene_omit))
        .route("/projects/script/scene/delete", post(script_scene_delete))
        .route("/projects/script/move", post(script_move))
        .route("/projects/script/aside", post(script_aside))
        .route("/projects/script/break/add", post(script_break_add))
        .route("/projects/script/break/rename", post(script_break_rename))
        .route("/projects/script/break/remove", post(script_break_remove))
        .route("/projects/script/numbers", post(script_numbers))
        .route("/projects/script/title-page", post(script_title_page))
        .route("/projects/script/card/place", post(script_card_place))
        .route("/projects/script/page-size", post(script_page_size))
        .route(
            "/projects/script/revisions",
            post(projects_script_revisions),
        )
        .route("/projects/script/restore", post(projects_script_restore))
        .route("/projects/script/review", post(projects_script_review))
        .route("/projects/script/import", post(projects_script_import))
        .route("/projects/script/export", post(projects_script_export))
        .route("/image/export/options", get(image_options::export_options))
        .route(
            "/image/export",
            post(image_export::export).layer(DefaultBodyLimit::max(100 * 1024 * 1024)),
        )
        .route("/image/steps", get(image_producer::steps))
        .route("/image/preview", post(image_preview::preview))
        .route("/image/preview/live", get(image_preview::live))
        .route(
            "/image/bridge/state",
            post(image_bridge::state).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/image/bridge/actions", post(image_bridge::actions))
        .route("/image/bridge/ack", post(image_bridge::ack))
        .route(
            "/image/bridge/view",
            post(image_bridge::view).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/image/box/prompt", post(image_box::prompt))
        .route("/image/box/find", post(image_box::find))
        .route("/image/edit", post(image_edit::submit))
        .route("/image/edit/capabilities", get(image_edit::capabilities))
        .route("/image/edit/status", get(image_edit::status))
        .route("/image/edit/result", get(image_edit::result))
        .route("/image/sources/catalog", post(image_sources::catalog))
        .route("/image/recipe/read", post(image_recipe::read))
        .route(
            "/projects/image-producer/workflow-health",
            post(image_producer::workflow_health),
        )
        .route(
            "/projects/image-producer/workflow-submit",
            post(image_producer::workflow_submit),
        )
        .route(
            "/projects/image-producer/contexts",
            post(image_producer::contexts),
        )
        .route(
            "/projects/image-producer/stage-opening-frame",
            post(image_producer::stage_opening_frame),
        )
        .route("/projects/image-producer/keep", post(image_producer::keep))
        .route(
            "/projects/image-producer/cancel",
            post(image_producer::cancel),
        )
        .route(
            "/image/upscale/capabilities",
            get(image_upscale_caps::capabilities),
        )
        .route("/image/upscale", post(image_upscale::submit))
        .route(
            "/image/compose",
            post(image_compose::submit).layer(DefaultBodyLimit::max(100 * 1024 * 1024)),
        )
        .route("/image/geometry-job", post(image_geometry::job))
        .route(
            "/image/mask-capabilities",
            get(image_mask_caps::capabilities),
        )
        .route("/image/mask-job", post(image_mask_jobs::mask_job))
        .route(
            "/projects/image-producer/session",
            post(image_producer_session),
        )
        .route(
            "/projects/image-producer/catalog",
            post(image_catalog::catalog),
        )
        .route(
            "/projects/image-producer/model-files",
            post(image_model_files::model_files),
        )
        .route("/projects/image-producer/loras", post(image_loras::loras))
        .route(
            "/projects/image-producer/lora-thumbs",
            post(image_loras::thumbs),
        )
        .route(
            "/projects/image-producer/lora-info",
            post(image_loras::info),
        )
        .route("/image/edits/read", post(image_edits_read))
        .route("/image/edits/write", post(image_edits_write))
        .route("/recipe/read", post(recipe::read))
        .route("/recipe/stamp", post(recipe::stamp))
        .route("/recipe/backfill", post(recipe::backfill))
        .route("/settings", get(settings::read).put(settings::write))
        .route("/styles/search", post(styles::search_route))
        .route("/styles/detail", post(styles::detail_route))
        .route("/styles/thumbs", post(styles::thumbs_route))
        .route("/styles/categories/read", post(styles::categories_read))
        .route("/styles/categories/write", post(styles::categories_write))
        .route("/settings/test", post(settings::test))
        .route("/models/catalog", post(models::catalog))
        .route("/models/missing", get(models::missing))
        .route("/scene/analyse", post(scene::analyse))
        .route("/scene/map", get(scene::map_get).post(scene::map_post))
        .route("/scene/camera", post(scene::camera))
        .route("/music/range", post(music::write))
        .route("/music/range/read", post(music::read))
        .route("/music/peaks", post(music::peaks))
        .route("/music/open", post(music::open))
        .route("/music/analyze", post(music::analyze))
        .route("/music/analyse/start", post(music::analyse_start))
        .route("/music/analyse/status", post(music::analyse_status))
        .route("/music/analyse/stop", post(music::analyse_stop))
        .route(
            "/music/interpretation/read",
            post(music::interpretation_read),
        )
        .route("/music/interpretation", put(music::interpretation_write))
        .route("/music/evidence/import-v6", post(music::evidence_import))
        .route("/music/evidence/read", post(music::evidence_read))
        .route("/music/waveform", post(music::waveform))
        .route("/music/map/resolve", post(music::map_resolve))
        .route("/music/map/preview", post(music::map_preview))
        .route("/music/bridge/state", post(music::bridge_state))
        .route("/music/bridge/actions", post(music::bridge_actions))
        .route("/music/bridge/ack", post(music::bridge_ack))
        .route("/audio/stems/start", post(music::stems_start))
        .route("/audio/stems/status", post(music::stems_status))
        .route("/audio/stems/stop", post(music::stems_stop))
        .route("/audio/stems/read", post(music::stems_read))
        .route("/audio/stems/sound", post(music::stems_sound))
        .route("/audio/stems/to-media", post(music::stems_to_media))
        .route("/music/song-map/start", post(music::song_map_start))
        .route("/music/song-map/status", get(music::song_map_status))
        .route("/music/song-map", get(music::song_map_read))
        .route("/music/gen/targets", post(music::music_gen_targets))
        .route("/music/gen/takes", post(music::music_gen_takes))
        .route("/music/gen/generate", post(music::music_gen_generate))
        .route("/generation/catalog", get(generation_catalog))
        .route("/generation/health", post(generation_health::health))
        .route("/generation/h3/controls", post(h3_controls::controls))
        .route("/generation/video-steps", get(generation_video_steps))
        .route(
            "/generation/video-step/support",
            post(video_support::support),
        )
        .route("/generation/sound/check", post(sound_check::check))
        .route("/generation/take/freeze-check", post(take_freeze_check))
        .route("/generation/take/finish", post(h3_finish::finish))
        .route("/generation/take/lineage", post(take_lineage))
        .route("/generation/take/upscale", post(video_upscale::upscale))
        .route(
            "/generation/take/upscale/settings",
            post(video_upscale::settings),
        )
        .route("/jobs/list", post(jobs_list))
        .route("/jobs/dismiss", post(jobs_dismiss))
        .route("/submit", post(generation_submit))
        .route("/poll", post(generation_poll))
        .route("/cancel", post(generation_cancel))
        .route("/projects/{project_id}/media", get(projects_media))
        .route("/media/list", post(media_list::list))
        .route("/media/control/extract", post(media_control_jobs::extract))
        .route("/media/control/status", post(media_control_jobs::status))
        .route("/media/control/stop", post(media_control_jobs::stop))
        .route("/media/control/list", post(media_control::list))
        .route("/media/control/use", post(media_control::use_layer))
        .route("/media/peaks", post(media_peaks::peaks))
        .route("/media/trim", post(media_trim::trim))
        .route("/media/thumb", post(media_thumb::thumb))
        .route("/media/prepare", post(media_prepare::prepare))
        .route("/media/feed/poster", post(media_poster::poster))
        .route("/media/probe", post(media_probe::probe))
        .route("/media/frame", post(media_probe::frame))
        .route("/media/feed", post(media_feed))
        .route("/media/marks/read", post(media_marks_read))
        .route("/media/marks/write", post(media_marks_write))
        .route(
            "/projects/image-producer/import",
            post(projects_image_import).layer(DefaultBodyLimit::max(90 * 1024 * 1024)),
        )
        .route(
            "/projects/image-producer/picture",
            post(projects_image_picture),
        )
        .route(
            "/projects/image-producer/submit",
            post(projects_image_submit),
        )
        .route(
            "/projects/image-producer/status",
            post(projects_image_status),
        )
        .route("/projects/elements/read", post(projects_elements_read))
        .route("/projects/elements/write", post(projects_elements_write))
        .route("/projects/previz/write", post(projects_previz_write))
        .route("/projects/previz/camera", post(projects_previz_camera))
        .route("/projects/previz/figure", post(projects_previz_figure))
        .route("/projects/previz/review", post(projects_previz_review))
        .route("/projects/previz/clip", post(projects_previz_clip))
        .route("/suite/bridge/state", post(suite_bridge::state))
        .route("/suite/bridge/actions", post(suite_bridge::actions))
        .route("/suite/bridge/ack", post(suite_bridge::ack))
        .route("/projects/shot-plan/read", post(projects_shot_plan_read))
        .route("/projects/shot-plan/write", post(projects_shot_plan_write))
        .route("/projects/previz/read", post(projects_previz_read))
        .route("/projects/previz/block", post(projects_previz_block))
        .route("/projects/timeline/read", post(projects_timeline_read))
        .route("/projects/timeline/write", post(projects_timeline_write))
        .route("/projects/timeline/apply", post(projects_timeline_apply))
        .route("/projects/timeline/peaks", post(timeline_export::peaks))
        .route("/projects/timeline/qc", post(timeline_export::qc))
        .route(
            "/projects/timeline/footage/add",
            post(timeline_export::footage_add),
        )
        .route(
            "/projects/timeline/audio/add",
            post(timeline_export::audio_add),
        )
        .route(
            "/projects/timeline/use-in-cut",
            post(timeline_export::use_in_cut),
        )
        .route(
            "/projects/timeline/export/check",
            post(timeline_export::export_check),
        )
        .route(
            "/projects/timeline/export/queue",
            post(timeline_export::export_queue),
        )
        .route(
            "/projects/timeline/export/status",
            post(timeline_export::export_status),
        )
        .route(
            "/projects/timeline/export/cancel",
            post(timeline_export::export_cancel),
        )
        .route(
            "/projects/timeline/export/reveal",
            post(timeline_export::export_reveal),
        )
        .route("/projects/timeline/export", post(timeline_export::export))
        .route("/voice/generate", post(voice_runtime::generate))
        .route("/voice/import", post(voice_runtime::import))
        .route("/voice/take/import", post(voice_runtime::take_import))
        .route("/voice/take/recut", post(voice_runtime::take_recut))
        .route("/voice/take/sound", post(voice_runtime::take_sound))
        .route("/voice/take/to-cut", post(voice_runtime::take_to_cut))
        .route("/voice/take/words", post(voice_runtime::take_words))
        .route("/voice/takes", post(voice_runtime::takes))
        .route("/voice/targets", post(voice_runtime::targets))
        .route("/voice/transcribe", post(voice_runtime::transcribe))
        .route("/voice/state/read", post(voice_state_read))
        .route("/voice/state/write", post(voice_state_write))
        .route("/voice/take/set", post(voice_take_set))
        .route("/voice/match", post(voice_match))
        .route("/voice/history/read", post(voice_history_read))
        .route("/voice/history/add", post(voice_history_add))
        .fallback(any(unregistered_route));

    let media = Router::new()
        .route("/stream", get(media_stream).head(media_stream))
        .route("/thumb", get(media_thumb))
        .fallback(any(unregistered_route));

    Router::new()
        .route("/auth/bootstrap", get(bootstrap))
        .route("/auth/bootstrap/new", post(bootstrap_new))
        .route("/auth/logout", post(logout))
        .route("/events", get(events))
        .route(
            "/mcp",
            any(mcp::handler).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .nest("/api", api)
        .nest("/media", media)
        .fallback(any(static_handler))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
struct BootstrapQuery {
    token: Option<String>,
}

async fn bootstrap(
    State(state): State<Arc<AppState>>,
    Query(query): Query<BootstrapQuery>,
) -> Response {
    if !state.auth.consume_bootstrap(query.token.as_deref()) {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_bootstrap",
            "This sign-in link is invalid or was already used",
        );
    }
    let session = state.auth.create_session();
    let cookie = format!(
        "{COOKIE_NAME}={session}; Max-Age={}; Path=/; HttpOnly; SameSite=Strict",
        state.auth.session_ttl.as_secs()
    );
    Response::builder()
        .status(StatusCode::FOUND)
        .header(LOCATION, "/")
        .header(SET_COOKIE, cookie)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn bootstrap_new(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.auth.validate_bearer(
        &state.layout,
        headers.get(axum::http::header::AUTHORIZATION),
    ) {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "A bearer token is required",
        );
    }
    let token = state.auth.new_bootstrap();
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let base = if host.is_empty() {
        format!("http://{}:{}", state.config.host(), state.config.port())
    } else {
        format!("http://{host}")
    };
    Json(json!({"url": format!("{base}/auth/bootstrap?token={token}"), "expires_in": 300}))
        .into_response()
}

async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let session = cookie_value(&headers, COOKIE_NAME);
    state.auth.revoke_session(session.as_deref());
    let mut response = Json(json!({"ok": true})).into_response();
    let cookie = format!("{COOKIE_NAME}=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict");
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(SET_COOKIE, value);
    }
    response
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let comfy = comfy_status(&state).await;
    let ffmpeg = command_available("ffmpeg");
    Json(json!({
        "ok": true,
        "version": state.version(),
        "upstream": {"version": UPSTREAM_VERSION, "commit": UPSTREAM_COMMIT},
        "pid": std::process::id(),
        "uptime_seconds": state.started.elapsed().as_secs_f64(),
        "core": {"loaded": true, "routes": CORE_ROUTE_COUNT},
        "state": {"ready": true},
        "comfy": comfy,
        "ffmpeg": ffmpeg,
        "mcp": state.mcp_health(),
        "auth": {"cookie": true, "bearer": true}
    }))
}

async fn capabilities(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "version": state.version(),
        "upstream": {"version": UPSTREAM_VERSION, "commit": UPSTREAM_COMMIT},
        "core": {"loaded": true, "routes": CORE_ROUTE_COUNT},
        "pages": [],
        "generation": {"local_comfy": true, "paid": false},
        "mcp": state.mcp_capabilities(),
        "features": {"browser_ui": false, "media_stream": false, "sse": true}
    }))
}

async fn runtime(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "version": state.version(),
        "pid": std::process::id(),
        "port": state.config.port(),
        "host": state.config.host(),
        "started_at": state.started_at,
        "core": "loaded",
        "mcp": {
            "enabled": true,
            "profile": "full",
            "endpoint": "/mcp"
        }
    }))
}

fn parse_nvidia_smi(text: &str) -> Vec<Value> {
    let mut gpus = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        if parts.len() != 3 {
            continue;
        }
        let (Ok(used), Ok(total)) = (parts[1].parse::<f64>(), parts[2].parse::<f64>()) else {
            continue;
        };
        let used = used as i64;
        let total = total as i64;
        if total <= 0 || used < 0 {
            continue;
        }
        let name: String = parts[0].chars().take(120).collect();
        gpus.push(json!({
            "name": name,
            "memory_used_mb": used,
            "memory_total_mb": total
        }));
    }
    gpus
}

async fn system_gpu() -> Json<Value> {
    static CACHE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
    const TTL: Duration = Duration::from_secs(2);
    if let Some((at, value)) = CACHE.lock().expect("gpu cache").as_ref() {
        if at.elapsed() < TTL {
            return Json(value.clone());
        }
    }
    let output = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new("nvidia-smi")
            .args([
                "--query-gpu=name,memory.used,memory.total",
                "--format=csv,noheader,nounits",
            ])
            .output(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .filter(|output| output.status.success())
    .map(|output| String::from_utf8_lossy(&output.stdout).to_string());
    let gpus = output.as_deref().map(parse_nvidia_smi).unwrap_or_default();
    let value = json!({
        "schema": "studio.gpu-status/1",
        "available": !gpus.is_empty(),
        "gpus": gpus,
        "source": "nvidia-smi",
        "cached_seconds": 2.0
    });
    *CACHE.lock().expect("gpu cache") = Some((Instant::now(), value.clone()));
    Json(value)
}

async fn wan_catalog(State(state): State<Arc<AppState>>) -> Json<Value> {
    let comfy = comfy_status(&state).await;
    let health = if comfy.get("reachable").and_then(Value::as_bool) == Some(true) {
        "ready"
    } else {
        "offline"
    };
    Json(json!({
        "ok": true,
        "providers": [{
            "id": "wan-local",
            "label": "Local ComfyUI",
            "targets": [{
                "id": "wan-2.2-ti2v-5b",
                "label": "Wan 2.2 TI2V 5B (silent)",
                "input_kind": "text",
                "health": {"state": health},
                "controls": [
                    {"id": "width", "label": "Width", "kind": "integer", "min": 256, "max": 1024, "step": 16, "default": 640},
                    {"id": "height", "label": "Height", "kind": "integer", "min": 256, "max": 1024, "step": 16, "default": 384},
                    {"id": "frames", "label": "Frames", "kind": "integer", "min": 17, "max": 161, "step": 4, "default": 33},
                    {"id": "steps", "label": "Steps", "kind": "integer", "min": 4, "max": 40, "default": 10},
                    {"id": "cfg", "label": "CFG", "kind": "number", "min": 1.0, "max": 20.0, "step": 0.5, "default": 5.0},
                    {"id": "seed", "label": "Seed", "kind": "integer", "min": 0, "max": 9_223_372_036_854_775_807u64, "default": 42}
                ]
            }]
        }]
    }))
}

async fn events() -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let hello = json!({
        "events": misc::EVENTS,
        "v": 1,
        "at": Utc::now().timestamp_millis()
    });
    let stream =
        stream::once(async move { Ok(Event::default().event("hello").data(hello.to_string())) });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

async fn folders_list(State(state): State<Arc<AppState>>) -> Json<Value> {
    let config = Config::load(Some(state.layout.home.clone()));
    let folders: Vec<Value> = config
        .folder_rows()
        .into_iter()
        .map(|row| json!({"id": row.id, "name": row.name, "available": row.available}))
        .collect();
    Json(json!({"folders": folders}))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderAddBody {
    path: String,
}

async fn folders_add(
    State(state): State<Arc<AppState>>,
    auth: Extension<AuthKind>,
    Json(body): Json<FolderAddBody>,
) -> Response {
    if auth.0 != AuthKind::Cookie {
        return json_error(
            StatusCode::FORBIDDEN,
            "artist_only",
            "Folder approval is the artist's action in the browser",
        );
    }
    let mut config = Config::load(Some(state.layout.home.clone()));
    match config.add_folder(Path::new(body.path.trim())) {
        Ok(row) => Json(json!({
            "ok": true,
            "folder": {"id": row.id, "name": row.name, "available": row.available}
        }))
        .into_response(),
        Err(error) => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "folder_invalid",
            &error.to_string(),
        ),
    }
}

async fn folders_remove(
    State(state): State<Arc<AppState>>,
    auth: Extension<AuthKind>,
    axum::extract::Path(folder_id): axum::extract::Path<String>,
) -> Response {
    if auth.0 != AuthKind::Cookie {
        return json_error(
            StatusCode::FORBIDDEN,
            "artist_only",
            "Folder approval is the artist's action in the browser",
        );
    }
    let mut config = Config::load(Some(state.layout.home.clone()));
    match config.remove_folder(&folder_id) {
        Ok(true) => Json(json!({"ok": true})).into_response(),
        Ok(false) => json_error(
            StatusCode::NOT_FOUND,
            "folder_not_found",
            "That approved folder was not found",
        ),
        Err(error) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "folder_write_failed",
            &error.to_string(),
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectCreateBody {
    name: String,
    #[serde(default)]
    folder_id: Option<String>,
    #[serde(default)]
    directory: Option<String>,
    #[serde(default)]
    copy_state: Option<Value>,
}

async fn projects_create(
    State(state): State<Arc<AppState>>,
    auth: Extension<AuthKind>,
    Json(body): Json<ProjectCreateBody>,
) -> Response {
    if auth.0 != AuthKind::Cookie {
        return json_error(
            StatusCode::FORBIDDEN,
            "artist_only",
            "Create projects from the browser with a session",
        );
    }
    // A copied project's state carries the folders to approve (the reference
    // reads them from `copy_state.approvedRoots`); a Hermes-made project
    // approves no folder, and creation here is the artist's alone anyway.
    let copy_state = body.copy_state.as_ref();
    let roots: Vec<String> = match copy_state.and_then(|copy| copy.get("approvedRoots")) {
        None => Vec::new(),
        Some(value) => {
            let Some(array) = value.as_array() else {
                return project_error("invalid_project", "Project request is invalid");
            };
            if array.len() > 64 {
                return project_error("invalid_project", "Project request is invalid");
            }
            let mut roots = Vec::with_capacity(array.len());
            for root in array {
                let Some(text) = root.as_str() else {
                    return project_error("invalid_project", "approved roots are invalid");
                };
                if text.chars().count() > 32_767 {
                    return project_error("invalid_project", "approved roots are invalid");
                }
                // The reference's `_normalize_roots` opens every folder on the
                // write path: it must exist, be a directory and be no symlink.
                // A missing folder answers `project_not_found`, anything else
                // `invalid_project`; both through the reference's public
                // message table.
                let path = Path::new(text);
                match std::fs::symlink_metadata(path) {
                    Ok(meta) if meta.is_symlink() => {
                        return project_error("invalid_project", "Project request is invalid");
                    }
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => return project_error("invalid_project", "Project request is invalid"),
                    Err(_) => return project_error("project_not_found", "Project not found"),
                }
                roots.push(text.to_string());
            }
            roots
        }
    };
    let config = Config::load(Some(state.layout.home.clone()));
    let target = if let Some(folder_id) = body.folder_id.filter(|value| !value.is_empty()) {
        let Some(folder) = config.folder_path(&folder_id) else {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "folder_unavailable",
                "That approved folder was not found",
            );
        };
        folder.join(cineo_store::project::project_folder_name(&body.name))
    } else if let Some(directory) = body.directory.filter(|value| !value.is_empty()) {
        let path = PathBuf::from(directory);
        let allowed = config.folders().iter().any(|root| {
            let root = Path::new(root);
            path == root || path.starts_with(root)
        });
        if !allowed {
            return json_error(
                StatusCode::FORBIDDEN,
                "folder_not_approved",
                "Choose one of the approved folders",
            );
        }
        path
    } else {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "folder_required",
            "folder_id or directory is required",
        );
    };
    if let Some(parent) = target.parent() {
        if !parent.is_dir() {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "folder_invalid",
                "The project folder could not be created",
            );
        }
    }
    if let Err(error) = std::fs::create_dir_all(&target) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "folder_invalid",
            &error.to_string(),
        );
    }
    match cineo_store::project::create_project_with_copy(
        &state.layout.home,
        &target,
        &body.name,
        &roots,
        copy_state,
    ) {
        Ok(project) => Json(json!({
            "project": {
                "project_id": project.project_id,
                "name": project.name,
                "revision": project.project_revision
            },
            "shoot": {
                "revision": project.state_revision,
                "state": project.state
            }
        }))
        .into_response(),
        Err(error) => project_error_response(&error),
    }
}

async fn projects_recent(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(cineo_store::project::list_recent(&state.layout.home))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectDirectoryBody {
    directory: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SampleOpenBody {
    #[serde(default)]
    parent: Option<String>,
}

async fn projects_sample_open(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SampleOpenBody>,
) -> Response {
    let source = state.config.sample_dir();
    match cineo_store::project::open_sample(&state.layout.home, &source, body.parent.as_deref()) {
        Ok(value) => Json(value).into_response(),
        Err(error) => Json(json!({
            "error": {
                "code": error.code,
                "message": error.message,
                "retryable": false,
                "next": Value::Null
            }
        }))
        .into_response(),
    }
}

fn image_import_error(error: cineo_media::MediaError) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": {"code": error.code, "message": error.message}})),
    )
        .into_response()
}

pub(crate) fn import_picture(
    home: &Path,
    owner_scope: &str,
    operation_id: &str,
    data: &[u8],
    file_name: &str,
) -> Result<Value, cineo_media::MediaError> {
    let (job, replayed) =
        cineo_media::import_image(home, owner_scope, operation_id, data, file_name)?;
    // The Python import opens the scope's working context before the
    // ledger admission; Keep and Contexts build on that same work.
    let _ = crate::image_state::ensure_working_context(home, owner_scope, operation_id);
    Ok(json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_import_result",
        "owner_scope": owner_scope,
        "operation_id": operation_id,
        "image_producer_job_id": job.image_producer_job_id,
        "state": "published",
        "replayed": replayed,
        "width": job.width,
        "height": job.height,
        "imported": {
            "schema": "studio.image-import/1",
            "file_name": job.file_name,
            "source_sha256": job.source_sha256,
            "picture_sha256": job.picture_sha256,
            "source_format": job.source_format,
            "bit_depth": job.bit_depth,
            "orientation": 1,
            "icc": null,
            "alpha": job.alpha
        },
        "render_spec": null
    }))
}

fn valid_operation_id(value: &str) -> bool {
    value.len() == 38
        && value.starts_with("imgop_")
        && value[6..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_job_id(value: &str) -> bool {
    value.len() == 39
        && value.starts_with("imgjob_")
        && value[7..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn valid_take_id(value: &str) -> bool {
    let Some(body) = value.strip_prefix("studio:") else {
        return false;
    };
    if body.len() == 32 {
        return body.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    body.len() == 36
        && body.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn media_suffix(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "tif"
                | "tiff"
                | "mp4"
                | "mov"
                | "webm"
                | "mkv"
                | "m4v"
                | "avi"
                | "wav"
                | "mp3"
                | "flac"
                | "opus"
                | "ogg"
                | "m4a"
                | "aac"
        )
    )
}

fn project_roots(directory: &Path) -> Vec<PathBuf> {
    let directory = std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    let mut roots = vec![directory.clone()];
    let manifest = std::fs::read_to_string(directory.join("project.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if let Some(items) = manifest
        .as_ref()
        .and_then(|value| value.get("approved_roots"))
        .and_then(Value::as_array)
    {
        for item in items.iter().filter_map(Value::as_str) {
            let path = if item == "." {
                directory.clone()
            } else if Path::new(item).is_absolute() {
                PathBuf::from(item)
            } else {
                directory.join(item)
            };
            if let Ok(path) = std::fs::canonicalize(path) {
                if !roots.contains(&path) {
                    roots.push(path);
                }
            }
        }
    }
    roots
}

fn path_is_inside(path: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .any(|root| path == root || path.starts_with(root))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageImportBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    operation_id: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(rename = "data_b64", default)]
    data_b64: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    picked: bool,
}

async fn projects_image_import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImageImportBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-import-request/1")
    {
        return image_import_error(cineo_media::MediaError::new(
            "invalid_import",
            "The import request is invalid",
        ));
    }
    if !body.owner_scope.starts_with("film_owner:") || body.owner_scope.len() > 80 {
        return image_import_error(cineo_media::MediaError::new(
            "invalid_import",
            "The picture owner is invalid",
        ));
    }
    if !valid_operation_id(&body.operation_id) {
        return image_import_error(cineo_media::MediaError::new(
            "invalid_import",
            "The import operation is invalid",
        ));
    }
    if body.path.is_some() == body.data_b64.is_some() {
        return image_import_error(cineo_media::MediaError::new(
            "invalid_import",
            "Needs exactly one of a file path or picture bytes",
        ));
    }
    let (data, file_name) = if let Some(path) = body.path.as_deref() {
        let canonical = match std::fs::canonicalize(path) {
            Ok(path) => path,
            Err(_) => {
                return image_import_error(cineo_media::MediaError::new(
                    "file_missing",
                    "The file does not exist",
                ))
            }
        };
        if !canonical.is_file() {
            return image_import_error(cineo_media::MediaError::new(
                "file_missing",
                "The file does not exist",
            ));
        }
        let roots = if let Some(project_ref) = &body.project_ref {
            if !valid_project_id(&project_ref.project_id) {
                return image_import_error(cineo_media::MediaError::new(
                    "invalid_import",
                    "The project identity is invalid",
                ));
            }
            if body.owner_scope != format!("film_owner:{}", project_ref.project_id) {
                return image_import_error(cineo_media::MediaError::new(
                    "invalid_import",
                    "The picture owner does not match the project",
                ));
            }
            let directory = match project_ref
                .directory
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                Some(directory) => PathBuf::from(directory),
                None => match cineo_store::project::find_recent(
                    &state.layout.home,
                    &project_ref.project_id,
                ) {
                    Ok(directory) => directory,
                    Err(error) => {
                        return image_import_error(cineo_media::MediaError::new(
                            &error.code,
                            &error.message,
                        ))
                    }
                },
            };
            project_roots(&directory)
        } else if body.picked {
            canonical
                .parent()
                .map(|parent| vec![parent.to_path_buf()])
                .unwrap_or_default()
        } else {
            body.approved_roots
                .iter()
                .filter_map(|root| std::fs::canonicalize(root).ok())
                .collect()
        };
        if !path_is_inside(&canonical, &roots) {
            return image_import_error(cineo_media::MediaError::new(
                "path_refused",
                "The file is outside the folders Continuo may read",
            ));
        }
        if canonical.metadata().map(|meta| meta.len()).unwrap_or(0) > 64 * 1024 * 1024 {
            return image_import_error(cineo_media::MediaError::new(
                "picture_too_large",
                "The file is too large to import (over 64 MB)",
            ));
        }
        match std::fs::read(&canonical) {
            Ok(data) => {
                let name = body
                    .file_name
                    .clone()
                    .or_else(|| {
                        canonical
                            .file_name()
                            .map(|value| value.to_string_lossy().to_string())
                    })
                    .unwrap_or_else(|| "Pasted picture".to_string());
                (data, name)
            }
            Err(_) => {
                return image_import_error(cineo_media::MediaError::new(
                    "file_missing",
                    "The file does not exist",
                ))
            }
        }
    } else {
        let encoded = body.data_b64.as_deref().unwrap_or("");
        match base64::engine::general_purpose::STANDARD.decode(encoded) {
            Ok(data) => (
                data,
                body.file_name
                    .clone()
                    .unwrap_or_else(|| "Pasted picture".to_string()),
            ),
            Err(_) => {
                return image_import_error(cineo_media::MediaError::new(
                    "not_a_picture",
                    "The file is not a picture Continuo can open (PNG, JPEG, WebP or TIFF)",
                ))
            }
        }
    };
    match import_picture(
        &state.layout.home,
        &body.owner_scope,
        &body.operation_id,
        &data,
        &file_name,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => image_import_error(error),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImagePictureBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    owner_scope: String,
    image_producer_job_id: String,
}

async fn projects_image_picture(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImagePictureBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-producer-operation/1")
        || body
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "image_producer_picture")
    {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_import",
            "The picture request is invalid",
        );
    }
    let Some(job) = cineo_media::picture(&state.layout.home, &body.image_producer_job_id) else {
        return json_error(
            StatusCode::NOT_FOUND,
            "job_unknown",
            "Generation job is unknown",
        );
    };
    if job.owner_scope != body.owner_scope {
        return json_error(
            StatusCode::NOT_FOUND,
            "job_unknown",
            "Generation job is unknown",
        );
    }
    let Some(bytes) = std::fs::read(&job.path).ok() else {
        return json_error(
            StatusCode::NOT_FOUND,
            "job_unknown",
            "Generation job is unknown",
        );
    };
    Json(json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_producer_picture_result",
        "owner_scope": body.owner_scope,
        "image_producer_job_id": body.image_producer_job_id,
        "mime_type": job.mime_type,
        "width": job.width,
        "height": job.height,
        "sha256": job.sha256,
        "data_base64": base64::engine::general_purpose::STANDARD.encode(bytes)
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaListQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    kind: Option<String>,
}

fn job_label(text: &str) -> String {
    let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.chars().count() > 120 {
        let mut out: String = value.chars().take(119).collect();
        out.push('\u{2026}');
        out
    } else {
        value
    }
}

fn media_items(home: &Path, owner_scope: &str, project_id: &str) -> Vec<Value> {
    let mut items = Vec::new();
    for picture in cineo_media::list_pictures(home, owner_scope) {
        let fallback = if picture.prompt.trim().is_empty() {
            picture.image_producer_job_id.clone()
        } else {
            picture.prompt.clone()
        };
        let mut item = json!({
            "kind": "image",
            "module": "image",
            "item_id": picture.image_producer_job_id,
            "label": job_label(&fallback),
            "prompt": picture.prompt,
            "render_spec": null,
            "width": picture.width,
            "height": picture.height,
            "target_id": picture.target_id,
            "finished_at": picture.finished_at,
            "kept": false,
            "kept_name": null,
            "kept_at": null,
            "rating": 0,
            "rejected": false,
            "tags": [],
            "bin": if picture.imported { Value::String("imported".to_string()) } else { Value::Null },
            "by": "artist"
        });
        if let Some(source) = picture.source_sha256 {
            item["source_sha256"] = Value::String(source);
        }
        items.push(item);
    }
    for take in cineo_media::list_takes(home, project_id) {
        let mut item = json!({
            "kind": take.kind,
            "module": "shoot",
            "item_id": take.studio_job_id,
            "label": take.label,
            "prompt": take.prompt,
            "settings": take.settings,
            "target_id": take.target_id,
            "finished_at": take.finished_at,
            "has_file": take.has_file,
            "kept": false,
            "kept_name": null,
            "kept_at": null,
            "rating": 0,
            "rejected": false,
            "tags": [],
            "bin": null,
            "by": "artist"
        });
        if let Some(path) = take.path {
            if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                item["name"] = Value::String(name.to_string());
            }
        }
        items.push(item);
    }
    items.sort_by(|left, right| {
        let left = left
            .get("finished_at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let right = right
            .get("finished_at")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        right
            .partial_cmp(&left)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    items
}

fn media_counts(items: &[Value], include_rejected: bool, min_rating: u8) -> Value {
    let rejected_count = items
        .iter()
        .filter(|item| item.get("rejected").and_then(Value::as_bool) == Some(true))
        .count();
    let visible = |item: &&Value| {
        item.get("rejected").and_then(Value::as_bool) != Some(true) || include_rejected
    };
    let not_rejected = |item: &&Value| item.get("rejected").and_then(Value::as_bool) != Some(true);
    let kind_count = |kind: &str| {
        items
            .iter()
            .filter(|item| visible(item))
            .filter(|item| item.get("kind").and_then(Value::as_str) == Some(kind))
            .count()
    };
    let all = items.iter().filter(visible).count();
    let kept = items
        .iter()
        .filter(visible)
        .filter(|item| item.get("kept").and_then(Value::as_bool) == Some(true))
        .count();
    let rated = items
        .iter()
        .filter(visible)
        .filter(|item| {
            item.get("rating").and_then(Value::as_u64).unwrap_or(0) >= u64::from(min_rating)
        })
        .count();
    let bins_all = items.iter().filter(not_rejected).count();
    let bins_kept = items
        .iter()
        .filter(not_rejected)
        .filter(|item| item.get("kept").and_then(Value::as_bool) == Some(true))
        .count();
    let bins_imported = items
        .iter()
        .filter(not_rejected)
        .filter(|item| item.get("bin").and_then(Value::as_str) == Some("imported"))
        .count();
    json!({
        "all": all,
        "image": kind_count("image"),
        "video": kind_count("video"),
        "audio": kind_count("audio"),
        "mark_any": all,
        "mark_kept": kept,
        "mark_rated": rated,
        "mark_rejected": rejected_count,
        "everything": all,
        "bins": {
            "all": bins_all,
            "kept": bins_kept,
            "imported": bins_imported,
            "rejected": rejected_count,
            "running": 0,
            "failed": 0
        }
    })
}

fn media_filter(
    items: Vec<Value>,
    kind: &str,
    query: &str,
    mark: &str,
    include_rejected: bool,
    min_rating: u8,
) -> Vec<Value> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .collect();
    items
        .into_iter()
        .filter(|item| {
            let rejected = item.get("rejected").and_then(Value::as_bool) == Some(true);
            if mark == "rejected" {
                if !rejected {
                    return false;
                }
            } else if rejected && !include_rejected {
                return false;
            }
            if mark == "kept" && item.get("kept").and_then(Value::as_bool) != Some(true) {
                return false;
            }
            if mark == "rated"
                && item.get("rating").and_then(Value::as_u64).unwrap_or(0) < u64::from(min_rating)
            {
                return false;
            }
            let item_kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
            if kind != "all" && item_kind != kind {
                return false;
            }
            if terms.is_empty() {
                return true;
            }
            let mut text = String::new();
            for key in ["prompt", "label", "name"] {
                if let Some(value) = item.get(key).and_then(Value::as_str) {
                    text.push_str(value);
                    text.push(' ');
                }
            }
            let text = text.to_lowercase();
            terms.iter().all(|term| text.contains(term))
        })
        .collect()
}

fn media_sort(items: &mut [Value], sort: &str) {
    match sort {
        "oldest" => items.sort_by(|left, right| {
            let left = left
                .get("finished_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let right = right
                .get("finished_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            left.partial_cmp(&right)
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        "name" => items.sort_by(|left, right| {
            let left = left.get("label").and_then(Value::as_str).unwrap_or("");
            let right = right.get("label").and_then(Value::as_str).unwrap_or("");
            left.to_lowercase().cmp(&right.to_lowercase())
        }),
        _ => items.sort_by(|left, right| {
            let left = left
                .get("finished_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let right = right
                .get("finished_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            right
                .partial_cmp(&left)
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
}

fn with_media_refs(mut item: Value) -> Value {
    let kind = item
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let has_file = item
        .get("has_file")
        .and_then(Value::as_bool)
        .unwrap_or(kind == "image");
    if !has_file {
        return item;
    }
    let Some(id) = item.get("item_id").and_then(Value::as_str) else {
        return item;
    };
    let id = id.to_string();
    item["stream_ref"] = Value::String(id.clone());
    item["thumb_ref"] = Value::String(id.clone());
    item["stream_url"] = Value::String(format!("/media/stream?ref={id}"));
    item["thumb_url"] = Value::String(format!("/media/thumb?ref={id}"));
    if kind == "image" && item.get("name").is_none() {
        let name = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        item["name"] = Value::String(name);
    }
    item
}

fn apply_media_marks(items: &mut [Value], marks: &Map<String, Value>) {
    for item in items {
        let Some(id) = item.get("item_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(mark) = marks.get(id).and_then(Value::as_object) else {
            continue;
        };
        if let Some(rating) = mark.get("rating").and_then(Value::as_u64) {
            item["rating"] = Value::from(rating);
        }
        if mark.get("rejected").and_then(Value::as_bool) == Some(true) {
            item["rejected"] = Value::Bool(true);
        }
        if let Some(tags) = mark.get("tags").and_then(Value::as_array) {
            item["tags"] = Value::Array(tags.clone());
        }
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
        if matches!(kind, "video" | "audio")
            && mark.get("kept").and_then(Value::as_bool) == Some(true)
        {
            item["kept"] = Value::Bool(true);
            item["kept_at"] = mark.get("kept_at").cloned().unwrap_or(Value::Null);
        }
    }
}

fn read_media_marks(
    home: &Path,
    owner_scope: &str,
    directory: Option<&Path>,
) -> (Map<String, Value>, &'static str) {
    match cineo_media::marks::read(home, owner_scope, directory) {
        Ok(value) => (
            value
                .get("items")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            "ok",
        ),
        Err(_) => (Map::new(), "unavailable"),
    }
}

async fn projects_media(
    State(state): State<Arc<AppState>>,
    AxumPath(project_id): AxumPath<String>,
    Query(query): Query<MediaListQuery>,
) -> Response {
    if !valid_project_id(&project_id) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_project",
            "Invalid project ID",
        );
    }
    let directory = match cineo_store::project::find_recent(&state.layout.home, &project_id) {
        Ok(directory) => directory,
        Err(_) => return Json(json!({
            "ok": false,
            "error": {"code": "project_unavailable", "message": "The project folder is unavailable"}
        }))
        .into_response(),
    };
    if cineo_store::project::read_project(&directory, Some(&project_id)).is_err() {
        return Json(json!({
            "ok": false,
            "error": {"code": "project_unavailable", "message": "The project folder is unavailable"}
        }))
        .into_response();
    }
    let owner_scope = format!("film_owner:{project_id}");
    let (marks, marks_state) =
        read_media_marks(&state.layout.home, &owner_scope, Some(directory.as_path()));
    let mut items = media_items(&state.layout.home, &owner_scope, &project_id);
    apply_media_marks(&mut items, &marks);
    let counts = media_counts(&items, false, 1);
    let kind = query.kind.as_deref().unwrap_or("all");
    let limit = query.limit.unwrap_or(200).clamp(1, 500);
    let filtered = media_filter(items.clone(), kind, "", "any", false, 1);
    let total = filtered.len();
    let page: Vec<Value> = filtered
        .into_iter()
        .take(limit)
        .map(with_media_refs)
        .collect();
    Json(json!({
        "ok": true,
        "data": {
            "schema": "studio.media-feed/1",
            "owner_scope": owner_scope,
            "sources": {"image": "ok", "shoot": "ok"},
            "items": page,
            "total": total,
            "counts": {
                "all": counts["all"],
                "image": counts["image"],
                "video": counts["video"],
                "audio": counts["audio"],
                "mark_any": counts["mark_any"],
                "mark_kept": counts["mark_kept"],
                "mark_rated": counts["mark_rated"],
                "mark_rejected": counts["mark_rejected"],
                "everything": counts["everything"]
            },
            "has_more": total > limit,
            "next_before": null,
            "bin_counts": counts["bins"],
            "marks": marks_state,
            "window_limited": false,
            "project_id": project_id
        }
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaFeedBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    mark: Option<String>,
    #[serde(default)]
    min_rating: Option<u8>,
    #[serde(default)]
    include_rejected: bool,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    before: Option<String>,
}

fn media_cursor(item: &Value, sort: &str) -> Option<String> {
    let id = item.get("item_id").and_then(Value::as_str)?;
    let raw = json!({"id": id, "sort": sort}).to_string();
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn media_start(items: &[Value], before: Option<&str>) -> usize {
    let Some(before) = before else {
        return 0;
    };
    let Ok(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(before) else {
        return 0;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&raw) else {
        return 0;
    };
    let Some(id) = value.get("id").and_then(Value::as_str) else {
        return 0;
    };
    items
        .iter()
        .position(|item| item.get("item_id").and_then(Value::as_str) == Some(id))
        .map(|index| index + 1)
        .unwrap_or(0)
}

async fn media_feed(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaFeedBody>,
) -> Response {
    let _ = (body.min_rating, body.include_rejected);
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.media-feed/1")
    {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media request is invalid",
        );
    }
    let Some(project_id) = body.owner_scope.strip_prefix("film_owner:") else {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media owner is invalid",
        );
    };
    if project_id != "scratch" && !valid_project_id(project_id) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media owner is invalid",
        );
    }
    let directory = if project_id == "scratch" {
        None
    } else {
        let directory = match cineo_store::project::find_recent(&state.layout.home, project_id) {
            Ok(directory) => directory,
            Err(_) => {
                return json_error(
                    StatusCode::NOT_FOUND,
                    "project_not_found",
                    "Project not found",
                )
            }
        };
        if cineo_store::project::read_project(&directory, Some(project_id)).is_err() {
            return json_error(
                StatusCode::NOT_FOUND,
                "project_not_found",
                "Project not found",
            );
        }
        Some(directory)
    };
    let (marks, marks_state) =
        read_media_marks(&state.layout.home, &body.owner_scope, directory.as_deref());
    let mut items = media_items(&state.layout.home, &body.owner_scope, project_id);
    apply_media_marks(&mut items, &marks);
    let include_rejected = body.include_rejected;
    let min_rating = body.min_rating.unwrap_or(1);
    let counts = media_counts(&items, include_rejected, min_rating);
    let mut filtered = media_filter(
        items,
        body.kind.as_deref().unwrap_or("all"),
        body.query.as_deref().unwrap_or(""),
        body.mark.as_deref().unwrap_or("any"),
        include_rejected,
        min_rating,
    );
    let sort = body.sort.as_deref().unwrap_or("newest");
    media_sort(&mut filtered, sort);
    let limit = body.limit.unwrap_or(120).clamp(1, 500);
    let total = filtered.len();
    let start = media_start(&filtered, body.before.as_deref());
    let page: Vec<Value> = filtered.iter().skip(start).take(limit).cloned().collect();
    let more = start + page.len() < total;
    let next_before = if more {
        page.last()
            .and_then(|item| media_cursor(item, sort))
            .map(Value::String)
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Json(json!({
        "schema": "studio.media-feed/1",
        "owner_scope": body.owner_scope,
        "sources": {"image": "ok", "shoot": "ok"},
        "items": page,
        "total": total,
        "counts": {
            "all": counts["all"],
            "image": counts["image"],
            "video": counts["video"],
            "audio": counts["audio"],
            "mark_any": counts["mark_any"],
            "mark_kept": counts["mark_kept"],
            "mark_rated": counts["mark_rated"],
            "mark_rejected": counts["mark_rejected"],
            "everything": counts["everything"]
        },
        "has_more": more,
        "next_before": next_before,
        "bin_counts": counts["bins"],
        "marks": marks_state,
        "window_limited": false
    }))
    .into_response()
}

fn valid_mark_item(value: &str) -> bool {
    if value.len() == 39 && value.starts_with("imgjob_") {
        return value[7..].bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    if let Some(hash) = value.strip_prefix("file:") {
        return hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    valid_take_id(value)
}

fn marks_error(error: cineo_media::MediaError) -> Response {
    let status = match error.code.as_str() {
        "media_marks_conflict" => StatusCode::CONFLICT,
        "picture_keep_is_image" | "media_marks_full" => StatusCode::UNPROCESSABLE_ENTITY,
        "project_not_found" => StatusCode::NOT_FOUND,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    (
        status,
        Json(json!({"error": {"code": error.code, "message": error.message}})),
    )
        .into_response()
}

fn marks_directory(
    state: &AppState,
    owner_scope: &str,
) -> Result<Option<PathBuf>, cineo_store::project::ProjectError> {
    let Some(project_id) = owner_scope.strip_prefix("film_owner:") else {
        return Err(cineo_store::project::ProjectError {
            code: "project_not_found".to_string(),
            message: "Project not found".to_string(),
        });
    };
    if project_id == "scratch" {
        return Ok(None);
    }
    if !valid_project_id(project_id) {
        return Err(cineo_store::project::ProjectError {
            code: "project_not_found".to_string(),
            message: "Project not found".to_string(),
        });
    }
    let directory = cineo_store::project::find_recent(&state.layout.home, project_id)?;
    cineo_store::project::read_project(&directory, Some(project_id))?;
    Ok(Some(directory))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaMarksReadBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaMarkChange {
    item_id: String,
    #[serde(default)]
    rating: Option<u8>,
    #[serde(default)]
    rejected: Option<bool>,
    #[serde(default)]
    kept: Option<bool>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaMarksWriteBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    expected_revision: u64,
    changes: Vec<MediaMarkChange>,
}

fn valid_marks_schema(schema: Option<&str>) -> bool {
    schema.is_none_or(|schema| schema == "studio.media-marks/1")
}

fn valid_owner_scope(owner_scope: &str) -> bool {
    owner_scope
        .strip_prefix("film_owner:")
        .is_some_and(|value| value == "scratch" || valid_project_id(value))
}

async fn media_marks_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaMarksReadBody>,
) -> Response {
    if !valid_marks_schema(body.schema.as_deref()) || !valid_owner_scope(&body.owner_scope) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media marks request is invalid",
        );
    }
    let directory = match marks_directory(&state, &body.owner_scope) {
        Ok(directory) => directory,
        Err(error) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "project_not_found", "message": error.message}})),
            )
                .into_response()
        }
    };
    match cineo_media::marks::read(&state.layout.home, &body.owner_scope, directory.as_deref()) {
        Ok(mut value) => {
            value["schema"] = Value::String("studio.media-marks/1".to_string());
            value["owner_scope"] = Value::String(body.owner_scope);
            Json(value).into_response()
        }
        Err(error) => marks_error(error),
    }
}

fn clean_mark(mark: &mut Map<String, Value>) {
    mark.retain(|_, value| match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::Array(value) => !value.is_empty(),
        _ => true,
    });
}

async fn media_marks_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MediaMarksWriteBody>,
) -> Response {
    if !valid_marks_schema(body.schema.as_deref()) || !valid_owner_scope(&body.owner_scope) {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media marks request is invalid",
        );
    }
    if body.changes.is_empty() || body.changes.len() > 500 {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The media marks request is invalid",
        );
    }
    for change in &body.changes {
        if !valid_mark_item(&change.item_id) {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "The media marks request is invalid",
            );
        }
        if change.rating.is_some_and(|rating| rating > 5) {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request",
                "The media marks request is invalid",
            );
        }
        if change.kept == Some(true) && change.item_id.starts_with("imgjob_") {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "picture_keep_is_image",
                "A picture is kept through Image (continuo_image_keep), not through marks.",
            );
        }
        if let Some(tags) = &change.tags {
            if tags.len() > 20
                || tags.iter().any(|tag| {
                    let trimmed = tag.trim();
                    trimmed.is_empty() || trimmed.chars().count() > 40
                })
            {
                return json_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_request",
                    "The media marks request is invalid",
                );
            }
        }
    }
    let directory = match marks_directory(&state, &body.owner_scope) {
        Ok(directory) => directory,
        Err(error) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"code": "project_not_found", "message": error.message}})),
            )
                .into_response()
        }
    };
    let current =
        match cineo_media::marks::read(&state.layout.home, &body.owner_scope, directory.as_deref())
        {
            Ok(value) => value,
            Err(error) => return marks_error(error),
        };
    let mut items = current
        .get("items")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
    for change in body.changes {
        let mut mark = items
            .get(&change.item_id)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(rating) = change.rating {
            mark.insert("rating".to_string(), Value::from(rating));
        }
        if let Some(rejected) = change.rejected {
            mark.insert("rejected".to_string(), Value::Bool(rejected));
        }
        if let Some(kept) = change.kept {
            mark.insert("kept".to_string(), Value::Bool(kept));
            mark.insert(
                "kept_at".to_string(),
                if kept { Value::from(now) } else { Value::Null },
            );
        }
        if let Some(tags) = change.tags {
            let mut seen: Vec<String> = Vec::new();
            let mut normalized = Vec::new();
            for tag in tags {
                let tag = tag.split_whitespace().collect::<Vec<_>>().join(" ");
                if tag.is_empty()
                    || seen
                        .iter()
                        .any(|value| value.to_lowercase() == tag.to_lowercase())
                {
                    continue;
                }
                seen.push(tag.clone());
                normalized.push(Value::String(tag));
            }
            mark.insert("tags".to_string(), Value::Array(normalized));
        }
        clean_mark(&mut mark);
        if mark.is_empty() {
            items.remove(&change.item_id);
        } else {
            items.insert(change.item_id, Value::Object(mark));
        }
    }
    if items.len() > 5000 {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "media_marks_full",
            "This project holds too many marks.",
        );
    }
    match cineo_media::marks::write(
        &state.layout.home,
        &body.owner_scope,
        directory.as_deref(),
        body.expected_revision,
        items,
    ) {
        Ok(mut value) => {
            value["schema"] = Value::String("studio.media-marks/1".to_string());
            value["owner_scope"] = Value::String(body.owner_scope);
            Json(value).into_response()
        }
        Err(error) => marks_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct MediaRefQuery {
    #[serde(rename = "ref", default)]
    reference: String,
}

fn media_bytes(body: Vec<u8>, content_type: &str, head: bool) -> Response {
    let length = body.len();
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).unwrap_or(HeaderValue::from_static("0")),
    );
    headers.insert(
        axum::http::header::ACCEPT_RANGES,
        HeaderValue::from_static("none"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    (
        StatusCode::OK,
        headers,
        if head {
            Body::empty()
        } else {
            Body::from(body)
        },
    )
        .into_response()
}

enum RangeRequest {
    None,
    Valid(u64, u64),
    Invalid,
}

fn parse_range(value: Option<&str>, size: u64) -> RangeRequest {
    let Some(value) = value else {
        return RangeRequest::None;
    };
    if !value.starts_with("bytes=") {
        return RangeRequest::None;
    }
    let spec = value[6..].split(',').next().unwrap_or("").trim();
    let Some((start_text, end_text)) = spec.split_once('-') else {
        return RangeRequest::Invalid;
    };
    let parsed = (|| {
        if start_text.is_empty() {
            let length = end_text.parse::<u64>().ok()?;
            if length == 0 || size == 0 {
                return None;
            }
            Some((size.saturating_sub(length), size - 1))
        } else {
            let start = start_text.parse::<u64>().ok()?;
            if start >= size {
                return None;
            }
            let end = if end_text.is_empty() {
                size - 1
            } else {
                end_text.parse::<u64>().ok()?.min(size - 1)
            };
            if end < start {
                return None;
            }
            Some((start, end))
        }
    })();
    match parsed {
        Some((start, end)) => RangeRequest::Valid(start, end),
        None => RangeRequest::Invalid,
    }
}

fn video_poster(path: &Path) -> Option<Vec<u8>> {
    let ffmpeg = std::env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string());
    let output = std::process::Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-ss", "0.1", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=480:-2",
            "-q:v",
            "4",
            "-f",
            "image2",
            "-vcodec",
            "mjpeg",
            "-pix_fmt",
            "yuvj420p",
            "-",
        ])
        .output()
        .ok()?;
    if output.status.success() && output.stdout.starts_with(&[0xff, 0xd8]) {
        Some(output.stdout)
    } else {
        None
    }
}

fn starlette_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-' | '~' | '/') {
            out.push(character);
            continue;
        }
        let mut buffer = [0_u8; 4];
        for byte in character.encode_utf8(&mut buffer).as_bytes() {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn serve_file(path: PathBuf, request: Request) -> Response {
    serve_file_named(path, request, None).await
}

pub(crate) async fn serve_file_named(
    path: PathBuf,
    request: Request,
    download_name: Option<&str>,
) -> Response {
    use std::io::SeekFrom;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let size = match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_file() => metadata.len(),
        _ => {
            return json_error(
                StatusCode::NOT_FOUND,
                "media_not_found",
                "That media reference is not available",
            )
        }
    };
    let range = parse_range(
        request
            .headers()
            .get(axum::http::header::RANGE)
            .and_then(|value| value.to_str().ok()),
        size,
    );
    let (status, start, length) = match range {
        RangeRequest::Invalid => {
            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}"))
                    .unwrap_or(HeaderValue::from_static("bytes */0")),
            );
            return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
        }
        RangeRequest::Valid(start, end) => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        RangeRequest::None => (StatusCode::OK, 0, size),
    };
    let content_type = mime_guess::from_path(&path)
        .first_or_octet_stream()
        .to_string();
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string()).unwrap_or(HeaderValue::from_static("0")),
    );
    headers.insert(
        axum::http::header::ACCEPT_RANGES,
        HeaderValue::from_static("bytes"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=60"),
    );
    if let Some(name) = download_name {
        let encoded = starlette_quote(name);
        let disposition = if encoded != name {
            format!("attachment; filename*=utf-8''{encoded}")
        } else {
            format!("attachment; filename=\"{name}\"")
        };
        if let Ok(value) = HeaderValue::from_str(&disposition) {
            headers.insert(axum::http::header::CONTENT_DISPOSITION, value);
        }
    }
    if status == StatusCode::PARTIAL_CONTENT {
        headers.insert(
            axum::http::header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{}/{}", start + length - 1, size))
                .unwrap_or(HeaderValue::from_static("bytes */0")),
        );
    }
    if request.method() == Method::HEAD {
        return (status, headers, Body::empty()).into_response();
    }
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(_) => {
            return json_error(
                StatusCode::NOT_FOUND,
                "media_not_found",
                "That media reference is not available",
            )
        }
    };
    if start > 0 && file.seek(SeekFrom::Start(start)).await.is_err() {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "media_unavailable",
            "That media file could not be read",
        );
    }
    let body = Body::from_stream(stream::unfold(
        (file, length),
        |(mut file, remaining)| async move {
            if remaining == 0 {
                return None;
            }
            let size = remaining.min(256 * 1024);
            let mut buffer = vec![0_u8; size as usize];
            match file.read(&mut buffer).await {
                Ok(0) => None,
                Ok(read) => {
                    buffer.truncate(read);
                    Some((
                        Ok::<_, std::io::Error>(Bytes::from(buffer)),
                        (file, remaining - read as u64),
                    ))
                }
                Err(error) => Some((Err(error), (file, 0))),
            }
        },
    ));
    (status, headers, body).into_response()
}

async fn media_stream(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MediaRefQuery>,
    request: Request,
) -> Response {
    if valid_job_id(&query.reference) {
        return match cineo_media::picture(&state.layout.home, &query.reference) {
            Some(picture) => match std::fs::read(&picture.path) {
                Ok(bytes) => {
                    media_bytes(bytes, &picture.mime_type, request.method() == Method::HEAD)
                }
                Err(_) => json_error(
                    StatusCode::NOT_FOUND,
                    "media_not_found",
                    "That media reference is not available",
                ),
            },
            None => json_error(
                StatusCode::NOT_FOUND,
                "media_not_found",
                "That media reference is not available",
            ),
        };
    }
    if valid_take_id(&query.reference) {
        return match cineo_media::take(&state.layout.home, &query.reference)
            .and_then(|take| take.path)
        {
            Some(path) => serve_file(path, request).await,
            None => json_error(
                StatusCode::NOT_FOUND,
                "media_not_found",
                "That media reference is not available",
            ),
        };
    }
    if let Some(entry) = state.media_refs.get(&query.reference) {
        if media_suffix(&entry.path) && entry.path.is_file() {
            return serve_file(entry.path, request).await;
        }
        return json_error(
            StatusCode::NOT_FOUND,
            "media_not_found",
            "That media reference is not available",
        );
    }
    json_error(
        StatusCode::NOT_FOUND,
        "media_not_found",
        "That media reference is not available",
    )
}

async fn media_thumb(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MediaRefQuery>,
) -> Response {
    if valid_job_id(&query.reference) {
        return match cineo_media::thumbnail(&state.layout.home, &query.reference, 480, 82) {
            Some(bytes) => media_bytes(bytes, "image/jpeg", false),
            None => json_error(
                StatusCode::NOT_FOUND,
                "media_not_found",
                "That thumbnail is not available",
            ),
        };
    }
    if valid_take_id(&query.reference) {
        return match cineo_media::take(&state.layout.home, &query.reference) {
            Some(take) if take.kind == "video" => {
                match take.path.and_then(|path| video_poster(&path)) {
                    Some(bytes) => media_bytes(bytes, "image/jpeg", false),
                    None => json_error(
                        StatusCode::NOT_FOUND,
                        "media_not_found",
                        "That thumbnail is not available",
                    ),
                }
            }
            _ => json_error(
                StatusCode::NOT_FOUND,
                "media_not_found",
                "That thumbnail is not available",
            ),
        };
    }
    if let Some(entry) = state.media_refs.get(&query.reference) {
        return match entry.media_kind.as_str() {
            "image" => {
                if let Some(bytes) = cineo_media::thumbnail_file(&entry.path, 480, 82) {
                    media_bytes(bytes, "image/jpeg", false)
                } else {
                    match std::fs::read(&entry.path) {
                        Ok(bytes) => media_bytes(
                            bytes,
                            mime_guess::from_path(&entry.path)
                                .first_or_octet_stream()
                                .as_ref(),
                            false,
                        ),
                        Err(_) => json_error(
                            StatusCode::NOT_FOUND,
                            "media_not_found",
                            "That thumbnail is not available",
                        ),
                    }
                }
            }
            "video" => match video_poster(&entry.path) {
                Some(bytes) => media_bytes(bytes, "image/jpeg", false),
                None => json_error(
                    StatusCode::NOT_FOUND,
                    "media_not_found",
                    "That thumbnail is not available",
                ),
            },
            _ => json_error(
                StatusCode::NOT_FOUND,
                "media_not_found",
                "That thumbnail is not available",
            ),
        };
    }
    json_error(
        StatusCode::NOT_FOUND,
        "media_not_found",
        "That thumbnail is not available",
    )
}

static PLANNING_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn planning_directory(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<PathBuf, cineo_store::project::ProjectError> {
    if !valid_project_id(&reference.project_id) {
        return Err(cineo_store::project::ProjectError {
            code: "project_not_found".to_string(),
            message: "Project not found".to_string(),
        });
    }
    let directory = match reference
        .directory
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(directory) => PathBuf::from(directory),
        None => cineo_store::project::find_recent(&state.layout.home, &reference.project_id)?,
    };
    cineo_store::project::read_project(&directory, Some(&reference.project_id))?;
    std::fs::canonicalize(directory).map_err(|_| cineo_store::project::ProjectError {
        code: "project_unavailable".to_string(),
        message: "The project folder is unavailable".to_string(),
    })
}

fn load_planning(
    directory: &Path,
    file: &str,
    empty: Value,
    schema: &str,
) -> Result<Value, String> {
    let path = directory.join("state").join(file);
    if !path.is_file() {
        return Ok(empty);
    }
    let raw = std::fs::read_to_string(&path).map_err(|_| "planning_unavailable".to_string())?;
    let value: Value =
        serde_json::from_str(&raw).map_err(|_| "planning_unavailable".to_string())?;
    if value.get("schema").and_then(Value::as_str) != Some(schema) {
        return Err("planning_unavailable".to_string());
    }
    Ok(value)
}

fn save_planning(directory: &Path, file: &str, document: &Value) -> Result<(), String> {
    let path = directory.join("state").join(file);
    let bytes = serde_json::to_vec(document).map_err(|_| "planning_unavailable".to_string())?;
    cineo_store::atomic_write(&path, &bytes, 0o600).map_err(|_| "planning_unavailable".to_string())
}

fn planning_error(code: &str, message: &str) -> Response {
    Json(json!({"ok": false, "reason_code": code, "message": message})).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShotPlanReadBody {
    project_ref: ProjectReferenceBody,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShotPlanWriteBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    #[serde(default)]
    changes: Vec<Value>,
    #[serde(default)]
    board: Option<Value>,
}

async fn projects_shot_plan_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ShotPlanReadBody>,
) -> Response {
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let document = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let public = cineo_plan::public_shot_plan(&document);
    Json(json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "migrated": 0,
        "schema": public["schema"],
        "revision": public["revision"],
        "shots": public["shots"],
        "board_order": public["board_order"],
        "vocabulary": public["vocabulary"]
    }))
    .into_response()
}

async fn projects_shot_plan_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ShotPlanWriteBody>,
) -> Response {
    if body.changes.len() > 500 {
        return planning_error("plan_invalid", "Too many changes.");
    }
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut document = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let revision = document
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if revision != body.expected_revision {
        return Json(json!({
            "ok": false,
            "reason_code": "plan_conflict",
            "message": "The plan changed meanwhile.",
            "revision": revision
        }))
        .into_response();
    }
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let touched = match cineo_plan::apply_shot_plan(
        &mut document,
        &body.changes,
        body.board.as_ref(),
        "artist",
        &at,
    ) {
        Ok(touched) => touched,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    document["revision"] = Value::from(revision + 1);
    if let Err(code) = save_planning(&directory, "shot-plan.json", &document) {
        return planning_error(&code, "The plan could not be saved.");
    }
    let public = cineo_plan::public_shot_plan(&document);
    Json(json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "touched": touched,
        "schema": public["schema"],
        "revision": public["revision"],
        "shots": public["shots"],
        "board_order": public["board_order"],
        "vocabulary": public["vocabulary"]
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrevizReadBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    scene: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrevizBlockBody {
    project_ref: ProjectReferenceBody,
    scene: String,
}

async fn projects_previz_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PrevizReadBody>,
) -> Response {
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let previz = match load_planning(
        &directory,
        "previz.json",
        cineo_plan::empty_previz(),
        "studio.previz/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The previz set is unavailable."),
    };
    let plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let public = cineo_plan::public_previz(&previz, body.scene.as_deref());
    let cameras = cineo_plan::cameras_public(&plan);
    Json(json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "schema": public["schema"],
        "revision": public["revision"],
        "scenes": public["scenes"],
        "proposals": public["proposals"],
        "conventions": public["conventions"],
        "cameras": cameras,
        "shot_plan_revision": plan.get("revision").and_then(Value::as_u64).unwrap_or(0)
    }))
    .into_response()
}

async fn projects_previz_block(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PrevizBlockBody>,
) -> Response {
    if body.scene.len() != 10
        || !body.scene.starts_with("s-")
        || !body.scene[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return planning_error("scene_invalid", "A scene id is s-<8 hex>.");
    }
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let script = match cineo_store::project::read_script(
        &state.layout.home,
        &body.project_ref.project_id,
        Some(directory.to_string_lossy().as_ref()),
        "structured",
    ) {
        Ok(script) if script.get("exists").and_then(Value::as_bool) == Some(true) => script,
        _ => return planning_error("script_missing", "The project has no script yet."),
    };
    let script_state = script.get("state").cloned().unwrap_or(Value::Null);
    let mut previz = match load_planning(
        &directory,
        "previz.json",
        cineo_plan::empty_previz(),
        "studio.previz/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The previz set is unavailable."),
    };
    let mut plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let mut elements = match load_planning(
        &directory,
        "elements.json",
        cineo_plan::empty_elements(),
        "studio.elements/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The elements are unavailable."),
    };
    let seeded = cineo_plan::seed_elements(
        &mut elements,
        &cineo_plan::script_characters(&script_state),
        &cineo_plan::script_places(&script_state),
    );
    if seeded > 0 {
        let revision = elements
            .get("revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        elements["revision"] = Value::from(revision + 1);
        let _ = save_planning(&directory, "elements.json", &elements);
    }
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let cameras = match cineo_plan::block_scene(
        &mut previz,
        &mut plan,
        &body.scene,
        &script_state,
        Some(&elements),
        "artist",
        &at,
    ) {
        Ok(cameras) => cameras,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    if let Err(code) = save_planning(&directory, "shot-plan.json", &plan) {
        return planning_error(&code, "The plan could not be saved.");
    }
    if let Err(code) = save_planning(&directory, "previz.json", &previz) {
        return planning_error(&code, "The previz set could not be saved.");
    }
    let public = cineo_plan::public_previz(&previz, Some(&body.scene));
    let proposal = previz
        .get("proposals")
        .and_then(Value::as_array)
        .and_then(|proposals| proposals.last())
        .and_then(|proposal| proposal.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    Json(json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "schema": public["schema"],
        "revision": public["revision"],
        "scenes": public["scenes"],
        "proposals": public["proposals"],
        "conventions": public["conventions"],
        "cameras": cineo_plan::cameras_public(&plan),
        "shot_plan_revision": plan.get("revision").and_then(Value::as_u64).unwrap_or(0),
        "proposal": proposal,
        "cameras_added": cameras
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElementsReadBody {
    project_ref: ProjectReferenceBody,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElementsWriteBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    #[serde(default)]
    changes: Vec<Value>,
    #[serde(default)]
    remove: Vec<String>,
}

fn script_state_for(
    state: &AppState,
    reference: &ProjectReferenceBody,
    directory: &Path,
) -> Option<Value> {
    cineo_store::project::read_script(
        &state.layout.home,
        &reference.project_id,
        Some(directory.to_string_lossy().as_ref()),
        "structured",
    )
    .ok()
    .filter(|script| script.get("exists").and_then(Value::as_bool) == Some(true))
    .and_then(|script| script.get("state").cloned())
}

fn previz_out(previz: &Value, plan: &Value, scene: Option<&str>) -> Value {
    let public = cineo_plan::public_previz(previz, scene);
    json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "schema": public["schema"],
        "revision": public["revision"],
        "scenes": public["scenes"],
        "proposals": public["proposals"],
        "conventions": public["conventions"],
        "cameras": cineo_plan::cameras_public(plan),
        "shot_plan_revision": plan.get("revision").and_then(Value::as_u64).unwrap_or(0)
    })
}

async fn projects_elements_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ElementsReadBody>,
) -> Response {
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut document = match load_planning(
        &directory,
        "elements.json",
        cineo_plan::empty_elements(),
        "studio.elements/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The elements are unavailable."),
    };
    let mut seeded = 0;
    if let Some(script) = script_state_for(&state, &body.project_ref, &directory) {
        let characters = cineo_plan::script_characters(&script);
        let places = cineo_plan::script_places(&script);
        seeded = cineo_plan::seed_elements(&mut document, &characters, &places);
    }
    if seeded > 0 {
        let revision = document
            .get("revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        document["revision"] = Value::from(revision + 1);
        if let Err(code) = save_planning(&directory, "elements.json", &document) {
            return planning_error(&code, "The elements could not be saved.");
        }
    }
    let public = cineo_plan::public_elements(&document);
    Json(json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "seeded": seeded,
        "schema": public["schema"],
        "revision": public["revision"],
        "kinds": public["kinds"],
        "elements": public["elements"]
    }))
    .into_response()
}

async fn projects_elements_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ElementsWriteBody>,
) -> Response {
    if body.changes.len() > 200 || body.remove.len() > 200 {
        return planning_error("elements_invalid", "Too many element changes.");
    }
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut document = match load_planning(
        &directory,
        "elements.json",
        cineo_plan::empty_elements(),
        "studio.elements/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The elements are unavailable."),
    };
    let revision = document
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if revision != body.expected_revision {
        return Json(json!({
            "ok": false,
            "reason_code": "elements_conflict",
            "message": "The elements changed meanwhile.",
            "revision": revision
        }))
        .into_response();
    }
    let plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let in_use = cineo_plan::elements_in_use(&plan);
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let touched = match cineo_plan::apply_elements(
        &mut document,
        &body.changes,
        &body.remove,
        &in_use,
        "artist",
        &at,
    ) {
        Ok(touched) => touched,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    document["revision"] = Value::from(revision + 1);
    if let Err(code) = save_planning(&directory, "elements.json", &document) {
        return planning_error(&code, "The elements could not be saved.");
    }
    let public = cineo_plan::public_elements(&document);
    Json(json!({
        "ok": true,
        "reason_code": null,
        "message": null,
        "touched": touched,
        "schema": public["schema"],
        "revision": public["revision"],
        "kinds": public["kinds"],
        "elements": public["elements"]
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrevizWriteBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    scene: String,
    set: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrevizCameraBody {
    project_ref: ProjectReferenceBody,
    shot: String,
    camera: Value,
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrevizFigureBody {
    project_ref: ProjectReferenceBody,
    scene: String,
    figure: Value,
    #[serde(default)]
    shot: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrevizReviewBody {
    project_ref: ProjectReferenceBody,
    action: String,
    #[serde(default)]
    proposal: Option<String>,
}

async fn projects_previz_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PrevizWriteBody>,
) -> Response {
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut previz = match load_planning(
        &directory,
        "previz.json",
        cineo_plan::empty_previz(),
        "studio.previz/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The previz set is unavailable."),
    };
    let revision = previz.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if revision != body.expected_revision {
        return Json(json!({
            "ok": false,
            "reason_code": "previz_conflict",
            "message": "The previz set changed meanwhile.",
            "revision": revision
        }))
        .into_response();
    }
    if let Err(error) = cineo_plan::apply_previz_set(&mut previz, &body.scene, &body.set) {
        return planning_error(&error.code, &error.message);
    }
    previz["revision"] = Value::from(revision + 1);
    if let Err(code) = save_planning(&directory, "previz.json", &previz) {
        return planning_error(&code, "The previz set could not be saved.");
    }
    let plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let mut answer = previz_out(&previz, &plan, Some(&body.scene));
    answer["proposal"] = Value::Null;
    Json(answer).into_response()
}

async fn projects_previz_camera(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PrevizCameraBody>,
) -> Response {
    if !body.shot.starts_with("sh-")
        || body.shot.len() != 11
        || !body.shot[3..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return planning_error("shot_invalid", "A shot id is sh-<8 hex>.");
    }
    let Some(expected_revision) = body.expected_revision else {
        return planning_error("revision_required", "Give expected_revision.");
    };
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let revision = plan.get("revision").and_then(Value::as_u64).unwrap_or(0);
    if revision != expected_revision {
        return Json(json!({
            "ok": false,
            "reason_code": "previz_conflict",
            "message": "The shot's camera changed meanwhile; nothing was saved.",
            "shot_plan_revision": revision
        }))
        .into_response();
    }
    let change = json!({"shot": body.shot, "camera": body.camera});
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    if let Err(error) = cineo_plan::apply_shot_plan(&mut plan, &[change], None, "artist", &at) {
        return planning_error(&error.code, &error.message);
    }
    plan["revision"] = Value::from(revision + 1);
    if let Err(code) = save_planning(&directory, "shot-plan.json", &plan) {
        return planning_error(&code, "The plan could not be saved.");
    }
    let previz = match load_planning(
        &directory,
        "previz.json",
        cineo_plan::empty_previz(),
        "studio.previz/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The previz set is unavailable."),
    };
    let scene = script_state_for(&state, &body.project_ref, &directory).and_then(|script| {
        script
            .get("scenes")
            .and_then(Value::as_object)
            .and_then(|scenes| {
                scenes.iter().find_map(|(scene, value)| {
                    value
                        .get("shots")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .any(|shot| shot.as_str() == Some(body.shot.as_str()))
                        .then(|| scene.clone())
                })
            })
    });
    let mut answer = previz_out(&previz, &plan, scene.as_deref());
    answer["proposal"] = Value::Null;
    Json(answer).into_response()
}

async fn projects_previz_figure(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PrevizFigureBody>,
) -> Response {
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut previz = match load_planning(
        &directory,
        "previz.json",
        cineo_plan::empty_previz(),
        "studio.previz/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The previz set is unavailable."),
    };
    let revision = previz.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let patch = if let Some(shot) = body.shot.as_deref() {
        if shot.len() != 11
            || !shot.starts_with("sh-")
            || !shot[3..].bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return planning_error("shot_invalid", "A shot id is sh-<8 hex>.");
        }
        let figure_id = body.figure.get("id").and_then(Value::as_str).unwrap_or("");
        let existing = previz
            .get("scenes")
            .and_then(|value| value.get(&body.scene))
            .and_then(|set| set.get("figures"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|figure| figure.get("id").and_then(Value::as_str) == Some(figure_id));
        if !existing {
            return planning_error(
                "figure_unknown",
                "A per-shot placement names a scene figure.",
            );
        }
        let mut override_ = body.figure.clone();
        if let Some(object) = override_.as_object_mut() {
            object.remove("id");
        }
        json!({"overrides": {shot: {figure_id: override_}}})
    } else {
        let mut figures = previz
            .get("scenes")
            .and_then(|value| value.get(&body.scene))
            .and_then(|set| set.get("figures"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let id = body.figure.get("id").and_then(Value::as_str);
        if let Some(id) = id {
            if let Some(index) = figures
                .iter()
                .position(|figure| figure.get("id").and_then(Value::as_str) == Some(id))
            {
                figures[index] = body.figure.clone();
            } else {
                return planning_error("figure_unknown", "No figure with that id in the scene.");
            }
        } else {
            figures.push(body.figure.clone());
        }
        json!({"figures": figures})
    };
    if let Err(error) = cineo_plan::apply_previz_set(&mut previz, &body.scene, &patch) {
        return planning_error(&error.code, &error.message);
    }
    previz["revision"] = Value::from(revision + 1);
    if let Err(code) = save_planning(&directory, "previz.json", &previz) {
        return planning_error(&code, "The previz set could not be saved.");
    }
    let plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let mut answer = previz_out(&previz, &plan, Some(&body.scene));
    answer["proposal"] = Value::Null;
    Json(answer).into_response()
}

async fn projects_previz_review(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PrevizReviewBody>,
) -> Response {
    if !["undo", "dismiss"].contains(&body.action.as_str()) {
        return planning_error("action_invalid", "action is undo or dismiss.");
    }
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let _guard = PLANNING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut previz = match load_planning(
        &directory,
        "previz.json",
        cineo_plan::empty_previz(),
        "studio.previz/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The previz set is unavailable."),
    };
    let mut plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let scene = previz
        .get("proposals")
        .and_then(Value::as_array)
        .and_then(|proposals| {
            proposals.iter().rfind(|proposal| {
                proposal.get("state").and_then(Value::as_str) == Some("open")
                    && body
                        .proposal
                        .as_deref()
                        .is_none_or(|id| proposal.get("id").and_then(Value::as_str) == Some(id))
            })
        })
        .and_then(|proposal| {
            proposal
                .get("scene")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });
    let (proposal_id, restored) = match cineo_plan::previz_review(
        &mut previz,
        &mut plan,
        body.proposal.as_deref(),
        &body.action,
    ) {
        Ok(result) => result,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let previz_revision = previz.get("revision").and_then(Value::as_u64).unwrap_or(0);
    previz["revision"] = Value::from(previz_revision + 1);
    if !restored.is_empty() {
        let plan_revision = plan.get("revision").and_then(Value::as_u64).unwrap_or(0);
        plan["revision"] = Value::from(plan_revision + 1);
        if let Err(code) = save_planning(&directory, "shot-plan.json", &plan) {
            return planning_error(&code, "The plan could not be saved.");
        }
    }
    if let Err(code) = save_planning(&directory, "previz.json", &previz) {
        return planning_error(&code, "The previz set could not be saved.");
    }
    let mut answer = previz_out(&previz, &plan, scene.as_deref());
    answer["proposal"] = Value::String(proposal_id);
    answer["state"] = Value::String(
        if body.action == "undo" {
            "undone"
        } else {
            "dismissed"
        }
        .to_string(),
    );
    answer["restored"] = json!(restored);
    Json(answer).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrevizClipBody {
    project_ref: ProjectReferenceBody,
    shot: String,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    frames: Vec<String>,
    #[serde(default)]
    sidecar: Option<Value>,
}

async fn projects_previz_clip(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PrevizClipBody>,
) -> Response {
    if !(16..=4096).contains(&body.width) || !(16..=4096).contains(&body.height) {
        return planning_error("size_invalid", "Width and height are 16 to 4096.");
    }
    if !body.width.is_multiple_of(2) || !body.height.is_multiple_of(2) {
        return planning_error("size_invalid", "Width and height are even numbers.");
    }
    if !(1..=240_000).contains(&body.fps_num) || !(1..=1001).contains(&body.fps_den) {
        return planning_error("fps_invalid", "The frame rate is invalid.");
    }
    if body.frames.is_empty() || body.frames.len() > 1201 {
        return planning_error("frames_invalid", "1 to 1201 frames.");
    }
    let directory = match planning_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(error) => return planning_error(&error.code, &error.message),
    };
    let plan = match load_planning(
        &directory,
        "shot-plan.json",
        cineo_plan::empty_shot_plan(),
        "studio.shot-plan/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The plan is unavailable."),
    };
    let previz = match load_planning(
        &directory,
        "previz.json",
        cineo_plan::empty_previz(),
        "studio.previz/1",
    ) {
        Ok(document) => document,
        Err(code) => return planning_error(&code, "The previz set is unavailable."),
    };
    let mut sidecar = match body.sidecar {
        Some(Value::Object(sidecar)) => sidecar,
        Some(_) => return planning_error("sidecar_invalid", "sidecar is an object."),
        None => Map::new(),
    };
    sidecar.insert(
        "previz_revision".to_string(),
        Value::from(previz.get("revision").and_then(Value::as_u64).unwrap_or(0)),
    );
    sidecar.insert(
        "shot_plan_revision".to_string(),
        Value::from(plan.get("revision").and_then(Value::as_u64).unwrap_or(0)),
    );
    let folder = directory.join("exports").join("previz");
    let request = cineo_plan::PrevizClipRequest {
        shot: body.shot,
        width: body.width,
        height: body.height,
        fps_num: body.fps_num,
        fps_den: body.fps_den,
        frames: body.frames,
        sidecar: Value::Object(sidecar),
    };
    match tokio::task::spawn_blocking(move || cineo_plan::encode_previz_clip(&folder, &request))
        .await
    {
        Ok(Ok(out)) => {
            let mut answer = json!({
                "ok": true,
                "reason_code": null,
                "message": null
            });
            if let Some(object) = answer.as_object_mut() {
                if let Some(out) = out.as_object() {
                    for (key, value) in out {
                        object.insert(key.clone(), value.clone());
                    }
                }
            }
            Json(answer).into_response()
        }
        Ok(Err(error)) => planning_error(&error.code, &error.message),
        Err(_) => planning_error("encode_failed", "The clip encoder did not finish."),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobsListBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_dismissed: bool,
}

async fn jobs_list(State(state): State<Arc<AppState>>, Json(body): Json<JobsListBody>) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.jobs-list/1")
        || !valid_owner_scope(&body.owner_scope)
    {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "The jobs request is invalid",
        );
    }
    match cineo_generation::jobs_list(
        &state.layout.home,
        &body.owner_scope,
        body.limit.unwrap_or(40),
        body.include_dismissed,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": {"code": error.code, "message": error.message}})),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TakeFactsBody {
    owner_scope: String,
    studio_job_id: String,
}

fn valid_studio_take_id(value: &str) -> bool {
    value
        .strip_prefix("studio:")
        .is_some_and(|body| body.len() == 32 && body.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn take_facts_error(error: cineo_generation::GenerationError) -> Response {
    Json(json!({
        "error": error.message,
        "reason_code": error.code
    }))
    .into_response()
}

async fn take_freeze_check(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TakeFactsBody>,
) -> Response {
    if !valid_owner_scope(&body.owner_scope) || !valid_studio_take_id(&body.studio_job_id) {
        return take_facts_error(cineo_generation::GenerationError::new(
            "invalid_request",
            "The take request is invalid.",
        ));
    }
    match cineo_generation::take_facts::freeze_check(
        &state.layout.home,
        &body.owner_scope,
        &body.studio_job_id,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => take_facts_error(error),
    }
}

async fn take_lineage(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TakeFactsBody>,
) -> Response {
    if !valid_owner_scope(&body.owner_scope) || !valid_studio_take_id(&body.studio_job_id) {
        return take_facts_error(cineo_generation::GenerationError::new(
            "invalid_request",
            "The take request is invalid.",
        ));
    }
    match cineo_generation::take_facts::lineage(
        &state.layout.home,
        &body.owner_scope,
        &body.studio_job_id,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => take_facts_error(error),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobsDismissBody {
    owner_scope: String,
    #[serde(default)]
    job_ids: Option<Vec<String>>,
    #[serde(default)]
    all_failed: bool,
}

fn jobs_dismiss_refusal(code: &str, message: &str) -> Response {
    Json(json!({
        "ok": false,
        "reason_code": code,
        "message": message,
        "dismissed": []
    }))
    .into_response()
}

async fn jobs_dismiss(
    State(state): State<Arc<AppState>>,
    Json(body): Json<JobsDismissBody>,
) -> Response {
    if !valid_owner_scope(&body.owner_scope) {
        return jobs_dismiss_refusal("invalid_request", "The jobs request is invalid");
    }
    if body.job_ids.as_ref().is_some_and(|ids| ids.len() > 200) {
        return jobs_dismiss_refusal("invalid_request", "The jobs request is invalid");
    }
    match cineo_generation::dismiss_jobs(
        &state.layout.home,
        &body.owner_scope,
        body.job_ids.as_deref(),
        body.all_failed,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => jobs_dismiss_refusal(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GenerationSubmitBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    args: Map<String, Value>,
    #[serde(default)]
    client_request_id: Option<String>,
    #[serde(default)]
    requested_basename: Option<String>,
    #[serde(default)]
    save_to: Option<String>,
    #[serde(default)]
    approved_roots: Vec<String>,
    #[serde(default)]
    project_ref: Option<ProjectReferenceBody>,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerationIdBody {
    id: String,
    #[serde(default)]
    expected_project_id: Option<String>,
}

fn generation_error(code: &str, message: &str) -> Response {
    Json(json!({"error": message, "reason_code": code})).into_response()
}

pub(crate) fn workflow_directory(root: &Path, target_id: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let manifest = std::fs::read_to_string(path.join("manifest.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        if manifest
            .as_ref()
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str)
            == Some(target_id)
        {
            return Some(path);
        }
    }
    None
}

async fn generation_submit(
    State(state): State<Arc<AppState>>,
    Json(body): Json<GenerationSubmitBody>,
) -> Response {
    submit_generation(&state, body).await
}

pub(crate) async fn submit_generation(state: &AppState, body: GenerationSubmitBody) -> Response {
    if body.schema.as_deref().is_some_and(|schema| {
        !matches!(
            schema,
            "studio.generation-request/1" | "studio.generation-submit/1"
        )
    }) {
        return generation_error("invalid_request", "The generation request is invalid.");
    }
    if body.provider_id.as_deref() != Some("comfyui-local") {
        return generation_error("unknown_target", "Generation provider not supported.");
    }
    let Some(target_id) = body.target_id.as_deref().filter(|value| !value.is_empty()) else {
        return generation_error("request_id_missing", "A target id is required.");
    };
    let Some(client_request_id) = body
        .client_request_id
        .as_deref()
        .filter(|value| !value.is_empty())
    else {
        return generation_error("request_id_missing", "A client_request_id is required.");
    };
    if !body.args.contains_key("prompt") {
        return generation_error("invalid_request", "A prompt is required.");
    }
    let Some(workflow_dir) = workflow_directory(&state.config.workflows_dir(), target_id) else {
        return generation_error("unknown_target", "Generation target not found.");
    };
    let workflow = match cineo_comfy::load_workflow(&workflow_dir) {
        Ok(workflow) => workflow,
        Err(error) => return generation_error("unknown_target", &error.to_string()),
    };
    let compiled = match workflow.compile(&body.args) {
        Ok(compiled) => compiled,
        Err(error) => return generation_error("invalid_request", &error.to_string()),
    };
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => client,
        Err(error) => return generation_error(&error.code, &error.message),
    };
    let provider_job_id = match client.submit(&compiled.graph, client_request_id).await {
        Ok(prompt_id) => prompt_id,
        Err(error) => return generation_error(&error.code, &error.message),
    };
    let directory = if let Some(reference) = &body.project_ref {
        match planning_directory(state, reference) {
            Ok(directory) => Some(directory),
            Err(error) => return generation_error(&error.code, &error.message),
        }
    } else {
        None
    };
    let destination = body
        .save_to
        .as_deref()
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
        .or_else(|| directory.as_ref().map(|directory| directory.join("output")))
        .unwrap_or_else(|| state.layout.scratch());
    if std::fs::create_dir_all(&destination).is_err() {
        let _ = client.cancel(&provider_job_id).await;
        return generation_error("ledger_unavailable", "The output folder is unavailable.");
    }
    let basename = body
        .requested_basename
        .as_deref()
        .map(|value| {
            value
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(value)
                .trim()
                .to_string()
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "take.mp4".to_string());
    let project_id = body.project_id.clone().or_else(|| {
        body.project_ref
            .as_ref()
            .map(|reference| reference.project_id.clone())
    });
    let mut request = Map::new();
    request.insert(
        "schema".to_string(),
        Value::String("studio.generation-request/1".to_string()),
    );
    request.insert(
        "client_request_id".to_string(),
        Value::String(client_request_id.to_string()),
    );
    request.insert(
        "provider_id".to_string(),
        Value::String("comfyui-local".to_string()),
    );
    request.insert(
        "target_id".to_string(),
        Value::String(target_id.to_string()),
    );
    request.insert("args".to_string(), Value::Object(body.args.clone()));
    request.insert(
        "save_to".to_string(),
        Value::String(
            body.save_to
                .clone()
                .unwrap_or_else(|| destination.to_string_lossy().to_string()),
        ),
    );
    request.insert(
        "approved_roots".to_string(),
        Value::Array(
            body.approved_roots
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    if let Some(project_id) = &project_id {
        request.insert("project_id".to_string(), Value::String(project_id.clone()));
    }
    let insert = cineo_generation::ComfyJobInsert {
        project_id: project_id.clone(),
        target_id: target_id.to_string(),
        client_request_id: client_request_id.to_string(),
        requested_basename: basename,
        destination,
        request: Value::Object(request),
        provider_job_id: provider_job_id.clone(),
    };
    match cineo_generation::insert_comfy_job(&state.layout.home, &insert) {
        Ok(receipt) => Json(receipt).into_response(),
        Err(error) => {
            let _ = client.cancel(&provider_job_id).await;
            generation_error(&error.code, &error.message)
        }
    }
}

fn comfy_output(history: &Value, prompt_id: &str) -> Option<Value> {
    let outputs = history
        .get(prompt_id)
        .and_then(|entry| entry.get("outputs"))
        .and_then(Value::as_object)?;
    for node in outputs.values() {
        for key in ["images", "videos", "gifs"] {
            if let Some(output) = node
                .get(key)
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .filter(|row| row.get("filename").and_then(Value::as_str).is_some())
            {
                return Some(output.clone());
            }
        }
    }
    None
}

async fn generation_poll(
    State(state): State<Arc<AppState>>,
    Json(body): Json<GenerationIdBody>,
) -> Response {
    let id = body.id.trim();
    let Some(row) = cineo_generation::read_job(&state.layout.home, id) else {
        return generation_error("invalid_request", "Generation job not found.");
    };
    if body
        .expected_project_id
        .as_deref()
        .is_some_and(|expected| row.project_id.as_deref() != Some(expected))
    {
        return generation_error("invalid_request", "Generation job not found.");
    }
    let Some(prompt_id) = row.provider_job_id.as_deref() else {
        return Json(h3_finish::receipt_with_facts(&state.layout.home, &row)).into_response();
    };
    if row.provider_id != "comfyui-local" {
        return Json(h3_finish::receipt_with_facts(&state.layout.home, &row)).into_response();
    }
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => client,
        Err(error) => return generation_error(&error.code, &error.message),
    };
    let mut state_now = row.state.clone();
    let mut reason = row.reason_code.clone();
    if let Ok(history) = client.history(prompt_id).await {
        if let Some(entry) = history.get(prompt_id) {
            let completed = entry
                .get("status")
                .and_then(|status| status.get("completed"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let failed = entry
                .get("status")
                .and_then(|status| status.get("status_str"))
                .and_then(Value::as_str)
                == Some("error");
            if completed && failed {
                state_now = "failed".to_string();
                reason = Some("execution_failed".to_string());
            } else if completed {
                if let Some(output) = comfy_output(&history, prompt_id) {
                    match client.view(&output).await {
                        Ok(bytes) => {
                            let directory = row
                                .request_json
                                .get("save_to")
                                .and_then(Value::as_str)
                                .filter(|value| Path::new(value).is_absolute())
                                .map(PathBuf::from)
                                .unwrap_or_else(|| state.layout.scratch());
                            let destination = directory.join(&row.requested_basename);
                            match cineo_generation::publish_job(
                                &state.layout.home,
                                id,
                                &bytes,
                                &destination,
                            ) {
                                Ok(updated) => {
                                    return Json(h3_finish::receipt_with_facts(
                                        &state.layout.home,
                                        &updated,
                                    ))
                                    .into_response()
                                }
                                Err(error) => {
                                    state_now = "failed".to_string();
                                    reason = Some(error.code);
                                }
                            }
                        }
                        Err(error) => {
                            state_now = "failed".to_string();
                            reason = Some(error.code);
                        }
                    }
                } else {
                    state_now = "failed".to_string();
                    reason = Some("output_invalid".to_string());
                }
            } else {
                state_now = "running".to_string();
            }
        } else if let Ok(queue) = client.queue().await {
            let running = queue
                .get("queue_running")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|row| row.get(1).and_then(Value::as_str) == Some(prompt_id));
            state_now = if running { "running" } else { "queued" }.to_string();
        }
    }
    if state_now != row.state {
        if let Some(updated) =
            cineo_generation::transition_job(&state.layout.home, id, &state_now, reason.as_deref())
        {
            return Json(h3_finish::receipt_with_facts(&state.layout.home, &updated))
                .into_response();
        }
    }
    Json(h3_finish::receipt_with_facts(&state.layout.home, &row)).into_response()
}

async fn generation_cancel(
    State(state): State<Arc<AppState>>,
    Json(body): Json<GenerationIdBody>,
) -> Response {
    let id = body.id.trim();
    let Some(row) = cineo_generation::read_job(&state.layout.home, id) else {
        return generation_error("invalid_request", "Generation job not found.");
    };
    if body
        .expected_project_id
        .as_deref()
        .is_some_and(|expected| row.project_id.as_deref() != Some(expected))
    {
        return generation_error("invalid_request", "Generation job not found.");
    }
    if matches!(
        row.state.as_str(),
        "ready" | "failed" | "moderated" | "cancelled"
    ) {
        return Json(h3_finish::receipt_with_facts(&state.layout.home, &row)).into_response();
    }
    if let Some(prompt_id) = row.provider_job_id.as_deref() {
        let origin = state
            .config
            .comfy_url()
            .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
        if let Ok(client) = cineo_generation::ComfyClient::new(&origin) {
            let _ = client.cancel(prompt_id).await;
        }
    }
    match cineo_generation::transition_job(&state.layout.home, id, "cancelled", Some("cancelled")) {
        Some(updated) => {
            Json(h3_finish::receipt_with_facts(&state.layout.home, &updated)).into_response()
        }
        None => generation_error("ledger_unavailable", "The job could not be updated."),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageSubmitBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    owner_scope: String,
    operation_id: String,
    prompt: String,
    seed: u64,
    width: u64,
    height: u64,
    #[serde(default)]
    shot_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageStatusBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    owner_scope: String,
    image_producer_job_id: String,
}

fn image_operation_error(code: &str, message: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message}})).into_response()
}

fn image_output(history: &Value, prompt_id: &str) -> Option<Value> {
    comfy_output(history, prompt_id)
}

async fn projects_image_submit(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImageSubmitBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-producer-operation/1")
        || body
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "image_producer_submit")
        || !valid_owner_scope(&body.owner_scope)
        || !valid_operation_id(&body.operation_id)
    {
        return image_operation_error("invalid_request", "The image request is invalid.");
    }
    if body.prompt.is_empty() || body.prompt.chars().count() > 16_384 {
        return image_operation_error("invalid_request", "The prompt is invalid.");
    }
    if !(16..=4096).contains(&body.width)
        || !(16..=4096).contains(&body.height)
        || body.width % 8 != 0
        || body.height % 8 != 0
    {
        return image_operation_error("invalid_request", "The picture size is invalid.");
    }
    let Some(workflow_dir) =
        workflow_directory(&state.config.workflows_dir(), "krea2-turbo-t2i-create")
    else {
        return image_operation_error("unknown_target", "The image workflow is unavailable.");
    };
    let workflow = match cineo_comfy::load_workflow(&workflow_dir) {
        Ok(workflow) => workflow,
        Err(error) => return image_operation_error("unknown_target", &error.to_string()),
    };
    let mut args = Map::new();
    args.insert("prompt".to_string(), Value::String(body.prompt.clone()));
    args.insert("seed".to_string(), Value::from(body.seed));
    args.insert("width".to_string(), Value::from(body.width));
    args.insert("height".to_string(), Value::from(body.height));
    let compiled = match workflow.compile(&args) {
        Ok(compiled) => compiled,
        Err(error) => return image_operation_error("invalid_request", &error.to_string()),
    };
    let origin = state
        .config
        .comfy_url()
        .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
    let client = match cineo_generation::ComfyClient::new(&origin) {
        Ok(client) => client,
        Err(error) => return image_operation_error(&error.code, &error.message),
    };
    let prompt_id = match client.submit(&compiled.graph, &body.operation_id).await {
        Ok(prompt_id) => prompt_id,
        Err(error) => return image_operation_error(&error.code, &error.message),
    };
    let input = cineo_generation::ImageSubmit {
        owner_scope: body.owner_scope.clone(),
        operation_id: body.operation_id.clone(),
        prompt: body.prompt,
        seed: body.seed,
        width: body.width,
        height: body.height,
        provider_prompt_id: prompt_id.clone(),
    };
    match cineo_generation::submit_image_job(&state.layout.home, &input) {
        Ok(job) => {
            let mut answer = json!({
                "schema": "studio.image-producer-operation/1",
                "kind": "image_producer_submit_result",
                "owner_scope": body.owner_scope,
                "operation_id": body.operation_id,
                "image_producer_job_id": job["image_producer_job_id"],
                "state": job["state"],
                "target_id": "krea2-turbo-t2i-create",
                "provider_id": "local-comfyui",
                "render_spec": null,
                "result_name": null
            });
            if let Some(shot_id) = body.shot_id {
                answer["shot_id"] = Value::String(shot_id);
            }
            Json(answer).into_response()
        }
        Err(error) => {
            let _ = client.cancel(&prompt_id).await;
            image_operation_error(&error.code, &error.message)
        }
    }
}

const SUBMIT_STUCK_SECONDS: f64 = 120.0;

#[derive(Debug)]
pub(crate) enum ProviderPoll {
    History(Value),
    Running,
    Queued,
    Missing,
    Transport,
}

fn queue_poll_state(queue: &Value, prompt_id: &str) -> Option<&'static str> {
    for (key, kind) in [("queue_running", "running"), ("queue_pending", "queued")] {
        if queue
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|item| item.get(1).and_then(Value::as_str) == Some(prompt_id))
        {
            return Some(kind);
        }
    }
    None
}

fn history_is_terminal(entry: &Value) -> bool {
    let status = entry.get("status");
    let status_str = status
        .and_then(|status| status.get("status_str"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let completed = status
        .and_then(|status| status.get("completed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    matches!(status_str, "error" | "failed" | "success") || completed
}

async fn provider_poll_once(
    client: &cineo_generation::ComfyClient,
    prompt_id: &str,
) -> ProviderPoll {
    match client.history(prompt_id).await {
        Ok(history) => {
            if history.get(prompt_id).is_some_and(history_is_terminal) {
                return ProviderPoll::History(history);
            }
            match client.queue().await {
                Ok(queue) => match queue_poll_state(&queue, prompt_id) {
                    Some("running") => ProviderPoll::Running,
                    Some(_) => ProviderPoll::Queued,
                    None => ProviderPoll::Missing,
                },
                Err(_) => ProviderPoll::Transport,
            }
        }
        Err(_) => ProviderPoll::Transport,
    }
}

/// Python's image coordinator reads history first, then the queue, and asks
/// once more before it calls an unowned prompt lost (a run that finishes
/// between the two reads is in neither answer).
pub(crate) async fn image_provider_poll(
    client: &cineo_generation::ComfyClient,
    prompt_id: &str,
) -> ProviderPoll {
    let first = provider_poll_once(client, prompt_id).await;
    if matches!(first, ProviderPoll::Missing) {
        provider_poll_once(client, prompt_id).await
    } else {
        first
    }
}

async fn projects_image_status(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImageStatusBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-producer-operation/1")
        || body
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "image_producer_status")
        || !valid_owner_scope(&body.owner_scope)
        || !valid_job_id(&body.image_producer_job_id)
    {
        return image_operation_error("invalid_request", "The image request is invalid.");
    }
    let Some(mut job) =
        cineo_generation::read_image_job(&state.layout.home, &body.image_producer_job_id)
    else {
        return json_error(
            StatusCode::NOT_FOUND,
            "job_unknown",
            "Generation job is unknown",
        );
    };
    if cineo_generation::image_owner(&state.layout.home, &job).as_deref()
        != Some(body.owner_scope.as_str())
    {
        return json_error(
            StatusCode::NOT_FOUND,
            "job_unknown",
            "Generation job is unknown",
        );
    }
    let ledger_state = job
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // A submit that stayed "submitting" past the grace (its process died
    // after recording the attempt) can never bind a prompt; settle it as
    // submit-reconciliation-required instead of leaving the row forever.
    if ledger_state == "submitting"
        && job
            .pointer("/provider/prompt_id")
            .is_none_or(Value::is_null)
        && cineo_generation::image_job_age_seconds(&state.layout.home, &body.image_producer_job_id)
            .is_some_and(|age| age >= SUBMIT_STUCK_SECONDS)
    {
        if let Some(updated) = cineo_generation::mark_image_job_submit_unresolved(
            &state.layout.home,
            &body.image_producer_job_id,
        ) {
            job = updated;
        }
    }
    if matches!(ledger_state.as_str(), "queued" | "running") {
        if let Some(prompt_id) = job
            .get("provider")
            .and_then(|value| value.get("prompt_id"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
        {
            let origin = state
                .config
                .comfy_url()
                .unwrap_or_else(|| "http://127.0.0.1:8188".to_string());
            if let Ok(client) = cineo_generation::ComfyClient::new(&origin) {
                match image_provider_poll(&client, &prompt_id).await {
                    ProviderPoll::History(history) => {
                        if let Some(entry) = history.get(&prompt_id) {
                            let status_str = entry
                                .get("status")
                                .and_then(|status| status.get("status_str"))
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let completed = entry
                                .get("status")
                                .and_then(|status| status.get("completed"))
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            if matches!(status_str, "error" | "failed") {
                                if let Some(updated) = cineo_generation::mark_image_job_failed(
                                    &state.layout.home,
                                    &body.image_producer_job_id,
                                    cineo_generation::comfy_failure_reason(entry),
                                ) {
                                    job = updated;
                                }
                            } else if status_str == "success" || completed {
                                if job.get("state").and_then(Value::as_str) == Some("queued") {
                                    if let Some(updated) = cineo_generation::mark_image_job_running(
                                        &state.layout.home,
                                        &body.image_producer_job_id,
                                    ) {
                                        job = updated;
                                    }
                                }
                                if let Some(output) = image_output(&history, &prompt_id) {
                                    match client.view(&output).await {
                                        Ok(bytes) => {
                                            match cineo_generation::publish_image_job(
                                                &state.layout.home,
                                                &body.image_producer_job_id,
                                                &bytes,
                                            ) {
                                                Ok(updated) => job = updated,
                                                Err(error) => {
                                                    if let Some(updated) =
                                                        cineo_generation::mark_image_job_failed(
                                                            &state.layout.home,
                                                            &body.image_producer_job_id,
                                                            &error.code,
                                                        )
                                                    {
                                                        job = updated;
                                                    }
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            if let Some(updated) =
                                                cineo_generation::mark_image_job_failed(
                                                    &state.layout.home,
                                                    &body.image_producer_job_id,
                                                    &error.code,
                                                )
                                            {
                                                job = updated;
                                            }
                                        }
                                    }
                                } else if let Some(updated) =
                                    cineo_generation::mark_image_job_failed(
                                        &state.layout.home,
                                        &body.image_producer_job_id,
                                        "output_invalid",
                                    )
                                {
                                    job = updated;
                                }
                            }
                        }
                    }
                    ProviderPoll::Running => {
                        if job.get("state").and_then(Value::as_str) == Some("queued") {
                            if let Some(updated) = cineo_generation::mark_image_job_running(
                                &state.layout.home,
                                &body.image_producer_job_id,
                            ) {
                                job = updated;
                            }
                        }
                    }
                    ProviderPoll::Queued | ProviderPoll::Transport => {}
                    ProviderPoll::Missing => {
                        if let Some(updated) = cineo_generation::mark_image_job_lost(
                            &state.layout.home,
                            &body.image_producer_job_id,
                        ) {
                            job = updated;
                        }
                    }
                }
            }
        }
    }
    let state_now = job.get("state").and_then(Value::as_str).unwrap_or("queued");
    let mut answer = json!({
        "schema": "studio.image-producer-operation/1",
        "kind": "image_producer_status_result",
        "owner_scope": body.owner_scope,
        "image_producer_job_id": body.image_producer_job_id,
        "state": state_now,
        "target_id": "krea2-turbo-t2i-create",
        "provider_id": "local-comfyui",
        "render_spec": null,
        "picture": if state_now == "published" { "available" } else { "pending" }
    });
    for optional in ["failure_reason", "quarantine_reason"] {
        if let Some(reason) = job.get(optional).filter(|value| !value.is_null()) {
            answer[optional] = reason.clone();
        }
    }
    Json(answer).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageEditsReadBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    #[serde(default)]
    sha256s: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageEditsWriteBody {
    #[serde(rename = "schema")]
    schema: Option<String>,
    owner_scope: String,
    sha256: String,
    expected_revision: u64,
    #[serde(default)]
    develop: Option<Value>,
    #[serde(default)]
    history: Option<Value>,
}

fn scope_directory(
    state: &AppState,
    owner_scope: &str,
) -> Result<Option<PathBuf>, cineo_store::project::ProjectError> {
    let Some(project_id) = owner_scope.strip_prefix("film_owner:") else {
        return Err(cineo_store::project::ProjectError {
            code: "project_not_found".to_string(),
            message: "Project not found".to_string(),
        });
    };
    if project_id == "scratch" {
        return Ok(None);
    }
    if !valid_project_id(project_id) {
        return Err(cineo_store::project::ProjectError {
            code: "project_not_found".to_string(),
            message: "Project not found".to_string(),
        });
    }
    let directory = cineo_store::project::find_recent(&state.layout.home, project_id)?;
    cineo_store::project::read_project(&directory, Some(project_id))?;
    Ok(Some(directory))
}

fn image_edits_error(error: cineo_media::MediaError) -> Response {
    let status = match error.code.as_str() {
        "image_edits_conflict" => StatusCode::CONFLICT,
        "image_edits_too_large" => StatusCode::PAYLOAD_TOO_LARGE,
        "invalid_image_edits" | "image_edits_full" => StatusCode::UNPROCESSABLE_ENTITY,
        "image_edits_damaged" => StatusCode::CONFLICT,
        "project_not_found" => StatusCode::NOT_FOUND,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    let mut body = json!({"error": {"code": error.code, "message": error.message}});
    if let Some(revision) = error.message.split("revision=").nth(1) {
        if let Ok(revision) = revision.trim().parse::<u64>() {
            body["revision"] = Value::from(revision);
        }
    }
    (status, Json(body)).into_response()
}

async fn image_producer_session() -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn image_edits_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImageEditsReadBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-edits/1")
        || !valid_owner_scope(&body.owner_scope)
    {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_image_edits",
            "The edits request is invalid",
        );
    }
    let directory = match scope_directory(&state, &body.owner_scope) {
        Ok(directory) => directory,
        Err(error) => {
            return image_edits_error(cineo_media::MediaError::new(&error.code, &error.message))
        }
    };
    match cineo_media::edits::read(
        &state.layout.home,
        &body.owner_scope,
        directory.as_deref(),
        body.sha256s.as_deref(),
    ) {
        Ok(mut value) => {
            value["schema"] = Value::String("studio.image-edits/1".to_string());
            value["owner_scope"] = Value::String(body.owner_scope);
            Json(value).into_response()
        }
        Err(error) => image_edits_error(error),
    }
}

async fn image_edits_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ImageEditsWriteBody>,
) -> Response {
    if body
        .schema
        .as_deref()
        .is_some_and(|schema| schema != "studio.image-edits/1")
        || !valid_owner_scope(&body.owner_scope)
    {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_image_edits",
            "The edits request is invalid",
        );
    }
    let directory = match scope_directory(&state, &body.owner_scope) {
        Ok(directory) => directory,
        Err(error) => {
            return image_edits_error(cineo_media::MediaError::new(&error.code, &error.message))
        }
    };
    let develop = body.develop.unwrap_or(Value::Null);
    let history = body.history.unwrap_or(Value::Null);
    match cineo_media::edits::write(
        &state.layout.home,
        &body.owner_scope,
        directory.as_deref(),
        &body.sha256,
        body.expected_revision,
        &develop,
        &history,
    ) {
        Ok(mut value) => {
            value["schema"] = Value::String("studio.image-edits/1".to_string());
            value["owner_scope"] = Value::String(body.owner_scope);
            value["sha256"] = Value::String(body.sha256);
            Json(value).into_response()
        }
        Err(error) => image_edits_error(error),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectRecentBody {
    project_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectStateBody {
    project_ref: ProjectReferenceBody,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectReferenceBody {
    pub(crate) project_id: String,
    #[serde(default)]
    pub(crate) directory: Option<String>,
}

async fn projects_open(Json(body): Json<ProjectDirectoryBody>) -> Response {
    open_response(Path::new(&body.directory), None)
}

async fn projects_open_recent(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ProjectRecentBody>,
) -> Response {
    if !valid_project_id(&body.project_id) {
        return project_error("project_invalid", "The project identity is invalid");
    }
    match cineo_store::project::find_recent(&state.layout.home, &body.project_id) {
        Ok(directory) => open_response(&directory, Some(&body.project_id)),
        Err(error) => project_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptReadBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    view: Option<String>,
}

async fn projects_script_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptReadBody>,
) -> Response {
    let reference = body.project_ref;
    if !valid_project_id(&reference.project_id) {
        return project_error("project_invalid", "The project identity is invalid");
    }
    let view = body.view.as_deref().unwrap_or("structured");
    match cineo_store::project::read_script(
        &state.layout.home,
        &reference.project_id,
        reference.directory.as_deref(),
        view,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => project_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptWriteBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    fountain: String,
    #[serde(default)]
    by: Option<String>,
}

async fn projects_script_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptWriteBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return script_error("invalid_script", "The project identity is invalid");
    }
    if body.fountain.len() > 8 * 1024 * 1024 {
        return script_error("script_too_large", "the script document exceeds 8 MiB");
    }
    let by = body.by.as_deref().unwrap_or("artist");
    if by != "artist" && by != "hermes" {
        return script_error("invalid_op", "by must be artist or hermes");
    }
    match cineo_store::project::write_script(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        body.expected_revision,
        &body.fountain,
        by,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => script_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
struct ScriptChangeBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    #[serde(default)]
    by: Option<String>,
    #[serde(flatten)]
    args: Map<String, Value>,
}

async fn run_script_change(
    state: Arc<AppState>,
    body: ScriptChangeBody,
    operation: &str,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return script_error("invalid_script", "The project identity is invalid");
    }
    let by = body.by.as_deref().unwrap_or("artist");
    if by != "artist" && by != "hermes" {
        return script_error("invalid_op", "by must be artist or hermes");
    }
    match cineo_store::project::change_script(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        body.expected_revision,
        operation,
        &Value::Object(body.args),
        by,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => script_error(&error.code, &error.message),
    }
}

async fn script_scene_add(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "scene_add").await
}
async fn script_scene_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "scene_write").await
}
async fn script_scene_omit(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "scene_omit").await
}
async fn script_scene_delete(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "scene_delete").await
}
async fn script_move(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "move").await
}
async fn script_aside(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "aside").await
}
async fn script_break_add(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "break_add").await
}
async fn script_break_rename(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "break_rename").await
}
async fn script_break_remove(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "break_remove").await
}
async fn script_numbers(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "numbers_lock").await
}
async fn script_title_page(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "title_page").await
}
async fn script_card_place(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "card_place").await
}
async fn script_page_size(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptChangeBody>,
) -> Response {
    run_script_change(state, body, "page_size").await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptRestoreBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    revision: u64,
    #[serde(default)]
    by: Option<String>,
}

async fn projects_script_restore(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptRestoreBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return script_error("invalid_script", "The project identity is invalid");
    }
    let by = body.by.as_deref().unwrap_or("artist");
    if by != "artist" && by != "hermes" {
        return script_error("invalid_op", "by must be artist or hermes");
    }
    match cineo_store::project::restore_script(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        body.expected_revision,
        body.revision,
        by,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => script_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineWriteBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    state: Value,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    by: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

async fn projects_timeline_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineWriteBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return timeline_error("invalid_timeline", "The project identity is invalid");
    }
    let by = body.by.as_deref().unwrap_or("artist");
    if by != "artist" && by != "hermes" {
        return timeline_error("invalid_op", "by must be artist or hermes");
    }
    match cineo_store::project::write_timeline(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        body.expected_revision,
        body.state,
        body.label.as_deref().unwrap_or(""),
        by,
        body.reason.as_deref().unwrap_or(""),
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => timeline_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineApplyBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    ops: Vec<Value>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    by: Option<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
}

async fn projects_timeline_apply(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineApplyBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return timeline_error("invalid_timeline", "The project identity is invalid");
    }
    let by = body.by.as_deref().unwrap_or("artist");
    if by != "artist" && by != "hermes" {
        return timeline_error("invalid_op", "by must be artist or hermes");
    }
    let project_id = &body.project_ref.project_id;
    let directory = match body.project_ref.directory.clone() {
        Some(directory) if !directory.trim().is_empty() => PathBuf::from(directory),
        _ => match cineo_store::project::find_recent(&state.layout.home, project_id) {
            Ok(directory) => directory,
            Err(error) => return timeline_error(&error.code, &error.message),
        },
    };
    // The current document and the conflict check (the reference's
    // `_timeline_current`), then enrich -> apply -> re-duck -> write, so the
    // duck lands in the SAME revision the edit writes (lane p12-cutb).
    let directory_str: &str = match directory.to_str() {
        Some(directory) => directory,
        None => {
            return timeline_error("timeline_unavailable", "The project folder is unavailable");
        }
    };
    let (revision, before) = match cineo_store::project::timeline_before(
        &state.layout.home,
        project_id,
        Some(directory_str),
    ) {
        Ok(value) => value,
        Err(error) => return timeline_error(&error.code, &error.message),
    };
    if body.expected_revision != revision {
        return timeline_error_at(
            "timeline_conflict",
            &format!("the timeline is at revision {revision}"),
            None,
        );
    }
    let directory = PathBuf::from(directory_str);
    // Enrich (the reference's `_timeline_enrich`): auto_duck speech from the
    // detector, place_audio media_info from the resolver.
    let ops = match timeline_duck::enrich(&state, &directory, project_id, &body.ops, Some(&before))
    {
        Ok(ops) => ops,
        Err(error) => return timeline_error_response(&error),
    };
    // The batch: all verbs or none; a refusal carries op_index.
    let (mut after, results) = match cineo_timeline::apply_ops(&before, &ops, false) {
        Ok(value) => value,
        Err(error) => return timeline_error_response(&error),
    };
    // Lane p12-cutb (CUT-043): the music ducks under the edited dialogue in
    // this same revision (one Undo).
    let ducking =
        match timeline_duck::reduck_batch(&state, &directory, project_id, &before, &mut after, &ops)
        {
            Ok(ducking) => ducking,
            Err(error) => return timeline_error_response(&error),
        };
    let summary = cineo_timeline::summarize(&before, &after);
    let label = body.label.as_deref().unwrap_or("");
    let mut answer = json!({
        "dry_run": body.dry_run,
        "revision": if body.dry_run { Value::from(revision) } else { Value::Null },
        "label": label,
        "results": results
    });
    if let Some(map) = summary.as_object() {
        for (key, value) in map {
            answer[key] = value.clone();
        }
    }
    if let Some(ducking) = ducking {
        answer["ducking"] = ducking;
    }
    if body.dry_run {
        return Json(answer).into_response();
    }
    match cineo_store::project::commit_timeline(
        &state.layout.home,
        project_id,
        Some(directory_str),
        revision,
        after,
        label,
        by,
        body.reason.as_deref().unwrap_or(""),
        body.request_id.as_deref(),
    ) {
        Ok(written) => {
            answer["revision"] = written["revision"].clone();
            Json(answer).into_response()
        }
        Err(error) => timeline_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptReviewBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    baselines: Option<Value>,
    #[serde(default)]
    clear: bool,
    #[serde(default)]
    undo: Option<Value>,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    expected_hermes_revision: Option<u64>,
    #[serde(default)]
    base_revision: Option<u64>,
    #[serde(default)]
    by: Option<String>,
}

async fn projects_script_review(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptReviewBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return script_error("invalid_script", "The project identity is invalid");
    }
    let by = body.by.as_deref().unwrap_or("artist");
    if by != "artist" && by != "hermes" {
        return script_error("invalid_op", "by must be artist or hermes");
    }
    let undo = body
        .undo
        .filter(|value| value.as_array().is_some_and(|items| !items.is_empty()));
    if let Some(undo) = undo {
        let Some(expected_revision) = body.expected_revision else {
            return script_error("invalid_op", "undo: needs expected_revision");
        };
        match cineo_store::project::undo_script_review(
            &state.layout.home,
            &body.project_ref.project_id,
            body.project_ref.directory.as_deref(),
            expected_revision,
            &undo,
            by,
        ) {
            Ok(value) => return Json(value).into_response(),
            Err(error) => return script_error(&error.code, &error.message),
        }
    }
    match cineo_store::project::script_review(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        body.baselines.as_ref(),
        body.clear,
        body.expected_hermes_revision,
        body.base_revision,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => script_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptImportBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    format: String,
    text: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    by: Option<String>,
}

async fn projects_script_import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptImportBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return script_error("invalid_script", "The project identity is invalid");
    }
    let by = body.by.as_deref().unwrap_or("artist");
    if by != "artist" && by != "hermes" {
        return script_error("invalid_op", "by must be artist or hermes");
    }
    match cineo_store::project::import_script(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        body.expected_revision,
        &body.format,
        &body.text,
        body.name.as_deref().unwrap_or(""),
        by,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => script_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptExportBody {
    project_ref: ProjectReferenceBody,
    format: String,
    #[serde(default)]
    name: Option<String>,
}

async fn projects_script_export(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptExportBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return script_error("invalid_script", "The project identity is invalid");
    }
    match cineo_store::project::export_script(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        &body.format,
        body.name.as_deref().unwrap_or(""),
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => script_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptRevisionsBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    view: Option<String>,
}

async fn projects_script_revisions(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ScriptRevisionsBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return script_error("invalid_script", "The project identity is invalid");
    }
    let result = match body.revision {
        Some(revision) => cineo_store::project::read_script_revision(
            &state.layout.home,
            &body.project_ref.project_id,
            body.project_ref.directory.as_deref(),
            revision,
            body.view.as_deref().unwrap_or("structured"),
        ),
        None => cineo_store::project::script_revisions(
            &state.layout.home,
            &body.project_ref.project_id,
            body.project_ref.directory.as_deref(),
        ),
    };
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => script_error(&error.code, &error.message),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineReadBody {
    project_ref: ProjectReferenceBody,
    #[serde(default, rename = "detail")]
    _detail: Option<String>,
    #[serde(default)]
    resolve: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectStateWriteBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    state: Value,
}

async fn projects_state_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ProjectStateWriteBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return project_error("project_invalid", "The project identity is invalid");
    }
    if !body.state.is_object() {
        return project_error("project_invalid", "The project state is invalid");
    }
    match cineo_store::project::write_state(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        body.expected_revision,
        body.state,
    ) {
        Ok(project) => Json(json!({
            "project_id": project.project_id,
            "revision": project.state_revision,
            "updated_at": project.updated_at,
            "state": project.state
        }))
        .into_response(),
        Err(error) => project_error_response(&error),
    }
}

async fn projects_timeline_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineReadBody>,
) -> Response {
    let reference = body.project_ref;
    if !valid_project_id(&reference.project_id) {
        return project_error("project_invalid", "The project identity is invalid");
    }
    match cineo_store::project::read_timeline(
        &state.layout.home,
        &reference.project_id,
        reference.directory.as_deref(),
    ) {
        Ok(mut value) => {
            if body.resolve && value.get("exists").and_then(Value::as_bool) == Some(true) {
                let directory = match reference.directory.clone() {
                    Some(directory) if !directory.trim().is_empty() => {
                        std::path::PathBuf::from(directory)
                    }
                    _ => match cineo_store::project::find_recent(
                        &state.layout.home,
                        &reference.project_id,
                    ) {
                        Ok(directory) => directory,
                        Err(error) => return project_error(&error.code, &error.message),
                    },
                };
                let state_value = value.get("state").cloned().unwrap_or(Value::Null);
                value["sources"] = json!(crate::timeline_resolve::sources(
                    &state,
                    &directory,
                    &reference.project_id,
                    &state_value
                ));
            }
            // Lane p12-cutb: each music track's ducking switch + the last
            // edit's notice, only when the cut exists.
            if value.get("exists").and_then(Value::as_bool) == Some(true) {
                if let Some(timeline_state) = value.get("state") {
                    if let Some(ducking) =
                        timeline_duck::ducking_state(timeline_state, &reference.project_id)
                    {
                        value["ducking"] = ducking;
                    }
                }
            }
            Json(value).into_response()
        }
        Err(error) => project_error(&error.code, &error.message),
    }
}

fn reference_directory(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<PathBuf, Box<Response>> {
    if !valid_project_id(&reference.project_id) {
        return Err(Box::new(project_error(
            "project_invalid",
            "The project identity is invalid",
        )));
    }
    match reference.directory.clone() {
        Some(directory) if !directory.trim().is_empty() => Ok(PathBuf::from(directory)),
        _ => cineo_store::project::find_recent(&state.layout.home, &reference.project_id)
            .map_err(|error| Box::new(project_error(&error.code, &error.message))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectNamingBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    template: Option<String>,
}

async fn projects_settings_naming(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ProjectNamingBody>,
) -> Response {
    let directory = match reference_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(response) => return *response,
    };
    if let Err(error) =
        cineo_store::project::read_project(&directory, Some(&body.project_ref.project_id))
    {
        return Json(json!({"ok": false, "error": {"code": error.code, "message": error.message}}))
            .into_response();
    }
    match cineo_store::naming::write_template(&directory, body.template.as_deref()) {
        Ok(_) => {}
        Err(error) => {
            return Json(json!({
                "ok": false,
                "reason_code": error.reason_code,
                "message": error.message
            }))
            .into_response()
        }
    }
    match cineo_store::project::project_state_extras(&directory, &body.project_ref.project_id) {
        Ok(extras) => Json(json!({
            "ok": true,
            "reason_code": null,
            "message": null,
            "name_template": extras["name_template"],
            "name_template_default": extras["name_template_default"],
            "name_example": extras["name_example"],
            "name_tokens": extras["name_tokens"]
        }))
        .into_response(),
        Err(error) => Json(json!({
            "ok": false,
            "error": {"code": error.code, "message": error.message}
        }))
        .into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectRenameBody {
    project_ref: ProjectReferenceBody,
    name: String,
}

async fn projects_rename(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ProjectRenameBody>,
) -> Response {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 120 || name.chars().any(char::is_control) {
        return Json(json!({
            "ok": false,
            "reason_code": "name_invalid",
            "message": "The name is empty or has a control character."
        }))
        .into_response();
    }
    let directory = match reference_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(response) => return *response,
    };
    match cineo_store::project::rename_project(&directory, &body.project_ref.project_id, name) {
        Ok(value) => {
            if let Ok(project) =
                cineo_store::project::read_project(&directory, Some(&body.project_ref.project_id))
            {
                let _ =
                    cineo_store::project::record_recent(&state.layout.home, &project, &directory);
            }
            Json(json!({
                "ok": true,
                "reason_code": null,
                "message": null,
                "project_id": value["project_id"],
                "name": value["name"],
                "folder_renamed": false
            }))
            .into_response()
        }
        Err(error) => Json(json!({
            "ok": false,
            "error": {"code": error.code, "message": error.message}
        }))
        .into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectMetadataBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    name: String,
    approved_roots: Vec<String>,
}

async fn projects_metadata(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ProjectMetadataBody>,
) -> Response {
    let directory = match reference_directory(&state, &body.project_ref) {
        Ok(directory) => directory,
        Err(response) => return *response,
    };
    match cineo_store::project::write_metadata(
        &directory,
        &body.project_ref.project_id,
        body.expected_revision,
        &body.name,
        &body.approved_roots,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => Json(json!({
            "error": {"code": error.code, "message": error.message}
        }))
        .into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineRevisionsBody {
    project_ref: ProjectReferenceBody,
    #[serde(default)]
    revision: Option<u64>,
}

async fn projects_timeline_revisions(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TimelineRevisionsBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return timeline_error("invalid_timeline", "The project identity is invalid");
    }
    let result = match body.revision {
        Some(revision) => cineo_store::project::read_timeline_revision(
            &state.layout.home,
            &body.project_ref.project_id,
            body.project_ref.directory.as_deref(),
            revision,
        ),
        None => cineo_store::project::timeline_revisions(
            &state.layout.home,
            &body.project_ref.project_id,
            body.project_ref.directory.as_deref(),
        ),
    };
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => timeline_error(&error.code, &error.message),
    }
}

fn endpoint_label_from_origin(origin: Option<&str>) -> String {
    origin
        .and_then(|value| comfy::label_of(value).ok())
        .unwrap_or_else(|| {
            comfy::label_of(comfy::DEFAULT_ORIGIN).unwrap_or_else(|_| "127.0.0.1:8188".to_string())
        })
}

fn comfy_endpoint_label(config: &Config) -> String {
    let origin = comfy::configured_origin(config).ok().flatten();
    endpoint_label_from_origin(origin.as_deref())
}

fn apply_comfy_endpoint_label(catalog: &mut Value, label: &str) {
    let Some(providers) = catalog.get_mut("providers").and_then(Value::as_array_mut) else {
        return;
    };
    for provider in providers {
        let Some(object) = provider.as_object_mut() else {
            continue;
        };
        if object.get("id").and_then(Value::as_str) == Some("comfyui-local") {
            object.insert("endpoint_label".into(), Value::String(label.to_string()));
        }
    }
}

async fn generation_catalog(State(state): State<Arc<AppState>>) -> Json<Value> {
    let mut catalog = cineo_contracts::generation_catalog();
    apply_comfy_endpoint_label(&mut catalog, &comfy_endpoint_label(&state.config));
    Json(catalog)
}

async fn generation_video_steps() -> Json<Value> {
    Json(json!({"steps": cineo_contracts::video_steps()}))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferencesReadBody {
    project_ref: ProjectReferenceBody,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceItemBody {
    id: String,
    kind: String,
    #[serde(default)]
    label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceUseBody {
    project_ref: ProjectReferenceBody,
    name: String,
    item: ReferenceItemBody,
}

fn reference_error(error: cineo_store::references::ReferenceError) -> Response {
    match error.reason_code {
        Some(reason_code) => Json(json!({
            "ok": false,
            "reason_code": reason_code,
            "message": error.message
        }))
        .into_response(),
        None => Json(json!({
            "ok": false,
            "error": {"code": error.code, "message": error.message}
        }))
        .into_response(),
    }
}

async fn projects_references_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ReferencesReadBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return Json(json!({
            "ok": false,
            "error": {"code": "project_invalid", "message": "The project identity is invalid"}
        }))
        .into_response();
    }
    match cineo_store::references::read(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
    ) {
        Ok(value) => Json(json!({
            "ok": true,
            "reason_code": null,
            "message": null,
            "schema": value["schema"],
            "revision": value["revision"],
            "references": value["references"]
        }))
        .into_response(),
        Err(error) => reference_error(error),
    }
}

async fn projects_references_use(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ReferenceUseBody>,
) -> Response {
    if !valid_project_id(&body.project_ref.project_id) {
        return Json(json!({
            "ok": false,
            "error": {"code": "project_invalid", "message": "The project identity is invalid"}
        }))
        .into_response();
    }
    if body.name.chars().count() > 400 || body.item.label.chars().count() > 200 {
        return Json(json!({
            "ok": false,
            "error": {"code": "invalid_project", "message": "Project request is invalid"}
        }))
        .into_response();
    }
    let item = cineo_store::references::Item {
        id: body.item.id,
        kind: body.item.kind,
        label: body.item.label,
    };
    match cineo_store::references::use_item(
        &state.layout.home,
        &body.project_ref.project_id,
        body.project_ref.directory.as_deref(),
        &body.name,
        &item,
        "artist",
    ) {
        Ok(value) => Json(json!({
            "ok": true,
            "reason_code": null,
            "message": null,
            "created": value["created"],
            "added": value["added"],
            "reference": value["reference"],
            "schema": value["schema"],
            "revision": value["revision"],
            "references": value["references"]
        }))
        .into_response(),
        Err(error) => reference_error(error),
    }
}

async fn projects_state(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ProjectStateBody>,
) -> Response {
    let reference = body.project_ref;
    if !valid_project_id(&reference.project_id) {
        return project_error("project_invalid", "The project identity is invalid");
    }
    let directory = match reference.directory {
        Some(directory) if !directory.trim().is_empty() => PathBuf::from(directory),
        _ => match cineo_store::project::find_recent(&state.layout.home, &reference.project_id) {
            Ok(directory) => directory,
            Err(error) => return project_error(&error.code, &error.message),
        },
    };
    match cineo_store::project::read_project(&directory, Some(&reference.project_id)) {
        Ok(project) => {
            let mut answer = json!({
                "project_id": project.project_id,
                "revision": project.state_revision,
                "updated_at": project.updated_at,
                "state": project.state
            });
            if let Ok(extras) =
                cineo_store::project::project_state_extras(&directory, &reference.project_id)
            {
                if let (Some(answer), Some(extras)) = (answer.as_object_mut(), extras.as_object()) {
                    for (key, value) in extras {
                        answer.insert(key.clone(), value.clone());
                    }
                }
            }
            Json(answer).into_response()
        }
        Err(error) => project_error(&error.code, &error.message),
    }
}

fn valid_voice_line_id(value: &str) -> bool {
    value.len() == 17
        && value.starts_with("line_")
        && value[5..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn voice_request_error(message: &str) -> Response {
    json_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_voice_request",
        message,
    )
}

fn voice_project_error(error: cineo_store::project::ProjectError) -> Response {
    let status = if error.code == "project_not_found" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    json_error(status, &error.code, "The project could not be read")
}

fn voice_error(error: cineo_voice::VoiceError) -> Response {
    match error.kind() {
        cineo_voice::VoiceErrorKind::Store if error.code() == "voice_state_conflict" => {
            json_error(StatusCode::CONFLICT, error.code(), error.message())
        }
        cineo_voice::VoiceErrorKind::Store => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            error.code(),
            error.message(),
        ),
        cineo_voice::VoiceErrorKind::Files => json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            error.code(),
            error.message(),
        ),
        cineo_voice::VoiceErrorKind::Fault => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "voice_internal_error",
            "Continuo could not finish this voice request",
        ),
    }
}

fn voice_project_directory(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<String, Box<Response>> {
    let project_id = &reference.project_id;
    if !valid_project_id(project_id) || project_id.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return Err(Box::new(voice_request_error(
            "The project reference is invalid",
        )));
    }
    if let Some(directory) = &reference.directory {
        if directory.is_empty() || directory.chars().count() > 32767 {
            return Err(Box::new(voice_request_error(
                "The project reference is invalid",
            )));
        }
    }
    let directory = match reference.directory.as_deref() {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => cineo_store::project::find_recent(&state.layout.home, project_id)
            .map_err(|error| Box::new(voice_project_error(error)))?,
    };
    cineo_store::project::read_project(&directory, Some(project_id))
        .map_err(|error| Box::new(voice_project_error(error)))?;
    Ok(project_id.clone())
}

fn voice_target(
    state: &AppState,
    reference: &ProjectReferenceBody,
) -> Result<(PathBuf, String), Box<Response>> {
    let project_id = voice_project_directory(state, reference)?;
    let root =
        cineo_voice::state_dir(&state.layout.home).map_err(|error| Box::new(voice_error(error)))?;
    Ok((root, project_id))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceProjectBody {
    project_ref: ProjectReferenceBody,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceStateWriteBody {
    project_ref: ProjectReferenceBody,
    expected_revision: u64,
    state: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceTakeSetBody {
    project_ref: ProjectReferenceBody,
    studio_job_id: String,
    #[serde(default)]
    selected: Option<bool>,
    #[serde(default)]
    gain_db: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceMatchBody {
    project_ref: ProjectReferenceBody,
    line_id: String,
    #[serde(default)]
    target_lufs: Option<f64>,
    #[serde(default)]
    reset: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceHistoryAddBody {
    project_ref: ProjectReferenceBody,
    text: String,
    #[serde(default = "voice_artist")]
    by: String,
}

fn voice_artist() -> String {
    "artist".to_string()
}

async fn voice_state_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceProjectBody>,
) -> Response {
    let (root, project_id) = match voice_target(&state, &body.project_ref) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match cineo_voice::read(&root, &project_id) {
        Ok(value) => Json(cineo_voice::public_state(value)).into_response(),
        Err(error) => voice_error(error),
    }
}

async fn voice_state_write(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceStateWriteBody>,
) -> Response {
    let (root, project_id) = match voice_target(&state, &body.project_ref) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match cineo_voice::write(&root, &project_id, body.expected_revision, &body.state) {
        Ok(value) => Json(cineo_voice::public_state(value)).into_response(),
        Err(error) => voice_error(error),
    }
}

async fn voice_take_set(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceTakeSetBody>,
) -> Response {
    if !valid_take_id(&body.studio_job_id) {
        return voice_request_error("The take identity is invalid");
    }
    if let Some(gain_db) = body.gain_db {
        if !gain_db.is_finite() || !(-24.0..=24.0).contains(&gain_db) {
            return voice_request_error("gain_db must be -24 to +24 dB");
        }
    }
    let (root, project_id) = match voice_target(&state, &body.project_ref) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match cineo_voice::set_take(
        &root,
        &project_id,
        &body.studio_job_id,
        body.selected,
        body.gain_db,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => voice_error(error),
    }
}

async fn voice_match(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceMatchBody>,
) -> Response {
    if !valid_voice_line_id(&body.line_id) {
        return voice_request_error("The line identity is invalid");
    }
    if let Some(target_lufs) = body.target_lufs {
        if !target_lufs.is_finite() || !(-40.0..=-6.0).contains(&target_lufs) {
            return voice_request_error("target_lufs must be -40 to -6");
        }
    }
    let (root, project_id) = match voice_target(&state, &body.project_ref) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match cineo_voice::match_line(
        &root,
        &project_id,
        &body.line_id,
        body.target_lufs,
        body.reset,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(error) => voice_error(error),
    }
}

async fn voice_history_read(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceProjectBody>,
) -> Response {
    let (root, project_id) = match voice_target(&state, &body.project_ref) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match cineo_voice::history_read(&root, &project_id) {
        Ok(entries) => Json(json!({ "entries": entries })).into_response(),
        Err(error) => voice_error(error),
    }
}

async fn voice_history_add(
    State(state): State<Arc<AppState>>,
    Json(body): Json<VoiceHistoryAddBody>,
) -> Response {
    let count = body.text.chars().count();
    if count == 0 || count > 200 {
        return voice_request_error("text must be 1 to 200 characters");
    }
    if body.by != "artist" && body.by != "hermes" {
        return voice_request_error("by must be artist or hermes");
    }
    let (root, project_id) = match voice_target(&state, &body.project_ref) {
        Ok(target) => target,
        Err(response) => return *response,
    };
    match cineo_voice::history_add(&root, &project_id, &body.by, &body.text) {
        Ok(entry) => Json(json!({ "entry": entry })).into_response(),
        Err(error) => voice_error(error),
    }
}

fn open_response(directory: &Path, expected_id: Option<&str>) -> Response {
    match cineo_store::project::read_project(directory, expected_id) {
        Ok(project) => Json(json!({
            "project": {
                "project_id": project.project_id,
                "name": project.name,
                "revision": project.project_revision
            },
            "shoot": {
                "revision": project.state_revision,
                "state": project.state
            }
        }))
        .into_response(),
        Err(error) => project_error(&error.code, &error.message),
    }
}

fn project_error(code: &str, message: &str) -> Response {
    Json(json!({"error": {"code": code, "message": message}})).into_response()
}

/// The reference's `_project_error_response`: a code the public table knows
/// keeps its code and answers the one public message for it; any other code
/// becomes `project_unavailable`, exactly as the reference falls back.
fn project_error_response(error: &cineo_store::project::ProjectError) -> Response {
    const MESSAGES: [(&str, &str); 12] = [
        ("invalid_project", "Project request is invalid"),
        ("project_not_found", "Project not found"),
        ("project_folder_missing", "The chosen folder does not exist"),
        (
            "project_manifest_missing",
            "The project folder no longer has its project file",
        ),
        (
            "project_incomplete",
            "This project was not finished being created.",
        ),
        ("project_exists", "Project already exists"),
        ("project_not_empty", "Project directory must be empty"),
        ("project_conflict", "Project changed since this revision"),
        (
            "project_scope_mismatch",
            "Project belongs to a different context",
        ),
        ("project_unavailable", "Project is unavailable"),
        ("project_io_failed", "Project could not be saved"),
        (
            "project_busy",
            "Project is busy: another window or Hermes is saving it. Nothing was changed.",
        ),
    ];
    match MESSAGES.iter().find(|(code, _)| *code == error.code) {
        Some((code, message)) => project_error(code, message),
        None => project_error("project_unavailable", "Project is unavailable"),
    }
}

/// `document.ERRORS`: stable error code -> (retryable, what to do next).
/// ``retryable`` means the same intent can succeed after the named step, never
/// that the same bytes will.
const TIMELINE_ERRORS: [(&str, bool, &str); 39] = [
    ("timeline_conflict", true, "The timeline changed since this revision."),
    (
        "invalid_timeline",
        false,
        "The named field is invalid; the document was not saved.",
    ),
    ("invalid_op", false, "The named argument of the op is invalid."),
    (
        "unknown_op",
        false,
        "Verb not among those in the tool description.",
    ),
    ("not_found", true, "No such id in the current timeline."),
    ("locked", false, "The artist locked the track."),
    (
        "overlap",
        false,
        "The overlay track holds a clip there; overwrite replaces it.",
    ),
    (
        "not_on_storyline",
        false,
        "Overwrite is for overlay tracks; the storyline takes insert or append.",
    ),
    (
        "not_adjacent",
        true,
        "Roll needs the clip directly after the left one.",
    ),
    ("nothing_to_split", true, "Frame not strictly inside a clip."),
    ("out_of_range", false, "Frame outside the timeline."),
    ("take_too_short", false, "Take shorter than the clip."),
    ("no_music_lane", false, "No music lane (place_music places one)."),
    (
        "linked",
        false,
        "Sound linked to a picture clip (unlink_sound unlinks it).",
    ),
    (
        "track_full",
        false,
        "The cut has three sound tracks (A1-A3), named by track or role.",
    ),
    ("not_empty", false, "The track holds sound clips."),
    (
        "no_sound",
        false,
        "The picture clip's take or file has no sound.",
    ),
    (
        "already_linked",
        false,
        "The picture's sound is already on a sound track.",
    ),
    (
        "no_handles",
        false,
        "The clips have too few unused frames at the cut for this transition.",
    ),
    (
        "retimed",
        false,
        "The clip is retimed and its sound is linked; sound is not retimed yet.",
    ),
    (
        "music_map_mismatch",
        true,
        "Song map of another song than the placed one.",
    ),
    ("timeline_too_large", false, "The document is capped at 4 MiB."),
    ("revision_unknown", true, "No kept revision with this id."),
    (
        "source_offline",
        false,
        "Source not a finished take or picture of this project, and no media_info given.",
    ),
    (
        "timeline_unavailable",
        true,
        "The project folder could not be read or written.",
    ),
    ("project_conflict", true, "The project changed since it was opened."),
    ("project_not_found", false, "No project open."),
    (
        "project_scope_mismatch",
        false,
        "The timeline belongs to another project.",
    ),
    (
        "request_id_reused",
        false,
        "This request_id already applied other ops; a retry repeats the same ops with the same request_id.",
    ),
    ("no_picture", false, "The cut has no picture clip."),
    ("nothing_to_trim", false, "The song already ends with the picture."),
    (
        "nothing_in_range",
        true,
        "No clip lies between IN and OUT on the chosen tracks.",
    ),
    (
        "nest_cycle",
        false,
        "A cut cannot contain itself, directly or through another cut.",
    ),
    (
        "nest_rate",
        false,
        "The nested cut runs at another frame rate than this cut.",
    ),
    ("nest_empty", false, "The cut has no item to place."),
    ("last_cut", false, "The project keeps at least one cut."),
    (
        "cut_in_use",
        false,
        "Another cut holds this cut as a nested clip.",
    ),
    (
        "not_framable",
        false,
        "Framing is for take, picture and footage clips on V1.",
    ),
    (
        "speed_curve",
        false,
        "Adjust the speed keys or the clip before this edit.",
    ),
];

/// `_timeline_error`: a code the public table knows keeps its code and names
/// the field that refused; any other code becomes `timeline_unavailable` under
/// the one public message. A refusal of one op of a batch carries its
/// `op_index`.
fn timeline_error_at(code: &str, message: &str, op_index: Option<usize>) -> Response {
    let known = TIMELINE_ERRORS
        .iter()
        .find(|(entry, _, _)| *entry == code);
    let (code, message) = match known {
        Some(_) if code != "timeline_unavailable" => (code, message),
        _ => ("timeline_unavailable", "Timeline is unavailable"),
    };
    let (_, retryable, next) = TIMELINE_ERRORS
        .iter()
        .find(|(entry, _, _)| *entry == code)
        .copied()
        .unwrap_or(("", false, "The timeline was not changed."));
    let mut body = json!({
        "code": code,
        "message": message,
        "retryable": retryable,
        "next": next
    });
    if let Some(op_index) = op_index {
        body["op_index"] = json!(op_index);
    }
    Json(json!({"error": body})).into_response()
}

fn timeline_error(code: &str, message: &str) -> Response {
    timeline_error_at(code, message, None)
}

fn timeline_error_response(error: &cineo_timeline::TimelineError) -> Response {
    timeline_error_at(&error.code, &error.message, error.op_index)
}

fn script_error(code: &str, message: &str) -> Response {
    let retryable = matches!(
        code,
        "scene_conflict"
            | "order_conflict"
            | "script_conflict"
            | "revision_unknown"
            | "project_conflict"
    );
    Json(json!({
        "error": {
            "code": code,
            "message": message,
            "retryable": retryable,
            "next": if retryable { "Reload the script and retry." } else { "The script was not changed." }
        }
    }))
    .into_response()
}

pub(crate) fn valid_project_id(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("prj_")
        && value[4..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Every `/api` and `/media` path no route claims: the port is complete, so
/// an unregistered path answers a plain native 404, never a sidecar hop.
async fn unregistered_route(OriginalUri(uri): OriginalUri) -> Response {
    tracing::debug!(%uri, "no route matches this request");
    json_error(
        StatusCode::NOT_FOUND,
        "not_found",
        "No route matches this request",
    )
}

async fn static_handler(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
    method: Method,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return json_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "Use GET",
        );
    }
    if !state.web_dist.is_dir() {
        return Html(format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Cineo</title></head>\
             <body style=\"font:15px/1.5 system-ui,sans-serif;max-width:40rem;margin:4rem auto;background:#111315;color:#e7e5e2\">\
             <h1>Cineo {}</h1><p>The Rust server is running. Build the web app into <code>web/dist</code>.</p>\
             <p>Upstream Continuo {}. Health: <a href=\"/api/health\">/api/health</a>.</p></body></html>",
            state.version(),
            UPSTREAM_VERSION
        ))
        .into_response();
    }
    let decoded = percent_encoding::percent_decode_str(uri.path())
        .decode_utf8_lossy()
        .to_string();
    if decoded.split('/').any(|part| part == ".." || part == ".") {
        return json_error(StatusCode::NOT_FOUND, "not_found", "Not found");
    }
    let mut relative = decoded.trim_start_matches('/').to_string();
    if relative.is_empty() || relative.ends_with('/') {
        relative.push_str("index.html");
    }
    let mut candidate = state.web_dist.join(&relative);
    if candidate.is_dir() {
        candidate = candidate.join("index.html");
    }
    if !candidate.is_file() && !relative.rsplit('/').next().unwrap_or("").contains('.') {
        candidate = state.web_dist.join("index.html");
    }
    if !candidate.is_file() {
        return json_error(StatusCode::NOT_FOUND, "not_found", "Not found");
    }
    let metadata = match tokio::fs::metadata(&candidate).await {
        Ok(metadata) => metadata,
        Err(_) => return json_error(StatusCode::NOT_FOUND, "not_found", "Not found"),
    };
    let mime = mime_guess::from_path(&candidate).first_or_octet_stream();
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, mime.as_ref())
        .header(
            CACHE_CONTROL,
            if relative.ends_with("index.html") {
                "no-cache"
            } else {
                "public, max-age=300"
            },
        )
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    if method == Method::HEAD {
        response
            .headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from(metadata.len()));
        return response;
    }
    let bytes = match tokio::fs::read(&candidate).await {
        Ok(bytes) => Bytes::from(bytes),
        Err(_) => return json_error(StatusCode::NOT_FOUND, "not_found", "Not found"),
    };
    *response.body_mut() = Body::from(bytes);
    response
}

async fn guard(State(state): State<Arc<AppState>>, mut request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string);
    if !host_allowed(host.as_deref(), &state) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_host",
            "Cineo only answers on loopback",
        );
    }
    let bearer = state.auth.validate_bearer(
        &state.layout,
        request.headers().get(axum::http::header::AUTHORIZATION),
    );
    let cookie = cookie_value(request.headers(), COOKIE_NAME);
    let cookie_ok = state.auth.validate_session(cookie.as_deref());
    let auth = if bearer {
        Some(AuthKind::Bearer)
    } else if cookie_ok {
        Some(AuthKind::Cookie)
    } else {
        None
    };
    if let Some(kind) = auth {
        request.extensions_mut().insert(kind);
    }
    if !is_public(&path) && auth.is_none() {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Sign in through the bootstrap URL printed by cineo serve",
        );
    }
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD && method != Method::OPTIONS {
        if auth == Some(AuthKind::Cookie)
            && request
                .headers()
                .get(CSRF_HEADER)
                .and_then(|value| value.to_str().ok())
                != Some("1")
        {
            return json_error(
                StatusCode::FORBIDDEN,
                "csrf_required",
                "X-Cineo-CSRF: 1 is required",
            );
        }
        if auth == Some(AuthKind::Cookie) && !origin_matches(&request) {
            return json_error(
                StatusCode::FORBIDDEN,
                "bad_origin",
                "The request did not come from this service",
            );
        }
    }
    next.run(request).await
}

fn is_public(path: &str) -> bool {
    PUBLIC_PATHS.contains(&path)
        || PUBLIC_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

fn host_allowed(host: Option<&str>, state: &AppState) -> bool {
    let Some(host) = host else {
        return false;
    };
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let name = authority
        .host()
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    let mut allowed = vec!["127.0.0.1", "localhost", "::1"];
    let configured = state.config.host().to_ascii_lowercase();
    allowed.push(configured.as_str());
    if state.testing {
        allowed.push("testserver");
    }
    allowed.iter().any(|candidate| *candidate == name)
}

fn origin_matches(request: &Request) -> bool {
    let Some(origin) = request
        .headers()
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };
    let Some(host) = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let scheme = request.uri().scheme_str().unwrap_or("http");
    let Ok(origin) = Url::parse(origin) else {
        return false;
    };
    let Ok(expected) = Url::parse(&format!("{scheme}://{host}")) else {
        return false;
    };
    origin.scheme() == expected.scheme()
        && origin.host_str().map(str::to_ascii_lowercase)
            == expected.host_str().map(str::to_ascii_lowercase)
        && origin.port_or_known_default() == expected.port_or_known_default()
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for header in headers.get_all(COOKIE) {
        let Ok(text) = header.to_str() else {
            continue;
        };
        for part in text.split(';') {
            let part = part.trim();
            if let Some((key, value)) = part.split_once('=') {
                if key.trim() == name {
                    return Some(value.trim().to_string());
                }
            }
        }
    }
    None
}

pub(crate) fn json_error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(ErrorBody::new(code, message))).into_response()
}

async fn comfy_status(state: &AppState) -> Value {
    let configured = state.config.comfy_url();
    if configured.is_none() {
        return json!({"configured": false, "reachable": false, "reason": "not_configured"});
    }
    if std::env::var_os("FILM_SUITE_COMFY_NO_PROBE").is_some() {
        return json!({"configured": true, "reachable": false, "reason": "probe_disabled"});
    }
    let url = configured.expect("configured");
    let Ok(mut parsed) = Url::parse(url.trim()) else {
        return json!({"configured": true, "reachable": false, "reason": "invalid_address"});
    };
    parsed.set_path("/system_stats");
    let client = reqwest::Client::new();
    let answer = tokio::time::timeout(Duration::from_millis(400), client.get(parsed).send()).await;
    let Ok(Ok(response)) = answer else {
        return json!({"configured": true, "reachable": false, "reason": "unreachable"});
    };
    let reachable = response
        .json::<Value>()
        .await
        .map(|value| value.get("system").is_some_and(Value::is_object))
        .unwrap_or(false);
    json!({
        "configured": true,
        "reachable": reachable,
        "reason": if reachable { Value::Null } else { Value::String("not_comfy".into()) }
    })
}

fn command_available(name: &str) -> bool {
    std::process::Command::new(name)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Write a runtime advertisement in the same shape the Python service uses.
pub fn write_runtime(state: &AppState) -> std::io::Result<()> {
    state.layout.write_runtime(&json!({
        "version": state.version(),
        "pid": std::process::id(),
        "host": state.config.host(),
        "port": state.config.port(),
        "started_at": state.started_at,
        "core": "loaded",
        "mcp": {"enabled": true, "profile": "full"}
    }))
}

/// Write a token with 0600 permissions, used by the CLI's rotation command.
pub fn write_token(layout: &Layout, token: &str) -> std::io::Result<()> {
    atomic_write(&layout.token_file(), format!("{token}\n").as_bytes(), 0o600)
}

/// Keep `/api/health/core` and `/api/*` proxy behavior visible in tests.
pub fn route_count() -> usize {
    CORE_ROUTE_COUNT + HOST_ROUTE_COUNT
}

#[allow(dead_code)]
fn _path_without_root(path: &Path) -> PathBuf {
    path.components()
        .filter(|component| !matches!(component, Component::RootDir))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_catalog_endpoint_label_follows_the_configured_address() {
        assert_eq!(
            endpoint_label_from_origin(Some("http://127.0.0.1:54321")),
            "127.0.0.1:54321"
        );
        assert_eq!(
            endpoint_label_from_origin(None),
            comfy::label_of(comfy::DEFAULT_ORIGIN).expect("default label")
        );

        let mut catalog = cineo_contracts::generation_catalog();
        apply_comfy_endpoint_label(&mut catalog, "127.0.0.1:54321");
        assert_eq!(
            catalog["providers"][0]["endpoint_label"],
            Value::String("127.0.0.1:54321".to_string())
        );
    }
}
