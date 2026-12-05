use crate::Catalog;
use reqwest::{header, Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const LATEST: &str = "https://api.github.com/repos/KiwordApp/KiwordListen-skills/releases/latest";
const LIMIT: usize = 1 << 20;
const PREFIX: &str = "https://github.com/KiwordApp/KiwordListen-skills/releases/download/";

#[derive(Clone, Debug, Deserialize, Serialize, specta::Type)]
pub struct Cache {
    pub release: u64,
    pub etag: Option<String>,
    pub checked: u64,
    pub catalog: Catalog,
}

#[derive(Deserialize)]
struct Release {
    id: u64,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

pub struct ReleaseStore {
    path: PathBuf,
    latest: String,
    asset_prefix: String,
    client: Client,
    // A waiter observes the result of the refresh that overlapped its request.
    refresh: Mutex<(u64, Option<Result<Cache, String>>)>,
    generation: std::sync::atomic::AtomicU64,
}

impl ReleaseStore {
    pub fn new(path: PathBuf) -> Result<Self, String> {
        let client = Client::builder()
            .user_agent("Kiword-Listen")
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let u = attempt.url();
                if attempt.previous().len() < 4
                    && u.scheme() == "https"
                    && u.port().is_none()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && matches!(
                        u.host_str(),
                        Some(
                            "release-assets.githubusercontent.com"
                                | "objects.githubusercontent.com"
                        )
                    )
                {
                    attempt.follow()
                } else {
                    attempt.error("unexpected GitHub redirect")
                }
            }))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            path,
            client,
            latest: LATEST.into(),
            asset_prefix: PREFIX.into(),
            refresh: Mutex::new((0, None)),
            generation: 0.into(),
        })
    }

    pub fn cached(&self) -> Option<Cache> {
        let bytes = std::fs::read(&self.path).ok()?;
        let cache: Cache = serde_json::from_slice(&bytes).ok()?;
        Catalog::parse(&serde_json::to_vec(&cache.catalog).ok()?).ok()?;
        Some(cache)
    }

    pub async fn refresh(&self) -> Result<Cache, String> {
        use std::sync::atomic::Ordering;
        let entered = self.generation.load(Ordering::Acquire);
        let mut guard = self.refresh.lock().await;
        if guard.0 != entered {
            if let Some(result) = &guard.1 {
                return result.clone();
            }
        }
        let result = self.check().await;
        guard.0 += 1;
        guard.1 = Some(result.clone());
        self.generation.store(guard.0, Ordering::Release);
        result
    }

    async fn check(&self) -> Result<Cache, String> {
        let old = self.cached();
        let mut request = self.client.get(&self.latest);
        if let Some(tag) = old.as_ref().and_then(|c| c.etag.as_ref()) {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let mut cache = match response.status() {
            StatusCode::NOT_MODIFIED => old.ok_or("304 without valid cache")?,
            StatusCode::OK => {
                let etag = response
                    .headers()
                    .get(header::ETAG)
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned);
                let release: Release = serde_json::from_slice(&bounded(response, LIMIT).await?)
                    .map_err(|e| e.to_string())?;
                if release.draft || release.prerelease {
                    return Err("no stable release".into());
                }
                let asset = release
                    .assets
                    .iter()
                    .find(|a| a.name == "catalog.json")
                    .ok_or("catalog asset missing")?;
                let bytes = self
                    .asset(&asset.browser_download_url, "catalog.json", LIMIT)
                    .await?;
                Cache {
                    release: release.id,
                    etag,
                    checked: 0,
                    catalog: Catalog::parse(&bytes)?,
                }
            }
            status => return Err(format!("GitHub HTTP {}", status.as_u16())),
        };
        cache.checked = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs();
        save(&self.path, &cache)?;
        Ok(cache)
    }

    pub(crate) async fn asset(
        &self,
        raw: &str,
        name: &str,
        limit: usize,
    ) -> Result<Vec<u8>, String> {
        let url = Url::parse(raw).map_err(|e| e.to_string())?;
        let (tag, file) = url
            .as_str()
            .strip_prefix(&self.asset_prefix)
            .and_then(|p| p.split_once('/'))
            .ok_or("untrusted asset")?;
        if tag.is_empty()
            || !tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || file != name
        {
            return Err("invalid release asset".into());
        }
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() != StatusCode::OK {
            return Err(format!("asset HTTP {}", response.status()));
        }
        bounded(response, limit).await
    }
}

