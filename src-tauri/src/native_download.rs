use crate::{
    download_errors,
    model::{safe_name, Task},
    providers::Download,
    AppState,
};
use base64::Engine as _;
use futures_util::{stream, StreamExt, TryStreamExt};
use reqwest::{
    header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE, USER_AGENT},
    StatusCode,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};
use tokio::sync::watch;

const STATE_VERSION: u32 = 1;

#[derive(Default)]
pub struct DownloadManager {
    running: Mutex<HashMap<String, watch::Sender<bool>>>,
}

impl DownloadManager {
    pub fn is_running(&self, id: &str) -> bool {
        self.running.lock().unwrap().contains_key(id)
    }

    pub fn pause(&self, id: &str) {
        if let Some(cancel) = self.running.lock().unwrap().get(id) {
            let _ = cancel.send(true);
        }
    }

    pub async fn stop_and_wait(&self, id: &str) -> Result<(), String> {
        self.pause(id);
        for _ in 0..100 {
            if !self.is_running(id) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("下载任务尚未停止，已保留任务和本地文件，请稍后重试".into())
    }

    pub fn start(
        &self,
        app: tauri::AppHandle,
        task: Task,
        download: Download,
    ) -> Result<(), String> {
        let (cancel, mut receiver) = watch::channel(false);
        {
            let mut running = self.running.lock().unwrap();
            if running.contains_key(&task.id) {
                return Err("该下载任务正在运行".into());
            }
            running.insert(task.id.clone(), cancel);
        }
        tauri::async_runtime::spawn(async move {
            let id = task.id.clone();
            let result = tokio::select! {
                result = run_download(&app, task, download) => result,
                _ = receiver.changed() => Err("__paused".into()),
            };
            finish_state(&app, &id, result);
            let state = app.state::<AppState>();
            state.downloads.running.lock().unwrap().remove(&id);
            let _ = app.emit_to("main", "tasks-changed", ());
        });
        Ok(())
    }
}

pub fn resume_path(task: &Task) -> PathBuf {
    Path::new(&task.directory).join(format!("{}.cdstate", task.name))
}

fn segment_size_for(size: u64) -> u64 {
    if size <= 4 * 1024 * 1024 * 1024 {
        1024 * 1024
    } else {
        4 * 1024 * 1024
    }
}

fn segment_count(size: u64, segment_size: u64) -> usize {
    if size == 0 {
        0
    } else {
        size.div_ceil(segment_size.max(1)) as usize
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResumeState {
    version: u32,
    task_id: String,
    size: u64,
    segment_size: u64,
    bitmap: String,
}

struct DownloadProgress {
    total: u64,
    segment_size: u64,
    done: Vec<AtomicBool>,
    active: Vec<AtomicU64>,
    confirmed: AtomicU64,
}

impl DownloadProgress {
    fn new(total: u64, segment_size: u64, initial_done: Vec<bool>, confirmed: u64) -> Self {
        Self {
            total,
            segment_size,
            done: initial_done.into_iter().map(AtomicBool::new).collect(),
            active: (0..segment_count(total, segment_size))
                .map(|_| AtomicU64::new(0))
                .collect(),
            confirmed: AtomicU64::new(confirmed),
        }
    }

    fn segment_len(&self, index: usize) -> u64 {
        self.total
            .saturating_sub(index as u64 * self.segment_size)
            .min(self.segment_size)
    }

    fn missing(&self) -> Vec<usize> {
        self.done
            .iter()
            .enumerate()
            .filter(|(_, done)| !done.load(Ordering::Relaxed))
            .map(|(index, _)| index)
            .collect()
    }

    fn reset_active(&self, index: usize) {
        if let Some(active) = self.active.get(index) {
            active.store(0, Ordering::Relaxed);
        }
    }

    fn reset_all_active(&self) {
        for active in &self.active {
            active.store(0, Ordering::Relaxed);
        }
    }

    fn add_active(&self, index: usize, bytes: u64) {
        if let Some(active) = self.active.get(index) {
            active.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    fn finish(&self, index: usize) {
        self.reset_active(index);
        if let Some(done) = self.done.get(index) {
            done.store(true, Ordering::Relaxed);
            self.confirmed
                .fetch_add(self.segment_len(index), Ordering::Relaxed);
        }
    }

    fn live(&self) -> u64 {
        self.confirmed.load(Ordering::Relaxed)
            + self
                .active
                .iter()
                .map(|value| value.load(Ordering::Relaxed))
                .sum::<u64>()
    }

    fn bitmap_bytes(&self) -> Vec<u8> {
        let mut bitmap = vec![0u8; self.done.len().div_ceil(8)];
        for (index, done) in self.done.iter().enumerate() {
            if done.load(Ordering::Relaxed) {
                bitmap[index / 8] |= 1 << (index % 8);
            }
        }
        bitmap
    }
}

fn load_state(task: &Task, segments: usize, segment_size: u64) -> Option<Vec<bool>> {
    let data = std::fs::read(resume_path(task)).ok()?;
    let state: ResumeState = serde_json::from_slice(&data).ok()?;
    if state.version != STATE_VERSION
        || state.task_id != task.id
        || state.size != task.size
        || state.segment_size != segment_size
    {
        return None;
    }
    let bitmap = base64::engine::general_purpose::STANDARD
        .decode(state.bitmap)
        .ok()?;
    if bitmap.len() != segments.div_ceil(8) {
        return None;
    }
    Some(
        (0..segments)
            .map(|index| bitmap[index / 8] & (1 << (index % 8)) != 0)
            .collect(),
    )
}

fn save_state(task: &Task, segment_size: u64, progress: &DownloadProgress) -> Result<(), String> {
    let state = ResumeState {
        version: STATE_VERSION,
        task_id: task.id.clone(),
        size: task.size,
        segment_size,
        bitmap: base64::engine::general_purpose::STANDARD.encode(progress.bitmap_bytes()),
    };
    let data = serde_json::to_vec(&state).map_err(|e| e.to_string())?;
    let path = resume_path(task);
    let temp = Path::new(&task.directory).join(format!("{}.cdstate.tmp", task.name));
    std::fs::write(&temp, data).map_err(|_| "无法保存下载续传信息")?;
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::rename(&temp, &path).map_err(|_| "无法保存下载续传信息".into())
}

fn clear_state(task: &Task) {
    let _ = std::fs::remove_file(resume_path(task));
    let _ =
        std::fs::remove_file(Path::new(&task.directory).join(format!("{}.cdstate.tmp", task.name)));
}

fn write_all_at(file: &File, mut offset: u64, mut data: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        while !data.is_empty() {
            let written = file.seek_write(data, offset)?;
            if written == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "写入下载文件失败"));
            }
            offset += written as u64;
            data = &data[written..];
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        while !data.is_empty() {
            let written = file.write_at(data, offset)?;
            if written == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "写入下载文件失败"));
            }
            offset += written as u64;
            data = &data[written..];
        }
        Ok(())
    }
}

