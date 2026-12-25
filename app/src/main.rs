//! Untitled Media on your own computer: one program, the same page, nothing to set up.
//! It listens to this computer only, so there is no code of access.
mod jobs;
mod source;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response, sse},
    routing::{get, post},
};
use include_dir::{Dir, include_dir};
use jobs::{Jobs, active};
use serde_json::{Value, json};
use std::{collections::HashMap, convert::Infallible, path::PathBuf, time::Duration};
use tokio_stream::{Stream, StreamExt, wrappers::BroadcastStream};
use tower::ServiceExt;

static PAGE: Dir = include_dir!("$CARGO_MANIFEST_DIR/../frontend/dist");

pub struct Failure {
    status: u16,
    code: &'static str,
    pub message: String,
}
pub fn fail(status: u16, code: &'static str, message: impl Into<String>) -> Failure {
    Failure { status, code, message: message.into() }
}
impl Failure {
    pub fn inner() -> Failure {
        fail(500, "INTERNAL", "Что-то пошло не так.")
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(json!({ "code": self.code, "message": self.message }))).into_response()
    }
}
type Answer = Result<Json<Value>, Failure>;
fn missing() -> Failure {
    fail(404, "JOB_NOT_FOUND", "Задача не найдена в истории.")
}

async fn health(State(jobs): State<Jobs>) -> Json<Value> {
    let all = jobs.list();
    let used: u64 = all.iter().filter(|j| j["file_available"] == true).filter_map(|j| j["file_size_bytes"].as_u64()).sum();
    let ytdlp = tokio::process::Command::new("yt-dlp").arg("--version").output().await.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let ffmpeg = tokio::process::Command::new("ffmpeg").arg("-version").output().await.is_ok();
    Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION"), "auth_required": false, "authenticated": true, "unified_frontend_ready": true,
        "ffmpeg_available": ffmpeg, "ytdlp_version": ytdlp.unwrap_or_else(|| "не найден".into()),
        "limits": { "max_file_size_mb": 4096, "max_duration_minutes": 600, "max_concurrent_jobs": 3, "job_ttl_minutes": 1440, "transcoding_disabled": false, "max_total_storage_mb": null },
        "storage": { "used_bytes": used, "active_jobs": all.iter().filter(|j| active(j)).count(), "total_tracked_jobs": all.len(),
            "downloadable_files": all.iter().filter(|j| j["file_available"] == true).count() },
        "database": { "schema_version": 1, "persisted_jobs": all.len(), "active_sse_clients": jobs.events.receiver_count() } }))
}

async fn providers() -> Json<Value> {
    Json(source::SOURCES.iter().map(|s| json!({ "id": s.0, "name": s.1, "domains": s.2, "supported_types": ["video", "audio", "image"], "status": "active",
        "notes": "Только открытые ссылки, без входа в аккаунт." })).collect())
}

async fn inspect(Json(want): Json<Value>) -> Answer {
    Ok(Json(source::inspect(want["url"].as_str().unwrap_or("")).await?))
}

