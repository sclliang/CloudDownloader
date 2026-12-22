//! Opt-in development verification. Does not export browser credentials.
use crate::{drive_commands, model::*, session, AppState};
use md5::Digest;
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
use tauri::Manager;

#[path = "verification_downloads.rs"]
mod downloads;

pub(crate) fn download_diagnostic(stage: &str, data: Value) {
    if std::env::args().any(|arg| arg == "--verify-download-optimizations") {
        let _ = std::fs::write(
            downloads::directory().join(format!("{stage}.json")),
            serde_json::to_vec_pretty(&data).unwrap(),
        );
    }
}

pub fn database_path(normal: PathBuf) -> Result<PathBuf, String> {
    if std::env::args().any(|arg| {
        matches!(
            arg.as_str(),
            "--verify-download-optimizations"
                | "--verify-baidu-download-probe"
                | "--verify-baidu-throughput"
                | "--verify-baidu-upload-throughput"
                | "--verify-baidu-speed-probe"
        )
    }) {
        std::fs::create_dir_all(downloads::directory()).map_err(|e| e.to_string())?;
        Ok(downloads::directory().join("tasks.sqlite3"))
    } else {
        Ok(normal)
    }
}

pub fn start(app: tauri::AppHandle, mode: String) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let result = if matches!(
            mode.as_str(),
            "--verify-pan115-cache-seed" | "--verify-pan115-cache-restore"
        ) {
            pan115_cookie_fixture(&app, mode.ends_with("restore")).await
        } else if mode == "--verify-pan115-session" {
            pan115_session_probe(&app).await
        } else if mode == "--verify-download-optimizations" {
            downloads::run(&app).await
        } else if mode == "--verify-cloud-diagnostics" {
            async {
                let session = session::connect(&app, Provider::C139).await?;
                session.c139_diagnostics().await
            }
            .await
        } else if mode == "--verify-baidu-probe" {
            async {
            let session = session::connect(&app, Provider::Baidu).await?;
            let listing = session.drive_list("/", 1, "").await?;
            Ok::<_, String>(json!({ "rootCount": listing.files.len(), "hasMore": listing.has_more, "authenticated": !listing.account_id.is_empty() }))
        }.await
        } else if mode == "--verify-baidu-download-probe" {
            download_probe(&app).await
        } else if mode == "--verify-baidu-throughput" {
            downloads::baidu_throughput(&app).await
        } else if mode == "--verify-baidu-upload-throughput" {
            upload_throughput(&app).await
        } else if mode == "--verify-baidu-speed-probe" {
            baidu_speed_probe(&app).await
        } else if mode == "--verify-baidu-checks" {
            extra_checks(&app).await
        } else if mode == "--verify-baidu-permanent-share" {
            permanent_share_check(&app).await
        } else {
            smoke(&app, mode == "--verify-baidu-resume").await
        };
        let dir = output_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            dir.join(if mode == "--verify-download-optimizations" {
                "download-optimizations.json"
            } else if mode == "--verify-pan115-session" {
                "pan115-session-probe.json"
            } else if mode == "--verify-pan115-cache-seed" {
                "pan115-cache-seed.json"
            } else if mode == "--verify-pan115-cache-restore" {
                "pan115-cache-restore.json"
            } else if mode == "--verify-cloud-diagnostics" {
                "cloud-diagnostics.json"
            } else if mode == "--verify-baidu-download-probe" {
                "baidu-download-probe.json"
            } else if mode == "--verify-baidu-throughput" {
                "baidu-throughput.json"
            } else if mode == "--verify-baidu-upload-throughput" {
                "baidu-upload-throughput.json"
            } else if mode == "--verify-baidu-speed-probe" {
                "baidu-speed-probe.json"
            } else if mode == "--verify-baidu-permanent-share" {
                "baidu-permanent-share.json"
            } else if mode == "--verify-baidu-checks" {
                "baidu-checks.json"
            } else if mode == "--verify-baidu-probe" {
                "baidu-probe.json"
            } else if mode == "--verify-baidu-resume" {
                "baidu-resume.json"
            } else {
                "baidu-smoke.json"
            }),
            serde_json::to_vec_pretty(&result).unwrap(),
        );
        if mode != "--verify-baidu-probe" {
            app.exit(if result.is_ok() { 0 } else { 1 });
        }
    });
}

// Only names/attributes and authentication success are reported, never values.
async fn pan115_session_probe(app: &tauri::AppHandle) -> Result<Value, String> {
    let path = app
        .path()
        .app_data_dir()
        .map_err(|_| "资料目录无效")?
        .join("pan115-session.dat");
    let saved_before = crate::pan115_session::load(&path)?.len();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let workers = (0..3)
        .map(|_| {
            let app = app.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                tauri::async_runtime::block_on(session::connect(&app, Provider::Pan115))
            })
        })
        .collect::<Vec<_>>();
    let mut sessions = Vec::new();
    let mut connection_errors = Vec::new();
    for worker in workers {
        match worker.join().map_err(|_| "并发会话验证线程失败")? {
            Ok(session) => sessions.push(session),
            Err(error) => connection_errors.push(error),
        }
    }
    let mut authentication_results = Vec::new();
    for session in &sessions {
        authentication_results.push(session.account().await.is_ok());
    }
    let window = app
        .get_webview_window("pan115-login")
        .ok_or("登录窗口未创建")?;
    let cookies = window
        .cookies_for_url("https://115.com/".parse().unwrap())
        .map_err(|_| "无法读取测试会话")?;
    let fields = cookies.iter().filter(|c| crate::pan115_session::COOKIE_NAMES.contains(&c.name())).map(|c| json!({"name":c.name(),"domain":c.domain(),"secure":c.secure(),"httpOnly":c.http_only(),"expires":c.expires_datetime().map(|v|v.unix_timestamp()),"valueBytes":c.value().len()})).collect::<Vec<_>>();
    let all = window.cookies().map_err(|_| "无法枚举测试会话")?;
    Ok(
        json!({"savedBefore":saved_before,"savedAfter":crate::pan115_session::load(&path)?.len(),"browser":fields,"allLoginCookies":all.iter().filter(|c| crate::pan115_session::COOKIE_NAMES.contains(&c.name())).count(),"authenticationResults":authentication_results,"connectionErrors":connection_errors}),
    )
}