fn content_range_matches(value: &str, start: u64, end: u64, total: u64) -> bool {
    let value = value.trim().strip_prefix("bytes ").unwrap_or("").trim();
    let Some((range, size)) = value.split_once('/') else {
        return false;
    };
    let Some((first, last)) = range.split_once('-') else {
        return false;
    };
    first.trim().parse::<u64>().ok() == Some(start)
        && last.trim().parse::<u64>().ok() == Some(end)
        && size.trim().parse::<u64>().ok() == Some(total)
}

fn apply_headers(
    mut request: reqwest::RequestBuilder,
    download: &Download,
) -> Result<reqwest::RequestBuilder, String> {
    for header in &download.headers {
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() || value.contains(['\r', '\n']) {
            return Err("下载请求头无效".into());
        }
        request = request.header(name, value);
    }
    if !download.user_agent.is_empty() {
        if download.user_agent.contains(['\r', '\n']) {
            return Err("下载请求头无效".into());
        }
        request = request.header(USER_AGENT, &download.user_agent);
    }
    Ok(request)
}

async fn stream_to_file(
    mut response: reqwest::Response,
    file: &File,
    progress: &DownloadProgress,
    index: usize,
    start: u64,
    length: u64,
) -> Result<(), String> {
    let mut written = 0u64;
    while let Some(chunk) = response.chunk().await.map_err(|_| "读取下载数据失败")? {
        if written + chunk.len() as u64 > length {
            return Err("下载服务器返回的数据超出分段范围".into());
        }
        write_all_at(file, start + written, &chunk)
            .map_err(|_| "写入下载文件失败，请检查磁盘空间")?;
        written += chunk.len() as u64;
        progress.add_active(index, chunk.len() as u64);
    }
    if written != length {
        return Err("下载连接提前结束，将重新获取该分段".into());
    }
    Ok(())
}

