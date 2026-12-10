//! Installing a newer climbid-data pack while the server runs.
//!
//! climbid-data publishes each pack as a GitHub release tagged
//! `<pack_id>-<YYYY-MM-DD>-<sha8>`, with `pack.db` and a `manifest.json` that
//! gives its schema version, size and SHA-256. A super admin checks for a newer
//! release on the Health page and installs it: the server downloads it beside
//! the current pack, checks the size, hash and schema, and compares it with the
//! pack in use. A pack that drops a climb or area a desk photo still uses is
//! refused unless the super admin insists. Then the old file is kept as
//! `<pack>.prev`, the new one takes its place, and every request from then on
//! reads it: no restart.
//!
//! Only releases from the configured list are ever downloaded, so a request
//! names a tag, never a URL.

use crate::desk::PackUses;
use crate::serve::{ApiError, Server};
use crate::web::{web, web_super_admin};
use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use climbid_engine_topo::pack::{Pack, SUPPORTED_PACK_SCHEMA_VERSIONS};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// Where climbid-data's releases are listed.
pub const DEFAULT_RELEASES_URL: &str = "https://api.github.com/repos/perryqh/climbid-data/releases";
/// The pack the server serves: Devil's Lake.
pub const DEFAULT_PACK_ID: &str = "devils_lake";
/// The largest pack.db the server downloads. Today's is about 1 MB.
pub const MAX_PACK_BYTES: u64 = 100 << 20;
/// The largest release list or manifest read.
const MAX_JSON_BYTES: u64 = 4 << 20;
/// How long one request to GitHub may take, download included.
const TIMEOUT: Duration = Duration::from_secs(120);
/// How many in-use climbs and areas an answer names; the count is always whole.
const MAX_LISTED: usize = 50;

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/web/admin/pack", get(status))
        .route("/web/admin/pack/check", post(check))
        .route("/web/admin/pack/install", post(install))
}

/// Pack updates for one pack file.
pub struct PackUpdates {
    /// The pack.db the server was started with (`--pack`). It may not exist yet.
    path: PathBuf,
    releases_url: String,
    pack_id: String,
    max_bytes: u64,
    client: reqwest::Client,
    /// One check or install at a time.
    busy: tokio::sync::Mutex<()>,
}

/// What the server knows about the installed pack, kept beside it as
/// `<pack>.release.json` once it has installed one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Installed {
    pub tag: String,
    pub published_at: Option<String>,
    pub sha256: String,
    pub bytes: u64,
    pub schema_version: u32,
    /// Unix seconds.
    pub installed_at: i64,
    pub installed_by: String,
}