// Synthetic session cookies in fresh isolated browser profiles. No navigation
// to the provider and no use of the user's actual 115 profile or credentials.
async fn pan115_cookie_fixture(app: &tauri::AppHandle, restoring: bool) -> Result<Value, String> {
    use tauri::webview::cookie::{Cookie, SameSite};
    use tauri::{WebviewUrl, WebviewWindowBuilder};
    let folder = output_dir().join("pan115-cookie-fixture");
    std::fs::create_dir_all(&folder).map_err(|_| "无法创建登录恢复测试目录")?;
    let cache = folder.join("session.dat");
    let window = WebviewWindowBuilder::new(
        app,
        "pan115-cookie-fixture",
        WebviewUrl::External("about:blank".parse().unwrap()),
    )
    .visible(false)
    .data_directory(folder.join(format!("profile-{}", uuid::Uuid::new_v4())))
    .build()
    .map_err(|_| "无法创建登录恢复测试窗口")?;
    let origin: url::Url = "https://115.com/".parse().unwrap();
    let before = window
        .cookies_for_url(origin.clone())
        .map_err(|_| "无法读取测试会话")?
        .len();
    if before != 0 {
        return Err("测试浏览器资料应为空".into());
    }
    let cookies = if restoring {
        crate::pan115_session::load(&cache)?
    } else {
        ["UID", "SEID"]
            .into_iter()
            .map(|name| {
                Cookie::build((name, format!("synthetic-{name}-session")))
                    .domain(".115.com")
                    .path("/")
                    .secure(true)
                    .http_only(true)
                    .same_site(SameSite::Lax)
                    .build()
            })
            .collect()
    };
    crate::pan115_session::restore(&window, cookies)?;
    let after = window
        .cookies_for_url(origin)
        .map_err(|_| "无法读取恢复后的测试会话")?;
    let api = window
        .cookies_for_url("https://proapi.115.com/".parse().unwrap())
        .map_err(|_| "无法读取测试 API 会话")?;
    if after.len() != 2
        || api.len() != 2
        || after.iter().any(|cookie| {
            cookie.value() != format!("synthetic-{}-session", cookie.name())
                || cookie.expires_datetime().is_some()
                || cookie.http_only() != Some(true)
        })
    {
        return Err("115 测试会话属性或子域恢复失败".into());
    }
    if !restoring {
        crate::pan115_session::save(&cache, after)?;
    }
    let bytes = std::fs::read(&cache).map_err(|_| "无法读取加密测试资料")?;
    let encrypted = !bytes
        .windows(b"synthetic".len())
        .any(|part| part == b"synthetic");
    if !encrypted {
        return Err("登录测试资料未加密".into());
    }
    Ok(
        json!({"restoring":restoring,"emptyBrowserBeforeRestore":true,"restoredCookies":2,"apiSubdomainCookies":api.len(),"httpOnlySessionAttributesPreserved":true,"encryptedAtRest":true,"actualProviderLoginAttempted":false}),
    )
}

fn output_dir() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.verification")
}

