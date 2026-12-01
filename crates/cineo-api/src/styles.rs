//! `/api/styles/*`: the bundled style boards, their search/detail text, the
//! preview cache and the per-project/user categories, ported from
//! `core/dashboard/routes/styles/browser.py`, `generation/style_boards.py`
//! and `generation/style_categories.py`.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use flate2::read::GzDecoder;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

const INDEX_BYTES: &[u8] = include_bytes!("../../../rust/contracts/style-boards.v1.json.gz");
const INDEX_MAX_BYTES: usize = 8 * 1024 * 1024;
const INDEX_MAX_RAW_BYTES: usize = 32 * 1024 * 1024;
const THUMB_HOST: &str = "https://optim-images.krea.ai/";
const THUMB_SIZE: u32 = 256;
const THUMB_MAX_BYTES: u64 = 256 * 1024;
const THUMB_MISS_TTL: Duration = Duration::from_secs(30 * 60);
const QUERY_MAX: usize = 200;
const CATEGORY_SCHEMA: &str = "studio.style-categories/1";
const MAX_CATEGORIES: usize = 64;
const MAX_BOARDS: usize = 2000;
const NAME_MAX: usize = 60;
const DOC_MAX_BYTES: usize = 1024 * 1024;
const USER: &str = "user";
const FAVOURITES_ID: &str = "cat_000000000000";
const FAVOURITES_NAME: &str = "Favourites";

#[derive(Debug, Clone)]
struct StyleError {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

impl StyleError {
    fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    fn invalid() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_style_request",
            "Style request is invalid",
        )
    }

    fn unknown() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "style_unknown",
            "The style is unknown",
        )
    }

    fn index_unavailable() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "style_index_unavailable",
            "The style index is unavailable",
        )
    }

    fn index_invalid() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "style_index_invalid",
            "The style index is invalid",
        )
    }

    fn categories_unavailable(message: &'static str) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "style_categories_unavailable",
            message,
        )
    }

    fn invalid_categories(message: &'static str) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_style_categories",
            message,
        )
    }

    fn category_exists() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "style_category_exists",
            "A category with this name already exists",
        )
    }

    fn conflict() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "style_categories_conflict",
            "Categories changed elsewhere",
        )
    }

    fn response(&self) -> Response {
        (
            self.status,
            Json(json!({"error": {"code": self.code, "message": self.message}})),
        )
            .into_response()
    }
}

#[derive(Debug, Clone)]
struct Board {
    id: String,
    title: String,
    keywords: Vec<String>,
    axes: Vec<String>,
    prompt: String,
    summary: String,
    thumb: String,
}

#[derive(Debug)]
struct Index {
    boards: Vec<Board>,
    by_id: HashMap<String, Board>,
}

fn board_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
            .expect("board id regex")
    })
}

fn valid_board_id(value: &str) -> bool {
    board_id_re().is_match(value)
}

fn value_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.clone(),
        Some(value) => value.to_string(),
    }
}

fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn string_list(value: Option<&Value>, item_max: usize, list_max: usize) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(list_max)
        .map(|value| truncate_chars(value, item_max))
        .collect()
}

fn validate_index(payload: Value) -> Result<Index, StyleError> {
    let object = payload.as_object().ok_or_else(StyleError::index_invalid)?;
    if object.get("schema").and_then(Value::as_str) != Some("studio.style-boards/1") {
        return Err(StyleError::index_invalid());
    }
    let raw_boards = object
        .get("boards")
        .and_then(Value::as_array)
        .ok_or_else(StyleError::index_invalid)?;
    let mut boards = Vec::with_capacity(raw_boards.len());
    let mut by_id = HashMap::new();
    for raw in raw_boards {
        let raw = raw.as_object().ok_or_else(StyleError::index_invalid)?;
        let id = raw
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(StyleError::index_invalid)?;
        if !valid_board_id(id) || by_id.contains_key(id) {
            return Err(StyleError::index_invalid());
        }
        let board = Board {
            id: id.to_string(),
            title: truncate_chars(&value_text(raw.get("title")), 120),
            keywords: string_list(raw.get("keywords"), 80, 16),
            axes: string_list(raw.get("axes"), 80, 12),
            prompt: truncate_chars(&value_text(raw.get("prompt")), 1600),
            summary: truncate_chars(&value_text(raw.get("summary")), 900),
            thumb: value_text(raw.get("thumb")),
        };
        by_id.insert(board.id.clone(), board.clone());
        boards.push(board);
    }
    Ok(Index { boards, by_id })
}

