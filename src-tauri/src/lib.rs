mod baidu_links;
mod bt;
mod cloud_commands;
mod direct;
mod direct_commands;
mod download_commands;
mod download_errors;
mod drive_commands;
mod engine;
#[cfg(windows)]
mod idm;
mod migration;
mod model;
mod native_download;
mod network;
mod pan115_session;
mod providers;
mod quark;
mod session;
mod share_links;
mod store;
mod task_actions;
mod task_removal;
mod tray;
mod upload;
#[cfg(debug_assertions)]
mod verification;

use engine::{Engine, Rpc};
use futures_util::{stream, StreamExt};
use model::*;
use serde_json::json;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};
use tauri::{Emitter, Manager, State, WebviewWindow};

struct AppState {
    store: std::sync::Arc<Mutex<store::Store>>,
    engine: Mutex<Option<Engine>>,
    engine_error: Mutex<String>,
    accounts: Mutex<Vec<Account>>,
    resolving: tokio::sync::Mutex<()>,
    downloads: native_download::DownloadManager,
    uploads: upload::UploadManager,
    session_cache_error: Mutex<String>,
    exiting: AtomicBool,
    bt_jobs: download_commands::Jobs,
    link_preview: share_links::Preview,
}

fn trusted(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("此窗口无权执行本地操作".into());
    }
    Ok(())
}

fn rpc(state: &AppState) -> Result<Rpc, String> {
    state
        .engine
        .lock()
        .unwrap()
        .as_ref()
        .map(|e| e.rpc.clone())
        .ok_or_else(|| state.engine_error.lock().unwrap().clone())
}

#[tauri::command]
async fn open_login(
    window: WebviewWindow,
    app: tauri::AppHandle,
    provider: Provider,
) -> Result<(), String> {
    trusted(&window)?;
    session::window(&app, provider, true)?;
    Ok(())
}

