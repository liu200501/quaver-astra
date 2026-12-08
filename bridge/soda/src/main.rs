use std::collections::HashMap;
use std::env;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use libresoda::soda::signature::HttpSignature;
use libresoda::{AppCredentials, Soda, Song};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::RwLock;

#[derive(Clone)]
struct AppState {
    soda: Arc<Soda>,
    cache_dir: PathBuf,
    streams: Arc<RwLock<HashMap<String, PathBuf>>>,
}

#[derive(Deserialize)]
struct SearchQuery {
    keyword: String,
    #[serde(default)]
    #[allow(dead_code)]
    r#type: i64,
    #[serde(default)]
    #[allow(dead_code)]
    page: i64,
    #[serde(default)]
    #[allow(dead_code)]
    num: i64,
}

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_num")]
    num: i64,
    #[serde(default)]
    id: String,
}

fn default_page() -> i64 { 1 }
fn default_num() -> i64 { 100 }

#[derive(Deserialize)]
struct ResolveBody {
    mid: String,
    #[serde(default)]
    tier: String,
}

#[derive(Deserialize)]
struct CacheLimitBody {
    bytes: i64,
}

#[derive(Deserialize)]
struct CacheDirBody {
    dir: String,
}

fn ok(data: Value) -> Response {
    Json(json!({"code": 0, "msg": "ok", "data": data})).into_response()
}

fn fail(status: StatusCode, code: i64, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"code": code, "msg": message.into(), "data": null})),
    )
        .into_response()
}

fn err_response(err: impl std::fmt::Display) -> Response {
    fail(StatusCode::INTERNAL_SERVER_ERROR, -1, err.to_string())
}

fn song_id(mid: &str) -> String {
    mid.trim().trim_start_matches("soda:").to_string()
}

fn to_song(song: &Song) -> Value {
    let artist = if song.artist.is_empty() {
        song.extra_get("artist").unwrap_or("").to_string()
    } else {
        song.artist.clone()
    };
    json!({
        "mid": format!("soda:{}", song.id),
        "id": song.id.parse::<i64>().unwrap_or_else(|_| song.id.parse::<u64>().unwrap_or(0) as i64),
        "name": song.name,
        "title": song.name,
        "subtitle": song.album,
        "singer": [{"id": 0, "mid": song.extra_get("artist_id").unwrap_or(""), "name": artist, "pmid": ""}],
        "album": {"mid": song.extra_get("album_id").unwrap_or(""), "name": song.album, "pmid": ""},
        "interval": song.duration.max(0) as i32,
        "picurl": song.cover,
    })
}

fn tier_id(quality: &str) -> &'static str {
    match quality.to_ascii_lowercase().as_str() {
        "hires" | "hi-res" | "hires_lossless" => "hires",
        "lossless" | "flac" => "flac",
        "dolby" => "dolby",
        "highest" | "excellent" | "640ogg" => "640ogg",
        "higher" | "320" => "320",
        _ => "128",
    }
}

fn quality_preference(tier: &str) -> &'static str {
    match tier {
        "hires" | "flac" => "lossless",
        "dolby" | "640ogg" => "highest",
        "320" => "medium",
        "128" | "96ogg" | "192ogg" | "320ogg" | "atmos2" | "atmos51" | "atmos71" | "master" => "low",
        _ => "",
    }
}

fn cache_status(dir: &Path, max_bytes: i64) -> Value {
    let mut items = 0i64;
    let mut bytes = 0i64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    items += 1;
                    bytes += meta.len() as i64;
                }
            }
        }
    }
    json!({
        "items": items,
        "bytes": bytes,
        "limit_bytes": max_bytes,
        "dir": dir.to_string_lossy(),
    })
}

async fn health() -> Response {
    ok(json!({"status": "ok", "source": "soda"}))
}

async fn login_status(State(state): State<AppState>) -> Response {
    ok(json!({"logged_in": !state.soda.cookie().trim().is_empty(), "expired": false, "credential_mode": "cookie"}))
}

async fn login_logout(State(state): State<AppState>) -> Response {
    state.soda.set_cookie("");
    ok(Value::Null)
}