fn index() -> Result<&'static Index, StyleError> {
    static INDEX: OnceLock<Result<Index, StyleError>> = OnceLock::new();
    let loaded = INDEX.get_or_init(|| {
        if INDEX_BYTES.len() > INDEX_MAX_BYTES {
            return Err(StyleError::index_invalid());
        }
        let mut decoder = GzDecoder::new(INDEX_BYTES);
        let mut raw = Vec::new();
        let mut limited = decoder.by_ref().take((INDEX_MAX_RAW_BYTES + 1) as u64);
        limited
            .read_to_end(&mut raw)
            .map_err(|_| StyleError::index_unavailable())?;
        if raw.len() > INDEX_MAX_RAW_BYTES {
            return Err(StyleError::index_invalid());
        }
        let payload: Value =
            serde_json::from_slice(&raw).map_err(|_| StyleError::index_unavailable())?;
        validate_index(payload)
    });
    match loaded {
        Ok(index) => Ok(index),
        Err(error) => Err(error.clone()),
    }
}

fn search_tokens(query: &str) -> Vec<String> {
    let re = Regex::new(r"[a-z0-9]+").expect("token regex");
    let mut seen = Vec::new();
    for token in re.find_iter(&query.to_lowercase()) {
        let token = token.as_str().to_string();
        if !seen.contains(&token) {
            seen.push(token);
            if seen.len() == 12 {
                break;
            }
        }
    }
    seen
}

fn variants(token: &str) -> Vec<String> {
    if token.len() > 3 && token.ends_with('s') {
        vec![token.to_string(), token[..token.len() - 1].to_string()]
    } else {
        vec![token.to_string()]
    }
}

fn word_start(haystack: &str, needle: &str) -> bool {
    haystack.match_indices(needle).any(|(index, _)| {
        index == 0
            || !haystack[..index]
                .chars()
                .next_back()
                .is_some_and(|character| character.is_alphanumeric() || character == '_')
    })
}

fn search(index: &Index, query: &str, limit: u64) -> Value {
    let text = truncate_chars(query, QUERY_MAX);
    let tokens = search_tokens(&text);
    let boards: Vec<&Board> = if tokens.is_empty() {
        index.boards.iter().collect()
    } else {
        let mut scored: Vec<(i64, String, &Board)> = Vec::new();
        for board in &index.boards {
            let title = board.title.to_lowercase();
            let keywords = board.keywords.join(" ").to_lowercase();
            let axes = board.axes.join(" ").to_lowercase();
            let body = format!("{} {}", board.prompt, board.summary).to_lowercase();
            let fields = [
                (title.as_str(), 8_i64, true),
                (keywords.as_str(), 4_i64, false),
                (axes.as_str(), 3_i64, false),
                (body.as_str(), 1_i64, false),
            ];
            let mut total = 0_i64;
            for token in &tokens {
                let mut best = 0_i64;
                for (field, weight, is_title) in fields {
                    let matched = variants(token)
                        .iter()
                        .any(|variant| field.contains(variant));
                    if matched {
                        let bonus = if is_title && word_start(field, token) {
                            2
                        } else {
                            0
                        };
                        best = best.max(weight + bonus);
                    }
                }
                if best == 0 {
                    total = 0;
                    break;
                }
                total += best;
            }
            if total > 0 {
                scored.push((-total, title, board));
            }
        }
        scored.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.id.cmp(&right.2.id))
        });
        scored.into_iter().map(|(_, _, board)| board).collect()
    };
    let limit = limit.min(4000) as usize;
    let items: Vec<Value> = boards
        .iter()
        .take(limit)
        .map(|board| json!({"id": board.id, "title": board.title}))
        .collect();
    json!({
        "query": text,
        "total": boards.len(),
        "catalog_total": index.boards.len(),
        "items": items
    })
}

