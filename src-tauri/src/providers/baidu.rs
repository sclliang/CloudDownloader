use super::{host_matches, number, text, Download, Session};
use crate::model::*;
use reqwest::cookie::CookieStore;
use reqwest::header::{ACCEPT_ENCODING, LOCATION, RANGE, REFERER, USER_AGENT};
use serde_json::{json, Value};

pub(super) const BAIDU_DOWNLOAD_AGENT: &str = "pan.baidu.com";
#[cfg(debug_assertions)]
const BAIDU_NETDISK_AGENT: &str = "netdisk;P2SP;3.0.0.8;netdisk;11.12.3;ANG-AN00;android-android;10.0;JSbridge4.4.0;jointBridge;1.1.0;";

pub(super) fn download_agent() -> &'static str {
    #[cfg(debug_assertions)]
    if std::env::var("CLOUD_VERIFY_BAIDU_UA").ok().as_deref() == Some("netdisk") {
        return BAIDU_NETDISK_AGENT;
    }
    BAIDU_DOWNLOAD_AGENT
}

pub(super) fn check(data: Value) -> Result<Value, String> {
    match data.get("errno").and_then(Value::as_i64) {
        Some(0) => Ok(data),
        Some(code) => {
            let message = match code {
                -9 => "提取码不正确",
                -6 | -100 | 111 => "请先登录百度网盘",
                -12 | -62 | 112 | 9019 => "需要网页验证，请打开百度网盘窗口完成验证后重试",
                -1 | 2 => "分享无效、已取消或参数已过期，请重新解析",
                118 | 119 => "下载权限不足，请在百度网盘官方页面检查账号或会员要求",
                _ => "请求未成功，请在百度网盘窗口检查提示",
            };
            Err(format!("百度网盘：{message}（错误码 {code}）"))
        }
        None => Err("百度网盘返回的数据不完整，请在官方窗口检查登录或验证提示".into()),
    }
}

// A single-file request can still return several rows. Never substitute
// another file or an archive for the selected file.
fn share_address(data: &Value, file: &ShareFile) -> Result<Option<String>, String> {
    const CHANGED: &str = "百度返回的文件与所选文件不一致，请重新解析分享";
    fn id(row: &Value) -> Option<String> {
        row.get("fs_id").or_else(|| row.get("fsid")).map(text)
    }
    fn check_status(row: &Value) -> Result<(), String> {
        for key in ["errno", "err_no", "error_code"] {
            if let Some(value) = row.get(key) {
                let code = value
                    .as_i64()
                    .or_else(|| value.as_str()?.parse().ok())
                    .ok_or("百度文件状态无效，请重新解析分享")?;
                if code != 0 {
                    check(json!({"errno":code}))?;
                }
            }
        }
        Ok(())
    }
    check_status(data)?;
    // Only parse plain JSON. An opaque response isn't a usable URL.
    let decoded = data["list"]
        .as_str()
        .filter(|s| s.trim_start().starts_with('['))
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let list = decoded.as_ref().unwrap_or(&data["list"]);
    let row = match list.as_array().map(Vec::as_slice) {
        Some([only]) => only,
        Some(rows) if !rows.is_empty() => {
            let mut matches = rows
                .iter()
                .filter(|row| id(row).as_deref() == Some(&file.id));
            let row = matches.next().ok_or(CHANGED)?;
            if matches.next().is_some() {
                return Err(CHANGED.into());
            }
            row
        }
        _ if list.is_object() => list,
        _ if id(data).is_some() && data["dlink"].is_string() => data,
        _ => return Ok(None),
    };
    check_status(row)?;
    if id(row).is_some_and(|v| v != file.id)
        || row
            .get("size")
            .is_some_and(|v| text(v).parse::<u64>().ok() != Some(file.size))
        || row["server_filename"]
            .as_str()
            .is_some_and(|v| v != file.name)
        || number(&row["isdir"]) == 1
    {
        return Err(CHANGED.into());
    }
    Ok(row["dlink"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from))
}