async fn download_segment(
    client: &reqwest::Client,
    download: &Download,
    file: &File,
    progress: &DownloadProgress,
    index: usize,
    active_connections: &AtomicUsize,
) -> Result<(), String> {
    let start = index as u64 * progress.segment_size;
    let length = progress.segment_len(index);
    if length == 0 {
        return Ok(());
    }
    let end = start + length - 1;
    let mut last_error = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(300 * (1 << (attempt - 1)))).await;
        }
        progress.reset_active(index);
        let request = client
            .get(&download.url)
            .header(RANGE, format!("bytes={start}-{end}"))
            .header(ACCEPT_ENCODING, "identity");
        let request = apply_headers(request, download)?;
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = if error.is_timeout() {
                    "下载连接超时，请稍后重试".into()
                } else {
                    "连接下载节点失败，请检查网络".into()
                };
                continue;
            }
        };
        let status = response.status();
        let whole_file = start == 0 && length == progress.total;
        if status == StatusCode::PARTIAL_CONTENT || (status == StatusCode::OK && whole_file) {
            if let Some(range) = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
            {
                if !content_range_matches(range, start, end, progress.total) {
                    last_error = "下载服务器返回的分段范围不匹配".into();
                    continue;
                }
            } else if status == StatusCode::PARTIAL_CONTENT {
                last_error = "下载服务器缺少分段范围信息".into();
                continue;
            }
            active_connections.fetch_add(1, Ordering::SeqCst);
            let outcome = stream_to_file(response, file, progress, index, start, length).await;
            active_connections.fetch_sub(1, Ordering::SeqCst);
            match outcome {
                Ok(()) => {
                    progress.finish(index);
                    return Ok(());
                }
                Err(error) => {
                    progress.reset_active(index);
                    last_error = error;
                }
            }
        } else {
            last_error = download_errors::http_status_message(status.as_u16(), false);
            if matches!(status.as_u16(), 401 | 403 | 404 | 410 | 416) {
                break;
            }
        }
    }
    Err(format!("分段 {} 下载失败：{last_error}", index + 1))
}

fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|_| "无法初始化下载连接".into())
}

async fn download_missing(
    download: &Download,
    file: &File,
    progress: &DownloadProgress,
    concurrency: usize,
    active_connections: Arc<AtomicUsize>,
) -> Result<(), String> {
    let missing = progress.missing();
    if missing.is_empty() {
        return Ok(());
    }
    let client = build_client()?;
    let concurrency = concurrency.clamp(1, 64).min(missing.len()).max(1);
    stream::iter(missing)
        .map(|index| {
            let client = client.clone();
            let download = download.clone();
            let active_connections = active_connections.clone();
            async move {
                download_segment(
                    &client,
                    &download,
                    file,
                    progress,
                    index,
                    &active_connections,
                )
                .await
            }
        })
        .buffer_unordered(concurrency)
        .try_for_each(|_| async { Ok(()) })
        .await
}

fn confirmed_bytes(progress: &DownloadProgress) -> u64 {
    progress.confirmed.load(Ordering::Relaxed)
}

fn should_downgrade(error: &str, connections: u8) -> bool {
    error.contains("HTTP 429") && connections > 16
}