async fn login_qr(
    State(state): State<AppState>,
    AxumPath(_channel): AxumPath<String>,
) -> Response {
    match state.soda.create_qr() {
        Ok(session) => {
            // 应用登录页把 data 当纯 base64 图片解码：data URL 要去掉前缀。
            let data = session
                .qr_image
                .strip_prefix("data:image/png;base64,")
                .unwrap_or(&session.qr_image)
                .to_string();
            ok(json!({
                "qr_type": "soda",
                "identifier": session.token,
                "mimetype": "image/png",
                "data": data,
                "img": session.qr_image,
            }))
        }
        Err(err) => err_response(err),
    }
}

async fn login_qr_status(
    State(state): State<AppState>,
    AxumPath(_channel): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let key = params.get("identifier").or_else(|| params.get("key")).cloned().unwrap_or_default();
    match state.soda.check_qr(&key) {
        Ok(result) => {
            let event = match result.status {
                libresoda::model::QRLoginStatus::Waiting => 0,
                libresoda::model::QRLoginStatus::Scanned => 1,
                libresoda::model::QRLoginStatus::Success => 0,
                libresoda::model::QRLoginStatus::Expired => 3,
                libresoda::model::QRLoginStatus::Failed => 4,
            };
            if result.status == libresoda::model::QRLoginStatus::Success
                && !result.cookie.trim().is_empty()
            {
                persist_cookie(&result.cookie);
            }
            ok(json!({
                "event": event,
                "done": result.status == libresoda::model::QRLoginStatus::Success,
                "error": if result.status == libresoda::model::QRLoginStatus::Failed { result.message.clone() } else { String::new() },
            }))
        }
        Err(err) => err_response(err),
    }
}

async fn user_me(State(state): State<AppState>) -> Response {
    let cookie = state.soda.cookie();
    ok(json!({
        "base_info": {
            "name": if cookie.is_empty() { "汽水音乐" } else { "汽水用户" },
            "avatar": "",
        }
    }))
}

async fn stream_tiers(State(state): State<AppState>) -> Response {
    let membership = if state.soda.cookie().trim().is_empty() { 0 } else { 1 };
    let all = vec![
        json!({"id":"hires","label":"Hi-Res","rank":110,"hi_res":true,"encrypted":true,"mime":"audio/flac","ext":"flac","requires":2,"locked":false}),
        json!({"id":"flac","label":"无损","rank":100,"hi_res":true,"encrypted":true,"mime":"audio/flac","ext":"flac","requires":2,"locked":false}),
        json!({"id":"dolby","label":"杜比全景声","rank":88,"hi_res":false,"encrypted":true,"mime":"audio/mp4","ext":"m4a","requires":2,"locked":false}),
        json!({"id":"640ogg","label":"HQ","rank":80,"hi_res":false,"encrypted":true,"mime":"audio/ogg","ext":"ogg","requires":2,"locked":false}),
        json!({"id":"320","label":"320K","rank":70,"hi_res":false,"encrypted":true,"mime":"audio/mpeg","ext":"mp3","requires":1,"locked":false}),
        json!({"id":"128","label":"128K","rank":50,"hi_res":false,"encrypted":false,"mime":"audio/mpeg","ext":"mp3","requires":0,"locked":false}),
    ];
    ok(json!({
        "membership": membership,
        "membership_label": if membership == 0 { "未登录" } else { "会员" },
        "tiers": all.clone(),
        "all_tiers": all,
        "max": if membership == 0 { "128" } else { "hires" },
    }))
}

async fn search(
    State(state): State<AppState>,
    Query(params): Query<SearchQuery>,
) -> Response {
    match state.soda.search(&params.keyword) {
        Ok(songs) => {
            let list: Vec<Value> = songs.iter().take(50).map(to_song).collect();
            let total = list.len() as i64;
            ok(json!({
                "song": list,
                "singer": [],
                "album": [],
                "songlist": [],
                "total_num": total,
                "nextpage": 0,
            }))
        }
        Err(err) => err_response(err),
    }
}

async fn song_detail(
    State(state): State<AppState>,
    AxumPath(mid): AxumPath<String>,
) -> Response {
    let id = song_id(&mid);
    match state.soda.parse(&id) {
        Ok(song) => ok(json!({
            "track_info": {"file": {
                "size_96ogg": 0, "size_192ogg": 0,
                "size_128mp3": if song.size > 0 { song.size } else { 0 },
                "size_320mp3": 0, "size_flac": 0, "size_new": [],
            }}
        })),
        Err(err) => err_response(err),
    }
}