async fn upload_throughput(app: &tauri::AppHandle) -> Result<Value, String> {
    use std::io::Write;
    let dir = output_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let window = app
        .get_webview_window("main")
        .ok_or("main window missing")?;
    let session = session::connect(app, Provider::Baidu).await?;
    let identity = session.baidu_identity(None).await?;
    let concurrency = std::env::var("CLOUD_VERIFY_BAIDU_UPLOAD_CONCURRENCY")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(crate::upload::DEFAULT_PER_FILE_CONCURRENCY);
    if !crate::upload::valid_concurrency(concurrency) {
        return Err("上传测速并发只能选择 1、2、4、8、16 或 32".into());
    }
    let suffix = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let abort_after_secs = std::env::var("CLOUD_VERIFY_BAIDU_UPLOAD_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| (1..=120).contains(value));
    let remote_dir = if abort_after_secs.is_some() {
        "/".to_string()
    } else {
        format!("/CloudDownloader-测速-{suffix}")
    };
    if abort_after_secs.is_none() {
        drive_commands::drive_mkdir(
            window.clone(),
            app.clone(),
            identity.account_id.clone(),
            "/".into(),
            remote_dir.trim_start_matches('/').into(),
        )
        .await?;
    }
    let local_path = if let Some(path) = std::env::var_os("CLOUD_VERIFY_BAIDU_UPLOAD_FILE") {
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Err("上传测速文件不存在".into());
        }
        path
    } else {
        let megabytes = std::env::var("CLOUD_VERIFY_BAIDU_UPLOAD_MB")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| (1..=8192).contains(value))
            .unwrap_or(192);
        let path = dir.join(format!("upload-benchmark-{suffix}.bin"));
        let target = megabytes * 1024 * 1024;
        let mut file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut state =
            u64::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..8].try_into().unwrap());
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut written = 0u64;
        while written < target {
            for chunk in buffer.chunks_exact_mut(8) {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                chunk.copy_from_slice(&state.to_le_bytes());
            }
            let take = (target - written).min(buffer.len() as u64) as usize;
            file.write_all(&buffer[..take]).map_err(|e| e.to_string())?;
            written += take as u64;
        }
        path
    };
    let csv_path = dir.join("upload-throughput-samples.csv");
    let mut log = std::fs::File::create(&csv_path).map_err(|e| e.to_string())?;
    writeln!(
        log,
        "elapsed_ms,status,completed,bytes_per_sec,completed_parts,total_parts"
    )
    .map_err(|e| e.to_string())?;
    let tasks = drive_commands::upload_enqueue(
        window.clone(),
        app.clone(),
        app.state(),
        identity.account_id,
        remote_dir.clone(),
        vec![local_path.to_string_lossy().into()],
        concurrency,
    )
    .await?;
    let id = tasks.first().ok_or("未创建上传测试任务")?.id.clone();
    let start = std::time::Instant::now();
    let mut active_started: Option<std::time::Instant> = None;
    let mut sample_speeds = Vec::new();
    let mut peak_speed = 0u64;
    let mut pausing = false;
    loop {
        let task = app
            .state::<AppState>()
            .store
            .lock()
            .unwrap()
            .uploads()?
            .into_iter()
            .find(|task| task.id == id)
            .ok_or("上传任务缺失")?;
        if task.status == "active" {
            if active_started.is_none() {
                active_started = Some(std::time::Instant::now());
            }
            peak_speed = peak_speed.max(task.speed);
            sample_speeds.push(task.speed);
            if let Some(seconds) = abort_after_secs {
                if !pausing
                    && active_started
                        .map(|started| started.elapsed() >= Duration::from_secs(seconds))
                        .unwrap_or(false)
                {
                    drive_commands::upload_action(
                        window.clone(),
                        app.clone(),
                        app.state(),
                        id.clone(),
                        "pause".into(),
                    )
                    .await?;
                    pausing = true;
                }
            }
        }
        let _ = writeln!(
            log,
            "{},{},{},{},{},{}",
            start.elapsed().as_millis(),
            task.status,
            task.completed,
            task.speed,
            task.done.iter().filter(|done| **done).count(),
            task.hashes.len()
        );
        let _ = log.flush();
        let summary = |aborted: bool, task: &crate::upload::UploadRecord| {
            let average = if sample_speeds.is_empty() {
                0.0
            } else {
                sample_speeds.iter().sum::<u64>() as f64
                    / sample_speeds.len() as f64
                    / (1024.0 * 1024.0)
            };
            json!({
                "ok": true,
                "aborted": aborted,
                "bytes": task.size,
                "confirmedBytes": task.completed,
                "elapsedMs": start.elapsed().as_millis(),
                "sampledSeconds": sample_speeds.len(),
                "averageMiBPerSec": average,
                "peakMiBPerSec": peak_speed as f64 / (1024.0 * 1024.0),
                "lastMiBPerSec": sample_speeds.last().copied().unwrap_or(0) as f64 / (1024.0 * 1024.0),
                "blockSize": task.block_size,
                "concurrency": task.concurrency,
                "completedParts": task.done.iter().filter(|done| **done).count(),
                "totalParts": task.hashes.len(),
                "hostMode": std::env::var("CLOUD_VERIFY_BAIDU_HOST_MODE").unwrap_or_else(|_| "discover".into()),
                "field": std::env::var("CLOUD_VERIFY_BAIDU_UPLOAD_FIELD").unwrap_or_else(|_| "file".into()),
                "vip": std::env::var("CLOUD_VERIFY_BAIDU_UPLOAD_VIP").unwrap_or_else(|_| "1".into()),
                "localFile": local_path.to_string_lossy(),
                "remoteDir": remote_dir,
                "samplesCsv": csv_path
            })
        };
        match task.status.as_str() {
            "complete" => return Ok(summary(false, &task)),
            "error" => return Err(format!("上传测速失败：{}", task.error)),
            "paused" | "cancelled" if pausing => return Ok(summary(true, &task)),
            "paused" | "cancelled" => return Err("上传测速已停止".into()),
            _ => {}
        }
        if start.elapsed() > Duration::from_secs(7200) {
            if !pausing {
                let _ = drive_commands::upload_action(
                    window.clone(),
                    app.clone(),
                    app.state(),
                    id.clone(),
                    "pause".into(),
                )
                .await;
            }
            return Err("上传测速超时".into());
        }
        tokio::time::sleep(Duration::from_millis(if pausing { 200 } else { 1000 })).await;
    }
}
fn record_step(step: &str) {
    let _ = std::fs::write(output_dir().join("current-step.txt"), step);
}

const NETDISK_PROBE_AGENT: &str =
    "netdisk;P2SP;3.0.0.8;netdisk;11.12.3;ANG-AN00;android-android;10.0;JSbridge4.4.0;jointBridge;1.1.0;";

async fn speed_variant_urls(
    urls: &[String],
    headers: &[String],
    size: u64,
    user_agent: &str,
    cookie: Option<String>,
    connections: usize,
    duration: Duration,
) -> Value {
    use std::sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    };
    if urls.is_empty() {
        return json!({"error": "no URLs"});
    }
    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(client) => client,
        Err(error) => return json!({"error": error.to_string()}),
    };
    let bytes = Arc::new(AtomicU64::new(0));
    let errors = Arc::new(AtomicUsize::new(0));
    let next_offset = Arc::new(AtomicU64::new(0));
    let chunk_size = 1024 * 1024u64;
    let started = std::time::Instant::now();
    let mut tasks = Vec::new();
    for worker in 0..connections {
        let client = client.clone();
        let url = urls[worker % urls.len()].clone();
        let headers = headers.to_vec();
        let user_agent = user_agent.to_string();
        let cookie = cookie.clone();
        let bytes = bytes.clone();
        let errors = errors.clone();
        let next_offset = next_offset.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                let offset = next_offset.fetch_add(chunk_size, Ordering::Relaxed);
                if offset >= size {
                    return;
                }
                let end = (offset + chunk_size - 1).min(size - 1);
                let mut request = client
                    .get(&url)
                    .header("User-Agent", &user_agent)
                    .header("Range", format!("bytes={offset}-{end}"))
                    .header("Accept-Encoding", "identity");
                for header in &headers {
                    if let Some((key, value)) = header.split_once(':') {
                        request = request.header(key.trim(), value.trim());
                    }
                }
                if let Some(cookie) = &cookie {
                    request = request.header("Cookie", cookie);
                }
                match request.send().await {
                    Ok(mut response) if response.status().is_success() => loop {
                        match response.chunk().await {
                            Ok(Some(chunk)) => {
                                bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                            }
                            Ok(None) => break,
                            Err(_) => {
                                errors.fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                        }
                    },
                    Ok(_) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    Err(_) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }));
    }
    tokio::time::sleep(duration).await;
    for task in &tasks {
        task.abort();
    }
    let _ = futures_util::future::join_all(tasks).await;
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    let total = bytes.load(Ordering::Relaxed);
    json!({
        "bytes": total,
        "elapsedMs": started.elapsed().as_millis(),
        "MiBPerSec": total as f64 / elapsed / (1024.0 * 1024.0),
        "connections": connections,
        "urlCount": urls.len(),
        "errors": errors.load(Ordering::Relaxed)
    })
}

async fn speed_variant(
    descriptor: &crate::providers::Download,
    size: u64,
    user_agent: &str,
    cookie: Option<String>,
    connections: usize,
    duration: Duration,
) -> Value {
    speed_variant_urls(
        std::slice::from_ref(&descriptor.url),
        &descriptor.headers,
        size,
        user_agent,
        cookie,
        connections,
        duration,
    )
    .await
}

