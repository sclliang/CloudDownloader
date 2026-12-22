use crate::{model::*, providers::Session, session, AppState};
use bytes::Bytes;
use futures_util::{stream, StreamExt};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::{watch, Semaphore},
};

pub const BLOCK_SIZE: u64 = 4 * 1024 * 1024;
pub const MEDIUM_BLOCK_SIZE: u64 = 16 * 1024 * 1024;
pub const LARGE_BLOCK_SIZE: u64 = 64 * 1024 * 1024;
const MEDIUM_BLOCK_THRESHOLD: u64 = 8 * 1024 * 1024 * 1024;
const LARGE_BLOCK_THRESHOLD: u64 = 32 * 1024 * 1024 * 1024;
pub const MAX_UPLOAD_FILES: usize = 4;
pub const MAX_UPLOAD_PARTS: usize = 32;
pub const MAX_PER_FILE_CONCURRENCY: usize = 32;
#[cfg(debug_assertions)]
pub const DEFAULT_PER_FILE_CONCURRENCY: usize = 8;

fn default_block_size() -> u64 {
    BLOCK_SIZE
}

fn adaptive_block_size(size: u64) -> u64 {
    if size >= LARGE_BLOCK_THRESHOLD {
        LARGE_BLOCK_SIZE
    } else if size >= MEDIUM_BLOCK_THRESHOLD {
        MEDIUM_BLOCK_SIZE
    } else {
        BLOCK_SIZE
    }
}

pub fn block_size_for(size: u64) -> u64 {
    #[cfg(debug_assertions)]
    if let Ok(raw) = std::env::var("CLOUD_VERIFY_BAIDU_BLOCK_MB") {
        match raw.trim() {
            "4" => return BLOCK_SIZE,
            "16" => return MEDIUM_BLOCK_SIZE,
            "64" => return LARGE_BLOCK_SIZE,
            _ => {}
        }
    }
    adaptive_block_size(size)
}

pub fn block_count(size: u64, block_size: u64) -> usize {
    if size == 0 {
        1
    } else {
        size.div_ceil(block_size.max(1)) as usize
    }
}