impl PackUpdates {
    pub fn new(path: PathBuf, releases_url: String, pack_id: String) -> Result<Self> {
        anyhow::ensure!(!pack_id.trim().is_empty(), "--pack-id is empty");
        let client = reqwest::Client::builder()
            // GitHub refuses API requests without one.
            .user_agent(concat!("climbid-engine/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .build()
            .context("building the HTTP client for pack updates")?;
        Ok(Self {
            path,
            releases_url,
            pack_id,
            max_bytes: MAX_PACK_BYTES,
            client,
            busy: tokio::sync::Mutex::new(()),
        })
    }

    /// Refuses packs larger than `n` bytes instead of [`MAX_PACK_BYTES`].
    pub fn with_max_bytes(mut self, n: u64) -> Self {
        self.max_bytes = n;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `pack.db` → `pack.db.<suffix>`, beside it.
    fn beside(&self, suffix: &str) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| "pack.db".into());
        name.push(".");
        name.push(suffix);
        self.path.with_file_name(name)
    }

    /// Where the installed release is recorded.
    pub fn record_path(&self) -> PathBuf {
        self.beside("release.json")
    }

    /// Where the pack before the last install is kept.
    pub fn previous_path(&self) -> PathBuf {
        self.beside("prev")
    }

    /// The release installed from here, if any. A pack copied in by hand has none.
    pub fn installed(&self) -> Option<Installed> {
        let text = std::fs::read_to_string(self.record_path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// This pack's releases, newest first. Drafts, pre-releases, other packs'
    /// releases and releases missing either file are left out.
    async fn releases(&self) -> Result<Vec<Release>, ApiError> {
        let url = format!("{}?per_page=100", self.releases_url);
        let body = self
            .get(&url, Some("application/vnd.github+json"), MAX_JSON_BYTES)
            .await?;
        let list: Vec<GhRelease> = serde_json::from_slice(&body)
            .map_err(|e| ApiError::upstream(format!("the release list isn't readable: {e}")))?;
        Ok(pack_releases(list, &self.pack_id))
    }

    /// A GET, read whole, refusing anything over `max` bytes.
    async fn get(&self, url: &str, accept: Option<&str>, max: u64) -> Result<Vec<u8>, ApiError> {
        let mut resp = self.open(url, accept, max).await?;
        let mut out = Vec::new();
        while let Some(chunk) = next_chunk(&mut resp, url).await? {
            out.extend_from_slice(&chunk);
            if out.len() as u64 > max {
                return Err(too_big(max));
            }
        }
        Ok(out)
    }

    /// Starts a GET, refusing an error status or a body declared over `max` bytes.
    async fn open(
        &self,
        url: &str,
        accept: Option<&str>,
        max: u64,
    ) -> Result<reqwest::Response, ApiError> {
        let mut req = self.client.get(url);
        if let Some(a) = accept {
            req = req.header(header::ACCEPT, a);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ApiError::upstream(format!("couldn't reach {}: {e}", host(url))))?;
        if !resp.status().is_success() {
            return Err(ApiError::upstream(format!(
                "{} answered {}",
                host(url),
                resp.status()
            )));
        }
        if resp.content_length().is_some_and(|n| n > max) {
            return Err(too_big(max));
        }
        Ok(resp)
    }

    /// Downloads `release` beside the pack and checks it against its manifest:
    /// size, SHA-256, schema version and pack id, then opens it.
    async fn download(&self, release: &Release) -> Result<Downloaded, ApiError> {
        let manifest = self
            .get(&release.manifest_url, None, MAX_JSON_BYTES)
            .await?;
        let manifest: Manifest = serde_json::from_slice(&manifest).map_err(|e| {
            ApiError::upstream(format!(
                "{}: manifest.json isn't readable: {e}",
                release.tag
            ))
        })?;
        let file = manifest.check(release, &self.pack_id, self.max_bytes)?;

        let temp = Temp(Some(
            self.beside(&format!("download-{}", std::process::id())),
        ));
        let mut out = tokio::fs::File::create(temp.path())
            .await
            .map_err(ApiError::internal)?;
        let max = file.bytes.min(self.max_bytes);
        let mut resp = self.open(&release.pack_url, None, max).await?;
        let mut hash = Sha256::new();
        let mut got: u64 = 0;
        while let Some(chunk) = next_chunk(&mut resp, &release.pack_url).await? {
            got += chunk.len() as u64;
            if got > max {
                return Err(too_big(max));
            }
            hash.update(&chunk);
            out.write_all(&chunk).await.map_err(ApiError::internal)?;
        }
        out.sync_all().await.map_err(ApiError::internal)?;
        drop(out);
        if got != file.bytes {
            return Err(ApiError::upstream(format!(
                "{}: pack.db is {got} bytes, the manifest says {}",
                release.tag, file.bytes
            )));
        }
        let sha256 = hex(&hash.finalize());
        if !sha256.eq_ignore_ascii_case(&file.sha256) {
            return Err(ApiError::upstream(format!(
                "{}: pack.db's SHA-256 is {sha256}, the manifest says {}",
                release.tag, file.sha256
            )));
        }
        let path = temp.path().to_path_buf();
        let pack = tokio::task::spawn_blocking(move || Pack::open(&path))
            .await
            .map_err(ApiError::internal)?
            .map_err(|e| ApiError::upstream(format!("{}: {e:#}", release.tag)))?;
        Ok(Downloaded {
            temp,
            pack,
            sha256,
            bytes: got,
            schema_version: manifest.schema_version,
        })
    }

    /// Puts a checked download in place of the pack file, keeping the old one as
    /// `<pack>.prev`, and records the release.
    fn put_in_place(&self, mut d: Downloaded, record: &Installed) -> Result<Pack> {
        if self.path.exists() {
            std::fs::rename(&self.path, self.previous_path()).with_context(|| {
                format!(
                    "keeping {} as {}",
                    self.path.display(),
                    self.previous_path().display()
                )
            })?;
            let rec = self.record_path();
            if rec.exists() {
                std::fs::rename(&rec, self.beside("release.json.prev"))?;
            }
        }
        let from = d.temp.keep();
        std::fs::rename(&from, &self.path)
            .with_context(|| format!("moving the download to {}", self.path.display()))?;
        let tmp = self.beside("release.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(record)?)?;
        std::fs::rename(&tmp, self.record_path())?;
        Ok(d.pack)
    }
}

/// The next piece of a body, or None at its end.
async fn next_chunk(
    resp: &mut reqwest::Response,
    url: &str,
) -> Result<Option<axum::body::Bytes>, ApiError> {
    resp.chunk()
        .await
        .map_err(|e| ApiError::upstream(format!("download from {} broke off: {e}", host(url))))
}

/// A file deleted when dropped, unless kept.
struct Temp(Option<PathBuf>);

impl Temp {
    fn path(&self) -> &Path {
        self.0.as_deref().expect("not kept yet")
    }
    fn keep(&mut self) -> PathBuf {
        self.0.take().expect("kept once")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct Downloaded {
    temp: Temp,
    pack: Pack,
    sha256: String,
    bytes: u64,
    schema_version: u32,
}

fn host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
}

fn too_big(max: u64) -> ApiError {
    ApiError::upstream(format!("larger than {} MB, so not downloaded", max >> 20))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A file's SHA-256, as lowercase hex.
fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(hex(&h.finalize())),
            n => h.update(&buf[..n]),
        }
    }
}

// ---- GitHub's release list ----

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// One release of this pack, with both files.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub published_at: Option<String>,
    pub pack_url: String,
    pub manifest_url: String,
}

/// The list's releases of `pack_id`, newest first.
fn pack_releases(list: Vec<GhRelease>, pack_id: &str) -> Vec<Release> {
    let prefix = format!("{pack_id}-");
    let mut out: Vec<Release> = list
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease && r.tag_name.starts_with(&prefix))
        .filter_map(|r| {
            let url = |name: &str| {
                r.assets
                    .iter()
                    .find(|a| a.name == name)
                    .map(|a| a.browser_download_url.clone())
            };
            Some(Release {
                pack_url: url("pack.db")?,
                manifest_url: url("manifest.json")?,
                tag: r.tag_name,
                published_at: r.published_at,
            })
        })
        .collect();
    // Tags carry the date, so they break ties between equal times.
    out.sort_by(|a, b| {
        (b.published_at.as_deref(), b.tag.as_str()).cmp(&(a.published_at.as_deref(), &a.tag))
    });
    out
}

// ---- The manifest ----

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    #[serde(default)]
    pack_id: Option<String>,
    #[serde(default)]
    files: Vec<ManifestFile>,
    #[serde(default)]
    stats: Option<Stats>,
}

