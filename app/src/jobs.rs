//! Saving: one folder for one job, progress told to the page as it goes, a history that survives a restart.
use crate::source;
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::PathBuf, process::Stdio, sync::{Arc, Mutex}, time::{SystemTime, UNIX_EPOCH}};
use tokio::{io::{AsyncBufReadExt, BufReader}, process::Command, sync::{Semaphore, broadcast}};

const KEEP_HOURS: i64 = 24;
const LIMIT: &str = "4G";

#[derive(Clone)]
pub struct Event {
    pub id: u64,
    pub kind: &'static str,
    pub data: Value,
}

struct State {
    jobs: HashMap<String, Value>,
    running: HashMap<String, i32>,
    seq: u64,
}

#[derive(Clone)]
pub struct Jobs {
    pub root: PathBuf,
    state: Arc<Mutex<State>>,
    pub events: broadcast::Sender<Event>,
    slots: Arc<Semaphore>,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
pub fn active(job: &Value) -> bool {
    matches!(job["status"].as_str(), Some("queued" | "downloading" | "converting"))
}

impl Jobs {
    pub fn open(root: PathBuf) -> Jobs {
        let _ = fs::create_dir_all(root.join("files"));
        let _ = fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let old: Vec<Value> = fs::read(root.join("history.json")).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        let jobs = old.into_iter().filter_map(|mut j| {
            if active(&j) {
                (j["status"], j["stage_label"]) = (json!("failed"), json!("Прервано перезапуском"));
            }
            Some((j["job_id"].as_str()?.to_string(), j))
        }).collect();
        // The numbers only grow, also over a restart: the page drops what it has already seen.
        let seq = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_millis() as u64);
        let jobs = Jobs { root, state: Arc::new(Mutex::new(State { jobs, running: HashMap::new(), seq })), events: broadcast::channel(256).0, slots: Arc::new(Semaphore::new(3)) };
        jobs.expire();
        jobs
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn folder(&self, id: &str) -> PathBuf {
        self.root.join("files").join(id)
    }
    fn save(&self, state: &State) {
        let all: Vec<&Value> = state.jobs.values().collect();
        if let Ok(data) = serde_json::to_vec(&all) {
            let new = self.root.join("history.new");
            let _ = fs::write(&new, data).and_then(|()| fs::rename(new, self.root.join("history.json")));
        }
    }
    fn tell(&self, state: &mut State, kind: &'static str, data: Value) {
        state.seq += 1;
        let _ = self.events.send(Event { id: state.seq, kind, data });
    }
    pub fn list(&self) -> Vec<Value> {
        let mut all: Vec<Value> = self.lock().jobs.values().cloned().collect();
        all.sort_by(|a, b| b["created_at"].as_str().cmp(&a["created_at"].as_str()));
        all
    }
    pub fn snapshot(&self) -> Event {
        let id = self.lock().seq;
        Event { id, kind: "snapshot", data: json!({ "jobs": self.list(), "event_seq": id }) }
    }
    pub fn get(&self, id: &str) -> Option<Value> {
        self.lock().jobs.get(id).cloned()
    }
    /// Changes a job, unless it is already stopped, and tells the page.
    fn change(&self, id: &str, fields: Value) {
        let mut state = self.lock();
        let Some(job) = state.jobs.get_mut(id).filter(|j| active(j)) else { return };
        if let Value::Object(fields) = fields {
            for (k, v) in fields {
                job[k] = v;
            }
        }
        let (copy, done) = (job.clone(), !active(job));
        self.tell(&mut state, "job_update", copy);
        if done {
            self.save(&state);
        }
    }
    pub fn start(&self, info: &Value, want: &Value, resolution: Option<&Value>, attempt: u64) -> Value {
        let mut state = self.lock();
        let id = format!("{:x}", { state.seq += 1; state.seq });
        let format = want["export_format"].as_str().unwrap_or("mp4").to_string();
        let ext = match format.as_str() { "image_original" => info["original_ext"].as_str().unwrap_or("jpg"), other => other };
        let job = json!({ "job_id": id, "url": info["url"], "title": info["title"], "source_id": info["source_id"], "source_name": info["source_name"],
            "media_type": info["media_type"], "export_format": format,
            "export_category": match format.as_str() { "mp4" => "video", "mp3" => "audio_export", _ => "image" },
            "resolution_id": resolution.map(|r| &r["id"]), "resolution_label": resolution.map(|r| &r["label"]),
            "audio_bitrate_kbps": want["audio_bitrate_kbps"].as_u64().unwrap_or(192).clamp(128, 320),
            "requires_transcoding": resolution.is_some_and(|r| r["requires_transcoding"] == true),
            "transcoding_note": resolution.map(|r| &r["processing_note"]), "status": "queued", "progress_percent": 0.0, "progress_known": false,
            "stage_label": "В очереди", "output_ext": ext, "file_available": false, "file_expired": false, "thumbnail_url": info["thumbnail_url"],
            "attempt_number": attempt, "created_at": now() });
        state.jobs.insert(id.clone(), job.clone());
        self.tell(&mut state, "job_update", job.clone());
        self.save(&state);
        drop(state);
        let (jobs, selector) = (self.clone(), resolution.and_then(|r| r["format_selector"].as_str()).map(str::to_string));
        let task = job.clone();
        tokio::spawn(async move {
            let _slot = jobs.slots.clone().acquire_owned().await;
            if !jobs.get(&id).is_some_and(|j| active(&j)) {
                return;
            }
            let done = jobs.work(&id, &task, selector).await;
            jobs.lock().running.remove(&id);
            match done {
                Ok((name, size)) => jobs.change(&id, json!({ "status": "completed", "stage_label": "Готово", "progress_percent": 100.0, "progress_known": true,
                    "filename": name, "file_size_bytes": size, "file_available": true, "speed_bytes_per_sec": null, "eta_seconds": null,
                    "completed_at": now(), "expires_at": (chrono::Utc::now() + chrono::Duration::hours(KEEP_HOURS)).to_rfc3339() })),
                Err(why) => {
                    let _ = fs::remove_dir_all(jobs.folder(&id));
                    jobs.change(&id, json!({ "status": "failed", "stage_label": "Ошибка обработки", "error_code": "PROCESSING_FAILED",
                        "error_message": why, "speed_bytes_per_sec": null, "eta_seconds": null }));
                }
            }
        });
        job
    }
    /// Runs one program in its own group, so that stopping it stops its helpers too.
    async fn run(&self, id: &str, mut command: Command) -> Result<(), String> {
        let mut child = command.process_group(0).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true)
            .spawn().map_err(|e| format!("Не запустилась нужная программа: {e}"))?;
        {
            let mut state = self.lock();
            let group = child.id().unwrap_or(0) as i32;
            if !state.jobs.get(id).is_some_and(active) {
                stop(group);
            }
            state.running.insert(id.to_string(), group);
        }
        let errors = child.stderr.take().map(|e| tokio::spawn(async move {
            let mut lines = BufReader::new(e).lines();
            let mut last = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.contains("ERROR") || line.contains("rror") {
                    last = line;
                }
            }
            last
        }));
        if let Some(out) = child.stdout.take() {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                // Our own progress line: percent, speed, seconds left.
                if let Some(rest) = line.strip_prefix("@ ") {
                    let mut parts = rest.split_whitespace().map(|p| p.trim_end_matches('%').parse::<f64>().ok());
                    let percent = parts.next().flatten();
                    self.change(id, json!({ "progress_percent": percent.unwrap_or(0.0), "progress_known": percent.is_some(),
                        "speed_bytes_per_sec": parts.next().flatten(), "eta_seconds": parts.next().flatten().map(|s| s as u64) }));
                }
            }
        }
        let status = child.wait().await.map_err(|e| e.to_string())?;
        let last = match errors { Some(task) => task.await.unwrap_or_default(), None => String::new() };
        if status.success() { Ok(()) } else { Err(if last.is_empty() { "Не получилось скачать файл.".into() } else { last.chars().take(300).collect() }) }
    }
    async fn work(&self, id: &str, job: &Value, selector: Option<String>) -> Result<(String, u64), String> {
        let folder = self.folder(id);
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let link = job["url"].as_str().unwrap_or("").to_string();
        let checked = link.clone();
        tokio::task::spawn_blocking(move || source::public(&checked)).await.map_err(|e| e.to_string())?.map_err(|f| f.message)?;
        self.change(id, json!({ "status": "downloading", "stage_label": "Скачивание" }));
        let format = job["export_format"].as_str().unwrap_or("");
        if format == "image_original" {
            let path = folder.join(format!("image.{}", job["output_ext"].as_str().unwrap_or("jpg")));
            let target = path.clone();
            tokio::task::spawn_blocking(move || download_picture(&link, &target)).await.map_err(|e| e.to_string())??;
        } else {
            let mut yt = Command::new("yt-dlp");
            yt.args(["--ignore-config", "--no-exec", "--no-playlist", "--socket-timeout", "30", "--newline", "--max-filesize", LIMIT,
                "--progress-template", "download:@ %(progress._percent_str)s %(progress.speed)s %(progress.eta)s", "-o"])
                .arg(folder.join("media.%(ext)s"));
            if format == "mp3" {
                yt.args(["-f", "bestaudio/best", "-x", "--audio-format", "mp3", "--audio-quality", &format!("{}K", job["audio_bitrate_kbps"])]);
            } else {
                yt.args(["-f", selector.as_deref().unwrap_or("bestvideo+bestaudio/best"), "--merge-output-format", "mp4", "--remux-video", "mp4"]);
            }
            yt.args(["--", &link]);
            self.run(id, yt).await?;
        }
        let mut file = fs::read_dir(&folder).map_err(|e| e.to_string())?.flatten().map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x != "part" && x != "ytdl"))
            .max_by_key(|p| p.metadata().map_or(0, |m| m.len()))
            .ok_or("Файл не появился: возможно, он больше 4 ГБ.")?;
        if format == "mp4" && job["requires_transcoding"] == true {
            self.change(id, json!({ "status": "converting", "stage_label": "Перекодирование в H.264", "progress_known": false }));
            let new = folder.join("ready.mp4");
            let mut ffmpeg = Command::new("ffmpeg");
            ffmpeg.args(["-y", "-v", "error", "-protocol_whitelist", "file", "-i"]).arg(&file)
                .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-c:a", "aac", "-movflags", "+faststart"]).arg(&new);
            self.run(id, ffmpeg).await?;
            let _ = fs::remove_file(&file);
            file = new;
        }
        let ext = file.extension().map_or("bin".into(), |e| e.to_string_lossy().into_owned());
        let title: String = job["title"].as_str().unwrap_or("").chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).take(80).collect();
        Ok((file_name(&title, &ext), file.metadata().map_err(|e| e.to_string())?.len()))
    }
    /// The one file of a finished job.
    pub fn file(&self, id: &str) -> Option<PathBuf> {
        self.get(id).filter(|j| j["file_available"] == true)?;
        fs::read_dir(self.folder(id)).ok()?.flatten().map(|e| e.path()).max_by_key(|p| p.metadata().map_or(0, |m| m.len()))
    }
    pub fn cancel(&self, id: &str) -> Option<Value> {
        let group = self.lock().running.get(id).copied();
        self.change(id, json!({ "status": "cancelled", "stage_label": "Отменено", "error_code": "USER_CANCELLED",
            "error_message": "Задача остановлена по вашей просьбе.", "speed_bytes_per_sec": null, "eta_seconds": null }));
        if let Some(group) = group {
            stop(group);
        }
        let _ = self.get(id).filter(|j| j["status"] == "cancelled").map(|_| fs::remove_dir_all(self.folder(id)));
        self.get(id)
    }
    pub fn delete(&self, id: &str) -> bool {
        self.cancel(id);
        let mut state = self.lock();
        if state.jobs.remove(id).is_none() {
            return false;
        }
        let _ = fs::remove_dir_all(self.folder(id));
        self.tell(&mut state, "job_deleted", json!({ "job_id": id }));
        self.save(&state);
        true
    }
    /// Takes the files of finished jobs away: all of them, or those whose day is over. The history stays.
    pub fn drop_files(&self, all: bool) -> (u64, u64) {
        let (mut count, mut bytes) = (0, 0);
        let mut state = self.lock();
        let mut gone = Vec::new();
        for job in state.jobs.values_mut() {
            let late = job["expires_at"].as_str().is_some_and(|t| chrono::DateTime::parse_from_rfc3339(t).is_ok_and(|t| t < chrono::Utc::now()));
            if job["file_available"] == true && (all || late) {
                let _ = fs::remove_dir_all(self.folder(job["job_id"].as_str().unwrap_or("-")));
                count += 1;
                bytes += job["file_size_bytes"].as_u64().unwrap_or(0);
                (job["file_available"], job["file_expired"]) = (json!(false), json!(true));
                gone.push(job.clone());
            }
        }
        for job in gone {
            self.tell(&mut state, "job_update", job);
        }
        self.save(&state);
        (count, bytes)
    }
    pub fn expire(&self) {
        self.drop_files(false);
    }
    pub fn stop_all(&self) {
        self.lock().running.values().for_each(|g| stop(*g));
    }
}

