//! What is behind a link: asks yt-dlp and turns its answer into the choices the page shows.
use crate::{Failure, fail};
use serde_json::{Value, json};
use std::{collections::BTreeMap, net::ToSocketAddrs, process::Stdio, time::Duration};
use tokio::process::Command;

/// An address of this computer or of the home network.
pub fn inside(ip: std::net::IpAddr) -> bool {
    match ip.to_canonical() {
        std::net::IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local() || a.is_unspecified() || a.is_broadcast() || a.is_multicast() || a.octets()[0] == 0 || (a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64),
        std::net::IpAddr::V6(a) => a.is_loopback() || a.is_unspecified() || a.is_multicast() || a.segments()[0] & 0xfe00 == 0xfc00 || a.segments()[0] & 0xffc0 == 0xfe80,
    }
}

/// Only public addresses of the web: a link must not reach into this computer or the home network.
pub fn public(link: &str) -> Result<url::Url, Failure> {
    let no = || fail(400, "UNSAFE_URL", "Эту ссылку открыть нельзя: нужна обычная публичная ссылка http или https.");
    let url = url::Url::parse(link.trim()).map_err(|_| no())?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return Err(no());
    }
    let host = url.host_str().ok_or_else(no)?.trim_matches(['[', ']']);
    let found: Vec<_> = (host, url.port_or_known_default().unwrap_or(443)).to_socket_addrs().map_err(|_| fail(400, "DNS_ERROR", "Не нашёл такой адрес. Проверьте ссылку и интернет."))?.collect();
    if found.is_empty() || found.iter().any(|a| inside(a.ip())) {
        return Err(no());
    }
    Ok(url)
}

pub const SOURCES: [(&str, &str, &[&str]); 6] = [
    ("youtube", "YouTube", &["youtube.com", "youtu.be"]),
    ("tiktok", "TikTok", &["tiktok.com"]),
    ("instagram", "Instagram", &["instagram.com"]),
    ("pinterest", "Pinterest", &["pinterest.com", "pin.it"]),
    ("x", "X (Twitter)", &["twitter.com", "x.com"]),
    ("compatible", "Веб-источник", &["vimeo.com", "soundcloud.com", "archive.org", "wikimedia.org", "dailymotion.com"]),
];

pub fn source_of(url: &url::Url) -> (&'static str, &'static str) {
    let host = url.host_str().unwrap_or("");
    SOURCES.iter().find(|s| s.2.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))).map_or(("compatible", "Веб-источник"), |s| (s.0, s.1))
}

fn explain(log: &str, name: &str) -> Failure {
    let low = log.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
    let (code, text) = if has(&["drm"]) {
        ("DRM_PROTECTED", "защищает это видео (DRM), такое не сохраняется.")
    } else if has(&["429", "rate-limit", "rate limit"]) {
        ("RATE_LIMITED", "просит подождать: слишком много запросов. Попробуйте позже.")
    } else if has(&["login required", "private", "sign in", "cookies"]) {
        ("LOGIN_REQUIRED", "отдаёт это только после входа в аккаунт. Сохраняются только открытые ссылки.")
    } else if has(&["captcha", "bot"]) {
        ("BLOCKED", "принял программу за робота и не пустил. Обновите yt-dlp и попробуйте позже.")
    } else if has(&["404", "unavailable", "removed", "not available"]) {
        ("UNAVAILABLE", "не показывает это: удалено, скрыто или недоступно в вашей стране.")
    } else {
        ("EXTRACTION_FAILED", "не отдал файл по этой ссылке. Проверьте, что она открывается без входа.")
    };
    fail(422, code, format!("{name} {text}"))
}

fn label(height: u64, width: Option<u64>, fps: Option<u64>) -> String {
    let tier = match height { 2160 => " 4K UHD", 1440 => " QHD", 1080 => " Full HD", 720 => " HD", _ => "" };
    let size = width.map_or(String::new(), |w| format!(" ({w}×{height})"));
    let rate = fps.filter(|f| *f > 30).map_or(String::new(), |f| format!(" · {f} fps"));
    format!("{height}p{tier}{size}{rate}")
}