async fn begin(jobs: &Jobs, want: &Value, attempt: u64) -> Answer {
    let info = source::inspect(want["url"].as_str().unwrap_or("")).await?;
    let unsupported = || fail(422, "FORMAT_NOT_SUPPORTED", "Такой формат для этой ссылки недоступен.");
    let option = info["export_options"].as_array().and_then(|all| all.iter().find(|o| o["format"] == want["export_format"])).ok_or_else(unsupported)?;
    let list = option["resolutions"].as_array().cloned().unwrap_or_default();
    let chosen = match want["resolution_id"].as_str() {
        Some(id) if !list.is_empty() => Some(list.iter().find(|r| r["id"] == id).ok_or_else(|| fail(422, "RESOLUTION_NOT_AVAILABLE", "Такого качества у этого видео нет."))?),
        _ => list.first(),
    };
    Ok(Json(jobs.start(&info, want, chosen, attempt)))
}
async fn create(State(jobs): State<Jobs>, Json(want): Json<Value>) -> Answer {
    begin(&jobs, &want, 1).await
}
async fn retry(State(jobs): State<Jobs>, Path(id): Path<String>) -> Answer {
    let old = jobs.get(&id).ok_or_else(missing)?;
    if active(&old) {
        return Err(fail(409, "JOB_STILL_RUNNING", "Эта задача уже выполняется."));
    }
    begin(&jobs, &old, old["attempt_number"].as_u64().unwrap_or(1) + 1).await
}
async fn list(State(jobs): State<Jobs>) -> Json<Value> {
    jobs.expire();
    Json(jobs.list().into())
}
async fn one(State(jobs): State<Jobs>, Path(id): Path<String>) -> Answer {
    jobs.get(&id).map(Json).ok_or_else(missing)
}
async fn cancel(State(jobs): State<Jobs>, Path(id): Path<String>) -> Answer {
    jobs.cancel(&id).map(Json).ok_or_else(missing)
}
async fn delete(State(jobs): State<Jobs>, Path(id): Path<String>) -> Answer {
    if jobs.delete(&id) { Ok(Json(json!({ "deleted": true, "job_id": id }))) } else { Err(missing()) }
}
async fn cleanup(State(jobs): State<Jobs>) -> Json<Value> {
    let (count, bytes) = jobs.drop_files(true);
    Json(json!({ "removed_jobs": count, "freed_bytes": bytes, "history_preserved": jobs.list().len(), "message": format!("Убрано файлов: {count}.") }))
}

async fn events(State(jobs): State<Jobs>) -> sse::Sse<impl Stream<Item = Result<sse::Event, Infallible>>> {
    let later = BroadcastStream::new(jobs.events.subscribe());
    let now = tokio_stream::once(jobs.snapshot());
    // A page that fell behind is cut off; it comes back by itself and gets a fresh picture.
    let stream = now.chain(later.map_while(Result::ok)).map(|e| Ok(sse::Event::default().id(e.id.to_string()).event(e.kind).data(e.data.to_string())));
    sse::Sse::new(stream).keep_alive(sse::KeepAlive::new().interval(Duration::from_secs(15)))
}

async fn download(State(jobs): State<Jobs>, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>, request: Request) -> Result<Response, Failure> {
    let job = jobs.get(&id).ok_or_else(missing)?;
    let path = jobs.file(&id).ok_or_else(|| fail(410, "FILE_EXPIRED", "Файл уже убран. Запустите сохранение ещё раз из истории."))?;
    let name = job["filename"].as_str().unwrap_or("media.bin");
    let ext = job["output_ext"].as_str().unwrap_or("bin");
    let encoded: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b".-_".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let how = if query.get("disposition").is_some_and(|d| d == "inline") { "inline" } else { "attachment" };
    let mut response = tower_http::services::ServeFile::new(path).oneshot(request).await.map_err(|_| Failure::inner())?.into_response();
    let value = format!("{how}; filename=\"untitled-media.{ext}\"; filename*=UTF-8''{encoded}");
    response.headers_mut().insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&value).map_err(|_| Failure::inner())?);
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store, private"));
    Ok(response)
}

async fn page(request: Request) -> Response {
    let asked = request.uri().path().trim_start_matches('/');
    if asked.starts_with("api/") {
        return fail(404, "API_ROUTE_NOT_FOUND", "Такого маршрута нет.").into_response();
    }
    let (name, file) = match PAGE.get_file(asked) {
        Some(file) => (asked, file),
        None => match PAGE.get_file("index.html") {
            Some(file) => ("index.html", file),
            None => return Failure::inner().into_response(),
        },
    };
    let kind = match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8", "js" => "text/javascript", "css" => "text/css", "svg" => "image/svg+xml",
        "png" => "image/png", "woff2" => "font/woff2", "webmanifest" => "application/manifest+json", _ => "application/octet-stream",
    };
    let keep = if name.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, keep)], file.contents()).into_response()
}