#[derive(Deserialize, Debug)]
struct ManifestFile {
    path: String,
    sha256: String,
    bytes: u64,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Stats {
    #[serde(default)]
    pub areas: Option<u64>,
    #[serde(default)]
    pub climbs: Option<u64>,
}

impl Manifest {
    /// The pack.db entry, once the manifest is one this server can install.
    fn check(&self, release: &Release, pack_id: &str, max: u64) -> Result<&ManifestFile, ApiError> {
        let bad = |m: String| ApiError::upstream(format!("{}: {m}", release.tag));
        if !SUPPORTED_PACK_SCHEMA_VERSIONS.contains(&self.schema_version) {
            return Err(bad(format!(
                "schema version {} isn't one this server reads ({SUPPORTED_PACK_SCHEMA_VERSIONS:?}); \
                 deploy a server that does first",
                self.schema_version
            )));
        }
        if let Some(id) = self.pack_id.as_deref().filter(|id| *id != pack_id) {
            return Err(bad(format!("it is pack {id:?}, not {pack_id:?}")));
        }
        let file = self
            .files
            .iter()
            .find(|f| f.path == "pack.db")
            .ok_or_else(|| bad("the manifest lists no pack.db".into()))?;
        if file.bytes > max {
            return Err(bad(format!(
                "pack.db is {} MB, more than the {} MB allowed",
                file.bytes >> 20,
                max >> 20
            )));
        }
        if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad("the manifest's SHA-256 for pack.db isn't one".into()));
        }
        Ok(file)
    }
}

// ---- Comparing packs ----