async fn run_download(
    app: &tauri::AppHandle,
    mut task: Task,
    download: Download,
) -> Result<(), String> {
    if safe_name(&task.name) != task.name {
        return Err("任务的本地文件路径无效".into());
    }
    let path = Path::new(&task.directory).join(&task.name);
    let size = task.size;
    if size == 0 {
        File::create(&path).map_err(|_| "无法创建下载文件，请检查目录权限")?;
        clear_state(&task);
        task.status = "complete".into();
        task.completed = 0;
        task.speed = 0;
        task.connections = 0;
        app.state::<AppState>().store.lock().unwrap().save(&task)?;
        return Ok(());
    }
    let segment_size = segment_size_for(size);
    let segments = segment_count(size, segment_size);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|_| "无法创建或打开下载文件，请检查目录权限")?;
    let existing_len = file.metadata().map_err(|_| "无法读取下载文件信息")?.len();
    let initial_done = if existing_len == size {
        load_state(&task, segments, segment_size).unwrap_or_else(|| vec![false; segments])
    } else {
        file.set_len(size)
            .map_err(|_| "无法准备下载文件，请检查磁盘空间")?;
        clear_state(&task);
        vec![false; segments]
    };
    if existing_len == size && !initial_done.iter().any(|done| *done) {
        clear_state(&task);
    }
    let initial_confirmed: u64 = initial_done
        .iter()
        .enumerate()
        .filter(|(_, done)| **done)
        .map(|(index, _)| {
            size.saturating_sub(index as u64 * segment_size)
                .min(segment_size)
        })
        .sum();
    let progress = Arc::new(DownloadProgress::new(
        size,
        segment_size,
        initial_done,
        initial_confirmed,
    ));
    let active_connections = Arc::new(AtomicUsize::new(0));
    task.status = "active".into();
    task.completed = initial_confirmed;
    task.speed = 0;
    task.connections = 0;
    task.error.clear();
    app.state::<AppState>().store.lock().unwrap().save(&task)?;
    let _ = app.emit_to("main", "tasks-changed", ());
    if progress.missing().is_empty() {
        clear_state(&task);
        task.status = "complete".into();
        task.completed = size;
        app.state::<AppState>().store.lock().unwrap().save(&task)?;
        return Ok(());
    }
    let mut effective_connections = task
        .requested_connections
        .unwrap_or(crate::model::BAIDU_DEFAULT_DOWNLOAD_CONNECTIONS)
        .clamp(1, 64);
    let result = loop {
        progress.reset_all_active();
        active_connections.store(0, Ordering::SeqCst);
        let workers = download_missing(
            &download,
            &file,
            &progress,
            effective_connections as usize,
            active_connections.clone(),
        );
        tokio::pin!(workers);
        let mut ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_secs(1),
        );
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_live = confirmed_bytes(&progress).min(size);
        let mut last_tick = Instant::now();
        let mut smoothed_speed = 0.0f64;
        let outcome = loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let live = progress.live().min(size);
                    let now = Instant::now();
                    let elapsed = now.duration_since(last_tick).as_secs_f64().max(0.001);
                    let instant = live.saturating_sub(last_live) as f64 / elapsed;
                    smoothed_speed = if smoothed_speed <= 0.0 {
                        instant
                    } else {
                        smoothed_speed * 0.6 + instant * 0.4
                    };
                    task.completed = confirmed_bytes(&progress).min(size);
                    task.speed = smoothed_speed.max(0.0) as u64;
                    task.connections = active_connections.load(Ordering::SeqCst) as u32;
                    app.state::<AppState>()
                        .store
                        .lock()
                        .unwrap()
                        .save(&task)?;
                    save_state(&task, segment_size, &progress)?;
                    let _ = app.emit_to("main", "tasks-changed", ());
                    last_live = live;
                    last_tick = now;
                }
                outcome = &mut workers => {
                    break outcome;
                }
            }
        };
        match outcome {
            Err(error) if should_downgrade(&error, effective_connections) => {
                effective_connections = (effective_connections / 2).max(16);
                task.requested_connections = Some(effective_connections);
                task.connections = 0;
                task.speed = 0;
                task.error.clear();
                app.state::<AppState>().store.lock().unwrap().save(&task)?;
                save_state(&task, segment_size, &progress)?;
                let _ = app.emit_to("main", "tasks-changed", ());
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            other => break other,
        }
    };
    match result {
        Ok(()) => {
            save_state(&task, segment_size, &progress)?;
            clear_state(&task);
            task.status = "complete".into();
            task.completed = size;
            task.speed = 0;
            task.connections = 0;
            task.error.clear();
            app.state::<AppState>().store.lock().unwrap().save(&task)?;
            Ok(())
        }
        Err(error) => {
            let _ = save_state(&task, segment_size, &progress);
            Err(error)
        }
    }
}