/// Only the heights the source really has, the best stream of each: H.264 in MP4 first.
pub fn resolutions(info: &Value) -> Vec<Value> {
    let text = |f: &Value, k: &str| f[k].as_str().unwrap_or("none").to_string();
    let mut best: BTreeMap<u64, (u32, &Value)> = BTreeMap::new();
    let formats = info["formats"].as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(info));
    for f in formats {
        let (codec, Some(height)) = (text(f, "vcodec"), f["height"].as_u64()) else { continue };
        if codec == "none" && info["formats"].is_array() || height == 0 {
            continue;
        }
        let score = if codec.starts_with("avc1") || codec.starts_with("h264") { 100 } else { 40 }
            + if text(f, "ext") == "mp4" { 30 } else { 10 }
            + if text(f, "acodec") != "none" { 15 } else { 0 };
        if best.get(&height).is_none_or(|b| b.0 < score) {
            best.insert(height, (score, f));
        }
    }
    let mut out: Vec<Value> = best.iter().rev().map(|(&height, &(_, f))| {
        let codec = text(f, "vcodec");
        let h264 = codec.starts_with("avc1") || codec.starts_with("h264") || codec == "none";
        let sound = text(f, "acodec") != "none";
        let note = match (h264, sound) {
            (true, true) => "Готовый поток MP4 — без перекодирования".to_string(),
            (true, false) => "Видео и звук будут собраны в MP4".to_string(),
            _ => format!("Будет перекодировано из {} в H.264", codec.split('.').next().unwrap_or("").to_uppercase()),
        };
        let (width, fps) = (f["width"].as_u64(), f["fps"].as_f64().map(|x| x.round() as u64).filter(|x| *x > 0));
        json!({ "id": format!("{height}p"), "label": label(height, width, fps), "width": width, "height": height, "fps": fps,
            "vcodec": codec, "acodec": text(f, "acodec"), "source_ext": text(f, "ext"),
            "format_selector": format!("bestvideo[height={height}][vcodec^=avc1]+bestaudio[ext=m4a]/bestvideo[height={height}]+bestaudio/best[height={height}]"),
            "filesize_bytes": f["filesize"].as_u64().or(f["filesize_approx"].as_u64()),
            "requires_transcoding": !h264, "requires_muxing": !sound || !h264, "processing_note": note })
    }).collect();
    if out.is_empty() && info["vcodec"].as_str() != Some("none") && info["ext"].as_str().is_some_and(|e| ["mp4", "webm", "mov", "mkv"].contains(&e)) {
        out.push(json!({ "id": "source", "label": "Исходное разрешение источника", "format_selector": "bestvideo+bestaudio/best",
            "requires_transcoding": false, "requires_muxing": true, "processing_note": "Сохранение исходного потока в MP4" }));
    }
    out
}

fn image_answer(link: &str, title: &str, source: (&str, &str), ext: &str) -> Value {
    json!({ "url": link, "title": title, "source_id": source.0, "source_name": source.1, "media_type": "image", "thumbnail_url": link,
        "original_ext": ext, "warnings": [], "export_options": [{ "format": "image_original", "category": "image",
        "label": format!("Оригинальное изображение ({})", ext.to_uppercase()), "badge": "Оригинал", "description": "Картинка как есть, без пережатия.",
        "output_ext": ext, "requires_transcoding": false, "transcoding_note": "Без перекодирования", "resolutions": [] }] })
}

/// A plain picture or a Pinterest pin, which yt-dlp does not take.
fn picture(link: &url::Url) -> Option<Value> {
    let agent = ureq::builder().redirects(0).timeout(Duration::from_secs(20)).user_agent("Mozilla/5.0").build();
    let mut at = link.clone();
    for _ in 0..6 {
        let answer = agent.get(at.as_str()).call().ok()?;
        if (300..400).contains(&answer.status()) {
            at = public(at.join(answer.header("location")?).ok()?.as_str()).ok()?;
            continue;
        }
        let kind = answer.content_type().to_string();
        let name = at.path_segments().and_then(|mut s| s.next_back()).filter(|s| !s.is_empty()).unwrap_or("Изображение").to_string();
        if let Some(ext) = kind.strip_prefix("image/") {
            let ext = match ext { "jpeg" => "jpg", "png" | "webp" | "gif" => ext, _ => return None };
            return Some(image_answer(at.as_str(), &name, source_of(&at), ext));
        }
        if source_of(&at).0 != "pinterest" || kind != "text/html" {
            return None;
        }
        let mut page = String::new();
        std::io::Read::read_to_string(&mut std::io::Read::take(answer.into_reader(), 1_500_000), &mut page).ok();
        let from = page.find("property=\"og:image\"")?;
        let tag = &page[page[..from].rfind('<')?..from + page[from..].find('>')?];
        let found = tag.split("content=\"").nth(1)?.split('"').next()?.replace("&amp;", "&");
        let found = public(&found).ok()?;
        return picture_direct(&found);
    }
    None
}
fn picture_direct(link: &url::Url) -> Option<Value> {
    let ext = link.path().rsplit('.').next().filter(|e| ["jpg", "png", "webp", "gif"].contains(e)).unwrap_or("jpg");
    Some(image_answer(link.as_str(), "Изображение Pinterest", ("pinterest", "Pinterest"), ext))
}