pub fn valid_concurrency(value: usize) -> bool {
    matches!(value, 1 | 2 | 4 | 8 | 16 | 32)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadRecord {
    pub id: String,
    pub name: String,
    pub local_path: String,
    pub remote_path: String,
    pub account_id: String,
    pub size: u64,
    #[serde(default = "default_block_size")]
    pub block_size: u64,
    pub modified_ns: String,
    pub concurrency: usize,
    pub status: String,
    pub error: String,
    pub completed: u64,
    pub speed: u64,
    pub created_at: u64,
    #[serde(default)]
    pub hashes: Vec<String>,
    #[serde(default)]
    pub done: Vec<bool>,
    #[serde(default)]
    pub upload_id: String,
    #[serde(default)]
    pub remote_file: Option<DriveFile>,
    #[serde(default)]
    pub confirmed_requests: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadView {
    pub id: String,
    pub name: String,
    pub local_path: String,
    pub remote_path: String,
    pub size: u64,
    pub block_size: u64,
    pub concurrency: usize,
    pub status: String,
    pub error: String,
    pub completed: u64,
    pub speed: u64,
    pub created_at: u64,
    pub completed_parts: usize,
    pub total_parts: usize,
}
impl From<UploadRecord> for UploadView {
    fn from(t: UploadRecord) -> Self {
        Self {
            completed_parts: t.done.iter().filter(|v| **v).count(),
            total_parts: t.hashes.len(),
            id: t.id,
            name: t.name,
            local_path: t.local_path,
            remote_path: t.remote_path,
            size: t.size,
            block_size: t.block_size,
            concurrency: t.concurrency,
            status: t.status,
            error: t.error,
            completed: t.completed,
            speed: t.speed,
            created_at: t.created_at,
        }
    }
}

pub struct UploadManager {
    running: Mutex<HashMap<String, watch::Sender<bool>>>,
    slots: Arc<Semaphore>,
    parts: Arc<Semaphore>,
}
impl Default for UploadManager {
    fn default() -> Self {
        Self {
            running: Mutex::new(HashMap::new()),
            slots: Arc::new(Semaphore::new(MAX_UPLOAD_FILES)),
            parts: Arc::new(Semaphore::new(MAX_UPLOAD_PARTS)),
        }
    }
}

pub fn fingerprint(path: &Path) -> Result<(u64, String), String> {
    let meta = path
        .metadata()
        .map_err(|_| "无法读取本地文件，请检查文件是否存在")?;
    if !meta.is_file() {
        return Err("暂不支持上传文件夹，请选择文件夹内的文件".into());
    }
    let modified = meta
        .modified()
        .map_err(|_| "无法读取文件修改时间")?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "文件时间无效")?
        .as_nanos()
        .to_string();
    Ok((meta.len(), modified))
}
fn check_local(t: &UploadRecord) -> Result<(), String> {
    let (size, modified) = fingerprint(Path::new(&t.local_path))?;
    if size != t.size || modified != t.modified_ns {
        return Err("本地文件已修改，请移除该任务并重新选择文件".into());
    }
    Ok(())
}
fn hash_blocks_worker(
    path: &Path,
    size: u64,
    block_size: u64,
    blocks: usize,
    cancelled: &AtomicBool,
    next: &std::sync::atomic::AtomicUsize,
) -> Result<Vec<(usize, String)>, String> {
    let mut file = std::fs::File::open(path).map_err(|_| "无法打开上传文件")?;
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut local = Vec::new();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err("已暂停".into());
        }
        let index = next.fetch_add(1, Ordering::Relaxed);
        if index >= blocks {
            break;
        }
        let start = index as u64 * block_size;
        let mut remaining = size.saturating_sub(start).min(block_size);
        file.seek(SeekFrom::Start(start))
            .map_err(|_| "读取分片位置失败")?;
        let mut hasher = Md5::new();
        while remaining > 0 {
            if cancelled.load(Ordering::Relaxed) {
                return Err("已暂停".into());
            }
            let take = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..take])
                .map_err(|_| "本地文件内容已改变")?;
            hasher.update(&buffer[..take]);
            remaining -= take as u64;
        }
        local.push((index, format!("{:x}", hasher.finalize())));
    }
    Ok(local)
}

pub fn hash_file(
    path: &Path,
    block_size: u64,
    cancelled: &AtomicBool,
) -> Result<Vec<String>, String> {
    let block_size = if block_size == 0 {
        BLOCK_SIZE
    } else {
        block_size
    };
    let file = std::fs::File::open(path).map_err(|_| "无法打开上传文件")?;
    let size = file.metadata().map_err(|_| "无法读取上传文件")?.len();
    drop(file);
    if size == 0 {
        if cancelled.load(Ordering::Relaxed) {
            return Err("已暂停".into());
        }
        return Ok(vec![format!("{:x}", Md5::digest([]))]);
    }
    let blocks = block_count(size, block_size);
    let workers = if blocks == 1 {
        1
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 4)
            .min(blocks)
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    if workers == 1 {
        let mut hashes = vec![String::new(); blocks];
        for (index, hash) in hash_blocks_worker(path, size, block_size, blocks, cancelled, &next)? {
            hashes[index] = hash;
        }
        return Ok(hashes);
    }
    let partials = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| hash_blocks_worker(path, size, block_size, blocks, cancelled, &next))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err("分片校验线程失败".into()))
            })
            .collect::<Vec<_>>()
    });
    let mut hashes = vec![String::new(); blocks];
    for partial in partials {
        for (index, hash) in partial? {
            hashes[index] = hash;
        }
    }
    if hashes.iter().any(String::is_empty) {
        return Err("分片校验未完成".into());
    }
    Ok(hashes)
}