/// How a new pack differs from the one in use.
#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Diff {
    pub climbs: Counts,
    pub areas: Counts,
    /// Climbs and areas the new pack drops that desk photos still use, most
    /// used first, at most [`MAX_LISTED`].
    pub in_use: Vec<InUse>,
    /// How many there are in all.
    pub in_use_total: usize,
}

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Counts {
    pub before: usize,
    pub after: usize,
    pub added: usize,
    pub removed: usize,
    /// Kept, but renamed, regraded or moved to another area.
    pub changed: usize,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct InUse {
    pub kind: &'static str,
    pub uuid: String,
    pub name: String,
    /// Desk photo ids, at most [`MAX_LISTED`].
    pub photos: Vec<String>,
    pub photo_count: usize,
}

fn counts<V: PartialEq>(
    old: Option<&std::collections::HashMap<String, V>>,
    new: &std::collections::HashMap<String, V>,
) -> Counts {
    let empty = std::collections::HashMap::new();
    let old = old.unwrap_or(&empty);
    Counts {
        before: old.len(),
        after: new.len(),
        added: new.keys().filter(|k| !old.contains_key(*k)).count(),
        removed: old.keys().filter(|k| !new.contains_key(*k)).count(),
        changed: new
            .iter()
            .filter(|(k, v)| old.get(*k).is_some_and(|o| o != *v))
            .count(),
    }
}

/// Compares `new` with `old` (none: the server had no pack) and finds what
/// desk photos use that `new` drops.
pub fn diff(old: Option<&Pack>, new: &Pack, uses: &PackUses) -> Diff {
    let mut in_use = Vec::new();
    let mut gone = |kind: &'static str,
                    used: &BTreeMap<String, Vec<String>>,
                    has: &dyn Fn(&str) -> bool,
                    name: &dyn Fn(&str) -> Option<String>| {
        for (uuid, photos) in used {
            if !has(uuid) {
                in_use.push(InUse {
                    kind,
                    uuid: uuid.clone(),
                    name: name(uuid).unwrap_or_else(|| uuid.clone()),
                    photo_count: photos.len(),
                    photos: photos.iter().take(MAX_LISTED).cloned().collect(),
                });
            }
        }
    };
    gone(
        "climb",
        &uses.climbs,
        &|u| new.climbs.contains_key(u),
        &|u| old.and_then(|p| p.climbs.get(u)).map(|c| c.name.clone()),
    );
    gone("area", &uses.areas, &|u| new.areas.contains_key(u), &|u| {
        old.and_then(|p| p.areas.get(u)).map(|a| a.name.clone())
    });
    in_use.sort_by(|a, b| b.photo_count.cmp(&a.photo_count).then(a.uuid.cmp(&b.uuid)));
    let in_use_total = in_use.len();
    in_use.truncate(MAX_LISTED);
    Diff {
        climbs: counts(old.map(|p| &p.climbs), &new.climbs),
        areas: counts(old.map(|p| &p.areas), &new.areas),
        in_use,
        in_use_total,
    }
}

// ---- Routes ----

/// The updater, for a super admin, or the reason not.
fn updates(
    st: &Server,
    headers: &HeaderMap,
    write: bool,
) -> Result<(Arc<PackUpdates>, String), ApiError> {
    if web(st).is_none() {
        return Err(ApiError::not_found("no such page"));
    }
    let who = web_super_admin(st, headers, write)?;
    let up = st
        .pack_updates
        .clone()
        .ok_or_else(|| ApiError::not_found("pack updates aren't set up on this server (--pack)"))?;
    Ok((up, who.email))
}

fn no_store(r: impl IntoResponse) -> Response {
    let mut r = r.into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn desk(st: &Server) -> Result<Arc<crate::desk::State>, ApiError> {
    st.desk
        .clone()
        .ok_or_else(|| ApiError::not_found("the desk is off"))
}

#[derive(Serialize)]
struct StatusOut {
    pack_id: String,
    /// The release installed from here; none for a pack copied in by hand.
    installed: Option<Installed>,
    /// The pack file on disk, when there is one.
    file: Option<FileOut>,
    /// What the server is using now.
    areas: usize,
    climbs: usize,
    /// A previous pack is kept beside this one.
    previous: bool,
}

#[derive(Serialize)]
struct FileOut {
    bytes: u64,
    sha256: String,
}

/// `GET /web/admin/pack`: the pack in use.
async fn status(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    let (up, _) = updates(&st, &headers, false)?;
    let pack = desk(&st)?.pack();
    let up2 = up.clone();
    let file = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::metadata(&up2.path).ok()?.len();
        let sha256 = sha256_file(&up2.path).ok()?;
        Some(FileOut { bytes, sha256 })
    })
    .await
    .map_err(ApiError::internal)?;
    Ok(no_store(Json(StatusOut {
        pack_id: up.pack_id.clone(),
        installed: up.installed(),
        file,
        areas: pack.as_ref().map_or(0, |p| p.areas.len()),
        climbs: pack.as_ref().map_or(0, |p| p.climbs.len()),
        previous: up.previous_path().exists(),
    })))
}