struct StyleText {
    subject: Regex,
    rewrites: Vec<(Regex, &'static str)>,
}

fn style_text_rule() -> &'static StyleText {
    static RULE: OnceLock<StyleText> = OnceLock::new();
    RULE.get_or_init(|| {
        let subject = "crowd|crowds|people|person|persons|human|humans|figure|figures|man|woman|men|women|child|children|animal|animals|lettering|building|buildings|architecture|architectural|vehicle|vehicles|face|faces|populated|unpopulated|empty scene|empty scenes";
        let subject = Regex::new(&format!(r"(?i)\b(?:{subject})\b")).expect("subject regex");
        let rewrites = vec![
            (
                Regex::new(r"(?i)\b(?:a|an|the)\s+(?:black and white|high-contrast|glitchy|cinematic|close-up)?\s*portrait of\s+(?:a|an|the)?\s*[^.]+").expect("portrait regex"),
                "portrait-style framing for the requested subject",
            ),
            (
                Regex::new(r"(?i)\b(?:a|the)\s+lone figure\b").expect("lone figure regex"),
                "a high-contrast silhouette treatment",
            ),
            (
                Regex::new(r"(?i)\b(?:lone|solitary|single|isolated)(?:,?\s+\w+){0,2}?\s+(?:silhouette|figure)s?\b").expect("silhouette regex"),
                "high-contrast silhouette treatment",
            ),
            (
                Regex::new(r"(?i)\bcentered figure\b").expect("centered figure regex"),
                "center-weighted contrast",
            ),
            (
                Regex::new(r"(?i)\bmany people\b").expect("many people regex"),
                "multi-subject compositions",
            ),
            (
                Regex::new(r"(?i)\bno people\b").expect("no people regex"),
                "subject-agnostic compositions",
            ),
            (
                Regex::new(r"(?i)\b(?:a|an|the)\s+(?:(?:single|lone|solitary|young|old|elderly)\s+){0,3}(?:woman|man|girl|boy|person|figure|child|face|subject|creature|animal)\b[^.]*").expect("subject regex"),
                "the requested subject rendered with the board's palette, lighting, and texture",
            ),
        ];
        StyleText { subject, rewrites }
    })
}

fn spaces(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sentence(text: &str) -> String {
    let cleaned = spaces(text);
    if cleaned.is_empty() || cleaned.ends_with(['.', '!', '?']) {
        cleaned
    } else {
        format!("{cleaned}.")
    }
}

fn abstract_text(text: &str) -> String {
    let mut result = text.to_string();
    for (pattern, replacement) in &style_text_rule().rewrites {
        result = pattern.replace_all(&result, *replacement).into_owned();
    }
    result
}

fn prose(text: &str) -> String {
    let mut kept = Vec::new();
    let mut current = Vec::new();
    let cleaned = spaces(&abstract_text(text));
    for word in cleaned.split_whitespace() {
        current.push(word);
        if word.ends_with(['.', '!', '?']) {
            let sentence = current.join(" ");
            if !style_text_rule().subject.is_match(&sentence) {
                kept.push(sentence);
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        let sentence = current.join(" ");
        if !style_text_rule().subject.is_match(&sentence) {
            kept.push(sentence);
        }
    }
    kept.join(" ")
}

fn fragment(text: &str) -> String {
    let value = spaces(&abstract_text(text));
    if style_text_rule().subject.is_match(&value) {
        String::new()
    } else {
        value
    }
}

fn style_text(board: &Board) -> String {
    let prose = sentence(&prose(&board.prompt));
    let low = prose.to_lowercase();
    let mut terms: Vec<String> = Vec::new();
    for raw in board.keywords.iter().chain(board.axes.iter()) {
        let term = fragment(raw);
        let key = term.to_lowercase();
        if !term.is_empty()
            && !low.contains(&key)
            && !terms.iter().any(|existing| existing.to_lowercase() == key)
        {
            terms.push(term);
        }
    }
    let mut parts = vec![prose];
    if !terms.is_empty() {
        parts.push(format!(
            "Style keywords: {}.",
            terms
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    truncate_chars(
        parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .trim(),
        2400,
    )
}

fn detail(index: &Index, id: &str) -> Result<Value, StyleError> {
    let board = index.by_id.get(id).ok_or_else(StyleError::unknown)?;
    Ok(json!({
        "id": board.id,
        "title": board.title,
        "keywords": board.keywords,
        "axes": board.axes,
        "summary": board.summary,
        "style": style_text(board)
    }))
}

fn thumb_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9._-]{8,400}-(?:\d{2,4})\.webp$").expect("thumb path regex")
    })
}

fn thumb_url(board: &Board) -> Option<String> {
    if !thumb_path_re().is_match(&board.thumb) {
        return None;
    }
    let re = Regex::new(r"-(\d{2,4})\.webp$").expect("thumb size regex");
    Some(format!(
        "{THUMB_HOST}{}",
        re.replace(&board.thumb, format!("-{THUMB_SIZE}.webp"))
    ))
}

fn image_mime(data: &[u8]) -> Option<&'static str> {
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    None
}

fn data_url(data: &[u8]) -> Option<String> {
    let mime = image_mime(data)?;
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(data)
    ))
}