pub(crate) fn confirmed_size(t: &UploadRecord) -> u64 {
    let block_size = t.block_size.max(1);
    t.done
        .iter()
        .enumerate()
        .filter(|(_, done)| **done)
        .map(|(i, _)| t.size.saturating_sub(i as u64 * block_size).min(block_size))
        .sum()
}
fn save(app: &tauri::AppHandle, task: &UploadRecord) -> Result<(), String> {
    app.state::<AppState>()
        .store
        .lock()
        .unwrap()
        .save_upload(task)?;
    let _ = app.emit_to("main", "tasks-changed", ());
    Ok(())
}

impl UploadManager {
    pub fn is_running(&self, id: &str) -> bool {
        self.running.lock().unwrap().contains_key(id)
    }
    pub fn pause(&self, id: &str) {
        if let Some(cancel) = self.running.lock().unwrap().get(id) {
            let _ = cancel.send(true);
        }
    }
    pub fn start(&self, app: tauri::AppHandle, task: UploadRecord) -> Result<(), String> {
        let (cancel, mut receiver) = watch::channel(false);
        {
            let mut running = self.running.lock().unwrap();
            if running.contains_key(&task.id) {
                return Err("上传任务正在运行或暂停中".into());
            }
            running.insert(task.id.clone(), cancel);
        }
        let slots = self.slots.clone();
        let parts = self.parts.clone();
        tauri::async_runtime::spawn(async move {
            let id = task.id.clone();
            let stop = Arc::new(AtomicBool::new(false));
            let result = tokio::select! {
                result = run_upload(&app, task, slots, parts, stop.clone()) => result,
                _ = receiver.changed() => { stop.store(true, Ordering::Relaxed); Err("__paused".into()) }
            };
            let state = app.state::<AppState>();
            finish_state(&app, &id, result);
            state.uploads.running.lock().unwrap().remove(&id);
            let _ = app.emit_to("main", "tasks-changed", ());
        });
        Ok(())
    }
}

fn finish_state(app: &tauri::AppHandle, id: &str, result: Result<(), String>) {
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap();
    if let Ok(records) = store.uploads() {
        if let Some(mut latest) = records.into_iter().find(|t| t.id == id) {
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
                if latest.error.contains("上传会话已失效") {
                    latest.upload_id.clear();
                    latest.done.fill(false);
                }
                latest.completed = confirmed_size(&latest);
                latest.speed = 0;
                let _ = store.save_upload(&latest);
            }
        }
    }
}

struct UploadRunProgress {
    confirmed: AtomicU64,
    active: Vec<AtomicU64>,
}

impl UploadRunProgress {
    fn new(parts: usize, confirmed: u64) -> Self {
        Self {
            confirmed: AtomicU64::new(confirmed),
            active: (0..parts).map(|_| AtomicU64::new(0)).collect(),
        }
    }
    fn reset(&self, index: usize) {
        if let Some(active) = self.active.get(index) {
            active.store(0, Ordering::Relaxed);
        }
    }
    fn add(&self, index: usize, bytes: u64) {
        if let Some(active) = self.active.get(index) {
            active.fetch_add(bytes, Ordering::Relaxed);
        }
    }
    fn finish(&self, index: usize, bytes: u64) {
        self.reset(index);
        self.confirmed.fetch_add(bytes, Ordering::Relaxed);
    }
    fn live(&self) -> u64 {
        self.confirmed.load(Ordering::Relaxed)
            + self
                .active
                .iter()
                .map(|value| value.load(Ordering::Relaxed))
                .sum::<u64>()
    }
}

fn part_length(task: &UploadRecord, index: usize) -> u64 {
    let block_size = task.block_size.max(1);
    task.size
        .saturating_sub(index as u64 * block_size)
        .min(block_size)
}

struct RangeStreamState {
    path: PathBuf,
    offset: u64,
    remaining: u64,
    file: Option<tokio::fs::File>,
    progress: Arc<UploadRunProgress>,
    index: usize,
}