async fn lyric(
    State(state): State<AppState>,
    AxumPath(mid): AxumPath<String>,
) -> Response {
    let id = song_id(&mid);
    match state.soda.parse(&id) {
        Ok(song) => match state.soda.get_lyrics(&song) {
            Ok(lrc) => ok(json!({
                "songid": id.parse::<i64>().unwrap_or_else(|_| id.parse::<u64>().unwrap_or(0) as i64),
                "lyric": lrc,
                "trans": "",
                "roma": "",
            })),
            Err(err) => err_response(err),
        },
        Err(err) => err_response(err),
    }
}

async fn resolve_stream(
    State(state): State<AppState>,
    Json(body): Json<ResolveBody>,
) -> Response {
    let id = song_id(&body.mid);
    let song = match state.soda.parse(&id) {
        Ok(song) => song,
        Err(err) => return err_response(err),
    };
    state
        .soda
        .set_quality_preference(quality_preference(&body.tier));
    let ext = if song.ext.trim().is_empty() { "m4a".to_string() } else { song.ext.trim().trim_start_matches('.').to_string() };
    let filename = format!("{}.{}", id, ext);
    let target = state.cache_dir.join(&filename);
    if !target.exists() {
        if let Err(err) = state.soda.download(&song, &target) {
            return err_response(err);
        }
    }
    let token = format!("soda-{}", id);
    let size = fs::metadata(&target).map(|meta| meta.len() as i64).unwrap_or(0);
    state.streams.write().await.insert(token.clone(), target);
    let requested = if body.tier.is_empty() { "auto".to_string() } else { body.tier.clone() };
    ok(json!({
        "token": token,
        "path": format!("/stream/file/{}", token),
        "tier": tier_id("highest"),
        "tier_label": "汽水音质",
        "degraded": false,
        "mime": if ext == "flac" { "audio/flac" } else { "audio/mp4" },
        "size": size,
        "filename": filename,
        "encrypted": false,
        "requested_tier": requested,
    }))
}

async fn stream_file(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
    request: axum::extract::Request,
) -> Response {
    let path = match state.streams.read().await.get(&token).cloned() {
        Some(path) => path,
        None => {
            // token 形如 soda-<id>；bridge 重启后内存映射会丢失，但缓存文件
            // 还在。按文件名回退，避免播放器重启后拿到失效的音频 URL。
            let id = token.strip_prefix("soda-").unwrap_or("");
            if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
                return fail(StatusCode::NOT_FOUND, -1, "unknown stream token");
            }
            let candidates = ["m4a", "mp3", "flac", "ogg"];
            let found = candidates
                .iter()
                .map(|ext| state.cache_dir.join(format!("{id}.{ext}")))
                .find(|path| path.is_file());
            match found {
                Some(path) => path,
                None => return fail(StatusCode::NOT_FOUND, -1, "unknown stream token"),
            }
        }
    };
    let range = request.headers().get(header::RANGE).and_then(|value| value.to_str().ok()).map(str::to_string);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let total = bytes.len();
            if let Some(range) = range {
                if let Some(spec) = range.strip_prefix("bytes=") {
                    let mut parts = spec.splitn(2, '-');
                    let start = parts.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
                    let end = parts.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or_else(|| total.saturating_sub(1)).min(total.saturating_sub(1));
                    if start <= end && start < total {
                        let slice = bytes[start..=end].to_vec();
                        return (
                            StatusCode::PARTIAL_CONTENT,
                            [
                                (header::CONTENT_TYPE, "audio/mp4".to_string()),
                                (header::CONTENT_RANGE, format!("bytes {}-{}/{}", start, end, total)),
                                (header::ACCEPT_RANGES, "bytes".to_string()),
                            ],
                            slice,
                        )
                            .into_response();
                    }
                }
            }
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "audio/mp4".to_string()),
                    (header::ACCEPT_RANGES, "bytes".to_string()),
                ],
                bytes,
            )
                .into_response()
        }
        Err(err) => err_response(err),
    }
}