/// yt-dlp says nothing about the codecs of a plain file, so a picture would pass for sound.
fn has_sound(info: &Value) -> bool {
    if info["ext"].as_str().is_some_and(|e| ["jpg", "jpeg", "png", "webp", "gif"].contains(&e.to_ascii_lowercase().as_str())) {
        return false;
    }
    !info.is_null() && info["acodec"].as_str() != Some("none")
        || info["formats"].as_array().is_some_and(|all| all.iter().any(|f| f["acodec"].as_str().is_some_and(|a| a != "none")))
}

pub async fn inspect(link: &str) -> Result<Value, Failure> {
    let link = link.to_string();
    let url = tokio::task::spawn_blocking(move || public(&link)).await.map_err(|_| Failure::inner())??;
    let source = source_of(&url);
    let run = Command::new("yt-dlp")
        .args(["--ignore-config", "--no-exec", "--no-playlist", "-J", "--socket-timeout", "20", "--", url.as_str()])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(90), run)
        .await
        .map_err(|_| fail(504, "TIMEOUT", format!("{} слишком долго не отвечает.", source.1)))?
        .map_err(|_| fail(500, "NO_YTDLP", "На компьютере не найдена программа yt-dlp."))?;
    let info: Value = if out.status.success() { serde_json::from_slice(&out.stdout).map_err(|_| Failure::inner())? } else { Value::Null };
    let videos = resolutions(&info);
    let sound = has_sound(&info);
    if videos.is_empty() && !sound {
        let page = url.clone();
        if let Ok(Some(found)) = tokio::task::spawn_blocking(move || picture(&page)).await {
            return Ok(found);
        }
        return Err(explain(&String::from_utf8_lossy(&out.stderr), source.1));
    }
    if info["is_live"].as_bool() == Some(true) {
        return Err(fail(422, "LIVE_STREAM", "Прямые эфиры не сохраняются: у них нет конца."));
    }
    let mut options = Vec::new();
    if let Some(first) = videos.first() {
        options.push(json!({ "format": "mp4", "category": "video", "label": "Видео MP4", "badge": "Видео", "description": "Видео со звуком.",
            "output_ext": "mp4", "requires_transcoding": first["requires_transcoding"], "transcoding_note": first["processing_note"], "resolutions": videos }));
    }
    if sound {
        options.push(json!({ "format": "mp3", "category": "audio_export", "label": "Аудиоэкспорт MP3", "badge": "Только звук",
            "description": "Только звуковая дорожка.", "output_ext": "mp3", "requires_transcoding": true,
            "transcoding_note": "Звук будет преобразован в MP3", "resolutions": [] }));
    }
    Ok(json!({ "url": url.as_str(), "title": info["title"].as_str().unwrap_or("Без названия"), "source_id": source.0, "source_name": source.1,
        "media_type": if videos.is_empty() { "audio" } else { "video" }, "thumbnail_url": info["thumbnail"], "duration_seconds": info["duration"],
        "uploader": info["uploader"], "original_ext": info["ext"], "filesize_approx": info["filesize_approx"].as_u64(),
        "width": info["width"], "height": info["height"], "export_options": options, "warnings": [] }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_picture_is_not_sound() {
        assert!(!has_sound(&json!({ "ext": "jpg", "direct": true })));
        assert!(!has_sound(&Value::Null));
        assert!(has_sound(&json!({ "ext": "mp3" })));
        assert!(has_sound(&json!({ "ext": "mp4", "formats": [{ "acodec": "mp4a" }] })));
    }
    #[test]
    fn links_into_the_home_are_refused() {
        for bad in ["file:///etc/passwd", "http://127.0.0.1:8000/", "http://[::1]/", "http://192.168.0.1/", "http://[::ffff:10.0.0.1]/", "ftp://a.b/", "http://u:p@example.com/"] {
            assert!(public(bad).is_err(), "{bad}");
        }
        assert!(public("https://1.1.1.1/a").is_ok());
    }
    #[test]
    fn only_real_heights_best_first() {
        let info = json!({ "formats": [
            { "height": 720, "vcodec": "vp9", "ext": "webm", "acodec": "none" },
            { "height": 720, "vcodec": "avc1.4d", "ext": "mp4", "acodec": "none" },
            { "height": 1080, "vcodec": "vp9", "ext": "webm", "acodec": "none" },
            { "vcodec": "none", "acodec": "opus" } ] });
        let got = resolutions(&info);
        assert_eq!(got.iter().map(|r| r["id"].as_str().unwrap()).collect::<Vec<_>>(), ["1080p", "720p"]);
        assert_eq!((&got[0]["requires_transcoding"], &got[1]["requires_transcoding"]), (&json!(true), &json!(false)));
    }
    #[test]
    fn sources_are_named_by_the_host_and_not_by_a_look_alike() {
        let of = |s: &str| source_of(&url::Url::parse(s).unwrap()).0;
        assert_eq!(of("https://vm.tiktok.com/x"), "tiktok");
        assert_eq!(of("https://nottiktok.com/x"), "compatible");
    }
}