async fn baidu_locatedownload_probe(
    session: &crate::providers::Session,
    uid: &str,
    path: &str,
    bduss: &str,
) -> Result<Vec<String>, String> {
    use md5::Digest;
    let devuid = format!(
        "{}|0",
        format!("{:x}", md5::Md5::digest(bduss.as_bytes())).to_uppercase()
    );
    let bduss_sha1 = format!("{:x}", sha1::Sha1::digest(bduss.as_bytes()));
    let time = crate::model::now();
    let mut hasher = sha1::Sha1::new();
    hasher.update(bduss_sha1.as_bytes());
    hasher.update(uid.as_bytes());
    hasher.update(b"ebrcUYiuxaZv2XGu7KIYKxUrqfnOfpDF");
    hasher.update(time.to_string().as_bytes());
    hasher.update(devuid.as_bytes());
    let rand = format!("{:x}", hasher.finalize());
    let data: Value = session
        .json(
            session
                .transport
                .client
                .post("https://d.pcs.baidu.com/rest/2.0/pcs/file")
                .header("User-Agent", NETDISK_PROBE_AGENT)
                .header("Referer", "https://pan.baidu.com/disk/main")
                .query(&[
                    ("ant", "1"),
                    ("check_blue", "1"),
                    ("es", "1"),
                    ("esl", "1"),
                    ("app_id", "250528"),
                    ("method", "locatedownload"),
                    ("path", path),
                    ("ver", "4.0"),
                    ("clienttype", "17"),
                    ("channel", "0"),
                    ("apn_id", "1_0"),
                    ("freeisp", "0"),
                    ("queryfree", "0"),
                    ("use", "0"),
                    ("time", &time.to_string()),
                    ("rand", &rand),
                    ("devuid", &devuid),
                    ("cuid", &devuid),
                ]),
        )
        .await?;
    let mut urls = Vec::new();
    if let Some(items) = data["urls"].as_array() {
        for item in items {
            if item["encrypt"].as_i64().unwrap_or(0) == 0 {
                if let Some(url) = item["url"].as_str().filter(|url| !url.is_empty()) {
                    urls.push(url.to_string());
                }
            }
        }
    }
    Ok(urls)
}

async fn baidu_speed_probe(app: &tauri::AppHandle) -> Result<Value, String> {
    use reqwest::cookie::CookieStore;
    let session = session::connect(app, Provider::Baidu).await?;
    let identity = session.baidu_identity(None).await?;
    let wanted = std::env::var("CLOUD_VERIFY_DOWNLOAD_NAME").ok();
    let listing = session.drive_list("/", 1, "").await?;
    let file = listing
        .files
        .into_iter()
        .filter(|file| {
            !file.is_dir
                && file.size > 64 * 1024 * 1024
                && wanted.as_deref().is_none_or(|name| file.name == name)
        })
        .max_by_key(|file| file.size)
        .ok_or("未找到用于测速的百度大文件")?;
    let source = OwnSource {
        account_id: identity.account_id.clone(),
        file: file.clone(),
    };
    let descriptor = session.drive_download(&source).await?;
    let cookie_url: url::Url = "https://pan.baidu.com/".parse().unwrap();
    let cookie_header = session
        .transport
        .jar
        .cookies(&cookie_url)
        .and_then(|value| value.to_str().ok().map(String::from));
    let cookies = cookie_header.clone();
    let bduss = cookie_header
        .as_deref()
        .unwrap_or_default()
        .split(';')
        .filter_map(|part| part.trim().strip_prefix("BDUSS="))
        .next()
        .unwrap_or_default()
        .to_string();
    let locatedownload = if bduss.is_empty() {
        json!({"error": "BDUSS cookie missing"})
    } else {
        match baidu_locatedownload_probe(&session, &identity.account_id, &file.path, &bduss).await {
            Ok(urls) => {
                let hosts: Vec<_> = urls
                    .iter()
                    .filter_map(|url| {
                        url::Url::parse(url)
                            .ok()
                            .and_then(|url| url.host_str().map(String::from))
                    })
                    .collect();
                let schemes: Vec<_> = urls
                    .iter()
                    .filter_map(|url| {
                        url::Url::parse(url)
                            .ok()
                            .map(|url| url.scheme().to_string())
                    })
                    .collect();
                let https_urls: Vec<String> = urls
                    .iter()
                    .filter(|url| url.starts_with("https://"))
                    .cloned()
                    .collect();
                let http_urls: Vec<String> = urls
                    .iter()
                    .filter(|url| url.starts_with("http://"))
                    .cloned()
                    .collect();
                let headers = vec!["Referer: https://pan.baidu.com/".to_string()];
                let single = if let Some(url) = https_urls.first() {
                    json!(
                        speed_variant_urls(
                            std::slice::from_ref(url),
                            &headers,
                            file.size,
                            NETDISK_PROBE_AGENT,
                            None,
                            32,
                            Duration::from_secs(6),
                        )
                        .await
                    )
                } else {
                    Value::Null
                };
                let multi = if https_urls.is_empty() {
                    Value::Null
                } else {
                    json!(
                        speed_variant_urls(
                            &https_urls,
                            &headers,
                            file.size,
                            NETDISK_PROBE_AGENT,
                            None,
                            48,
                            Duration::from_secs(6),
                        )
                        .await
                    )
                };
                let http_single = if let Some(url) = http_urls.first() {
                    json!(
                        speed_variant_urls(
                            std::slice::from_ref(url),
                            &headers,
                            file.size,
                            NETDISK_PROBE_AGENT,
                            None,
                            32,
                            Duration::from_secs(6),
                        )
                        .await
                    )
                } else {
                    Value::Null
                };
                let http_multi = if http_urls.is_empty() {
                    Value::Null
                } else {
                    json!(
                        speed_variant_urls(
                            &http_urls,
                            &headers,
                            file.size,
                            NETDISK_PROBE_AGENT,
                            None,
                            48,
                            Duration::from_secs(6),
                        )
                        .await
                    )
                };
                json!({
                    "urlCount": urls.len(),
                    "hosts": hosts,
                    "schemes": schemes,
                    "single": single,
                    "multi48": multi,
                    "httpSingle32": http_single,
                    "httpMulti48": http_multi
                })
            }
            Err(error) => json!({"error": error}),
        }
    };
    let upload_hosts = session.baidu_upload_hosts().await;
    let locate = session
        .json(
            session
                .transport
                .client
                .get("https://d.pcs.baidu.com/rest/2.0/pcs/file")
                .timeout(Duration::from_secs(8))
                .header("Referer", "https://pan.baidu.com/disk/main")
                .query(&[
                    ("method", "locateupload"),
                    ("upload_version", "2.0"),
                    ("app_id", "250528"),
                    ("channel", "chunlei"),
                    ("clienttype", "0"),
                    ("web", "1"),
                ]),
        )
        .await
        .ok()
        .map(|data| {
            json!({
                "errno": data.get("errno"),
                "servers": data["servers"].as_array().map(|items| items.len()),
                "server": data["server"].as_array().map(|items| items.len()),
                "host": data.get("host").is_some()
            })
        });
    let duration = Duration::from_secs(6);
    let mut variants = serde_json::Map::new();
    for (label, agent, cookie, connections) in [
        ("pan-16", "pan.baidu.com", None, 16usize),
        ("pan-32", "pan.baidu.com", None, 32),
        ("netdisk-32", NETDISK_PROBE_AGENT, None, 32),
        (
            "netdisk-cookie-32",
            NETDISK_PROBE_AGENT,
            cookies.clone(),
            32,
        ),
    ] {
        variants.insert(
            label.into(),
            speed_variant(&descriptor, file.size, agent, cookie, connections, duration).await,
        );
    }
    Ok(json!({
        "file": file.name,
        "size": file.size,
        "resolvedHost": url::Url::parse(&descriptor.url).ok().and_then(|url| url.host_str().map(String::from)),
        "hasCookies": cookies.is_some(),
        "uploadHostCount": upload_hosts.len(),
        "uploadHosts": upload_hosts,
        "locateUploadResponse": locate,
        "locateDownload": locatedownload,
        "variants": variants
    }))
}