#[derive(Serialize)]
struct ReleaseOut {
    tag: String,
    published_at: Option<String>,
    bytes: u64,
    sha256: String,
    schema_version: u32,
    stats: Option<Stats>,
}

#[derive(Serialize)]
struct CheckOut {
    latest: Option<ReleaseOut>,
    /// The newest release is the pack on disk (same SHA-256).
    up_to_date: bool,
}

/// `POST /web/admin/pack/check`: the newest release, and whether it's the
/// pack on disk. Reads only the release list and its manifest.
async fn check(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    let (up, _) = updates(&st, &headers, true)?;
    let Ok(_one) = up.busy.try_lock() else {
        return Err(ApiError::conflict(
            "a pack check or install is already running",
        ));
    };
    let Some(latest) = up.releases().await?.into_iter().next() else {
        return Ok(no_store(Json(CheckOut {
            latest: None,
            up_to_date: false,
        })));
    };
    let manifest = up.get(&latest.manifest_url, None, MAX_JSON_BYTES).await?;
    let manifest: Manifest = serde_json::from_slice(&manifest).map_err(|e| {
        ApiError::upstream(format!("{}: manifest.json isn't readable: {e}", latest.tag))
    })?;
    let file = manifest.check(&latest, &up.pack_id, up.max_bytes)?;
    let path = up.path.clone();
    let on_disk = tokio::task::spawn_blocking(move || sha256_file(&path).ok())
        .await
        .map_err(ApiError::internal)?;
    Ok(no_store(Json(CheckOut {
        up_to_date: on_disk.is_some_and(|s| s.eq_ignore_ascii_case(&file.sha256)),
        latest: Some(ReleaseOut {
            bytes: file.bytes,
            sha256: file.sha256.to_ascii_lowercase(),
            schema_version: manifest.schema_version,
            stats: manifest.stats.clone(),
            tag: latest.tag,
            published_at: latest.published_at,
        }),
    })))
}

#[derive(Deserialize)]
struct InstallIn {
    tag: String,
    /// Download, check and compare, but don't install.
    #[serde(default)]
    dry_run: bool,
    /// Install even though desk photos use climbs or areas the pack drops.
    #[serde(default)]
    force: bool,
}

#[derive(Serialize)]
struct InstallOut {
    /// False for a dry run.
    installed: bool,
    release: Installed,
    diff: Diff,
}