async fn cache_music_status(State(state): State<AppState>) -> Response {
    let max = env::var("SODA_CACHE_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(2 * 1024 * 1024 * 1024);
    ok(cache_status(&state.cache_dir, max))
}

async fn cache_music_clear(
    State(state): State<AppState>,
    Json(_): Json<Value>,
) -> Response {
    let max = env::var("SODA_CACHE_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(2 * 1024 * 1024 * 1024);
    if let Ok(entries) = fs::read_dir(&state.cache_dir) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    state.streams.write().await.clear();
    ok(cache_status(&state.cache_dir, max))
}

async fn cache_music_limit(
    State(state): State<AppState>,
    Json(body): Json<CacheLimitBody>,
) -> Response {
    let _ = body.bytes;
    let max = if body.bytes <= 0 {
        2 * 1024 * 1024 * 1024
    } else {
        body.bytes
    };
    env::set_var("SODA_CACHE_MAX_BYTES", max.to_string());
    ok(cache_status(&state.cache_dir, max))
}

async fn cache_music_dir(
    Json(body): Json<CacheDirBody>,
) -> Response {
    let dir = if body.dir.trim().is_empty() {
        default_cache_dir()
    } else {
        PathBuf::from(body.dir.trim())
    };
    if let Err(err) = fs::create_dir_all(&dir) {
        return err_response(err);
    }
    let max = env::var("SODA_CACHE_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(2 * 1024 * 1024 * 1024);
    ok(cache_status(&dir, max))
}

// ===== 汽水「我喜欢」与「首页推荐」 =====
// libresoda 返回官方原始 JSON，字段随版本变动较大。这里用递归解析把
// track / playlist 从任意嵌套结构里捞出来，转换成 quaver 前端的 Song /
// SonglistSummary 形状，避免绑死某一版客户端的字段路径。

/// 递归找对象里第一个非空字符串字段（按候选顺序）。
fn first_str(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    String::new()
}

/// 从 Image 结构 {urls:[..], uri, template_prefix} 拼封面地址。
fn image_url(v: Option<&Value>) -> String {
    let Some(img) = v else { return String::new() };
    if let Some(first) = img.get("urls").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str) {
        let base = first.trim();
        let uri = first_str(img, &["uri"]);
        let tpl = first_str(img, &["template_prefix"]);
        if !uri.is_empty() && !tpl.is_empty() {
            return format!("https://p3-luna.douyinpic.com/img/{uri}~{tpl}-resize:960:960.png");
        }
        if !uri.is_empty() && !base.contains(&uri) {
            return format!("{base}{uri}");
        }
        return base.to_string();
    }
    String::new()
}

/// 判断对象是否像一条 track：要有 id、name，并且带 artists 或 duration
/// （歌单只有 id+name+url_cover，靠这个区分，避免把歌单标题当歌曲）。
fn looks_like_track(v: &Value) -> bool {
    !first_str(v, &["id", "track_id"]).is_empty()
        && !first_str(v, &["name", "title"]).is_empty()
        && (v.get("artists").is_some() || v.get("duration").is_some())
}

/// 把汽水 track 原始对象转成 quaver to_song 风格的 Song。
fn raw_track_to_song(t: &Value) -> Value {
    let id = first_str(t, &["id", "track_id"]);
    let name = first_str(t, &["name", "title"]);
    let artists: Vec<Value> = t
        .get("artists")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let n = first_str(a, &["name"]);
                    if n.is_empty() { None } else {
                        Some(json!({"id":0,"mid":first_str(a,&["id"]),"name":n,"pmid":""}))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let artist_name = if artists.is_empty() {
        first_str(t, &["artist"])
    } else {
        artists.iter().filter_map(|a| a.get("name").and_then(Value::as_str)).collect::<Vec<_>>().join("/")
    };
    let null_val = Value::Null;
    let album_obj = t.get("album").unwrap_or(&null_val);
    let album_name = first_str(album_obj, &["name", "title"]);
    let album_mid = first_str(album_obj, &["id"]);
    // 汽水 duration 是毫秒；quaver 的 interval 是秒。
    let duration_ms = t.get("duration").and_then(Value::as_i64).unwrap_or(0);
    let duration = if duration_ms > 10000 { duration_ms / 1000 } else { duration_ms };
    let mut cover = image_url(t.get("cover").or_else(|| t.get("url_cover")));
    if cover.is_empty() {
        cover = image_url(album_obj.get("cover").or_else(|| album_obj.get("url_cover")));
    }
    json!({
        "mid": format!("soda:{id}"),
        "id": id.parse::<i64>().unwrap_or_else(|_| id.parse::<u64>().unwrap_or(0) as i64),
        "name": name,
        "title": name,
        "subtitle": album_name,
        "singer": if artists.is_empty() { json!([{"id":0,"mid":"","name":artist_name,"pmid":""}]) } else { json!(artists) },
        "album": {"mid":album_mid,"name":album_name,"pmid":""},
        "interval": duration.max(0) as i32,
        "picurl": cover,
    })
}

/// 深度优先遍历 JSON，收集所有"像 track"的对象（去重 by id），转换成 Song 列表。
fn collect_tracks(v: &Value, out: &mut Vec<Value>, seen: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            // track_wrapper.track / entity.track 这类包装：只取最内层的 track 对象，
            // 避免把一个 track 的父节点也误判。looks_like_track 已经要求有 name，
            // 父包装节点一般没有，所以直接判断即可。
            if looks_like_track(v) {
                let id = first_str(v, &["id", "track_id"]);
                if !seen.contains(&id) {
                    seen.push(id);
                    out.push(raw_track_to_song(v));
                }
            }
            for value in map.values() {
                collect_tracks(value, out, seen);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_tracks(item, out, seen);
            }
        }
        _ => {}
    }
}

/// 递归收集歌单对象（有 id + title/public_title + count_tracks/cover）。
fn collect_playlists(v: &Value, out: &mut Vec<Value>, seen: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            let id = first_str(v, &["id"]);
            let title = first_str(v, &["public_title", "title"]);
            let has_cover = v.get("url_cover").is_some();
            if !id.is_empty() && !title.is_empty() && has_cover {
                if !seen.contains(&id) {
                    seen.push(id.clone());
                    let null_val = Value::Null;
                    let owner = v.get("owner").unwrap_or(&null_val);
                    out.push(json!({
                        "id": id.parse::<i64>().unwrap_or_else(|_| id.parse::<u64>().unwrap_or(0) as i64),
                        "title": title,
                        "picurl": image_url(v.get("url_cover")),
                        "desc": first_str(v, &["desc"]),
                        "songnum": first_str(v, &["count_tracks"]).parse::<i64>().unwrap_or(
                            v.get("count_tracks").and_then(Value::as_i64).unwrap_or(0)
                        ),
                        "listennum": 0,
                        "nickname": first_str(owner, &["nickname", "public_name"]),
                    }));
                }
            }
            for value in map.values() {
                collect_playlists(value, out, seen);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_playlists(item, out, seen);
            }
        }
        _ => {}
    }
}