// Read-only cloud verification; the optional engine check uses an isolated local
// directory and does not insert, edit, or delete user task records.
async fn download_probe(app: &tauri::AppHandle) -> Result<Value, String> {
    let session = session::connect(app, Provider::Baidu).await?;
    let source = if std::env::var_os("CLOUD_VERIFY_BAIDU_SOURCE").is_some() {
        downloads::baidu_source()?
    } else {
        let name = std::env::var("CLOUD_VERIFY_DOWNLOAD_NAME")
            .map_err(|_| "Set CLOUD_VERIFY_DOWNLOAD_NAME to the explicitly requested file")?;
        let listing = session.drive_list("/", 1, &name).await?;
        let mut files = listing
            .files
            .into_iter()
            .filter(|f| !f.is_dir && f.name == name);
        let file = files.next().ok_or("No matching file")?;
        if files.next().is_some() {
            return Err("Expected a unique matching file".into());
        }
        OwnSource {
            account_id: listing.account_id,
            file,
        }
    };
    if source.file.size < 1024 {
        return Err("Probe requires at least 1024 bytes".into());
    }
    let descriptor = session.drive_download(&source).await?;
    let mut offsets = vec![0];
    if source.file.size > (1_u64 << 32) + 1024 {
        offsets.push(1_u64 << 32);
    }
    offsets.push(source.file.size - 1024);
    let mut ranges = Vec::new();
    for offset in offsets {
        ranges
            .push(download_range_probe(&session, &descriptor.url, source.file.size, offset).await?);
    }
    let engine = if std::env::var("CLOUD_VERIFY_DOWNLOAD_ENGINE").as_deref() == Ok("1") {
        Some(download_engine_probe(&session, &source).await?)
    } else {
        None
    };
    Ok(json!({"name":source.file.name,"size":source.file.size,"ranges":ranges,"engine":engine}))
}

async fn download_range_probe(
    session: &crate::providers::Session,
    address: &str,
    size: u64,
    offset: u64,
) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| e.to_string())?;
    let mut current = url::Url::parse(address).map_err(|_| "Invalid download URL")?;
    let end = offset + 1023;
    let expected = format!("bytes {offset}-{end}/{size}");
    let mut hops = Vec::new();
    for _ in 0..8 {
        // Validate each redirect and select cookies for that destination's domain.
        let descriptor = session.download_descriptor(current.to_string())?;
        let mut request = client
            .get(current.clone())
            .header("User-Agent", descriptor.user_agent)
            .header("Range", format!("bytes={offset}-{end}"))
            .header("Accept-Encoding", "identity");
        for header in &descriptor.headers {
            if let Some((key, value)) = header.split_once(':') {
                request = request.header(key.trim(), value.trim());
            }
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| "Download probe connection failed")?;
        let status = response.status();
        hops.push(json!({"host":current.host_str(),"status":status.as_u16(),
            "http":format!("{:?}", response.version()),"length":response.content_length()}));
        if status.is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or("Redirect without location")?;
            current = current.join(location).map_err(|_| "Invalid redirect")?;
            continue;
        }
        let content_range = response
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if status.as_u16() != 206 || content_range != expected {
            return Err(format!(
                "Range probe failed at {offset}: HTTP {}, range {content_range}",
                status.as_u16()
            ));
        }
        let mut bytes = 0;
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            format!(
                "Range body failed after {bytes} bytes at {offset}; timeout={}; route={}",
                error.is_timeout(),
                json!(hops)
            )
        })? {
            bytes += chunk.len();
            if bytes > 1024 {
                return Err("Range response exceeded requested length".into());
            }
        }
        if bytes != 1024 {
            return Err("Range response was incomplete".into());
        }
        return Ok(json!({"offset":offset,"contentRange":content_range,"bytes":bytes,"hops":hops}));
    }
    Err("Too many download redirects".into())
}