impl Session {
    pub(super) async fn baidu_download_descriptor(
        &self,
        mut address: String,
    ) -> Result<Download, String> {
        let client = self.no_redirect()?;
        // The personal and share APIs can return a login-domain gateway rather
        // than a file. Resolve it once for all ranges. The jar scopes cookies to
        // each gateway, and the final descriptor selects headers for the CDN.
        for _ in 0..=5 {
            let url = super::validate_download(Provider::Baidu, &address)?;
            if !host_matches(url.host_str().unwrap_or_default(), "baidu.com") {
                return self.download_descriptor(address);
            }
            let request = client
                .get(self.endpoint(url.as_str()))
                .header(USER_AGENT, download_agent())
                .header(REFERER, "https://pan.baidu.com/")
                .header(ACCEPT_ENCODING, "identity")
                .header(RANGE, "bytes=0-0");
            let response = crate::network::send_read_request(request)
                .await
                .map_err(|_| "无法连接百度下载入口，请稍后重试")?;
            let status = response.status();
            if status.is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or("百度下载跳转缺少地址")?;
                address = url
                    .join(location)
                    .map_err(|_| "百度下载跳转地址无效")?
                    .into();
            } else if status.is_success() || status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                // A direct response (including an empty file) needs the original URL.
                return self.download_descriptor(address);
            } else {
                return Err(crate::download_errors::http_status_message(
                    status.as_u16(),
                    false,
                ));
            }
        }
        Err("百度下载跳转次数过多，请稍后重试".into())
    }

    pub(super) fn baidu_get(&self, path: &str) -> reqwest::RequestBuilder {
        self.transport
            .client
            .get(self.endpoint(&format!("https://pan.baidu.com{path}")))
            .header("Referer", "https://pan.baidu.com/")
            .query(&[
                ("channel", "chunlei"),
                ("clienttype", "0"),
                ("web", "1"),
                ("app_id", "250528"),
            ])
    }
    pub async fn baidu_account(&self) -> Result<String, String> {
        let data = check(
            self.json(
                self.baidu_get("/api/gettemplatevariable")
                    .query(&[("fields", r#"["username","loginstate","bdstoken"]"#)]),
            )
            .await?,
        )?;
        let result = &data["result"];
        if text(&result["bdstoken"]).is_empty() || result["loginstate"] == 0 {
            return Err("请在百度网盘窗口完成登录".into());
        }
        Ok(result["username"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("百度网盘账号")
            .into())
    }
    pub async fn baidu_list(
        &self,
        share: &ShareLink,
        parent: &str,
    ) -> Result<ShareListing, String> {
        let short = share.id.strip_prefix('1').unwrap_or(&share.id);
        if !share.passcode.is_empty() {
            let req = self
                .transport
                .client
                .post(self.endpoint("https://pan.baidu.com/share/verify"))
                .query(&[
                    ("surl", short),
                    ("web", "1"),
                    ("channel", "chunlei"),
                    ("clienttype", "0"),
                ])
                .header("Referer", format!("https://pan.baidu.com/s/{}", share.id))
                .form(&[
                    ("pwd", share.passcode.as_str()),
                    ("vcode", ""),
                    ("vcode_str", ""),
                ]);
            check(self.json(req).await?)?;
            // reqwest retains the server BDCLND cookie verbatim; randsk is already URL-encoded.
        }
        let mut files = Vec::new();
        for page in 1..=200 {
            let mut req = self
                .baidu_get("/share/list")
                .query(&[
                    ("shorturl", short),
                    ("order", "name"),
                    ("desc", "0"),
                    ("num", "100"),
                ])
                .query(&[("page", page)]);
            req = if parent == "0" {
                req.query(&[("root", "1")])
            } else {
                req.query(&[("dir", parent)])
            };
            let data = check(self.json(req).await?)?;
            let batch = data["list"].as_array().ok_or("百度分享文件列表无效")?;
            for item in batch {
                let dir = number(&item["isdir"]) == 1;
                let id = text(&item[if dir { "path" } else { "fs_id" }]);
                if id.is_empty() {
                    return Err("百度文件标识缺失".into());
                }
                files.push(ShareFile {
                    id,
                    name: item["server_filename"]
                        .as_str()
                        .unwrap_or("未命名文件")
                        .into(),
                    size: number(&item["size"]),
                    is_dir: dir,
                    parent_id: parent.into(),
                    // Keep a file-specific link from the fresh listing private.
                    // Some responses have only one of these two fields.
                    token: json!({"md5": text(&item["md5"]), "dlink": text(&item["dlink"])})
                        .to_string(),
                });
            }
            if batch.len() < 100 {
                let share_id = text(&data["share_id"]);
                let metadata = json!({
                    "uk": data["uk"],
                    "shareid": if share_id.is_empty() {text(&data["shareid"])} else {share_id}
                });
                return Ok(ShareListing {
                    share: share.clone(),
                    title: "百度网盘分享".into(),
                    parent_id: parent.into(),
                    files,
                    stoken: metadata.to_string(),
                });
            }
        }
        Err("百度目录超过 20000 项，请分批下载".into())
    }
    pub async fn baidu_download(
        &self,
        share: &ShareLink,
        file: &ShareFile,
        token: &str,
    ) -> Result<Download, String> {
        let metadata: Value = serde_json::from_str(token).map_err(|_| "百度分享信息已过期")?;
        let account = check(
            self.json(
                self.baidu_get("/api/gettemplatevariable")
                    .query(&[("fields", r#"["bdstoken","uk","loginstate"]"#)]),
            )
            .await?,
        )?;
        let bdtoken = text(&account["result"]["bdstoken"]);
        if bdtoken.is_empty() || account["result"]["loginstate"] == 0 {
            return Err("请先登录百度网盘".into());
        }
        let current = text(&account["result"]["uk"]);
        let uk = text(&metadata["uk"]);
        let share_id = text(&metadata["shareid"]);
        if let Some(copy) = self.baidu_copy(&current, &uk, &share_id, file)? {
            return self.download_baidu_copy(&copy).await;
        }
        let sign_data = check(
            self.json(self.baidu_get("/share/tplconfig").query(&[
                ("fields", "sign,timestamp"),
                ("surl", share.id.as_str()),
                ("bdstoken", bdtoken.as_str()),
            ]))
            .await?,
        )?;
        let sign = text(&sign_data["data"]["sign"]);
        let timestamp = text(&sign_data["data"]["timestamp"]);
        if sign.is_empty() || timestamp.is_empty() || uk.is_empty() || share_id.is_empty() {
            return Err("百度分享签名不完整，请在官方窗口打开分享后重试".into());
        }
        let cookie = self
            .transport
            .jar
            .cookies(&"https://pan.baidu.com/".parse().unwrap())
            .and_then(|v| v.to_str().ok().map(String::from))
            .unwrap_or_default();
        let encoded = cookie
            .split(';')
            .map(str::trim)
            .find_map(|v| v.strip_prefix("BDCLND="))
            .unwrap_or_default();
        let decoded = url::form_urlencoded::parse(format!("k={encoded}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        let body = vec![
            ("encrypt", "0".to_string()),
            ("product", "share".to_string()),
            ("uk", uk.clone()),
            ("primaryid", share_id),
            (
                "fid_list",
                json!([file.id.parse::<u64>().map_err(|_| "百度文件 ID 无效")?]).to_string(),
            ),
            ("extra", json!({"sekey":decoded}).to_string()),
        ];
        let data = check(
            self.json(
                self.transport
                    .client
                    .post(self.endpoint("https://pan.baidu.com/api/sharedownload"))
                    .header("Referer", format!("https://pan.baidu.com/s/{}", share.id))
                    .query(&[
                        ("channel", "chunlei"),
                        ("clienttype", "0"),
                        ("web", "1"),
                        ("app_id", "250528"),
                        ("sign", &sign),
                        ("timestamp", &timestamp),
                        ("bdstoken", &bdtoken),
                    ])
                    .form(&body),
            )
            .await?,
        )?;
        if let Some(link) = share_address(&data, file)? {
            return self.baidu_download_descriptor(link).await;
        }
        // A fresh per-file URL can also be supplied by the listing. Do not
        // consult it after a denial, challenge or mismatched download result.
        let details: Value = serde_json::from_str(&file.token).unwrap_or_default();
        if let Some(url) = details["dlink"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self.baidu_download_descriptor(url.to_owned()).await;
        }
        let file = ShareFile {
            token: text(&details["md5"]),
            ..file.clone()
        };
        self.baidu_saved_share_download(&uk, &current, &file)
            .await?
            .ok_or_else(|| {
                if uk == current {
                    "这是当前账号的分享，请从「我的网盘」选择原文件取链。".into()
                } else {
                    super::BAIDU_COPY_REQUIRED.into()
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_link_matches_the_requested_file_without_rounding_ids() {
        let file = ShareFile {
            id: "9007199254740993".into(),
            name: "image.ffu".into(),
            size: 24_910_810_317,
            is_dir: false,
            parent_id: "/folder".into(),
            token: String::new(),
        };
        let url = "https://nd7.baidupcs.com/file/image";
        let item = json!({"fs_id":9007199254740993_u64,"size":"24910810317","dlink":url});
        let other =
            json!({"fs_id":9007199254740992_u64,"dlink":"https://nd7.baidupcs.com/file/text"});
        for response in [
            json!({"list":[other,item]}),
            json!({"list":json!([item]).to_string()}),
            json!({"list":item}),
            item.clone(),
        ] {
            assert_eq!(
                share_address(&response, &file).unwrap().as_deref(),
                Some(url)
            );
        }
        for response in [
            json!({"list":[other]}),
            json!({"list":[item,item]}),
            json!({"list":[{"size":298,"dlink":url}]}),
            json!({"list":[{"server_filename":"CRC.txt","dlink":url}]}),
        ] {
            assert!(share_address(&response, &file).is_err());
        }
        for response in [
            json!({"list":"opaque"}),
            json!({"list":[]}),
            json!({"list":[{"dlink":" "}]}),
            json!({"dlink":url}),
        ] {
            assert!(share_address(&response, &file).unwrap().is_none());
        }
    }
    #[test]
    fn verification_and_password_are_actionable_errors() {
        assert!(check(json!({"errno":9019})).unwrap_err().contains("验证"));
        assert!(check(json!({"errno":-9})).unwrap_err().contains("提取码"));
        assert!(check(json!({"errno":0,"list":[]})).is_ok());
    }
}