/// 诊断端点：列出用户歌单（含「我喜欢的音乐」），便于校准收藏解析。
async fn debug_liked(State(state): State<AppState>) -> Response {
    match state.soda.get_user_playlists(1, 50) {
        Ok(playlists) => {
            let summary: Vec<Value> = playlists
                .iter()
                .map(|p| json!({"id": p.id, "name": p.name, "count": p.track_count, "source": p.source}))
                .collect();
            ok(json!({"count": summary.len(), "playlists": summary}))
        }
        Err(err) => err_response(err),
    }
}

/// 诊断端点：返回发现页原始 JSON。
async fn debug_discover(State(state): State<AppState>) -> Response {
    match state.soda.fetch_discover() {
        Ok(value) => ok(value),
        Err(err) => err_response(err),
    }
}

/// GET /user/liked → SonglistDetail（我喜欢）。
/// 官方把「我喜欢的音乐」当作一张 type==1 的系统歌单（名字含「喜欢」），
/// 而不是 collected/playable 混合列表——后者实测恒为空。对齐 sodam 的做法。
async fn user_liked(State(state): State<AppState>) -> Response {
    let playlists = match state.soda.get_user_playlists(1, 50) {
        Ok(p) => p,
        Err(err) => return err_response(err),
    };
    let liked = playlists.iter().find(|p| {
        let name = p.name.as_str();
        name.contains("喜欢") || name.contains("收藏")
    });
    let Some(liked) = liked else {
        // 没找到系统歌单时返回空列表，而不是报错（账号可能确实没有）。
        return ok(json!({
            "info": {"id":0,"title":"我喜欢","songnum":0},
            "creator": {},
            "songs": [],
            "hasmore": 0,
            "total": 0,
        }));
    };
    match state.soda.get_playlist_songs(&liked.id) {
        Ok(songs) => {
            let list: Vec<Value> = songs.iter().map(to_song).collect();
            let total = list.len() as i64;
            ok(json!({
                "info": {"id":0,"title":"我喜欢","songnum":total},
                "creator": {},
                "songs": list,
                "hasmore": 0,
                "total": total,
            }))
        }
        Err(err) => err_response(err),
    }
}