/// A picture's title is often its file name already: the ending is not written twice.
fn file_name(title: &str, ext: &str) -> String {
    let title = title.trim();
    let title = match title.rsplit_once('.') {
        Some((stem, end)) if end.eq_ignore_ascii_case(ext) => stem.trim(),
        _ => title,
    };
    format!("{}.{ext}", if title.is_empty() { "media" } else { title })
}

fn stop(group: i32) {
    if group > 1 {
        // SAFETY: a signal to the process group that was started for one job.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
}

fn download_picture(link: &str, to: &std::path::Path) -> Result<(), String> {
    fetch_picture(link, to, |ip| !source::inside(ip))
}

/// Follows the redirects of picture servers. Every address of every step passes `allowed`
/// at the moment of connecting, so a redirect cannot lead into the home.
fn fetch_picture(link: &str, to: &std::path::Path, allowed: fn(std::net::IpAddr) -> bool) -> Result<(), String> {
    let resolver = move |address: &str| -> std::io::Result<Vec<std::net::SocketAddr>> {
        let found: Vec<_> = std::net::ToSocketAddrs::to_socket_addrs(address)?.collect();
        if found.iter().any(|a| !allowed(a.ip())) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "адрес внутри домашней сети"));
        }
        Ok(found)
    };
    let agent = ureq::builder().redirects(5).resolver(resolver).user_agent("Mozilla/5.0").timeout(std::time::Duration::from_secs(60)).build();
    let answer = agent.get(link).call().map_err(|e| e.to_string())?;
    // More than five steps: ureq hands back the redirect itself.
    if answer.status() != 200 {
        return Err("Картинка не отдаётся по этой ссылке.".into());
    }
    if !answer.content_type().starts_with("image/") {
        return Err("По ссылке оказалась не картинка.".into());
    }
    let mut file = fs::File::create(to).map_err(|e| e.to_string())?;
    let size = std::io::copy(&mut std::io::Read::take(answer.into_reader(), 100 << 20), &mut file).map_err(|e| e.to_string())?;
    if size == 0 { Err("Пустой файл.".into()) } else { Ok(()) }
}

