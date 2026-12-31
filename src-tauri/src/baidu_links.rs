use crate::{
    direct,
    model::{OwnSource, Provider, ShareFile, ShareLink},
    providers::{Download, Session},
    session, trusted, AppState,
};
use serde::Deserialize;
use std::path::PathBuf;
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BaiduSource {
    Drive(OwnSource),
    Share { share: ShareLink, file: ShareFile },
}

impl BaiduSource {
    pub(crate) async fn resolve(self, session: &Session) -> Result<(String, Download), String> {
        match self {
            Self::Drive(source) => {
                if source.file.is_dir || source.account_id.is_empty() {
                    return Err("请选择百度网盘中的单个文件".into());
                }
                // Use the path verified by drive_download, not a suggested local filename.
                let download = session.drive_download(&source).await?;
                let name = source
                    .file
                    .path
                    .rsplit('/')
                    .next()
                    .filter(|name| !name.is_empty())
                    .ok_or("百度文件名无效")?;
                Ok((name.to_owned(), download))
            }
            Self::Share { share, file } => {
                if share.provider != Provider::Baidu || file.is_dir {
                    return Err("请选择百度分享中的单个文件".into());
                }
                crate::share_links::reload(session, &share, &file).await
            }
        }
    }
}

fn baidu_share_page(text: &str, code: &str) -> Result<url::Url, String> {
    let share = crate::providers::parse_share(text, code)?;
    if share.provider != Provider::Baidu {
        return Err("请先解析百度网盘分享".into());
    }
    // Rebuild the official URL from validated fields. Ignore arbitrary query
    // parameters, fragments and other links in the pasted text.
    let mut page = url::Url::parse(&format!("https://pan.baidu.com/s/{}", share.id))
        .map_err(|_| "百度分享地址无效")?;
    if !share.passcode.is_empty() {
        page.query_pairs_mut().append_pair("pwd", &share.passcode);
    }
    Ok(page)
}

#[tauri::command]
pub async fn open_baidu_share(
    window: WebviewWindow,
    app: tauri::AppHandle,
    text: String,
    code: String,
) -> Result<(), String> {
    trusted(&window)?;
    let page = baidu_share_page(&text, &code)?;
    session::window(&app, Provider::Baidu, true)?
        .navigate(page)
        .map_err(|_| "无法打开百度分享页面，请稍后重试".into())
}

#[tauri::command]
pub async fn baidu_transfer_link(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    text: String,
    code: String,
    file: ShareFile,
) -> Result<Option<TransferLink>, String> {
    trusted(&window)?;
    let share = crate::providers::parse_share(&text, &code)?;
    if share.provider != Provider::Baidu || file.is_dir || file.name.chars().any(char::is_control) {
        return Err("请选择百度分享中的单个文件".into());
    }
    let session = session::connect(&app, Provider::Baidu).await?;
    let account = session.baidu_identity(None).await?.account_id;
    let username = session.baidu_account().await?;
    let size = if file.size >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", file.size as f64 / 1073741824.0)
    } else {
        format!("{} 字节", file.size)
    };
    let message = format!(
        "将「{}」（{}）保存到百度网盘账号「{}」的根目录，并获取直链？\n\n副本会占用网盘空间，同名文件将另存。程序不会自动删除副本或开始本地下载。",
        file.name, size, username
    );
    let (send, answer) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .message(message)
        .parent(&window)
        .title("转存并获取直链")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "确认转存".into(),
            "取消".into(),
        ))
        .show(move |accepted| {
            let _ = send.send(accepted);
        });
    if !answer.await.unwrap_or(false) {
        return Ok(None);
    }
    let _guard = state.resolving.lock().await;
    let fresh = session::connect(&app, Provider::Baidu).await?;
    let (download, path) = fresh.confirmed_baidu_link(&account, &share, &file).await?;
    Ok(Some(TransferLink {
        url: crate::share_links::address(download)?,
        path,
    }))
}

#[derive(serde::Serialize)]
pub struct TransferLink {
    url: String,
    path: Option<String>,
}

#[tauri::command]
pub async fn baidu_direct_link(
    window: WebviewWindow,
    app: tauri::AppHandle,
    source: BaiduSource,
) -> Result<String, String> {
    trusted(&window)?;
    let session = session::connect(&app, Provider::Baidu).await?;
    let (_, download) = source.resolve(&session).await?;
    crate::share_links::address(download)
}

#[tauri::command]
pub async fn baidu_send_to_idm(
    window: WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    source: BaiduSource,
) -> Result<(), String> {
    trusted(&window)?;
    // Never accept an arbitrary download URL, headers or save path from the webview.
    let session = session::connect(&app, Provider::Baidu).await?;
    let (name, download) = source.resolve(&session).await?;
    let (directory, tasks) = {
        let store = state.store.lock().unwrap();
        let dir = store.setting("download_dir").ok_or("请先选择下载目录")?;
        (PathBuf::from(dir), store.tasks()?)
    };
    if !directory.is_absolute() || !directory.is_dir() {
        return Err("下载目录不存在，请重新选择".into());
    }
    let filename = direct::available_name(&directory, &name, &tasks);
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(move || {
            crate::idm::send(&download, &directory, &filename)
        })
        .await
        .map_err(|_| "调用 IDM 失败，请重试")?
    }
    #[cfg(not(windows))]
    {
        let _ = (download, filename);
        Err("仅 Windows 支持发送到 IDM".into())
    }
}

#[cfg(test)]
mod tests {
    use super::baidu_share_page;

    #[test]
    fn open_share_uses_only_the_baidu_id_and_validated_code() {
        let url = baidu_share_page(
            "http://pan.baidu.com/s/1Ab_-?pwd=abcd&from=test#fragment",
            "pass",
        )
        .unwrap();
        assert_eq!(url.as_str(), "https://pan.baidu.com/s/1Ab_-?pwd=pass");
        assert!(baidu_share_page("https://pan.quark.cn/s/1Ab", "").is_err());
        assert!(baidu_share_page("https://pan.baidu.com.example.org/s/1Ab", "").is_err());
        assert!(baidu_share_page("https://pan.baidu.com/s/1Ab", "a&b=c").is_err());
    }
}
