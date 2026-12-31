use super::{baidu_drive, text, Session};
use crate::model::{DriveFile, OwnSource, Provider, ShareFile, ShareListing};
use serde_json::{json, Value};

const UNKNOWN: &str = "未能确认百度转存结果。请先检查「我的网盘」根目录，避免重复转存。";
const INVALID: &str = "百度分享信息无效，请重新解析后选择文件";

fn id(value: &str) -> Option<u64> {
    if !matches!(value.as_bytes().first(), Some(b'1'..=b'9')) {
        return None;
    }
    value.parse().ok()
}

fn check_status(row: &Value) -> Result<(), String> {
    for field in ["errno", "err_no", "error_code"] {
        if let Some(raw) = row.get(field) {
            let code = raw
                .as_i64()
                .or_else(|| raw.as_str()?.parse().ok())
                .ok_or(UNKNOWN)?;
            let reason = match code {
                0 => continue,
                -6 | -100 | 111 => "请重新登录百度网盘",
                -12 | -62 | 112 | 9019 => "请在百度网盘官方窗口完成验证",
                -10 | 31021 => "请检查百度网盘剩余空间",
                _ => "请在百度网盘官方窗口检查提示",
            };
            return Err(format!(
                "百度转存失败（错误码 {code}），{reason}。请先检查根目录，避免重复转存。"
            ));
        }
    }
    Ok(())
}

fn receipt(data: &Value, file: &ShareFile, account: &str) -> Result<OwnSource, String> {
    check_status(data)?;
    if data.get("errno").is_none() {
        return Err(UNKNOWN.into());
    }
    // A task ID alone does not identify a saved file. With newcopy, even the
    // destination filename can differ from the selected share's filename.
    let Some([row]) = data["extra"]["list"].as_array().map(Vec::as_slice) else {
        return Err(UNKNOWN.into());
    };
    check_status(row)?;
    if let Some(items) = data["info"].as_array() {
        for item in items {
            check_status(item)?;
        }
    }
    if row.get("from_fs_id").is_some_and(|v| text(v) != file.id)
        || row.get("from").is_some_and(|v| {
            v.as_str().and_then(|s| s.rsplit('/').next()) != Some(file.name.as_str())
        })
    {
        return Err(UNKNOWN.into());
    }
    for entry in [row, &row["meta"]] {
        if entry
            .get("size")
            .is_some_and(|v| text(v).parse::<u64>().ok() != Some(file.size))
            || entry
                .get("isdir")
                .is_some_and(|v| v.as_bool() != Some(false) && text(v) != "0")
        {
            return Err(UNKNOWN.into());
        }
    }
    let target_id = text(&row["to_fs_id"]);
    let path = row["to"].as_str().ok_or(UNKNOWN)?;
    let name = path.strip_prefix('/').ok_or(UNKNOWN)?;
    if id(&target_id).is_none()
        || baidu_drive::remote_path(path).is_err()
        || name.trim().is_empty()
        || name.contains('/')
    {
        return Err(UNKNOWN.into());
    }
    Ok(OwnSource {
        account_id: account.to_owned(),
        file: DriveFile {
            id: target_id,
            name: name.to_owned(),
            path: path.to_owned(),
            size: file.size,
            is_dir: false,
            modified: 0,
            md5: String::new(),
        },
    })
}