#[tauri::command]
async fn refresh_account(
    provider: Provider,
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Account, String> {
    trusted(&window)?;
    let result = match session::connect(&app, provider).await {
        Ok(session) => session.account().await,
        Err(error) => Err(error),
    };
    let account = match result {
        Ok(name) => Account {
            provider,
            logged_in: true,
            name,
            message: if provider == Provider::Pan115 {
                let warning = state.session_cache_error.lock().unwrap().clone();
                if warning.is_empty() {
                    "账号已连接".into()
                } else {
                    format!("账号已连接；{warning}")
                }
            } else {
                "账号已连接".into()
            },
        },
        Err(message) => Account {
            provider,
            message,
            ..Account::default()
        },
    };
    if let Some(current) = state
        .accounts
        .lock()
        .unwrap()
        .iter_mut()
        .find(|a| a.provider == provider)
    {
        *current = account.clone();
    }
    Ok(account)
}

#[tauri::command]
async fn parse_link(
    window: WebviewWindow,
    app: tauri::AppHandle,
    text: String,
    code: String,
    parent_id: Option<String>,
    on_link: tauri::ipc::Channel<share_links::Update>,
) -> Result<ShareListing, String> {
    trusted(&window)?;
    let share = providers::parse_share(&text, &code)?;
    share_links::list(&app, &share, parent_id.as_deref().unwrap_or("0"), on_link).await
}

#[tauri::command]
fn snapshot(window: WebviewWindow, state: State<'_, AppState>) -> Result<Snapshot, String> {
    trusted(&window)?;
    let store = state.store.lock().unwrap();
    let engine_running = state
        .engine
        .lock()
        .unwrap()
        .as_mut()
        .is_some_and(Engine::alive);
    let baidu_download_connections =
        parse_baidu_download_connections(store.setting("baidu_download_connections").as_deref());
    Ok(Snapshot {
        accounts: state.accounts.lock().unwrap().clone(),
        tasks: store.tasks()?,
        download_dir: store.setting("download_dir").unwrap_or_default(),
        baidu_download_connections,
        engine_running,
        engine_error: state.engine_error.lock().unwrap().clone(),
        uploads: store.uploads()?.into_iter().map(Into::into).collect(),
        shares: store.shares()?,
    })
}

#[tauri::command]
fn set_directory(
    window: WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    trusted(&window)?;
    let directory = PathBuf::from(&path);
    if !directory.is_absolute() || !directory.is_dir() {
        return Err("请选择已存在的本地文件夹".into());
    }
    state
        .store
        .lock()
        .unwrap()
        .set_setting("download_dir", &path)
}

#[tauri::command]
fn set_baidu_download_connections(
    window: WebviewWindow,
    state: State<'_, AppState>,
    connections: u8,
) -> Result<(), String> {
    trusted(&window)?;
    if !valid_baidu_download_connections(connections) {
        return Err("百度下载连接数只能选择 16、32 或 64".into());
    }
    state
        .store
        .lock()
        .unwrap()
        .set_setting("baidu_download_connections", &connections.to_string())
}

enum PreparedSource {
    Direct(direct::Metadata),
    Resolved(providers::Download),
    Share {
        session: providers::Session,
        token: String,
    },
    Cloud {
        session: providers::Session,
        entry: providers::cloud::Entry,
    },
    Baidu(providers::Session),
}

async fn start_batch(
    app: &tauri::AppHandle,
    state: &AppState,
    tasks: Vec<(Task, PreparedSource)>,
) -> Result<Vec<Task>, String> {
    // Keep draining after a per-task failure so an in-flight engine submission
    // always reaches its final database update. Callers hold resolving.
    state
        .store
        .lock()
        .unwrap()
        .save_batch(tasks.iter().map(|(task, _)| task))?;
    let results = stream::iter(tasks)
        .map(|(task, source)| start_task(app, state, task, Some(source)))
        .buffered(3)
        .collect::<Vec<_>>()
        .await;
    results.into_iter().collect()
}

async fn start_task(
    app: &tauri::AppHandle,
    state: &AppState,
    mut task: Task,
    prepared: Option<PreparedSource>,
) -> Result<Task, String> {
    task.status = "resolving".into();
    task.error.clear();
    task.speed = 0;
    task.upload_speed = 0;
    state.store.lock().unwrap().save(&task)?;
    let result = async {
        std::fs::create_dir_all(&task.directory)
            .map_err(|_| "无法创建下载目录，请选择可写的文件夹")?;
        if let Some(source) = &task.bt {
            let base = app.path().app_data_dir().map_err(|_| "无法定位种子缓存")?;
            let (torrent, data) = bt::load(&base, &source.info_hash)?;
            if torrent.name != task.name
                || torrent.files != source.files
                || torrent.piece_length != source.piece_length
            {
                return Err("种子缓存与任务文件清单不一致，请重新导入种子".into());
            }
            return rpc(state)?.add_bt(&data, &task).await.map(Some);
        }
        if let Some(source) = &mut task.direct {
            let metadata = match prepared {
                Some(PreparedSource::Direct(metadata)) => metadata,
                None => direct::probe(&source.url).await?,
                _ => return Err("下载来源与任务类型不一致".into()),
            };
            let partial = task.completed > 0
                || PathBuf::from(&task.directory)
                    .join(&task.name)
                    .metadata()
                    .is_ok_and(|m| m.len() > 0);
            direct::update_source(source, task.size, partial, &metadata)?;
            task.size = metadata.size;
            task.file.size = metadata.size;
            return rpc(state)?
                .add_direct(source, &task.directory, &task.name)
                .await
                .map(Some);
        }
        let download = match prepared {
            Some(PreparedSource::Resolved(download)) => download,
            Some(PreparedSource::Share { session, token }) => {
                session.download(&task.share, &task.file, &token).await?
            }
            Some(PreparedSource::Cloud { session, entry }) => {
                session
                    .cloud_download_entry(task.own.as_ref().ok_or("个人文件来源缺失")?, entry)
                    .await?
            }
            Some(PreparedSource::Baidu(session)) => {
                session
                    .drive_download(task.own.as_ref().ok_or("个人文件来源缺失")?)
                    .await?
            }
            Some(PreparedSource::Direct(_)) => return Err("下载来源与任务类型不一致".into()),
            None => {
                let session = session::connect(app, task.share.provider).await?;
                if task.own.is_some() || !task.share.provider.anonymous_share() {
                    session.account().await?;
                }
                if let Some(source) = &task.own {
                    if task.share.provider == Provider::Baidu {
                        session.drive_download(source).await?
                    } else {
                        session.cloud_download(source).await?
                    }
                } else {
                    let listing = session.list(&task.share, &task.file.parent_id).await?;
                    let fresh = listing
                        .files
                        .into_iter()
                        .find(|f| f.id == task.file.id)
                        .ok_or("分享中的文件已经被移除")?;
                    if task.completed > 0 && fresh.size != task.file.size {
                        return Err("源文件大小已变化，请重新解析分享并创建新任务".into());
                    }
                    session
                        .download(&task.share, &fresh, &listing.stoken)
                        .await?
                }
            }
        };
        if let Some(size) = download.size {
            if task.completed > 0 && task.size > 0 && size != task.size {
                return Err("源文件大小已变化，请重新创建下载任务".into());
            }
            task.size = size;
        }
        if task.share.provider == Provider::Baidu {
            task.gid = None;
            task.status = "waiting".into();
            task.error.clear();
            state.store.lock().unwrap().save(&task)?;
            state.downloads.start(app.clone(), task.clone(), download)?;
            return Ok(None);
        }
        let gid = rpc(state)?.add_cloud(&task, &download).await?;
        Ok::<Option<String>, String>(Some(gid))
    }
    .await;
    match result {
        Ok(Some(gid)) => {
            task.gid = Some(gid);
            task.status = "waiting".into();
            state.store.lock().unwrap().save(&task)?;
        }
        Ok(None) => {
            let _ = app.emit_to("main", "tasks-changed", ());
            return Ok(task);
        }
        Err(error) => {
            task.status = "error".into();
            task.error = error;
            state.store.lock().unwrap().save(&task)?;
        }
    }
    let _ = app.emit_to("main", "tasks-changed", ());
    Ok(task)
}

fn reusable_baidu_share_task(
    task: &Task,
    share: &ShareLink,
    file: &ShareFile,
    dir: &std::path::Path,
) -> bool {
    if task.status != "error"
        || task.completed != 0
        || task.gid.is_some()
        || task.own.is_some()
        || task.direct.is_some()
        || task.bt.is_some()
        || task.share.provider != Provider::Baidu
        || task.share.id != share.id
        || task.file.is_dir
        || task.file.id != file.id
        || task.file.name != file.name
        || task.file.size != file.size
        || task.size != file.size
        || task.directory != dir.to_string_lossy()
        || safe_name(&task.name) != task.name
    {
        return false;
    }
    // Zero reported progress does not rule out a preallocated file or a checkpoint.
    ["", ".cdstate", ".cdstate.tmp", ".aria2"]
        .iter()
        .all(|suffix| {
            dir.join(format!("{}{suffix}", task.name))
                .symlink_metadata()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
}

#[tauri::command]
async fn enqueue(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    share: ShareLink,
    parent_id: String,
    ids: Vec<String>,
) -> Result<Vec<Task>, String> {
    trusted(&window)?;
    let _guard = state.resolving.lock().await;
    let session = session::connect(&app, share.provider).await?;
    if !share.provider.anonymous_share() {
        let name = session.account().await?;
        if let Some(current) = state
            .accounts
            .lock()
            .unwrap()
            .iter_mut()
            .find(|a| a.provider == share.provider)
        {
            *current = Account {
                provider: share.provider,
                logged_in: true,
                name,
                message: "账号已连接".into(),
            };
        }
    }
    if ids.is_empty() {
        return Err("请先选择文件".into());
    }
    let directory = state
        .store
        .lock()
        .unwrap()
        .setting("download_dir")
        .ok_or("请先选择下载目录")?;
    let listing = session.list(&share, &parent_id).await?;
    let selected: Vec<_> = listing
        .files
        .into_iter()
        .filter(|f| ids.contains(&f.id))
        .collect();
    if selected.len() != ids.len() {
        return Err("文件列表已变化，请重新解析分享".into());
    }
    let mut pending: Vec<(ShareFile, PathBuf, String)> = selected
        .into_iter()
        .map(|f| (f, PathBuf::from(&directory), listing.stoken.clone()))
        .collect();
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    while let Some((file, dir, token)) = pending.pop() {
        if !visited.insert(file.id.clone()) {
            continue;
        }
        if visited.len() > 10000 {
            return Err("所选文件过多，请分批下载".into());
        }
        if file.is_dir {
            let listing = session.list(&share, &file.id).await?;
            let subdir = dir.join(safe_name(&file.name));
            pending.extend(
                listing
                    .files
                    .into_iter()
                    .map(|f| (f, subdir.clone(), listing.stoken.clone())),
            );
        } else {
            files.push((file, dir, token));
        }
    }
    let mut created = Vec::new();
    let mut existing = state.store.lock().unwrap().tasks()?;
    let single_baidu = share.provider == Provider::Baidu && files.len() == 1;
    for (file, dir, token) in files {
        if existing.iter().any(|t| {
            t.share.provider == share.provider
                && t.share.id == share.id
                && t.file.id == file.id
                && t.directory == dir.to_string_lossy()
                && !matches!(t.status.as_str(), "error" | "cancelled")
        }) {
            continue;
        }
        let (source, retry) = if single_baidu {
            // Resolve before start_batch persists anything, including a folder's only file.
            let download = session.download(&share, &file, &token).await?;
            let retry = existing.iter().find(|task| {
                reusable_baidu_share_task(task, &share, &file, &dir)
                    && !state.downloads.is_running(&task.id)
            });
            (PreparedSource::Resolved(download), retry)
        } else {
            (
                PreparedSource::Share {
                    session: session.clone(),
                    token,
                },
                None,
            )
        };
        let (id, name, created_at) = match retry {
            Some(old) => (old.id.clone(), old.name.clone(), old.created_at),
            None => (
                uuid::Uuid::new_v4().to_string(),
                direct::available_name(&dir, &file.name, &existing),
                now(),
            ),
        };
        let task = Task {
            id,
            name,
            size: file.size,
            completed: 0,
            speed: 0,
            status: "resolving".into(),
            error: String::new(),
            directory: dir.to_string_lossy().into(),
            created_at,
            gid: None,
            share: share.clone(),
            file,
            own: None,
            direct: None,
            connections: 0,
            requested_connections: (share.provider == Provider::Baidu).then(|| {
                parse_baidu_download_connections(
                    state
                        .store
                        .lock()
                        .unwrap()
                        .setting("baidu_download_connections")
                        .as_deref(),
                )
            }),
            connection_retries: 0,
            bt: None,
            upload_speed: 0,
        };
        existing.push(task.clone());
        created.push((task, source));
    }
    if created.is_empty() {
        return Err("所选文件已在下载列表中，或文件夹为空".into());
    }
    start_batch(&app, &state, created).await
}

#[tauri::command]
fn open_directory(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: Option<String>,
) -> Result<(), String> {
    trusted(&window)?;
    let store = state.store.lock().unwrap();
    let path = if let Some(id) = id {
        store
            .tasks()?
            .into_iter()
            .find(|t| t.id == id)
            .map(|t| t.directory)
            .ok_or("任务不存在")?
    } else {
        store.setting("download_dir").ok_or("未设置下载目录")?
    };
    tauri_plugin_opener::open_path(path, None::<&str>).map_err(|e| e.to_string())
}

async fn poll_engine(app: tauri::AppHandle) {
    loop {
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let state = app.state::<AppState>();
        let Ok(rpc) = rpc(&state) else {
            continue;
        };
        download_commands::expire_jobs(&state, &rpc).await;
        let tasks = state.store.lock().unwrap().tasks().unwrap_or_default();
        for mut task in tasks {
            if !matches!(
                task.status.as_str(),
                "active" | "waiting" | "paused" | "seeding"
            ) {
                continue;
            }
            let Some(gid) = task.gid.clone() else {
                continue;
            };
            let before_status = task.status.clone();
            let Ok(value) = rpc
                .call(
                    "aria2.tellStatus",
                    vec![
                        json!(gid),
                        json!([
                            "status",
                            "totalLength",
                            "completedLength",
                            "downloadSpeed",
                            "connections",
                            "errorCode",
                            "errorMessage",
                            "files",
                            "numPeers",
                            "uploadSpeed",
                            "seeder",
                            "bitfield"
                        ]),
                    ],
                )
                .await
            else {
                continue;
            };
            let number = |key: &str| {
                value[key]
                    .as_str()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
            };
            task.status = value["status"].as_str().unwrap_or("waiting").into();
            task.completed = number("completedLength");
            task.speed = if task.status == "active" {
                number("downloadSpeed")
            } else {
                0
            };
            task.connections = number("connections") as u32;
            if number("totalLength") > 0 {
                task.size = number("totalLength");
            }
            if let Some(source) = &task.bt {
                let (size, completed) = bt_progress(source, &value);
                task.size = size;
                task.completed = completed;
                task.connections = number("numPeers") as u32;
                task.upload_speed = if task.status == "active" {
                    number("uploadSpeed")
                } else {
                    0
                };
                if task.status == "active" && source.seed_minutes > 0 && task.completed == task.size
                {
                    task.status = "seeding".into();
                    task.speed = 0;
                }
            }
            let mut retry = false;
            if task.status == "error" {
                let code = value["errorCode"].as_str().unwrap_or("未知");
                let detail = value["errorMessage"].as_str().unwrap_or_default();
                task.error = download_errors::message(code, detail, task.direct.is_some());
                retry =
                    task_actions::queue_connection_retry(&mut task, &before_status, code, detail);
            }
            let store = state.store.lock().unwrap();
            let current = store.task(&task.id).ok().flatten().is_some_and(|t| {
                t.gid.as_deref() == Some(gid.as_str()) && t.status == before_status
            });
            if !current || store.save(&task).is_err() {
                continue;
            }
            drop(store);
            if retry {
                task_actions::retry_connection(app.clone(), task.id, gid, task.connection_retries);
            }
        }
        let _ = app.emit_to("main", "tasks-changed", ());
    }
}

fn bt_progress(source: &BtSource, value: &serde_json::Value) -> (u64, u64) {
    let selected: HashSet<_> = source.selected.iter().copied().collect();
    let size = source
        .files
        .iter()
        .filter(|f| selected.contains(&f.index))
        .map(|f| f.size)
        .sum();
    // aria2 1.37 undercounts per-file completedLength for selected multi-file
    // torrents. Intersect verified pieces with each selected byte range instead.
    let bitfield = value["bitfield"].as_str().unwrap_or_default();
    let verified = |piece: u64| -> bool {
        let Some(hex) = bitfield.as_bytes().get((piece / 4) as usize) else {
            return false;
        };
        let Some(nibble) = (*hex as char).to_digit(16) else {
            return false;
        };
        nibble & (8 >> (piece % 4)) != 0
    };
    let mut completed = 0;
    let mut offset = 0;
    if source.piece_length > 0 {
        for file in &source.files {
            let end = offset + file.size;
            if file.size > 0 && selected.contains(&file.index) {
                for piece in offset / source.piece_length..end.div_ceil(source.piece_length) {
                    if verified(piece) {
                        completed += end.min((piece + 1) * source.piece_length)
                            - offset.max(piece * source.piece_length);
                    }
                }
            }
            offset = end;
        }
    }
    (size, completed)
}

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            tray::restore(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            tray::setup(app)?;
            let dir = app.path().app_data_dir()?;
            migration::migrate(&dir)?;
            std::fs::create_dir_all(&dir)?;
            let database = dir.join("tasks.sqlite3");
            #[cfg(debug_assertions)]
            let database = verification::database_path(database)?;
            let store = store::Store::open(&database)?;
            if store.setting("download_dir").is_none() {
                let downloads = app
                    .path()
                    .download_dir()
                    .unwrap_or(dir.clone())
                    .join("CloudDownloader");
                std::fs::create_dir_all(&downloads)?;
                store.set_setting("download_dir", &downloads.to_string_lossy())?;
            }
            for mut task in store.tasks()? {
                if matches!(
                    task.status.as_str(),
                    "active" | "waiting" | "resolving" | "seeding"
                ) {
                    task.status = "paused".into();
                }
                task.gid = None;
                task.speed = 0;
                task.upload_speed = 0;
                task.connections = 0;
                store.save(&task)?;
            }
            for mut upload in store.uploads()? {
                if !matches!(upload.status.as_str(), "complete" | "error" | "paused") {
                    upload.status = "paused".into();
                }
                upload.speed = 0;
                store.save_upload(&upload)?;
            }
            let (engine, engine_error) = match Engine::start() {
                Ok(v) => (Some(v), String::new()),
                Err(e) => (None, e),
            };
            app.manage(AppState {
                store: std::sync::Arc::new(Mutex::new(store)),
                engine: Mutex::new(engine),
                engine_error: Mutex::new(engine_error),
                accounts: Mutex::new(
                    Provider::ALL
                        .into_iter()
                        .map(|provider| Account {
                            provider,
                            ..Account::default()
                        })
                        .collect(),
                ),
                resolving: tokio::sync::Mutex::new(()),
                downloads: native_download::DownloadManager::default(),
                uploads: upload::UploadManager::default(),
                session_cache_error: Mutex::new(String::new()),
                exiting: AtomicBool::new(false),
                bt_jobs: Default::default(),
                link_preview: Default::default(),
            });
            if let Some(main) = app.get_webview_window("main") {
                let handle = app.handle().clone();
                main.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        if let Some(window) = handle.get_webview_window("main") {
                            let _ = window.hide();
                        }
                    }
                });
            }
            tauri::async_runtime::spawn(poll_engine(app.handle().clone()));
            #[cfg(debug_assertions)]
            if let Some(mode) = std::env::args().find(|a| {
                a.starts_with("--verify-baidu-")
                    || a == "--verify-cloud-diagnostics"
                    || a == "--verify-download-optimizations"
                    || matches!(
                        a.as_str(),
                        "--verify-pan115-cache-seed"
                            | "--verify-pan115-cache-restore"
                            | "--verify-pan115-session"
                    )
            }) {
                verification::start(app.handle().clone(), mode);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_login,
            refresh_account,
            parse_link,
            share_links::cancel_link_preview,
            share_links::refresh_share_link,
            snapshot,
            set_directory,
            set_baidu_download_connections,
            enqueue,
            direct_commands::enqueue_direct,
            download_commands::inspect_download,
            download_commands::poll_bt_inspection,
            download_commands::cancel_bt_inspection,
            download_commands::enqueue_bt,
            task_actions::task_action,
            task_actions::task_action_all,
            task_actions::task_action_selected,
            open_directory,
            drive_commands::drive_list,
            cloud_commands::cloud_list,
            cloud_commands::cloud_enqueue,
            drive_commands::drive_enqueue,
            baidu_links::open_baidu_share,
            baidu_links::baidu_transfer_link,
            baidu_links::baidu_direct_link,
            baidu_links::baidu_send_to_idm,
            drive_commands::drive_mkdir,
            drive_commands::drive_share,
            drive_commands::drive_cancel_share,
            drive_commands::upload_enqueue,
            drive_commands::upload_action
        ])
        .build(tauri::generate_context!())
        .expect("程序初始化失败");
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, code, .. } = &event {
            if let Some(state) = app.try_state::<AppState>() {
                if !state.exiting.swap(true, Ordering::SeqCst) {
                    api.prevent_exit();
                    let app = app.clone();
                    let code = code.unwrap_or(0);
                    tauri::async_runtime::spawn(async move {
                        let save_app = app.clone();
                        let save = tauri::async_runtime::spawn_blocking(move || {
                            session::save_before_exit(&save_app)
                        });
                        let _ = tokio::time::timeout(Duration::from_secs(3), save).await;
                        app.exit(code);
                    });
                }
            }
        }
        if let tauri::RunEvent::Exit = event {
            if let Some(state) = app.try_state::<AppState>() {
                state.engine.lock().unwrap().take();
            }
        }
    });
}