fn cache_root(state: &AppState) -> PathBuf {
    cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "style-thumbs")
        .unwrap_or_else(|_| {
            state
                .layout
                .home
                .join("plugin-data")
                .join("hermes")
                .join("film-suite")
        })
        .join("style-thumbs")
}

fn thumb_file(root: &Path, id: &str) -> Option<PathBuf> {
    if !valid_board_id(id) {
        return None;
    }
    Some(root.join(format!("{id}-{THUMB_SIZE}.img")))
}

fn read_cached(root: &Path, id: &str) -> Option<Vec<u8>> {
    let path = thumb_file(root, id)?;
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > THUMB_MAX_BYTES
    {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    if data.is_empty() || data.len() as u64 > THUMB_MAX_BYTES || image_mime(&data).is_none() {
        return None;
    }
    Some(data)
}

fn missed(id: &str) -> bool {
    static MISSES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let misses = MISSES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut misses = misses.lock().expect("thumb misses lock");
    match misses.get(id) {
        Some(at) if at.elapsed() < THUMB_MISS_TTL => true,
        Some(_) => {
            misses.remove(id);
            false
        }
        None => false,
    }
}

fn note_miss(id: &str) {
    static MISSES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let misses = MISSES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut misses = misses.lock().expect("thumb misses lock");
    if misses.len() > 8192 {
        misses.clear();
    }
    misses.insert(id.to_string(), Instant::now());
}

fn write_cached(root: &Path, id: &str, data: &[u8]) {
    let Some(path) = thumb_file(root, id) else {
        return;
    };
    if std::fs::create_dir_all(root).is_err() {
        return;
    }
    let Ok(metadata) = std::fs::symlink_metadata(root) else {
        return;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return;
    }
    let _ = cineo_store::atomic_write(&path, data, 0o600);
}

async fn fetch_thumb(url: &str) -> Option<Vec<u8>> {
    if !url.starts_with(THUMB_HOST) {
        return None;
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let response = client
        .get(url)
        .timeout(Duration::from_secs(8))
        .header(reqwest::header::USER_AGENT, "film-suite-style-browser/1")
        .header(reqwest::header::ACCEPT, "image/webp,image/*")
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let data = response.bytes().await.ok()?.to_vec();
    if data.is_empty() || data.len() as u64 > THUMB_MAX_BYTES || image_mime(&data).is_none() {
        return None;
    }
    Some(data)
}

async fn thumbs(index: &Index, root: &Path, ids: &[String], cached_only: bool) -> Value {
    let mut seen = HashSet::new();
    let boards: Vec<&Board> = ids
        .iter()
        .filter(|id| seen.insert((*id).clone()))
        .filter_map(|id| index.by_id.get(id))
        .collect();
    let mut out = Map::new();
    for board in boards {
        if let Some(data) = read_cached(root, &board.id) {
            if let Some(url) = data_url(&data) {
                out.insert(board.id.clone(), Value::String(url));
                continue;
            }
        }
        if cached_only {
            continue;
        }
        let url = if missed(&board.id) {
            None
        } else {
            match thumb_url(board) {
                None => None,
                Some(url) => match fetch_thumb(&url).await {
                    Some(data) => {
                        write_cached(root, &board.id, &data);
                        data_url(&data)
                    }
                    None => {
                        note_miss(&board.id);
                        None
                    }
                },
            }
        };
        out.insert(
            board.id.clone(),
            url.map(Value::String).unwrap_or(Value::Null),
        );
    }
    Value::Object(out)
}

#[derive(Debug, Deserialize)]
pub struct SearchBody {
    #[serde(default)]
    query: String,
    #[serde(default = "default_limit")]
    limit: u64,
}

fn default_limit() -> u64 {
    4000
}

pub async fn search_route(Json(body): Json<SearchBody>) -> Response {
    if body.query.chars().count() > 200 || !(1..=4000).contains(&body.limit) {
        return StyleError::invalid().response();
    }
    let Ok(index) = index() else {
        return index()
            .err()
            .unwrap_or_else(StyleError::index_unavailable)
            .response();
    };
    Json(search(index, &body.query, body.limit)).into_response()
}

#[derive(Debug, Deserialize)]
pub struct DetailBody {
    id: String,
}

pub async fn detail_route(Json(body): Json<DetailBody>) -> Response {
    if !valid_board_id(&body.id) {
        return StyleError::invalid().response();
    }
    match index().and_then(|index| detail(index, &body.id)) {
        Ok(value) => Json(value).into_response(),
        Err(error) => error.response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct ThumbsBody {
    ids: Vec<String>,
    #[serde(default)]
    cached_only: bool,
}

pub async fn thumbs_route(
    State(state): State<std::sync::Arc<AppState>>,
    Json(body): Json<ThumbsBody>,
) -> Response {
    if body.ids.is_empty() || body.ids.len() > 60 || body.ids.iter().any(|id| !valid_board_id(id)) {
        return StyleError::invalid().response();
    }
    let Ok(index) = index() else {
        return index()
            .err()
            .unwrap_or_else(StyleError::index_unavailable)
            .response();
    };
    let root = cache_root(&state);
    Json(json!({"thumbs": thumbs(index, &root, &body.ids, body.cached_only).await})).into_response()
}

#[derive(Debug, Deserialize)]
pub struct CategoriesReadBody {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CategoriesWriteBody {
    #[serde(default)]
    project_id: Option<String>,
    expected_revision: u64,
    #[serde(default)]
    categories: Vec<Value>,
}

fn valid_project_id(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("prj_")
        && value[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn require_project(state: &AppState, project_id: Option<&str>) -> Result<(), StyleError> {
    let Some(project_id) = project_id else {
        return Ok(());
    };
    let directory =
        cineo_store::project::find_recent(&state.layout.home, project_id).map_err(|_| {
            StyleError::new(
                StatusCode::NOT_FOUND,
                "project_not_found",
                "The project is not open on this computer",
            )
        })?;
    cineo_store::project::read_project(&directory, Some(project_id)).map_err(|_| {
        StyleError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "project_unavailable",
            "The project is unavailable",
        )
    })?;
    Ok(())
}

fn category_root(state: &AppState, create: bool) -> Result<Option<PathBuf>, StyleError> {
    let root =
        cineo_store::roots::state_root(&state.layout.home.join("plugin-data"), "style-categories")
            .map_err(|_| StyleError::categories_unavailable("Categories are unavailable"))?;
    match std::fs::symlink_metadata(&root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(StyleError::categories_unavailable(
                    "Categories are unavailable",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
            }
            Ok(Some(root))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&root)
                .map_err(|_| StyleError::categories_unavailable("Categories are unavailable"))?;
            Ok(Some(root))
        }
        Err(_) => Err(StyleError::categories_unavailable(
            "Categories are unavailable",
        )),
    }
}

fn empty_categories(project_id: &str) -> Value {
    let categories = if project_id == USER {
        json!([{"id": FAVOURITES_ID, "name": FAVOURITES_NAME, "boards": []}])
    } else {
        json!([])
    };
    json!({"schema": CATEGORY_SCHEMA, "project_id": project_id, "revision": 0, "categories": categories})
}

fn normalise_categories(
    categories: &[Value],
    known_board: Option<&dyn Fn(&str) -> bool>,
) -> Result<Vec<Value>, StyleError> {
    if categories.len() > MAX_CATEGORIES {
        return Err(StyleError::invalid_categories(
            "categories must be a list of at most 64 entries",
        ));
    }
    let mut out = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut ids: HashSet<String> = HashSet::new();
    let category_id_re = Regex::new(r"^cat_[0-9a-f]{12}$").expect("category id regex");
    for raw in categories {
        let object = raw.as_object().ok_or_else(|| {
            StyleError::invalid_categories("category entries have id, name and boards only")
        })?;
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "id" | "name" | "boards"))
        {
            return Err(StyleError::invalid_categories(
                "category entries have id, name and boards only",
            ));
        }
        let name = match object.get("name") {
            Some(Value::String(value)) => spaces(value),
            _ => String::new(),
        };
        if name.is_empty() || name.chars().count() > NAME_MAX {
            return Err(StyleError::invalid_categories(
                "category names are 1 to 60 characters",
            ));
        }
        let folded = name.to_lowercase();
        if names.contains(&folded) {
            return Err(StyleError::category_exists());
        }
        names.insert(folded);
        let category_id = match object.get("id") {
            None | Some(Value::Null) => {
                format!("cat_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
            }
            Some(Value::String(value)) if category_id_re.is_match(value) => value.clone(),
            _ => return Err(StyleError::invalid_categories("category id is invalid")),
        };
        if !ids.insert(category_id.clone()) {
            return Err(StyleError::invalid_categories("category id is invalid"));
        }
        let boards_raw = object
            .get("boards")
            .map(|value| value.as_array().cloned().ok_or(()))
            .transpose()
            .map_err(|_| {
                StyleError::invalid_categories("category boards must be a list of at most 2000 ids")
            })?
            .unwrap_or_default();
        if boards_raw.len() > MAX_BOARDS {
            return Err(StyleError::invalid_categories(
                "category boards must be a list of at most 2000 ids",
            ));
        }
        let mut boards: Vec<String> = Vec::new();
        for board in boards_raw {
            let Some(board) = board.as_str().filter(|board| valid_board_id(board)) else {
                return Err(StyleError::invalid_categories("board id is invalid"));
            };
            if let Some(known) = known_board {
                if !known(board) {
                    return Err(StyleError::unknown());
                }
            }
            if !boards.iter().any(|existing| existing == board) {
                boards.push(board.to_string());
            }
        }
        out.push(json!({"id": category_id, "name": name, "boards": boards}));
    }
    Ok(out)
}

fn with_favourites(categories: Vec<Value>) -> Result<Vec<Value>, StyleError> {
    let favourite = categories
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(FAVOURITES_ID));
    let rest: Vec<Value> = categories
        .iter()
        .filter(|item| item.get("id").and_then(Value::as_str) != Some(FAVOURITES_ID))
        .cloned()
        .collect();
    if rest.iter().any(|item| {
        item.get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.eq_ignore_ascii_case(FAVOURITES_NAME))
    }) {
        return Err(StyleError::category_exists());
    }
    let boards = favourite
        .and_then(|item| item.get("boards"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let mut out = vec![json!({"id": FAVOURITES_ID, "name": FAVOURITES_NAME, "boards": boards})];
    out.extend(rest);
    Ok(out)
}

fn read_categories(root: Option<&Path>, project_id: &str) -> Result<Value, StyleError> {
    let Some(root) = root else {
        return Ok(empty_categories(project_id));
    };
    let target = if project_id == USER {
        root.join("user.json")
    } else {
        root.join(format!("{project_id}.json"))
    };
    let metadata = match std::fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(empty_categories(project_id))
        }
        Err(_) => {
            return Err(StyleError::categories_unavailable(
                "Categories are unavailable",
            ))
        }
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() as usize > DOC_MAX_BYTES
    {
        return Err(StyleError::categories_unavailable(
            "Categories are unavailable",
        ));
    }
    let data = std::fs::read(&target)
        .map_err(|_| StyleError::categories_unavailable("Categories are unavailable"))?;
    let value: Value = serde_json::from_slice(&data)
        .map_err(|_| StyleError::categories_unavailable("Saved categories are unreadable"))?;
    let object = value
        .as_object()
        .ok_or_else(|| StyleError::categories_unavailable("Saved categories are unreadable"))?;
    let revision = object
        .get("revision")
        .and_then(Value::as_u64)
        .filter(|revision| *revision >= 1)
        .ok_or_else(|| StyleError::categories_unavailable("Saved categories are unreadable"))?;
    if object.get("schema").and_then(Value::as_str) != Some(CATEGORY_SCHEMA)
        || object.get("project_id").and_then(Value::as_str) != Some(project_id)
    {
        return Err(StyleError::categories_unavailable(
            "Saved categories are unreadable",
        ));
    }
    let raw = object
        .get("categories")
        .and_then(Value::as_array)
        .ok_or_else(|| StyleError::categories_unavailable("Saved categories are unreadable"))?;
    let mut categories = normalise_categories(raw, None)
        .map_err(|_| StyleError::categories_unavailable("Saved categories are unreadable"))?;
    if project_id == USER {
        categories = with_favourites(categories)
            .map_err(|_| StyleError::categories_unavailable("Saved categories are unreadable"))?;
    }
    Ok(json!({
        "schema": CATEGORY_SCHEMA,
        "project_id": project_id,
        "revision": revision,
        "categories": categories
    }))
}

fn sorted_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sorted_json(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_json).collect()),
        other => other.clone(),
    }
}

