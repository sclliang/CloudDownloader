//! BEP 19 metadata only. Never request addresses supplied by a torrent during inspection.
use super::{component, Node, Value, MAX_TORRENT};
use crate::direct;
use url::Url;

#[derive(Clone, Default, serde::Serialize)]
pub(super) struct Preview(Vec<Option<String>>);

impl std::fmt::Debug for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Preview").field(&self.0.len()).finish()
    }
}

fn seed(raw: &str, multiple: bool, count: usize) -> Option<Url> {
    let (scheme, rest) = raw.split_once("://")?;
    let url = direct::validate_url(raw).ok()?;
    if !url.scheme().eq_ignore_ascii_case(scheme)
        || raw.contains('\\')
        || rest.starts_with('/')
        || raw.trim() != raw
    {
        return None;
    }
    // A multi-file seed must be a directory. Bound expansion of repeated roots
    // before allocating URLs for up to 10,000 files.
    if (multiple && !url.path().ends_with('/'))
        || url.as_str().len().saturating_mul(count) > MAX_TORRENT
    {
        return None;
    }
    Some(url)
}

fn segment(node: &Node) -> Option<&str> {
    let text = std::str::from_utf8(node.bytes().ok()?).ok()?;
    component(text).ok()?;
    Some(text)
}

fn file_url(base: &Url, name: Option<&str>, entry: &Node, multiple: bool) -> Option<String> {
    if entry
        .optional(b"attr")
        .is_some_and(|attr| attr.bytes().is_ok_and(|v| v.contains(&b'p')))
    {
        return None; // Synthetic padding file.
    }
    let mut url = base.clone();
    if url.path().ends_with('/') {
        // The Web Seed uses the original name/path, even when the local display
        // path uses UTF-8 aliases. Push each segment to escape '%' and '#' safely.
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop_if_empty().push(name?);
        if multiple {
            let parts = entry.optional(b"path")?.list().ok()?;
            if parts.is_empty() {
                return None;
            }
            for part in parts {
                segments.push(segment(part)?);
            }
        }
    }
    (url.as_str().len() <= 16384).then(|| url.into())
}

pub(super) fn preview(root: &Node, info: &Node, magnet_seeds: Option<&[String]>) -> Preview {
    let files = info.optional(b"files").and_then(|n| n.list().ok());
    let entries = files.unwrap_or_else(|| std::slice::from_ref(info));
    let candidate = |raw: &str| seed(raw, files.is_some(), entries.len());
    let base = match magnet_seeds {
        Some(values) => values.iter().find_map(|raw| candidate(raw)),
        None => root.optional(b"url-list").and_then(|seeds| {
            let nodes = match &seeds.value {
                Value::List(items) => items.as_slice(),
                _ => std::slice::from_ref(seeds),
            };
            nodes
                .iter()
                .find_map(|node| candidate(std::str::from_utf8(node.bytes().ok()?).ok()?))
        }),
    };
    let Some(base) = base else {
        return Preview::default();
    };
    let name = info.optional(b"name").and_then(segment);
    let mut remaining = MAX_TORRENT;
    let mut urls = Vec::with_capacity(entries.len());
    for entry in entries {
        let url = file_url(&base, name, entry, files.is_some());
        if let Some(value) = &url {
            let Some(left) = remaining.checked_sub(value.len()) else {
                return Preview::default();
            };
            remaining = left;
        }
        urls.push(url);
    }
    if remaining == MAX_TORRENT {
        return Preview::default();
    }
    Preview(urls)
}

#[cfg(test)]
mod tests {
    use crate::bt::{parse, tests::single};
    use serde_json::{json, Value};

    fn inspect(mut data: Vec<u8>, urls: &[&str]) -> Value {
        let original = parse(&data).unwrap();
        data.pop();
        data.extend(b"8:url-list");
        if urls.len() != 1 {
            data.push(b'l');
        }
        for url in urls {
            data.extend(format!("{}:{url}", url.len()).as_bytes());
        }
        if urls.len() != 1 {
            data.push(b'e');
        }
        data.push(b'e');
        let torrent = parse(&data).unwrap();
        assert_eq!(torrent.info_hash, original.info_hash);
        assert_eq!(torrent.files, original.files);
        assert!(!format!("{torrent:?}").contains("https://"));
        serde_json::to_value(torrent).unwrap()["directUrls"].clone()
    }