async fn range_stream_next(
    mut state: RangeStreamState,
) -> Option<(Result<Bytes, std::io::Error>, RangeStreamState)> {
    if state.remaining == 0 {
        return None;
    }
    if state.file.is_none() {
        let mut file = match tokio::fs::File::open(&state.path).await {
            Ok(file) => file,
            Err(error) => {
                state.remaining = 0;
                return Some((Err(error), state));
            }
        };
        if let Err(error) = file.seek(SeekFrom::Start(state.offset)).await {
            state.remaining = 0;
            return Some((Err(error), state));
        }
        state.file = Some(file);
    }
    let take = state.remaining.min(64 * 1024) as usize;
    let mut buffer = vec![0u8; take];
    let read = match state.file.as_mut().unwrap().read(&mut buffer).await {
        Ok(0) => {
            state.remaining = 0;
            return Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "本地文件内容已改变",
                )),
                state,
            ));
        }
        Ok(read) => read,
        Err(error) => {
            state.remaining = 0;
            return Some((Err(error), state));
        }
    };
    buffer.truncate(read);
    state.remaining -= read as u64;
    state.progress.add(state.index, read as u64);
    Some((Ok(Bytes::from(buffer)), state))
}

fn file_range_body(
    path: PathBuf,
    offset: u64,
    length: u64,
    progress: Arc<UploadRunProgress>,
    index: usize,
) -> reqwest::Body {
    reqwest::Body::wrap_stream(stream::unfold(
        RangeStreamState {
            path,
            offset,
            remaining: length,
            file: None,
            progress,
            index,
        },
        range_stream_next,
    ))
}