#[cfg(test)]
mod picture_tests {
    use super::fetch_picture;
    use std::io::{Read, Write};

    /// Answers one request per reply, then stops.
    fn serve(replies: Vec<String>) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        port
    }
    fn redirect(to: &str) -> String {
        format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }
    const PICTURE: &str = "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 4\r\nConnection: close\r\n\r\nPNG!";

    #[test]
    fn the_ending_is_written_once() {
        assert_eq!(super::file_name("ant.JPG", "jpg"), "ant.jpg");
        assert_eq!(super::file_name("v1.2 demo", "mp4"), "v1.2 demo.mp4");
        assert_eq!(super::file_name("  ", "mp3"), "media.mp3");
    }

    #[test]
    fn a_redirect_to_the_picture_is_followed() {
        let port = serve(vec![redirect("/real.png"), PICTURE.into()]);
        let to = std::env::temp_dir().join(format!("untitled-media-picture-{port}"));
        fetch_picture(&format!("http://127.0.0.1:{port}/cover"), &to, |_| true).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"PNG!");
        let _ = std::fs::remove_file(to);
    }

    #[test]
    fn a_redirect_into_the_home_is_refused() {
        let port = serve(vec![redirect("http://10.0.0.1/secret.png")]);
        let to = std::env::temp_dir().join(format!("untitled-media-refused-{port}"));
        // Only the test server itself counts as outside.
        let error = fetch_picture(&format!("http://127.0.0.1:{port}/cover"), &to, |ip| ip.is_loopback()).unwrap_err();
        assert!(!to.exists(), "{error}");
    }
}