fn finish_state(app: &tauri::AppHandle, id: &str, result: Result<(), String>) {
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap();
    if let Ok(Some(mut latest)) = store.task(id) {
        if let Err(error) = result {
            latest.status = if error == "__paused" {
                "paused"
            } else {
                "error"
            }
            .into();
            latest.error = if error == "__paused" {
                String::new()
            } else {
                error
            };
            latest.speed = 0;
            latest.connections = 0;
            let _ = store.save(&latest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_state_is_bound_to_task_size_and_segment_size() {
        let directory =
            std::env::temp_dir().join(format!("clouddownloader-state-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let mut task: Task = serde_json::from_value(serde_json::json!({
            "id": "task-1", "name": "fixture.bin", "size": 3_000_000u64,
            "completed": 0, "speed": 0, "status": "paused", "error": "",
            "directory": directory.to_string_lossy(), "createdAt": 1, "gid": null,
            "share": {"provider": "baidu", "id": "", "passcode": ""},
            "file": {"id": "", "name": "fixture.bin", "size": 3_000_000u64, "isDir": false, "parentId": ""}
        }))
        .unwrap();
        let segment_size = 1_048_576;
        let segments = segment_count(task.size, segment_size);
        let progress = DownloadProgress::new(task.size, segment_size, vec![false; segments], 0);
        progress.finish(0);
        progress.finish(2);
        save_state(&task, segment_size, &progress).unwrap();
        let loaded = load_state(&task, segments, segment_size).unwrap();
        assert!(loaded[0] && !loaded[1] && loaded[2]);
        assert!(content_range_matches("bytes 0-3/4", 0, 3, 4));
        assert!(!content_range_matches("bytes 0-2/4", 0, 3, 4));
        assert!(should_downgrade(
            "分段 1 下载失败：服务器请求过于频繁（HTTP 429）",
            64
        ));
        assert!(!should_downgrade(
            "分段 1 下载失败：服务器请求过于频繁（HTTP 429）",
            16
        ));
        assert!(!should_downgrade("status=403", 64));
        task.id = "another".into();
        assert!(load_state(&task, segments, segment_size).is_none());
        task.id = "task-1".into();
        task.size += 1;
        assert!(load_state(&task, segments, segment_size).is_none());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn range_downloader_exceeds_aria2_connection_limit_and_resumes() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let size = 24 * 1024 * 1024usize;
        let bytes: Arc<Vec<u8>> = Arc::new((0..size).map(|index| (index % 251) as u8).collect());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let server_bytes = bytes.clone();
        let server_active = active.clone();
        let server_peak = peak.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let bytes = server_bytes.clone();
                let active = server_active.clone();
                let peak = server_peak.clone();
                tokio::spawn(async move {
                    let mut input = Vec::new();
                    let mut buffer = [0u8; 4096];
                    while !input.windows(4).any(|window| window == b"\r\n\r\n") {
                        let Ok(n) = socket.read(&mut buffer).await else {
                            return;
                        };
                        if n == 0 || input.len() > 65536 {
                            return;
                        }
                        input.extend_from_slice(&buffer[..n]);
                    }
                    let headers = String::from_utf8_lossy(&input).to_lowercase();
                    let range = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("range: bytes="));
                    let (start, end) = range
                        .map(|value| {
                            let (start, end) = value.trim().split_once('-').unwrap();
                            (
                                start.parse::<usize>().unwrap(),
                                end.parse::<usize>()
                                    .unwrap_or(bytes.len() - 1)
                                    .min(bytes.len() - 1),
                            )
                        })
                        .unwrap_or((0, bytes.len() - 1));
                    let status = if range.is_some() {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\n",
                            bytes.len()
                        )
                    } else {
                        "HTTP/1.1 200 OK\r\n".into()
                    };
                    let response = format!(
                        "{status}Content-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                        end - start + 1
                    );
                    if socket.write_all(response.as_bytes()).await.is_err() {
                        return;
                    }
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    for chunk in bytes[start..=end].chunks(64 * 1024) {
                        if socket.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        let directory =
            std::env::temp_dir().join(format!("clouddownloader-native-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.bin");
        let download = Download {
            url: format!("http://{address}/fixture.bin"),
            headers: vec![],
            user_agent: "CloudDownloader-test".into(),
            size: Some(size as u64),
        };
        let segment_size = segment_size_for(size as u64);
        let segments = segment_count(size as u64, segment_size);
        std::fs::write(&path, &*bytes).unwrap();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut initial_done = vec![false; segments];
        initial_done[0] = true;
        let progress = DownloadProgress::new(size as u64, segment_size, initial_done, segment_size);
        let active_connections = Arc::new(AtomicUsize::new(0));
        download_missing(&download, &file, &progress, 24, active_connections)
            .await
            .unwrap();
        assert!(
            peak.load(Ordering::SeqCst) > 16,
            "peak connections: {}",
            peak.load(Ordering::SeqCst)
        );
        assert_eq!(std::fs::read(&path).unwrap(), *bytes);
        drop(file);
        server.abort();
        let _ = std::fs::remove_dir_all(&directory);
    }
}