    #[test]
    fn single_file_explicit_url_or_escaped_name() {
        let data = single("文 #%.txt", b"x");
        assert_eq!(
            inspect(data.clone(), &["https://cdn.test/blob?id=42#fragment"]),
            json!(["https://cdn.test/blob?id=42"])
        );
        assert_eq!(
            inspect(data, &["ftp://cdn.test/", "https://cdn.test/p/"]),
            json!(["https://cdn.test/p/%E6%96%87%20%23%25.txt"])
        );
    }

    #[test]
    fn directory_uses_original_components_and_skips_padding() {
        let data = b"d4:infod5:filesld6:lengthi1e4:pathl3:foo4:a #be10:path.utf-8l3:bareed4:attr1:p6:lengthi1e4:pathl3:padeee4:name4:root10:name.utf-83:alt12:piece lengthi2e6:pieces20:12345678901234567890ee";
        assert_eq!(
            inspect(
                data.to_vec(),
                &["https://cdn.test/file", "https://cdn.test/pub/"]
            ),
            json!(["https://cdn.test/pub/root/foo/a%20%23b", null])
        );
        assert_eq!(
            inspect(data.to_vec(), &["https://cdn.test/file"]),
            json!([])
        );
    }

    #[test]
    fn no_seed_or_invalid_seeds_leave_bt_preview_intact() {
        let data = single("file", b"x");
        assert_eq!(
            serde_json::to_value(parse(&data).unwrap()).unwrap()["directUrls"],
            json!([])
        );
        assert_eq!(
            inspect(
                data,
                &[
                    "file:///disk",
                    "http://user:secret@cdn.test/",
                    "javascript:alert(1)"
                ]
            ),
            json!([])
        );
    }

    #[test]
    fn rejects_oversized_repeated_seed_roots() {
        let source = format!("https://cdn.test/{}/", "x".repeat(600));
        assert!(super::seed(&source, true, 10_000).is_none());
        assert!(super::seed(&source, true, 2).is_some());
    }

    #[test]
    fn magnet_uses_only_current_ws_for_cached_and_new_metadata() {
        use crate::bt::{cache, cache_path, magnet, magnet_seeds, magnet_torrent, read};
        let base = std::env::temp_dir().join(format!("cloud-bt-ws-{}", uuid::Uuid::new_v4()));
        let mut data = single("a #.txt", b"x");
        data.pop();
        let private = "https://private.test/";
        data.extend(format!("8:url-list{}:{private}e", private.len()).as_bytes());
        let hash = cache(&base, &data).unwrap().info_hash;
        let path = cache_path(&base, &hash).unwrap();
        let input =
            format!("magnet:?xt=urn:btih:{hash}&ws=file:///bad&ws=https%3A%2F%2Fcdn.test%2F");
        let seeds = magnet_seeds(&input);
        assert!(!magnet(&input).unwrap().1.contains("ws="));
        for incoming in [None, Some(data.as_slice())] {
            for (urls, expected) in [
                (&seeds[..], json!(["https://cdn.test/a%20%23.txt"])),
                (&seeds[..1], json!([])),
                (&seeds[..0], json!([])),
            ] {
                let torrent = magnet_torrent(&base, &hash, urls, incoming).unwrap();
                assert_eq!(
                    serde_json::to_value(torrent).unwrap()["directUrls"],
                    expected
                );
            }
            assert_eq!(read(&path).unwrap(), data);
        }
        assert!(magnet_torrent(&base, &hash, &seeds, Some(&single("b", b"x"))).is_err());
        assert_eq!(read(&path).unwrap(), data);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(base.join("bt-torrents")).unwrap();
        std::fs::remove_dir(base).unwrap();
    }
}