async fn download_engine_probe(
    session: &crate::providers::Session,
    source: &OwnSource,
) -> Result<Value, String> {
    let directory = output_dir().join(format!("download-probe-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let mut engine = Some(crate::engine::Engine::start()?);
    let result = async {
        let rpc = engine.as_ref().unwrap().rpc.clone();
        engine_probe_ready(&rpc).await?;
        // Bound network and disk usage. HTTP range probes separately verify >4 GiB
        // and EOF offsets; here the real engine verifies startup and checkpoint reuse.
        let first = session.drive_download(source).await?;
        let gid = rpc
            .add(
                &first.url,
                &directory.to_string_lossy(),
                "sample.bin",
                &first.headers,
                &first.user_agent,
            )
            .await?;
        engine_probe_progress(&rpc, &gid, source.file.size, 1024 * 1024).await?;
        rpc.call("aria2.forcePause", vec![json!(gid)]).await?;
        let mut paused = 0;
        for _ in 0..40 {
            let value = rpc
                .call(
                    "aria2.tellStatus",
                    vec![json!(gid), json!(["status", "completedLength"])],
                )
                .await?;
            if value["status"] == "paused" {
                paused = value["completedLength"]
                    .as_str()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if paused == 0 {
            return Err("Engine did not pause".to_string());
        }
        drop(engine.take());
        if !directory.join("sample.bin.aria2").is_file() {
            return Err("Resume checkpoint missing".into());
        }
        engine = Some(crate::engine::Engine::start()?);
        let rpc = engine.as_ref().unwrap().rpc.clone();
        engine_probe_ready(&rpc).await?;
        let fresh = session.drive_download(source).await?;
        let resumed = rpc
            .add(
                &fresh.url,
                &directory.to_string_lossy(),
                "sample.bin",
                &fresh.headers,
                &fresh.user_agent,
            )
            .await?;
        let progress =
            engine_probe_progress(&rpc, &resumed, source.file.size, paused + 1024 * 1024).await?;
        rpc.call("aria2.forcePause", vec![json!(resumed)]).await?;
        Ok::<_, String>(json!({"totalLength":source.file.size,"pausedBytes":paused,
            "resumedBytes":progress,"refreshedLink":true,"engineRestarted":true,"temporaryTaskOnly":true}))
    }
    .await;
    drop(engine);
    // This fresh UUID directory belongs only to this opt-in probe.
    let directory = directory.canonicalize().map_err(|e| e.to_string())?;
    let root = output_dir().canonicalize().map_err(|e| e.to_string())?;
    if directory.parent() != Some(root.as_path()) {
        return Err("Probe cleanup target is outside the verification directory".into());
    }
    std::fs::remove_dir_all(&directory).map_err(|e| format!("Probe cleanup failed: {e}"))?;
    result
}

async fn engine_probe_ready(rpc: &crate::engine::Rpc) -> Result<(), String> {
    for _ in 0..50 {
        if rpc.call("aria2.getVersion", vec![]).await.is_ok() {
            rpc.call(
                "aria2.changeGlobalOption",
                vec![json!({
                    "split":"1","max-connection-per-server":"1","max-download-limit":"1M"
                })],
            )
            .await?;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("Probe engine did not start".into())
}

async fn engine_probe_progress(
    rpc: &crate::engine::Rpc,
    gid: &str,
    size: u64,
    minimum: u64,
) -> Result<u64, String> {
    for _ in 0..240 {
        let value = rpc
            .call(
                "aria2.tellStatus",
                vec![
                    json!(gid),
                    json!([
                        "status",
                        "totalLength",
                        "completedLength",
                        "errorCode",
                        "errorMessage"
                    ]),
                ],
            )
            .await?;
        if value["status"] == "error" {
            return Err(crate::download_errors::message(
                value["errorCode"].as_str().unwrap_or_default(),
                value["errorMessage"].as_str().unwrap_or_default(),
                false,
            ));
        }
        let total = value["totalLength"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let completed = value["completedLength"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        if total != 0 && total != size {
            return Err("Engine total size differs".into());
        }
        if completed >= minimum {
            return Ok(completed);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err("Engine transfer timed out".into())
}

async fn permanent_share_check(app: &tauri::AppHandle) -> Result<Value, String> {
    // Reuse only the synthetic file from the opt-in upload verification.
    let fixture: Value = serde_json::from_slice(
        &std::fs::read(output_dir().join("baidu-run.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let upload = app
        .state::<AppState>()
        .store
        .lock()
        .unwrap()
        .uploads()?
        .into_iter()
        .find(|t| Some(t.id.as_str()) == fixture["id"].as_str())
        .ok_or("generated upload fixture missing")?;
    let file = upload
        .remote_file
        .ok_or("generated upload fixture incomplete")?;
    let window = app
        .get_webview_window("main")
        .ok_or("main window missing")?;
    let session = session::connect(app, Provider::Baidu).await?;
    let share = drive_commands::drive_share(
        window.clone(),
        app.clone(),
        app.state(),
        upload.account_id,
        vec![file.clone()],
        0,
        "cd26".into(),
    )
    .await?;
    std::fs::write(
        output_dir().join("permanent-fixture-share-id.txt"),
        &share.id,
    )
    .map_err(|e| e.to_string())?;
    let verification = async {
        let link = crate::providers::parse_share(&share.url, &share.password)?;
        let listing = session.list(&link, "0").await?;
        if !listing
            .files
            .iter()
            .any(|f| f.id == file.id && f.size == file.size)
        {
            return Err("permanent share contents differ from fixture".to_string());
        }
        Ok::<_, String>(
            json!({"shareCreated": true, "shareReadable": true, "requestedPeriod": share.period}),
        )
    }
    .await;
    // Cancel our test link even when the verification fails; never touch user shares.
    drive_commands::drive_cancel_share(window, app.clone(), app.state(), share.id.clone()).await?;
    let mut result = verification?;
    let saved = app
        .state::<AppState>()
        .store
        .lock()
        .unwrap()
        .shares()?
        .into_iter()
        .find(|s| s.id == share.id)
        .ok_or("saved fixture share missing")?;
    if saved.period != 0 || !saved.cancelled {
        return Err("permanent share persistence or cancellation mismatch".into());
    }
    result["shareCancelled"] = json!(true);
    result["persistedPeriod"] = json!(saved.period);
    Ok(result)
}

async fn extra_checks(app: &tauri::AppHandle) -> Result<Value, String> {
    let record: Value = serde_json::from_slice(
        &std::fs::read(output_dir().join("baidu-run.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let window = app
        .get_webview_window("main")
        .ok_or("main window missing")?;
    let session = session::connect(app, Provider::Baidu).await?;
    let identity = session.baidu_identity(None).await?;
    let original = app
        .state::<AppState>()
        .store
        .lock()
        .unwrap()
        .uploads()?
        .into_iter()
        .find(|t| t.id == record["id"].as_str().unwrap_or_default())
        .ok_or("fixture task missing")?;
    let remote = original.remote_file.clone().ok_or("fixture incomplete")?;
    record_step("verify account guard and search");
    if session
        .baidu_identity(Some("wrong-account-for-test"))
        .await
        .is_ok()
    {
        return Err("account mismatch was accepted".into());
    }
    let search = session
        .drive_list(record["remoteDir"].as_str().unwrap(), 1, &remote.name)
        .await?;
    if !search.files.iter().any(|f| f.id == remote.id) {
        return Err("search did not find uploaded fixture".into());
    }
    record_step("download through the normal aria2 queue");
    let previous = app
        .state::<AppState>()
        .store
        .lock()
        .unwrap()
        .tasks()?
        .into_iter()
        .find(|t| {
            t.own
                .as_ref()
                .is_some_and(|s| s.file.id == remote.id && s.account_id == identity.account_id)
        });
    let tasks = if let Some(task) = previous {
        vec![task]
    } else {
        drive_commands::drive_enqueue(
            window.clone(),
            app.clone(),
            app.state(),
            identity.account_id.clone(),
            vec![remote.clone()],
        )
        .await?
    };
    let id = &tasks[0].id;
    let mut downloaded = None;
    for _ in 0..300 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let task = app
            .state::<AppState>()
            .store
            .lock()
            .unwrap()
            .tasks()?
            .into_iter()
            .find(|t| &t.id == id)
            .ok_or("download missing")?;
        if task.status == "error" {
            return Err(task.error);
        }
        if task.status == "complete" {
            downloaded = Some(PathBuf::from(task.directory).join(task.name));
            break;
        }
    }
    let downloaded = downloaded.ok_or("aria2 task timeout")?;
    let original_bytes = std::fs::read(&original.local_path).map_err(|e| e.to_string())?;
    if std::fs::read(downloaded).map_err(|e| e.to_string())? != original_bytes {
        return Err("aria2 bytes differ".into());
    }
    record_step("verify same-name protection without overwriting fixture");
    let collision = drive_commands::upload_enqueue(
        window.clone(),
        app.clone(),
        app.state(),
        identity.account_id.clone(),
        record["remoteDir"].as_str().unwrap().into(),
        vec![original.local_path.clone()],
        4,
    )
    .await;
    let collision_rejected = collision.is_err();
    if !collision_rejected {
        return Err("same-name file was accepted into upload queue".into());
    }
    let fresh = session
        .drive_meta(std::slice::from_ref(&remote.path))
        .await?
        .into_iter()
        .next()
        .ok_or("fixture vanished")?;
    if fresh.id != remote.id || fresh.size != remote.size {
        return Err("same-name precreate changed existing file".into());
    }
    record_step("verify server-side final commit conflict protection");
    let guard_path = format!(
        "{}/同名保护-{}.txt",
        record["remoteDir"].as_str().unwrap(),
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    );
    let guard_bytes = b"collision-original".to_vec();
    let guard_hashes = vec![format!("{:x}", md5::Md5::digest(&guard_bytes))];
    let pre = session
        .upload_precreate(
            &identity,
            &guard_path,
            guard_bytes.len() as u64,
            &guard_hashes,
            "",
        )
        .await?;
    if !pre.complete {
        session
            .upload_part(
                &identity.token,
                crate::providers::baidu_drive::BAIDU_UPLOAD_FALLBACK_HOST,
                &guard_path,
                &pre.upload_id,
                0,
                0,
                reqwest::Body::from(guard_bytes.clone()),
                guard_bytes.len() as u64,
            )
            .await?;
        session
            .upload_finish(
                &identity,
                &guard_path,
                guard_bytes.len() as u64,
                &guard_hashes,
                &pre.upload_id,
            )
            .await?;
    }
    let replacement = b"replacement".to_vec();
    let hashes = vec![format!("{:x}", md5::Md5::digest(&replacement))];
    let pre = session
        .upload_precreate(
            &identity,
            &guard_path,
            replacement.len() as u64,
            &hashes,
            "",
        )
        .await;
    if let Ok(pre) = pre {
        if pre.complete {
            return Err("server precreate replaced collision fixture".into());
        }
        session
            .upload_part(
                &identity.token,
                crate::providers::baidu_drive::BAIDU_UPLOAD_FALLBACK_HOST,
                &guard_path,
                &pre.upload_id,
                0,
                0,
                reqwest::Body::from(replacement.clone()),
                replacement.len() as u64,
            )
            .await?;
        if session
            .upload_finish(
                &identity,
                &guard_path,
                replacement.len() as u64,
                &hashes,
                &pre.upload_id,
            )
            .await
            .is_ok()
        {
            return Err("server commit did not reject same-name fixture".into());
        }
    }
    let original_guard = session.drive_meta(&[guard_path]).await?;
    if original_guard[0].size != guard_bytes.len() as u64 {
        return Err("collision fixture was overwritten".into());
    }
    record_step("upload empty and small files concurrently");
    let suffix = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    let empty = output_dir().join(format!("空文件-{suffix}.txt"));
    let small = output_dir().join(format!("中文内容-{suffix}.txt"));
    std::fs::write(&empty, []).map_err(|e| e.to_string())?;
    std::fs::write(&small, "CloudDownloader 上传验证\n").map_err(|e| e.to_string())?;
    let tasks = drive_commands::upload_enqueue(
        window,
        app.clone(),
        app.state(),
        identity.account_id,
        record["remoteDir"].as_str().unwrap().into(),
        vec![
            empty.to_string_lossy().into(),
            small.to_string_lossy().into(),
        ],
        2,
    )
    .await?;
    for _ in 0..120 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let records = app.state::<AppState>().store.lock().unwrap().uploads()?;
        let ours = records
            .iter()
            .filter(|r| tasks.iter().any(|t| r.id == t.id))
            .collect::<Vec<_>>();
        if let Some(failed) = ours.iter().find(|t| t.status == "error") {
            return Err(format!("{}: {}", failed.name, failed.error));
        }
        if ours.len() == 2 && ours.iter().all(|t| t.status == "complete") {
            record_step("extra checks verified");
            return Ok(
                json!({"aria2QueueBytesIdentical": true, "accountGuard": true, "search": true, "sameNameRejected": collision_rejected, "emptyUpload": true, "smallUpload": true, "resumeConfirmedRequests": original.confirmed_requests}),
            );
        }
    }
    Err("empty/small uploads timed out".into())
}

async fn smoke(app: &tauri::AppHandle, resume: bool) -> Result<Value, String> {
    let dir = output_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let window = app
        .get_webview_window("main")
        .ok_or("main window missing")?;
    let session = session::connect(app, Provider::Baidu).await?;
    let identity = session.baidu_identity(None).await?;
    if !resume {
        record_step("create generated fixture");
        let suffix = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        let remote_dir = format!("/CloudDownloader-验证-{suffix}");
        let path = dir.join(format!("分片验证-{suffix}.bin"));
        let mut bytes = vec![0u8; 25 * 1024 * 1024 + 133];
        let seed = uuid::Uuid::new_v4();
        let mut x = u64::from_le_bytes(seed.as_bytes()[..8].try_into().unwrap());
        for byte in &mut bytes {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *byte = x as u8;
        }
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        drive_commands::drive_mkdir(
            window.clone(),
            app.clone(),
            identity.account_id.clone(),
            "/".into(),
            remote_dir.trim_start_matches('/').into(),
        )
        .await?;
        record_step("enqueue multipart upload");
        let tasks = drive_commands::upload_enqueue(
            window.clone(),
            app.clone(),
            app.state(),
            identity.account_id,
            remote_dir.clone(),
            vec![path.to_string_lossy().into()],
            4,
        )
        .await?;
        let id = tasks[0].id.clone();
        std::fs::write(
            dir.join("baidu-run.json"),
            json!({"id": id, "remoteDir": remote_dir, "localPath": path}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        for _ in 0..1200 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let task = app
                .state::<AppState>()
                .store
                .lock()
                .unwrap()
                .uploads()?
                .into_iter()
                .find(|t| t.id == id)
                .ok_or("upload missing")?;
            if task.status == "error" {
                return Err(task.error);
            }
            if task.status == "complete" {
                return Err("Fixture finished before pause; retry with larger fixture".into());
            }
            if task.status == "active"
                && task.done.iter().any(|d| *d)
                && task.done.iter().any(|d| !*d)
            {
                drive_commands::upload_action(
                    window,
                    app.clone(),
                    app.state(),
                    id.clone(),
                    "pause".into(),
                )
                .await?;
                for _ in 0..40 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let task = app
                        .state::<AppState>()
                        .store
                        .lock()
                        .unwrap()
                        .uploads()?
                        .into_iter()
                        .find(|t| t.id == id)
                        .unwrap();
                    if task.status == "paused" {
                        record_step("paused; restart with --verify-baidu-resume");
                        return Ok(
                            json!({"paused": true, "completedParts": task.done.iter().filter(|v| **v).count(), "totalParts": task.hashes.len(), "completedBytes": task.completed, "size": task.size}),
                        );
                    }
                }
                return Err("pause timed out".into());
            }
        }
        return Err("upload timed out".into());
    }
    let record: Value = serde_json::from_slice(
        &std::fs::read(dir.join("baidu-run.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let id = record["id"].as_str().ok_or("missing id")?.to_string();
    record_step("resume persisted upload after application restart");
    drive_commands::upload_action(
        window.clone(),
        app.clone(),
        app.state(),
        id.clone(),
        "resume".into(),
    )
    .await?;
    let mut remote = None;
    for _ in 0..900 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let task = app
            .state::<AppState>()
            .store
            .lock()
            .unwrap()
            .uploads()?
            .into_iter()
            .find(|t| t.id == id)
            .ok_or("upload missing")?;
        if task.status == "error" {
            return Err(task.error);
        }
        if task.status == "complete" {
            remote = task.remote_file;
            break;
        }
    }
    let remote = remote.ok_or("resume did not complete")?;
    record_step("download owned file and compare bytes");
    let source = OwnSource {
        account_id: identity.account_id.clone(),
        file: remote.clone(),
    };
    let download = session.drive_download(&source).await?;
    let mut request = session
        .transport
        .client
        .get(&download.url)
        .header("User-Agent", download.user_agent)
        .header("Referer", "https://pan.baidu.com/")
        .timeout(Duration::from_secs(300));
    for header in &download.headers {
        if let Some((key, value)) = header.split_once(':') {
            request = request.header(key, value.trim());
        }
    }
    let response = request
        .send()
        .await
        .map_err(|_| "fixture download request failed")?;
    if !response.status().is_success() {
        return Err(format!("fixture download HTTP {}", response.status()));
    }
    let received = response
        .bytes()
        .await
        .map_err(|_| "fixture download body failed")?;
    let local = std::fs::read(record["localPath"].as_str().ok_or("missing fixture path")?)
        .map_err(|e| e.to_string())?;
    if received.as_ref() != local.as_slice() {
        return Err("downloaded bytes differ from generated fixture".into());
    }
    record_step("create temporary share of generated fixture");
    let share = drive_commands::drive_share(
        window.clone(),
        app.clone(),
        app.state(),
        identity.account_id,
        vec![remote],
        1,
        "cd26".into(),
    )
    .await?;
    // Persist the generated fixture share for cancellation even if the next check fails.
    std::fs::write(dir.join("fixture-share-id.txt"), &share.id).map_err(|e| e.to_string())?;
    let link = crate::providers::parse_share(&share.url, &share.password)?;
    let listing_result = session.list(&link, "0").await;
    record_step("cancel temporary fixture share");
    drive_commands::drive_cancel_share(window, app.clone(), app.state(), share.id).await?;
    let listing = listing_result?;
    if listing.files.len() != 1 || listing.files[0].size != received.len() as u64 {
        return Err("shared fixture listing mismatch".into());
    }
    record_step("verified");
    Ok(
        json!({"resumed": true, "bytesIdentical": true, "size": received.len(), "shareCreated": true, "shareReadable": true, "shareCancelled": true, "fixtureFolder": record["remoteDir"]}),
    )
}