/// GET /recommend/newsong → {songs:[]}（首页推荐曲目，取发现页里的 track）。
async fn recommend_newsong(State(state): State<AppState>) -> Response {
    match state.soda.fetch_discover() {
        Ok(value) => {
            let mut songs = Vec::new();
            let mut seen = Vec::new();
            collect_tracks(&value, &mut songs, &mut seen);
            ok(json!({"songs": songs}))
        }
        Err(err) => err_response(err),
    }
}

/// GET /recommend/songlist → {songlists:[]}（首页推荐歌单）。
/// 用官方 `GET /luna/me/playlist/recommend`；失败时回退到发现页递归解析。
async fn recommend_songlist(State(state): State<AppState>) -> Response {
    match state.soda.get_recommend_playlists() {
        Ok(playlists) => {
            let lists: Vec<Value> = playlists
                .iter()
                .filter(|p| !p.id.is_empty())
                .map(|p| {
                    let id = p.id.parse::<i64>().unwrap_or_else(|_| p.id.parse::<u64>().unwrap_or(0) as i64);
                    json!({
                        "id": id,
                        "title": p.name,
                        "picurl": p.cover,
                        "desc": p.description,
                        "songnum": p.track_count,
                        "listennum": p.play_count,
                        "nickname": p.creator,
                    })
                })
                .collect();
            if !lists.is_empty() {
                return ok(json!({"songlists": lists}));
            }
            fallback_recommend_songlist(&state).await
        }
        Err(_) => fallback_recommend_songlist(&state).await,
    }
}

/// 发现页递归解析兜底。
async fn fallback_recommend_songlist(state: &AppState) -> Response {
    match state.soda.fetch_discover() {
        Ok(value) => {
            let mut lists = Vec::new();
            let mut seen = Vec::new();
            collect_playlists(&value, &mut lists, &mut seen);
            ok(json!({"songlists": lists}))
        }
        Err(err) => err_response(err),
    }
}

/// libresoda Playlist → quaver SonglistSummary。
fn playlist_to_summary(p: &libresoda::Playlist) -> Value {
    let raw_id = p.id.trim().trim_start_matches("soda:");
    let id = raw_id.parse::<i64>().unwrap_or_else(|_| raw_id.parse::<u64>().unwrap_or(0) as i64);
    json!({
        "id": id,
        "dirid": 0,
        "title": p.name,
        "picurl": p.cover,
        "desc": p.description,
        "songnum": p.track_count,
        "listennum": p.play_count,
        "nickname": p.creator,
    })
}

/// GET /user/created-songlists → 我的歌单列表。
async fn created_songlists(State(state): State<AppState>) -> Response {
    match state.soda.get_user_playlists(1, 50) {
        Ok(playlists) => {
            let list: Vec<Value> = playlists.iter().map(playlist_to_summary).collect();
            let total = list.len() as i64;
            ok(json!({"total": total, "playlists": list, "hasmore": false}))
        }
        Err(err) => err_response(err),
    }
}

