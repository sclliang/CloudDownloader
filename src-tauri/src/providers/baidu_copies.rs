//! Only a confirmed transfer receipt can bind a share with no checksum to a
//! personal file. Never persist a share password, session token or signed URL.
use super::{text, Download, Session};
use crate::model::{OwnSource, Provider, ShareFile, ShareLink};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const BAIDU_COPY_REQUIRED: &str = "百度未提供分享直链，可转存后取链。";

#[derive(Serialize, Deserialize)]
struct Receipt {
    original_name: String,
    source: OwnSource,
}

fn key(account: &str, owner: &str, share: &str, id: &str) -> Option<String> {
    [account, owner, share, id]
        .iter()
        .all(|s| {
            s.parse::<u64>()
                .is_ok_and(|n| n != 0 && n.to_string() == *s)
        })
        .then(|| format!("baidu-copy:{account}:{owner}:{share}:{id}"))
}

impl Session {
    pub(super) fn baidu_copy(
        &self,
        account: &str,
        owner: &str,
        share: &str,
        file: &ShareFile,
    ) -> Result<Option<OwnSource>, String> {
        let (Some(db), Some(key)) = (&self.baidu_store, key(account, owner, share, &file.id))
        else {
            return Ok(None);
        };
        let Some(value) = db.lock().unwrap().setting(&key) else {
            return Ok(None);
        };
        let receipt: Receipt = serde_json::from_str(&value)
            .map_err(|_| "无法读取转存记录，请从「我的网盘」选择已保存的文件")?;
        let source = receipt.source;
        if receipt.original_name != file.name
            || source.account_id != account
            || source.file.size != file.size
            || source.file.is_dir
        {
            return Err("分享文件与转存记录不符，请从「我的网盘」核对文件".into());
        }
        Ok(Some(source))
    }

    pub(super) async fn download_baidu_copy(&self, source: &OwnSource) -> Result<Download, String> {
        self.drive_download(source)
            .await
            .map_err(|e| format!("已转存至「{}」，取链失败。{e}", source.file.path))
    }

    // Called only after the native confirmation, under the same lock as
    // enqueue. Re-read the share and the current account before any write.
    pub(crate) async fn confirmed_baidu_link(
        &self,
        expected_account: &str,
        share: &ShareLink,
        selected: &ShareFile,
    ) -> Result<(Download, Option<String>), String> {
        if self.provider != Provider::Baidu || share.provider != Provider::Baidu || selected.is_dir
        {
            return Err("请选择百度分享中的单个文件".into());
        }
        let db = self.baidu_store.as_ref().ok_or("无法保存转存记录")?;
        let identity = self.baidu_identity(Some(expected_account)).await?;
        let listing = self.list(share, &selected.parent_id).await?;
        let file = listing
            .files
            .iter()
            .find(|file| {
                !file.is_dir
                    && file.id == selected.id
                    && file.name == selected.name
                    && file.size == selected.size
            })
            .ok_or("分享文件已变化，已取消转存，请重新解析")?;
        // A retry, concurrent confirmation or a newly available link may
        // already have resolved this file. Only a missing link permits saving.
        match self.download(share, file, &listing.stoken).await {
            Ok(download) => return Ok((download, None)),
            Err(error) if error == BAIDU_COPY_REQUIRED => (),
            Err(error) => return Err(error),
        }
        let metadata: Value =
            serde_json::from_str(&listing.stoken).map_err(|_| "分享信息已过期")?;
        let key = key(
            expected_account,
            &text(&metadata["uk"]),
            &text(&metadata["shareid"]),
            &file.id,
        )
        .ok_or("百度文件标识无效，已取消转存")?;
        let source = self.transfer_baidu_file(&listing, file, &identity).await?;
        // Save before requesting the CDN URL. A temporary failure here should
        // retry just the read, never create another copy.
        let receipt = Receipt {
            original_name: file.name.clone(),
            source,
        };
        let stored =
            serde_json::to_string(&receipt).map_err(|_| "已转存，请从「我的网盘」获取直链")?;
        db.lock()
            .unwrap()
            .set_setting(&key, &stored)
            .map_err(|_| "已转存，无法保存本地记录。请从「我的网盘」获取直链")?;
        let download = self.download_baidu_copy(&receipt.source).await?;
        Ok((download, Some(receipt.source.file.path)))
    }
}