async fn run_upload(
    app: &tauri::AppHandle,
    mut t: UploadRecord,
    slots: Arc<Semaphore>,
    parts: Arc<Semaphore>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let _slot = slots.acquire().await.map_err(|_| "上传队列已关闭")?;
    let session = session::connect(app, Provider::Baidu).await?;
    let identity = session.baidu_identity(Some(&t.account_id)).await?;
    check_local(&t)?;
    if session.drive_find(&t.remote_path).await?.is_some() {
        return Err("目标位置已有同名文件，请修改本地文件名或选择其他目录上传".into());
    }
    t.block_size = if matches!(
        t.block_size,
        BLOCK_SIZE | MEDIUM_BLOCK_SIZE | LARGE_BLOCK_SIZE
    ) {
        t.block_size
    } else {
        block_size_for(t.size)
    };
    let expected_blocks = block_count(t.size, t.block_size);
    let hashes_ready = t.hashes.len() == expected_blocks
        && !t.hashes.is_empty()
        && t.hashes.iter().all(|hash| hash.len() == 32);
    if !hashes_ready {
        t.status = "hashing".into();
        save(app, &t)?;
        let path = t.local_path.clone();
        let block_size = t.block_size;
        let hashes =
            tokio::task::spawn_blocking(move || hash_file(Path::new(&path), block_size, &stop))
                .await
                .map_err(|_| "文件校验任务失败")??;
        check_local(&t)?;
        if t.hashes != hashes {
            t.upload_id.clear();
            t.done = vec![false; hashes.len()];
            t.confirmed_requests = 0;
        }
        t.hashes = hashes;
    } else if t.done.len() != t.hashes.len() {
        t.done = vec![false; t.hashes.len()];
    }
    let pre = session
        .upload_precreate(&identity, &t.remote_path, t.size, &t.hashes, &t.upload_id)
        .await?;
    #[cfg(debug_assertions)]
    if std::env::args().any(|a| a.starts_with("--verify-baidu-")) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.verification");
        let _ = std::fs::write(dir.join("resume-checkpoint.json"), serde_json::json!({"savedParts": t.done.iter().filter(|v| **v).count(), "totalParts": t.hashes.len(), "serverMissing": pre.missing.len(), "sameSession": t.upload_id == pre.upload_id, "confirmedRequests": t.confirmed_requests, "blockSize": t.block_size}).to_string());
    }
    t.upload_id = pre.upload_id;
    t.done = vec![true; t.hashes.len()];
    for index in &pre.missing {
        t.done[*index] = false;
    }
    t.completed = confirmed_size(&t);
    t.status = "active".into();
    save(app, &t)?;
    let baseline = t.completed;
    let progress = Arc::new(UploadRunProgress::new(t.hashes.len(), baseline));
    let hosts = Arc::new(session.baidu_upload_hosts().await);
    let pending = t.clone();
    let concurrency = t.concurrency.clamp(1, MAX_PER_FILE_CONCURRENCY);
    let requests = stream::iter(pre.missing)
        .map(|index| {
            let session = &session;
            let token = &identity.token;
            let pending = &pending;
            let parts = &parts;
            let progress = progress.clone();
            let hosts = hosts.clone();
            async move {
                let _permit = parts.acquire().await.map_err(|_| "上传已停止")?;
                upload_one(session, token, &hosts, pending, index, progress)
                    .await
                    .map(|_| index)
            }
        })
        .buffer_unordered(concurrency);
    tokio::pin!(requests);
    let mut ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(1),
        Duration::from_secs(1),
    );
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_live = t.completed;
    let mut last_tick = Instant::now();
    let mut smoothed_speed = 0.0f64;
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let live = progress.live().min(t.size);
                let now = Instant::now();
                let elapsed = now.duration_since(last_tick).as_secs_f64().max(0.001);
                let instant = live.saturating_sub(last_live) as f64 / elapsed;
                smoothed_speed = if smoothed_speed <= 0.0 {
                    instant
                } else {
                    smoothed_speed * 0.6 + instant * 0.4
                };
                t.completed = live;
                t.speed = smoothed_speed.max(0.0) as u64;
                save(app, &t)?;
                last_live = live;
                last_tick = now;
            }
            result = requests.next() => {
                match result {
                    Some(Ok(index)) => {
                        progress.finish(index, part_length(&t, index));
                        t.done[index] = true;
                        t.confirmed_requests += 1;
                        t.completed = progress.live().min(t.size);
                        save(app, &t)?;
                    }
                    Some(Err(error)) => return Err(error),
                    None => break,
                }
            }
        }
    }
    check_local(&t)?;
    t.status = "merging".into();
    t.completed = confirmed_size(&t);
    t.speed = 0;
    save(app, &t)?;
    let remote = if pre.complete {
        session
            .drive_meta(std::slice::from_ref(&t.remote_path))
            .await?
            .into_iter()
            .next()
            .ok_or("上传完成但未查到文件")?
    } else {
        session
            .upload_finish(&identity, &t.remote_path, t.size, &t.hashes, &t.upload_id)
            .await?
    };
    if remote.size != t.size || remote.path != t.remote_path {
        return Err("云端文件信息与上传任务不一致，请检查目标目录".into());
    }
    t.remote_file = Some(remote);
    t.status = "complete".into();
    t.completed = t.size;
    t.upload_id.clear();
    save(app, &t)?;
    Ok(())
}

async fn upload_one(
    session: &Session,
    token: &str,
    hosts: &Arc<Vec<String>>,
    task: &UploadRecord,
    index: usize,
    progress: Arc<UploadRunProgress>,
) -> Result<(), String> {
    if hosts.is_empty() {
        return Err("百度上传节点不可用".into());
    }
    let session = session.clone();
    let token = token.to_string();
    let hosts = hosts.clone();
    let local_path = PathBuf::from(&task.local_path);
    let remote_path = task.remote_path.clone();
    let upload_id = task.upload_id.clone();
    let block_size = task.block_size.max(1);
    let size = task.size;
    upload_one_with(task, index, Duration::from_secs(1), move |attempt| {
        let session = session.clone();
        let token = token.clone();
        let hosts = hosts.clone();
        let local_path = local_path.clone();
        let remote_path = remote_path.clone();
        let upload_id = upload_id.clone();
        let progress = progress.clone();
        let host = hosts[(index + attempt) % hosts.len()].clone();
        async move {
            progress.reset(index);
            let offset = index as u64 * block_size;
            let length = size.saturating_sub(offset).min(block_size);
            let body = file_range_body(local_path, offset, length, progress, index);
            session
                .upload_part(
                    &token,
                    &host,
                    &remote_path,
                    &upload_id,
                    index,
                    offset,
                    body,
                    length,
                )
                .await
        }
    })
    .await
}