/// GET /user/fav-songlists → 我收藏的歌单（混合收藏里的 playlist/album 项）。
async fn fav_songlists(State(state): State<AppState>) -> Response {
    // 收藏接口用游标翻页，当前只取第一页；hasmore 固定 false。
    match state.soda.collected_items("", 50, &["playlist", "album"]) {
        Ok(items) => {
            let list: Vec<Value> = items
                .iter()
                .filter(|item| !item.id().is_empty())
                .map(|item| {
                    json!({
                        "id": item.id().parse::<i64>().unwrap_or(0),
                        "title": item.title(),
                        "picurl": item.cover_url(),
                        "songnum": 0,
                    })
                })
                .collect();
            let total = list.len() as i64;
            ok(json!({"total": total, "playlists": list, "hasmore": false}))
        }
        Err(err) => err_response(err),
    }
}

/// GET /songlist/detail?id=&page=&num= → 歌单详情曲目。
async fn songlist_detail(State(state): State<AppState>, Query(q): Query<PageQuery>) -> Response {
    let raw_id = q.id.trim().trim_start_matches("soda:");
    if raw_id.is_empty() {
        return fail(StatusCode::BAD_REQUEST, -1, "缺少歌单 id");
    }
    match state.soda.get_playlist_songs(raw_id) {
        Ok(songs) => {
            let list: Vec<Value> = songs.iter().map(to_song).collect();
            let total = list.len() as i64;
            ok(json!({
                "info": {"id": raw_id.parse::<i64>().unwrap_or(0), "title": "歌单", "songnum": total},
                "creator": {},
                "songs": list,
                "hasmore": 0,
                "total": total,
            }))
        }
        Err(err) => err_response(err),
    }
}

/// GET /recommend/daily → 汽水个性化推荐队列（官方 feed/song-tab）。
async fn recommend_daily(State(state): State<AppState>) -> Response {
    let body = json!({
        "played_media": [],
        "is_first_request": true,
        "is_did_first_request": true,
        "feed_counts": {"mix_session_count": 1},
    });
    match state.soda.fetch_feed_song_tab(&body) {
        Ok(value) => {
            let mut songs = Vec::new();
            let mut seen = Vec::new();
            if let Some(items) = value.get("items").and_then(Value::as_array) {
                for item in items {
                    if item.get("type").and_then(Value::as_str) != Some("track") {
                        continue;
                    }
                    if let Some(track) = item.pointer("/entity/track_wrapper/track") {
                        collect_tracks(track, &mut songs, &mut seen);
                    }
                }
            }
            let total = songs.len() as i64;
            ok(json!({
                "info": {"id":0,"title":"每日推荐","songnum":total},
                "creator": {},
                "songs": songs,
                "hasmore": value.get("has_more").and_then(Value::as_bool).unwrap_or(false) as i64,
                "total": total,
            }))
        }
        Err(err) => err_response(err),
    }
}

async fn empty(Query(_): Query<HashMap<String, String>>) -> Response {
    ok(Value::Null)
}

async fn empty_post(Json(_): Json<Value>) -> Response {
    ok(Value::Null)
}

/// 读取汽水登录 Cookie：环境变量优先，其次可执行文件同目录的 cookie.txt。
/// 只保留登录必需的几项，避免把整串浏览器 Cookie（含第三方追踪字段）发给汽水。
fn load_cookie() -> String {
    let raw = env::var("SODA_COOKIE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            sibling_file("cookie.txt").and_then(|path| fs::read_to_string(path).ok())
        })
        .unwrap_or_default();
    filter_cookie(&raw)
}

/// 可执行文件同目录的辅助配置文件路径。
fn sibling_file(name: &str) -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
}

/// 签名器配置：环境变量优先，其次读同目录 signer.json。
/// 环境变量名与 libresoda 约定一致；文件只在本机保存，不进日志、不提交。
fn load_signer() -> Option<HttpSignature> {
    let (url, token) = match env::var("QISHUI_SIGNER_URL") {
        Ok(url) if !url.trim().is_empty() => (
            url.trim().to_string(),
            env::var("QISHUI_SIGNER_TOKEN").unwrap_or_default(),
        ),
        _ => {
            let path = sibling_file("signer.json")?;
            let raw = fs::read_to_string(path).ok()?;
            let value: Value = serde_json::from_str(&raw).ok()?;
            (
                value.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                value
                    .get("token")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
            )
        }
    };
    if url.is_empty() {
        return None;
    }
    Some(HttpSignature::new(url).with_token(token))
}