async fn bounded(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit - bytes.len() {
            return Err("response exceeds size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn save(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let parent = path.parent().ok_or("missing data directory")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut tmp, value).map_err(|e| e.to_string())?;
    tmp.flush()
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[tokio::test]
    async fn retries_failed_asset_and_preserves_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let release=serde_json::json!({"id":1,"draft":false,"prerelease":false,"assets":[
            {"name":"catalog.json","browser_download_url":format!("{address}/assets/v1/catalog.json")}
        ]}).to_string();
        let catalog = r#"{"schemaVersion":1,"categories":[],"skills":[]}"#;
        let replies = vec![
            (200, release.clone(), "v1", false),
            (200, catalog.into(), "", false),
            (304, String::new(), "", true),
            (404, String::new(), "", true),
            (429, String::new(), "", true),
            (200, release.clone(), "v2", true),
            (500, String::new(), "", false),
            (200, release, "v2", true),
            (200, catalog.into(), "", false),
        ];
        let server = std::thread::spawn(move || {
            for (status, body, etag, conditional) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let headers = BufReader::new(&stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .to_lowercase();
                assert_eq!(headers.contains("if-none-match: v1"), conditional);
                write!(stream,"HTTP/1.1 {status} Mock\r\nETag: {etag}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let mut store = ReleaseStore::new(temp.path().join("cache.json")).unwrap();
        store.latest = format!("{address}/latest");
        store.asset_prefix = format!("{address}/assets/");
        store.refresh().await.unwrap();
        store.refresh().await.unwrap();
        for _ in 0..3 {
            assert!(store.refresh().await.is_err());
            assert_eq!(store.cached().unwrap().etag.as_deref(), Some("v1"));
        }
        assert_eq!(store.refresh().await.unwrap().etag.as_deref(), Some("v2"));
        server.join().unwrap();
        assert!(store.refresh().await.is_err());
        assert_eq!(store.cached().unwrap().etag.as_deref(), Some("v2"));
    }
    #[test]
    fn cached_catalog_revalidates_the_agent_whitelist() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cache.json");
        let store = ReleaseStore::new(path.clone()).unwrap();
        // "claude-code" is whitelisted, so a cached catalog using it stays readable.
        let mut catalog = crate::tests::fixture();
        catalog["skills"][0]["agents"] = serde_json::json!(["claude-code"]);
        let cache = Cache {
            release: 1,
            etag: None,
            checked: 0,
            catalog: Catalog::parse(catalog.to_string().as_bytes()).unwrap(),
        };
        save(&path, &cache).unwrap();
        assert!(store.cached().is_some());
        // An unknown agent value fails revalidation, so the cached copy is dropped.
        let mut raw = serde_json::to_value(&cache).unwrap();
        raw["catalog"]["skills"][0]["agents"] = serde_json::json!(["warp"]);
        save(&path, &raw).unwrap();
        assert!(store.cached().is_none());
    }
    #[tokio::test]
    async fn release_to_install_update_offline_and_uninstall() {
        use crate::{
            managed::Managed,
            package::{digest, Package},
        };
        use std::io::{Cursor, Write};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let mut replies = Vec::new();
        for version in ["1.0.0", "2.0.0"] {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(
                "meeting-recap/SKILL.md",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            write!(zip, "---\nname: meeting-recap\n---\nVersion {version}").unwrap();
            let bytes = zip.finish().unwrap().into_inner();
            let mut catalog = crate::tests::fixture();
            let skill = &mut catalog["skills"][0];
            skill["version"] = version.into();
            skill["sha256"] = digest(&bytes).into();
            skill["url"] = format!("{PREFIX}{version}/meeting-recap-{version}.zip").into();
            let release = serde_json::json!({"id":1,"draft":false,"prerelease":false,"assets":[{"name":"catalog.json","browser_download_url":format!("{address}/assets/{version}/catalog.json")}]});
            replies.extend([
                release.to_string().into_bytes(),
                catalog.to_string().into_bytes(),
                bytes,
            ]);
        }
        let server = std::thread::spawn(move || {
            for bytes in replies {
                let (mut stream, _) = listener.accept().unwrap();
                for line in BufReader::new(&stream).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                )
                .unwrap();
                stream.write_all(&bytes).unwrap();
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let managed = Managed {
            root: tmp.path().join("skills"),
            data: tmp.path().join("data"),
        };
        let mut release = ReleaseStore::new(managed.data.join("catalog.json")).unwrap();
        release.latest = format!("{address}/latest");
        release.asset_prefix = format!("{address}/assets/");
        for version in ["1.0.0", "2.0.0"] {
            let skill = release.refresh().await.unwrap().catalog.skills.remove(0);
            let raw = skill.url.replace(PREFIX, &release.asset_prefix);
            let name = format!("{}-{}.zip", skill.id, skill.version);
            let bytes = release.asset(&raw, &name, 16 << 20).await.unwrap();
            managed
                .change(&skill, Some(&Package::verify(&skill, bytes).unwrap()))
                .unwrap();
            assert_eq!(
                managed.records().unwrap().codex[&skill.id].skill.version,
                version
            );
        }
        server.join().unwrap();
        assert!(release.refresh().await.is_err());
        let skill = release.cached().unwrap().catalog.skills.remove(0);
        assert!(managed.intact(&managed.records().unwrap().codex[&skill.id]));
        managed.change(&skill, None).unwrap();
        assert!(managed.records().unwrap().codex.is_empty());
    }
}
