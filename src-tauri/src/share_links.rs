//! Direct links for the current download preview. The session and file tokens
//! stay here and are dropped as soon as the preview finishes or is cancelled.
use crate::{
    direct,
    model::{Provider, ShareFile, ShareLink, ShareListing},
    providers::{self, Download, Session},
    session, trusted, AppState,
};
use futures_util::{stream, StreamExt};
use serde::Serialize;
use std::{sync::Mutex, time::Duration};
use tauri::{ipc::Channel, Manager, State, WebviewWindow};
use tokio::sync::oneshot;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Update {
    Login,
    Ready {
        id: String,
        url: String,
    },
    Failed {
        id: String,
        #[serde(flatten)]
        failure: LinkFailure,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkFailure {
    error: String,
    can_transfer: bool,
}

impl From<String> for LinkFailure {
    fn from(error: String) -> Self {
        Self {
            can_transfer: error == providers::BAIDU_COPY_REQUIRED,
            error,
        }
    }
}

// Only the main window has a download box. Replacing or dropping its sender
// interrupts the previous batch, including any requests already in flight.
#[derive(Default)]
pub struct Preview(Mutex<Option<(u32, oneshot::Sender<()>)>>);

impl Preview {
    fn begin(&self, id: u32) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        *self.0.lock().unwrap() = Some((id, tx));
        rx
    }

    fn cancel(&self, id: u32) {
        let mut current = self.0.lock().unwrap();
        if current.as_ref().is_some_and(|(active, _)| *active == id) {
            *current = None;
        }
    }
}

#[tauri::command]
pub fn cancel_link_preview(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: u32,
) -> Result<(), String> {
    trusted(&window)?;
    state.link_preview.cancel(id);
    Ok(())
}

pub async fn list(
    app: &tauri::AppHandle,
    share: &ShareLink,
    parent: &str,
    on_link: Channel<Update>,
) -> Result<ShareListing, String> {
    let state = app.state::<AppState>();
    let mut cancelled = state.link_preview.begin(on_link.id());
    let can_resolve = share.provider.anonymous_share()
        || state
            .accounts
            .lock()
            .unwrap()
            .iter()
            .any(|account| account.provider == share.provider && account.logged_in);
    let (session, listing) = tokio::select! {
        _ = &mut cancelled => return Err("已取消解析".into()),
        result = async {
            let session = session::connect(app, share.provider).await?;
            let listing = session.list(share, parent).await?;
            Ok::<_, String>((session, listing))
        } => result?,
    };
    if listing.files.iter().any(|file| !file.is_dir) {
        if can_resolve {
            let batch = listing.clone();
            tauri::async_runtime::spawn(async move {
                tokio::select! {
                    biased;
                    _ = cancelled => (),
                    _ = resolve_files(&session, &batch, &on_link) => (),
                }
            });
        } else {
            let _ = on_link.send(Update::Login);
        }
    }
    Ok(listing)
}

// Never return the provider's headers or join untrusted lines on the clipboard.
pub(crate) fn address(download: Download) -> Result<String, String> {
    direct::validate_url(&download.url).map(Into::into)
}

pub(crate) async fn resolve_files(
    session: &Session,
    listing: &ShareListing,
    on_link: &Channel<Update>,
) {
    // Some hosts use a rotating challenge cookie shared by the whole session.
    let parallelism = match session.provider {
        Provider::Lanzou | Provider::Pan115 => 1,
        _ => 2,
    };
    let files = (0..listing.files.len()).filter(|&i| !listing.files[i].is_dir);
    let mut updates = stream::iter(files)
        .map(|index| async move {
            let file = &listing.files[index];
            let id = file.id.clone();
            let result = tokio::time::timeout(
                Duration::from_secs(60),
                session.download(&listing.share, file, &listing.stoken),
            )
            .await
            .unwrap_or_else(|_| Err("获取直链超时，请重试".into()))
            .and_then(address);
            match result {
                Ok(url) => Update::Ready { id, url },
                Err(error) => Update::Failed {
                    id,
                    failure: error.into(),
                },
            }
        })
        .buffer_unordered(parallelism);
    while let Some(update) = updates.next().await {
        if on_link.send(update).is_err() {
            break;
        }
    }
}

// Manual refresh and IDM must use current metadata from the provider, not a
// filename, address or credentials supplied by the webview.
pub async fn reload(
    session: &Session,
    share: &ShareLink,
    file: &ShareFile,
) -> Result<(String, Download), String> {
    if file.is_dir || file.id.is_empty() {
        return Err("请选择单个文件".into());
    }
    let listing = session.list(share, &file.parent_id).await?;
    let fresh = listing
        .files
        .iter()
        .find(|f| !f.is_dir && f.id == file.id && f.size == file.size)
        .ok_or("分享文件已变化，请重新解析后选择")?;
    let download = session.download(share, fresh, &listing.stoken).await?;
    Ok((fresh.name.clone(), download))
}

#[tauri::command]
pub async fn refresh_share_link(
    window: WebviewWindow,
    app: tauri::AppHandle,
    text: String,
    code: String,
    file: ShareFile,
) -> Result<String, LinkFailure> {
    trusted(&window)?;
    let share = providers::parse_share(&text, &code)?;
    let session = session::connect(&app, share.provider).await?;
    let (name, download) = reload(&session, &share, &file).await?;
    if name != file.name {
        return Err(String::from("分享文件已更名，请重新解析后选择").into());
    }
    address(download).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_missing_direct_link_offers_transfer() {
        for (message, allowed) in [
            (providers::BAIDU_COPY_REQUIRED, true),
            ("请先登录", false),
            ("权限不足", false),
        ] {
            let update = Update::Failed {
                id: "35".into(),
                failure: message.to_owned().into(),
            };
            let wire = serde_json::to_value(update).unwrap();
            assert_eq!(wire["canTransfer"], allowed);
            assert_eq!(wire["error"], message);
            assert_eq!(wire["kind"], "failed");
        }
    }

    #[tokio::test]
    async fn replacing_the_preview_cancels_only_the_old_channel() {
        let preview = Preview::default();
        let first = preview.begin(7);
        let mut second = preview.begin(8);
        assert!(first.await.is_err());
        preview.cancel(7);
        assert_eq!(second.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        preview.cancel(8);
        assert!(second.await.is_err());
    }
}