fn write_categories(
    root: &Path,
    project_id: &str,
    expected_revision: u64,
    categories: &[Value],
    known_board: &dyn Fn(&str) -> bool,
) -> Result<Value, StyleError> {
    let mut categories = normalise_categories(categories, Some(known_board))?;
    if project_id == USER {
        categories = with_favourites(categories)?;
    }
    let current = read_categories(Some(root), project_id)?;
    if current["revision"].as_u64() != Some(expected_revision) {
        return Err(StyleError::conflict());
    }
    let document = json!({
        "schema": CATEGORY_SCHEMA,
        "project_id": project_id,
        "revision": expected_revision + 1,
        "categories": categories
    });
    let mut payload = serde_json::to_string(&sorted_json(&document))
        .map_err(|_| StyleError::invalid_categories("categories are too large"))?
        .into_bytes();
    payload.push(b'\n');
    if payload.len() > DOC_MAX_BYTES {
        return Err(StyleError::invalid_categories("categories are too large"));
    }
    let target = if project_id == USER {
        root.join("user.json")
    } else {
        root.join(format!("{project_id}.json"))
    };
    cineo_store::atomic_write(&target, &payload, 0o600)
        .map_err(|_| StyleError::categories_unavailable("Categories could not be saved"))?;
    let read_back = std::fs::read(&target)
        .map_err(|_| StyleError::categories_unavailable("Categories could not be saved"))?;
    if read_back != payload {
        return Err(StyleError::categories_unavailable(
            "Categories could not be saved",
        ));
    }
    Ok(document)
}