/// Another site open in the browser must not be able to order this program about, under its own name or a borrowed one.
fn ours(host: &str, origin: Option<&str>, safe: bool, port: u16) -> bool {
    let names = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    names.iter().any(|n| n == host) && (safe || origin.is_none_or(|o| names.iter().any(|n| o == format!("http://{n}"))))
}
async fn guard(State(port): State<u16>, request: Request, next: Next) -> Response {
    // Looked at before the request travels on: its body cannot be shared across a wait.
    let allowed = {
        let text = |name: header::HeaderName| request.headers().get(name).and_then(|v| v.to_str().ok());
        ours(text(header::HOST).unwrap_or(""), text(header::ORIGIN), matches!(*request.method(), Method::GET | Method::HEAD), port)
    };
    if !allowed {
        return fail(403, "FOREIGN", "Запрос не от этой программы.").into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

/// A window of its own, with its own profile, so that closing it can be waited for.
fn window(address: &str, root: &std::path::Path) -> std::io::Result<tokio::process::Child> {
    tokio::process::Command::new("google-chrome-stable")
        .arg(format!("--app={address}"))
        .arg(format!("--user-data-dir={}", root.join("window").display()))
        .args(["--class=untitled-media", "--password-store=basic", "--disable-background-mode", "--no-first-run", "--no-default-browser-check", "--window-size=1200,820"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
}

/// After the window is closed the program stays while something is being saved
/// or a page still listens, and then ends: nothing is left running unseen.
async fn linger(jobs: &Jobs) {
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if jobs.events.receiver_count() == 0 && !jobs.list().iter().any(active) {
            return;
        }
    }
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("UNTITLED_MEDIA_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(7788);
    let quiet = std::env::args().any(|a| a == "--quiet");
    let address = format!("http://127.0.0.1:{port}");
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let root = std::env::var_os("UNTITLED_MEDIA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share/untitled-media"));
    let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await else {
        // It is running already: show it.
        if !quiet {
            let _ = window(&address, &root);
        }
        return;
    };
    let jobs = Jobs::open(root.clone());
    let api = Router::new()
        .route("/api/auth/status", get(|| async { Json(json!({ "auth_required": false, "authenticated": true })) }))
        .route("/api/health", get(health))
        .route("/api/providers", get(providers))
        .route("/api/inspect", post(inspect))
        .route("/api/jobs", get(list).post(create))
        .route("/api/jobs/events", get(events))
        .route("/api/jobs/cleanup", post(cleanup))
        .route("/api/jobs/{id}", get(one).delete(delete))
        .route("/api/jobs/{id}/cancel", post(cancel))
        .route("/api/jobs/{id}/retry", post(retry))
        .route("/api/jobs/{id}/download", get(download))
        .fallback(page)
        .with_state(jobs.clone())
        .layer(middleware::from_fn_with_state(port, guard));
    println!("Untitled Media: {address}");
    if !quiet {
        match window(&address, &root) {
            Ok(mut child) => {
                let jobs = jobs.clone();
                tokio::spawn(async move {
                    let _ = child.wait().await;
                    linger(&jobs).await;
                    std::process::exit(0);
                });
            }
            // Without Chrome the page opens in the usual browser and the program stays.
            Err(_) => {
                let _ = std::process::Command::new("xdg-open").arg(&address).spawn();
            }
        }
    }
    let stop = async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {} }
        jobs.stop_all();
        // Open pages hold their stream for ever; do not wait for them.
        std::process::exit(0);
    };
    if let Err(error) = axum::serve(listener, api).with_graceful_shutdown(stop).await {
        eprintln!("{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::ours;
    #[test]
    fn strangers_are_not_obeyed() {
        assert!(ours("127.0.0.1:7788", None, false, 7788));
        assert!(ours("localhost:7788", Some("http://localhost:7788"), false, 7788));
        assert!(!ours("127.0.0.1:7788", Some("https://evil.example"), false, 7788));
        assert!(!ours("evil.example:7788", None, true, 7788));
    }
}