#[cfg(test)]
mod share_enqueue_tests {
    use super::*;

    #[test]
    fn only_reuse_an_untouched_failed_baidu_share_task() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let original: Task = serde_json::from_value(json!({
            "id": "old", "name": "image (1).iso", "size": 1024, "completed": 0,
            "speed": 0, "status": "error", "error": "no link", "directory": dir,
            "createdAt": 1, "gid": null,
            "share": {"provider": "baidu", "id": "1share", "passcode": ""},
            "file": {"id": "123", "name": "image.iso", "size": 1024,
                     "isDir": false, "parentId": "/folder"}
        }))
        .unwrap();
        let reusable =
            |task: &Task| reusable_baidu_share_task(task, &original.share, &original.file, &dir);
        assert!(reusable(&original));
        let changes: [fn(&mut Task); 10] = [
            |t| t.completed = 1,
            |t| t.status = "paused".into(),
            |t| t.gid = Some("pending".into()),
            |t| t.directory.push('x'),
            |t| t.share.provider = Provider::Quark,
            |t| t.share.id.push('x'),
            |t| t.file.id.push('x'),
            |t| t.file.name.push('x'),
            |t| t.file.size += 1,
            |t| t.size += 1,
        ];
        for change in changes {
            let mut changed = original.clone();
            change(&mut changed);
            assert!(!reusable(&changed));
        }
        for suffix in ["", ".cdstate", ".cdstate.tmp", ".aria2"] {
            let path = dir.join(format!("{}{suffix}", original.name));
            std::fs::write(&path, []).unwrap();
            assert!(
                !reusable(&original),
                "existing output or checkpoint {suffix}"
            );
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