static CATEGORY_LOCK: Mutex<()> = Mutex::new(());

pub async fn categories_read(
    State(state): State<std::sync::Arc<AppState>>,
    Json(body): Json<CategoriesReadBody>,
) -> Response {
    if body
        .project_id
        .as_deref()
        .is_some_and(|project_id| !valid_project_id(project_id))
    {
        return StyleError::invalid().response();
    }
    if let Err(error) = require_project(&state, body.project_id.as_deref()) {
        return error.response();
    }
    let project_id = body.project_id.as_deref().unwrap_or(USER);
    let _guard = CATEGORY_LOCK.lock().expect("category lock");
    let root = match category_root(&state, false) {
        Ok(root) => root,
        Err(error) => return error.response(),
    };
    match read_categories(root.as_deref(), project_id) {
        Ok(document) => Json(json!({
            "revision": document["revision"],
            "categories": document["categories"]
        }))
        .into_response(),
        Err(error) => error.response(),
    }
}

pub async fn categories_write(
    State(state): State<std::sync::Arc<AppState>>,
    Json(body): Json<CategoriesWriteBody>,
) -> Response {
    if body
        .project_id
        .as_deref()
        .is_some_and(|project_id| !valid_project_id(project_id))
    {
        return StyleError::invalid().response();
    }
    if body.categories.len() > MAX_CATEGORIES {
        return StyleError::invalid().response();
    }
    if let Err(error) = require_project(&state, body.project_id.as_deref()) {
        return error.response();
    }
    let Ok(index) = index() else {
        return index()
            .err()
            .unwrap_or_else(StyleError::index_unavailable)
            .response();
    };
    let known = |board: &str| index.by_id.contains_key(board);
    let project_id = body.project_id.as_deref().unwrap_or(USER);
    let _guard = CATEGORY_LOCK.lock().expect("category lock");
    let root = match category_root(&state, true) {
        Ok(Some(root)) => root,
        Ok(None) => {
            return StyleError::categories_unavailable("Categories are unavailable").response()
        }
        Err(error) => return error.response(),
    };
    match write_categories(
        &root,
        project_id,
        body.expected_revision,
        &body.categories,
        &known,
    ) {
        Ok(document) => Json(json!({
            "revision": document["revision"],
            "categories": document["categories"]
        }))
        .into_response(),
        Err(error) => error.response(),
    }
}