/// libresoda 扫码登录校验 `sessionid|sessionid_ss|sid_guard|sid_tt`，
/// 少落盘 sid_guard 会让重启后的账号接口判定登录失效。odin_tt 是服务端
/// 在设备身份稳定后补发的会话字段，一并保留。
const COOKIE_KEEP: [&str; 7] = [
    "sessionid",
    "sessionid_ss",
    "sid_guard",
    "sid_tt",
    "passport_csrf_token",
    "ttwid",
    "odin_tt",
];

/// 只保留登录必需字段，去掉空值与多余空格。
fn filter_cookie(raw: &str) -> String {
    raw.split(';')
        .filter_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            let name = name.trim();
            let value = value.trim();
            if value.is_empty() || !COOKIE_KEEP.contains(&name) {
                return None;
            }
            Some(format!("{name}={value}"))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// 扫码成功后把登录态写回同目录 cookie.txt，避免重启后丢失。
fn persist_cookie(raw: &str) {
    let Some(path) = sibling_file("cookie.txt") else {
        return;
    };
    let filtered = filter_cookie(raw);
    if filtered.is_empty() {
        return;
    }
    if fs::write(&path, filtered).is_err() {
        eprintln!("汽水登录: cookie.txt 写入失败，登录态仅保存在本次进程内");
    }
}

fn default_cache_dir() -> PathBuf {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("quaver-astra")
        .join("soda-cache")
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let port = env::var("SODA_BRIDGE_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(18081);
    let soda = Arc::new(Soda::new(load_cookie()));
    soda.set_app_credentials(AppCredentials {
        device_id: env::var("SODA_DEVICE_ID").unwrap_or_default(),
        iid: env::var("SODA_IID").unwrap_or_default(),
        fp: env::var("SODA_FP").unwrap_or_default(),
        ..Default::default()
    });
    if let Some(provider) = load_signer() {
        use libresoda::soda::signature::SignatureProvider;
        if !provider.exposes_credentials_over_plain_http() {
            eprintln!("汽水签名器: 已启用");
            soda.set_signature_provider(Arc::new(provider));
        } else {
            eprintln!("汽水签名器: 已忽略不安全的明文配置（仅允许 127.0.0.1）");
        }
    } else {
        eprintln!("汽水签名器: 未配置，搜索不可用（详见 docs/soda-bridge-contract.md）");
    }
    let cache_dir = default_cache_dir();
    fs::create_dir_all(&cache_dir)?;
    let state = AppState {
        soda,
        cache_dir,
        streams: Arc::new(RwLock::new(HashMap::new())),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/login/status", get(login_status))
        .route("/login/logout", post(login_logout))
        .route("/login/qrcode/{channel}", get(login_qr))
        .route("/login/qrcode/{channel}/status", get(login_qr_status))
        .route("/user/me", get(user_me))
        .route("/stream/tiers", get(stream_tiers))
        .route("/search", get(search))
        .route("/song/{mid}/detail", get(song_detail))
        .route("/song/{mid}/lyric", get(lyric))
        .route("/stream/resolve", post(resolve_stream))
        .route("/stream/file/{token}", get(stream_file))
        .route("/lyric/{mid}", get(lyric))
        .route("/cache/music/status", get(cache_music_status))
        .route("/cache/music/clear", post(cache_music_clear))
        .route("/cache/music/limit", post(cache_music_limit))
        .route("/cache/music/dir", post(cache_music_dir))
        .route("/user/liked", get(user_liked))
        .route("/recommend/newsong", get(recommend_newsong))
        .route("/recommend/songlist", get(recommend_songlist))
        .route("/debug/liked", get(debug_liked))
        .route("/debug/discover", get(debug_discover))
        .route("/user/created-songlists", get(created_songlists))
        .route("/user/fav-songlists", get(fav_songlists))
        .route("/songlist/detail", get(songlist_detail))
        .route("/recommend/daily", get(recommend_daily))
        .route("/login/qq-quick", get(empty))
        .route("/user/vip", get(empty))
        .fallback(|| async { fail(StatusCode::NOT_FOUND, -1, "not implemented by soda bridge") })
        .with_state(state);

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    eprintln!("quaver-soda-bridge listening on http://{}", addr);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await
}