/// `POST /web/admin/pack/install`: downloads a release of this pack, checks it,
/// and puts it in place.
async fn install(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    Json(req): Json<InstallIn>,
) -> Result<Response, ApiError> {
    let (up, by) = updates(&st, &headers, true)?;
    let desk = desk(&st)?;
    let Ok(_one) = up.busy.try_lock() else {
        return Err(ApiError::conflict(
            "a pack check or install is already running",
        ));
    };
    let release = up
        .releases()
        .await?
        .into_iter()
        .find(|r| r.tag == req.tag)
        .ok_or_else(|| {
            ApiError::not_found(format!("no release {} of pack {}", req.tag, up.pack_id))
        })?;
    let d = up.download(&release).await?;
    let record = Installed {
        tag: release.tag.clone(),
        published_at: release.published_at.clone(),
        sha256: d.sha256.clone(),
        bytes: d.bytes,
        schema_version: d.schema_version,
        installed_at: climbid_engine_store::clock::now_unix(),
        installed_by: by.clone(),
    };
    let (d, diff) = {
        let desk = desk.clone();
        tokio::task::spawn_blocking(move || {
            let diff = diff(desk.pack().as_deref(), &d.pack, &desk.pack_uses());
            (d, diff)
        })
        .await
        .map_err(ApiError::internal)?
    };
    if req.dry_run {
        return Ok(no_store(Json(InstallOut {
            installed: false,
            release: record,
            diff,
        })));
    }
    if diff.in_use_total > 0 && !req.force {
        let body = serde_json::json!({
            "error": {
                "code": "in_use",
                "message": format!(
                    "{} drops {} climb(s) or area(s) that desk photos still use",
                    release.tag, diff.in_use_total
                ),
            },
            "diff": diff,
        });
        return Ok(no_store((StatusCode::CONFLICT, Json(body))));
    }
    let (pack, record) = {
        let up = up.clone();
        tokio::task::spawn_blocking(move || -> Result<(Pack, Installed)> {
            let pack = up.put_in_place(d, &record)?;
            Ok((pack, record))
        })
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?
    };
    {
        let desk = desk.clone();
        tokio::task::spawn_blocking(move || desk.set_pack(pack))
            .await
            .map_err(ApiError::internal)?;
    }
    println!(
        "pack: {by} installed {} ({} climbs, {} areas{})",
        record.tag,
        diff.climbs.after,
        diff.areas.after,
        if diff.in_use_total > 0 {
            format!(", {} in use dropped", diff.in_use_total)
        } else {
            String::new()
        }
    );
    Ok(no_store(Json(InstallOut {
        installed: true,
        release: record,
        diff,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_topo::pack::testing as pk;

    fn gh(tag: &str, at: &str, files: &[&str]) -> GhRelease {
        GhRelease {
            tag_name: tag.into(),
            published_at: Some(at.into()),
            draft: false,
            prerelease: false,
            assets: files
                .iter()
                .map(|f| GhAsset {
                    name: f.to_string(),
                    browser_download_url: format!("https://x/{tag}/{f}"),
                })
                .collect(),
        }
    }

    #[test]
    fn only_this_packs_whole_releases_newest_first() {
        let both = ["pack.db", "manifest.json"];
        let mut draft = gh(
            "devils_lake-2026-12-20-00000003",
            "2026-12-20T00:00:00Z",
            &both,
        );
        draft.draft = true;
        let list = vec![
            gh(
                "devils_lake-2026-12-07-00000001",
                "2026-12-07T23:56:15Z",
                &both,
            ),
            gh(
                "tiles-devils-lake-2026-12-01",
                "2026-12-21T00:00:00Z",
                &["manifest.json"],
            ),
            gh(
                "devils_lake-2026-12-14-00000002",
                "2026-12-14T23:00:00Z",
                &both,
            ),
            gh(
                "devils_lake-2026-12-15-00000004",
                "2026-12-15T23:00:00Z",
                &["manifest.json"],
            ),
            gh("other-2026-12-16-00000005", "2026-12-16T23:00:00Z", &both),
            draft,
        ];
        let tags: Vec<String> = pack_releases(list, "devils_lake")
            .into_iter()
            .map(|r| r.tag)
            .collect();
        assert_eq!(
            tags,
            [
                "devils_lake-2026-12-14-00000002",
                "devils_lake-2026-12-07-00000001"
            ]
        );
    }

    #[test]
    fn a_prefix_of_another_pack_id_isnt_a_match() {
        let both = ["pack.db", "manifest.json"];
        let list = vec![gh(
            "devils_lake_west-2026-12-07-1",
            "2026-12-07T00:00:00Z",
            &both,
        )];
        assert!(pack_releases(list, "devils_lake").is_empty());
    }

    fn release() -> Release {
        Release {
            tag: "devils_lake-2026-12-07-2d035f64".into(),
            published_at: None,
            pack_url: String::new(),
            manifest_url: String::new(),
        }
    }

    fn manifest(v: u32, id: Option<&str>, bytes: u64, sha: &str) -> Manifest {
        Manifest {
            schema_version: v,
            pack_id: id.map(str::to_string),
            files: vec![ManifestFile {
                path: "pack.db".into(),
                sha256: sha.into(),
                bytes,
            }],
            stats: None,
        }
    }

    #[test]
    fn manifests_the_server_cant_use_are_refused() {
        let sha = "a".repeat(64);
        let r = release();
        assert!(
            manifest(3, Some("devils_lake"), 10, &sha)
                .check(&r, "devils_lake", 100)
                .is_ok()
        );
        assert!(
            manifest(3, None, 10, &sha)
                .check(&r, "devils_lake", 100)
                .is_ok()
        );
        let msg = |m: Manifest| format!("{:?}", m.check(&r, "devils_lake", 100).unwrap_err());
        assert!(msg(manifest(99, None, 10, &sha)).contains("schema version 99"));
        assert!(msg(manifest(3, Some("yosemite"), 10, &sha)).contains("yosemite"));
        assert!(msg(manifest(3, None, 101, &sha)).contains("allowed"));
        assert!(msg(manifest(3, None, 10, "abc")).contains("SHA-256"));
        let mut none = manifest(3, None, 10, &sha);
        none.files[0].path = "other.db".into();
        assert!(msg(none).contains("no pack.db"));
    }

    fn test_pack() -> Pack {
        Pack::from_connection(&pk::connection()).unwrap()
    }

    #[test]
    fn diff_counts_and_finds_dropped_climbs_and_areas_in_use() {
        let old = test_pack();
        let mut new = old.clone();
        new.climbs.remove(pk::BIG_FLAT_IRON);
        new.climbs.remove(pk::FAR_CLIMB);
        new.areas.remove(pk::EMPTY_WALL);
        new.climbs.get_mut(pk::THE_FLATIRON).unwrap().grade = Some("5.7".into());
        let mut added = new.climbs[pk::WEST_CLIMB].clone();
        added.uuid = "new-climb".into();
        new.climbs.insert(added.uuid.clone(), added);

        let mut uses = PackUses::default();
        uses.climbs
            .insert(pk::BIG_FLAT_IRON.into(), vec!["a".into(), "b".into()]);
        uses.climbs
            .insert(pk::THE_FLATIRON.into(), vec!["a".into()]);
        uses.areas.insert(pk::EMPTY_WALL.into(), vec!["c".into()]);
        uses.areas.insert(pk::FLATIRON.into(), vec!["a".into()]);

        let d = diff(Some(&old), &new, &uses);
        assert_eq!(
            d.climbs,
            Counts {
                before: 5,
                after: 4,
                added: 1,
                removed: 2,
                changed: 1
            }
        );
        assert_eq!(
            d.areas,
            Counts {
                before: 6,
                after: 5,
                added: 0,
                removed: 1,
                changed: 0
            }
        );
        assert_eq!(d.in_use_total, 2);
        assert_eq!(d.in_use[0].uuid, pk::BIG_FLAT_IRON);
        assert_eq!(d.in_use[0].name, "Big Flat Iron");
        assert_eq!(d.in_use[0].kind, "climb");
        assert_eq!(d.in_use[0].photos, ["a", "b"]);
        assert_eq!(d.in_use[1].kind, "area");
        assert_eq!(d.in_use[1].name, "06: Empty Wall");
    }

    #[test]
    fn with_no_pack_before_everything_is_added_and_ids_in_use_still_count() {
        let new = test_pack();
        let mut uses = PackUses::default();
        uses.climbs
            .insert("not-in-any-pack".into(), vec!["a".into()]);
        let d = diff(None, &new, &uses);
        assert_eq!(d.climbs.added, 5);
        assert_eq!(d.climbs.before, 0);
        assert_eq!(d.in_use_total, 1);
        // No old pack to name it from.
        assert_eq!(d.in_use[0].name, "not-in-any-pack");
    }

    #[test]
    fn in_use_lists_are_capped_but_the_total_is_whole() {
        let new = test_pack();
        let mut uses = PackUses::default();
        for i in 0..(MAX_LISTED + 7) {
            uses.climbs.insert(format!("gone-{i:03}"), vec!["a".into()]);
        }
        let d = diff(Some(&new), &new, &uses);
        assert_eq!(d.in_use.len(), MAX_LISTED);
        assert_eq!(d.in_use_total, MAX_LISTED + 7);
    }

    #[test]
    fn files_beside_the_pack() {
        let up =
            PackUpdates::new("/srv/x/pack.db".into(), "http://h/r".into(), "p".into()).unwrap();
        assert_eq!(up.record_path(), Path::new("/srv/x/pack.db.release.json"));
        assert_eq!(up.previous_path(), Path::new("/srv/x/pack.db.prev"));
    }

    #[test]
    fn host_names_the_server_only() {
        assert_eq!(host("https://api.github.com/repos/x?y"), "api.github.com");
        assert_eq!(host("nonsense"), "nonsense");
    }
}