async fn upload_one_with<F, Fut>(
    task: &UploadRecord,
    index: usize,
    retry_delay: Duration,
    mut send: F,
) -> Result<(), String>
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    let mut last_error = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            tokio::time::sleep(retry_delay * (1 << (attempt - 1))).await;
        }
        check_local(task)?;
        match send(attempt).await {
            Ok(md5) if md5.eq_ignore_ascii_case(&task.hashes[index]) => return Ok(()),
            Ok(_) => last_error = "百度返回的分片校验值不匹配".into(),
            Err(e) => last_error = e,
        }
    }
    Err(format!("第 {} 个分片上传失败：{last_error}", index + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn fixture(bytes: &[u8]) -> (PathBufGuard, UploadRecord) {
        let path = std::env::temp_dir().join(format!(
            "clouddownloader-upload-test-{}.bin",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, bytes).unwrap();
        let (size, modified_ns) = fingerprint(&path).unwrap();
        let hashes = hash_file(&path, BLOCK_SIZE, &AtomicBool::new(false)).unwrap();
        let record = UploadRecord {
            id: uuid::Uuid::new_v4().to_string(),
            name: "test.bin".into(),
            local_path: path.to_string_lossy().into(),
            remote_path: "/test.bin".into(),
            account_id: "account".into(),
            size,
            block_size: BLOCK_SIZE,
            modified_ns,
            concurrency: 4,
            status: "paused".into(),
            error: String::new(),
            completed: 0,
            speed: 0,
            created_at: now(),
            done: vec![false; hashes.len()],
            hashes,
            upload_id: "session-private".into(),
            remote_file: None,
            confirmed_requests: 0,
        };
        (PathBufGuard(path), record)
    }
    struct PathBufGuard(std::path::PathBuf);
    impl Drop for PathBufGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[tokio::test]
    async fn retry_resends_only_the_failed_slice_and_checks_response_hash() {
        let mut data = vec![37u8; BLOCK_SIZE as usize];
        data.extend_from_slice(b"final slice");
        let (_path, record) = fixture(&data);
        assert_eq!(
            record.hashes[1],
            format!("{:x}", Md5::digest(b"final slice"))
        );
        let expected_hash = record.hashes[1].clone();
        let calls = AtomicUsize::new(0);
        upload_one_with(&record, 1, Duration::ZERO, |_attempt| {
            let attempt = calls.fetch_add(1, Ordering::SeqCst);
            let expected_hash = expected_hash.clone();
            async move {
                match attempt {
                    0 => Err("transient connection failure".into()),
                    1 => Ok("bad-md5".into()),
                    _ => Ok(expected_hash),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let calls = AtomicUsize::new(0);
        assert!(upload_one_with(&record, 1, Duration::ZERO, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err("offline".into()) }
        })
        .await
        .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn refuses_changed_source_before_resending_or_resuming() {
        let (path, record) = fixture(b"original");
        let calls = AtomicUsize::new(0);
        let result = upload_one_with(&record, 0, Duration::ZERO, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            std::fs::write(&path.0, b"modified and larger").unwrap();
            async { Err("transient".into()) }
        })
        .await;
        assert!(result.unwrap_err().contains("本地文件已修改"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn streaming_multipart_keeps_content_length_and_payload() {
        use reqwest::multipart::{Form, Part};
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = None;
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos);
                        let headers = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                        content_length = headers.lines().find_map(|line| {
                            line.strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        });
                    }
                }
                if let (Some(pos), Some(length)) = (header_end, content_length) {
                    if buf.len() >= pos + 4 + length {
                        break;
                    }
                }
            }
            let pos = header_end.unwrap();
            let headers = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
            let body = buf[pos + 4..].to_vec();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
            (headers, body)
        });
        let path = std::env::temp_dir().join(format!(
            "clouddownloader-stream-test-{}.bin",
            uuid::Uuid::new_v4()
        ));
        let payload = b"streaming upload body";
        std::fs::write(&path, payload).unwrap();
        let progress = Arc::new(UploadRunProgress::new(1, 0));
        let body = file_range_body(path.clone(), 0, payload.len() as u64, progress.clone(), 0);
        let part = Part::stream_with_length(body, payload.len() as u64)
            .file_name("blob")
            .mime_str("application/octet-stream")
            .unwrap();
        let result = reqwest::Client::new()
            .post(format!("http://{address}/upload"))
            .multipart(Form::new().part("file", part))
            .send()
            .await
            .unwrap();
        assert!(result.status().is_success());
        let (headers, received) = server.await.unwrap();
        assert!(headers.contains("content-length:"));
        assert!(!headers.contains("transfer-encoding: chunked"));
        let body_text = String::from_utf8_lossy(&received);
        assert!(body_text.contains("name=\"file\""));
        assert!(body_text.contains("streaming upload body"));
        assert_eq!(progress.live(), payload.len() as u64);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn adaptive_blocks_and_legacy_records_stay_compatible() {
        assert_eq!(adaptive_block_size(8 * 1024 * 1024), BLOCK_SIZE);
        assert_eq!(
            adaptive_block_size(8 * 1024 * 1024 * 1024),
            MEDIUM_BLOCK_SIZE
        );
        assert_eq!(
            adaptive_block_size(32 * 1024 * 1024 * 1024),
            LARGE_BLOCK_SIZE
        );
        assert_eq!(block_count(0, BLOCK_SIZE), 1);
        assert_eq!(block_count(BLOCK_SIZE + 1, BLOCK_SIZE), 2);
        let mut record = fixture(&vec![1u8; (MEDIUM_BLOCK_SIZE + 17) as usize]).1;
        record.block_size = MEDIUM_BLOCK_SIZE;
        record.done = vec![true, false];
        assert_eq!(confirmed_size(&record), MEDIUM_BLOCK_SIZE);
        let legacy: UploadRecord = serde_json::from_value(serde_json::json!({
            "id": "legacy", "name": "old.bin", "localPath": "C:/old.bin",
            "remotePath": "/old.bin", "accountId": "a", "size": 8,
            "modifiedNs": "1", "concurrency": 4, "status": "paused",
            "error": "", "completed": 0, "speed": 0, "createdAt": 1
        }))
        .unwrap();
        assert_eq!(legacy.block_size, BLOCK_SIZE);
    }

    #[test]
    fn checkpoints_survive_reopen_and_private_fields_stay_out_of_ui() {
        let mut data = vec![4; BLOCK_SIZE as usize];
        data.extend_from_slice(b"tail");
        let (_path, mut record) = fixture(&data);
        record.done[0] = true;
        record.completed = confirmed_size(&record);
        let db_path = std::env::temp_dir().join(format!(
            "clouddownloader-upload-test-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        {
            let store = crate::store::Store::open(&db_path).unwrap();
            store.save_upload(&record).unwrap();
        }
        {
            let store = crate::store::Store::open(&db_path).unwrap();
            let resumed = store.uploads().unwrap().remove(0);
            assert_eq!(resumed.upload_id, record.upload_id);
            assert_eq!(resumed.done, vec![true, false]);
            assert_eq!(resumed.completed, BLOCK_SIZE);
            assert_eq!(resumed.block_size, BLOCK_SIZE);
            assert_eq!(resumed.hashes, record.hashes);
            let view = serde_json::to_string(&UploadView::from(resumed)).unwrap();
            assert!(!view.contains("session-private"));
            assert!(!view.contains(&record.hashes[0]));
        }
        std::fs::remove_file(db_path).unwrap();
        let (_path, empty) = fixture(&[]);
        assert_eq!(empty.hashes, vec!["d41d8cd98f00b204e9800998ecf8427e"]);
    }
}