impl Session {
    pub(crate) async fn transfer_baidu_file(
        &self,
        listing: &ShareListing,
        file: &ShareFile,
        identity: &baidu_drive::Identity,
    ) -> Result<OwnSource, String> {
        if self.provider != Provider::Baidu
            || listing.share.provider != Provider::Baidu
            || file.is_dir
            || file.parent_id != listing.parent_id
            || identity.token.is_empty()
        {
            return Err(INVALID.into());
        }
        let metadata: Value = serde_json::from_str(&listing.stoken).map_err(|_| INVALID)?;
        let owner = text(&metadata["uk"]);
        let share_id = text(&metadata["shareid"]);
        let file_id = id(&file.id).ok_or(INVALID)?;
        if id(&owner).is_none() || id(&share_id).is_none() || id(&identity.account_id).is_none() {
            return Err(INVALID.into());
        }
        if owner == identity.account_id {
            return Err("这是当前账号的分享，请直接从「我的网盘」获取直链。".into());
        }
        // The write may succeed even if its reply is lost. Do not follow a
        // redirect or use the read-only retry helper for this request.
        let response = self
            .no_redirect()?
            .post(self.endpoint("https://pan.baidu.com/share/transfer"))
            .header("Origin", "https://pan.baidu.com")
            .header(
                "Referer",
                format!("https://pan.baidu.com/s/{}", listing.share.id),
            )
            .query(&[
                ("shareid", share_id.as_str()),
                ("from", owner.as_str()),
                ("ondup", "newcopy"),
                ("channel", "chunlei"),
                ("web", "1"),
                ("app_id", "250528"),
                ("clienttype", "0"),
                ("bdstoken", identity.token.as_str()),
            ])
            .form(&[
                ("fsidlist", json!([file_id]).to_string()),
                ("path", "/".into()),
            ])
            .send()
            .await
            .map_err(|_| UNKNOWN)?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}。{UNKNOWN}", response.status().as_u16()));
        }
        let data = response.json::<Value>().await.map_err(|_| UNKNOWN)?;
        receipt(&data, file, &identity.account_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected() -> ShareFile {
        ShareFile {
            id: "9007199254740993".into(),
            name: "image.ffu".into(),
            size: 24_910_810_317,
            is_dir: false,
            parent_id: "/folder".into(),
            token: String::new(),
        }
    }

    #[test]
    fn receipt_keeps_exact_saved_id_and_server_renamed_path_without_a_share_checksum() {
        let data = json!({"errno":"0","extra":{"list":[{
            "from_fs_id":9007199254740993_u64,"from":"/folder/image.ffu",
            "to_fs_id":"9007199254740995","to":"/image(1).ffu",
            "meta":{"size":"24910810317","isdir":"0"}
        }]}});
        let source = receipt(&data, &selected(), "42").unwrap();
        assert_eq!(source.account_id, "42");
        assert_eq!(source.file.path, "/image(1).ffu");
        assert_eq!(source.file.name, "image(1).ffu");
        assert_eq!(source.file.id, "9007199254740995");
        assert_eq!(source.file.size, selected().size);
    }

    #[test]
    fn receipt_rejects_incomplete_ambiguous_or_mismatched_destinations() {
        let row = json!({"to_fs_id":123,"to":"/image.ffu"});
        let file = selected();
        let baseline = json!({"errno":0,"extra":{"list":[row]}});
        assert!(receipt(&baseline, &file, "42").is_ok());
        for data in [
            json!({"errno":0,"taskid":15}),
            json!({"errno":0,"extra":{"list":[row,row]}}),
            json!({"errno":-6,"extra":{"list":[row]}}),
            json!({"errno":0,"extra":{"list":[row]},"info":[{"errno":12}]}),
        ] {
            assert!(receipt(&data, &file, "42")
                .unwrap_err()
                .contains("重复转存"));
        }
        for (field, value) in [
            ("errno", json!(12)),
            ("from_fs_id", json!("9007199254740992")),
            ("from", json!("/folder/other.ffu")),
            ("to_fs_id", Value::Null),
            ("to_fs_id", json!(0)),
            ("to", Value::Null),
            ("to", json!("/")),
            ("to", json!("/../image.ffu")),
            ("to", json!("/nested/image.ffu")),
            ("to", json!("image.ffu")),
            ("size", json!(1)),
            ("meta", json!({"isdir":1})),
        ] {
            let mut data = baseline.clone();
            data["extra"]["list"][0][field] = value;
            assert!(receipt(&data, &file, "42").is_err(), "{field}");
        }
    }
}
