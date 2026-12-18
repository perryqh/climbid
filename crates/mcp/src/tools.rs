//! The tools and resources. Each tool answers JSON (also as structured
//! content); `identify_photo` adds the photo with its inliers and lines drawn.
//!
//! Every tool is read-only except `approve_suggestion` and `reject_suggestion`,
//! which need `--allow-writes` and an operator account (`--as`) with the crag
//! admin role on the suggestion's crag.
//!
//! Served over HTTP from inside `serve` ([`crate::http`]), the same tools act
//! on the live server as the signed-in caller: crag admins see their own crags
//! and decide suggestions there, super admins see everything and the health
//! counters. Photos come as base64 there, since the server can't read the
//! caller's disk, and `run_eval_identify` isn't served (minutes of the
//! server's CPU).
//!
//! What a tool can't do (a missing file, a refusal) comes back as a tool error
//! the agent reads, not a protocol error.

use crate::eval::{Diff, Summary, diff, latest_report};
use crate::explain::{Explanation, explain};
use crate::{Config, Opened};
use anyhow::{Context, Result};
use base64::Engine as _;
use climbid_engine_matcher::eval::render_overlay;
use climbid_engine_matcher::eval_identify::{self, Labels};
use climbid_engine_matcher::identify::{Identification, Index, Verdict, identify, query_inliers};
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_matcher::transfer::Projected;
use climbid_engine_server::coverage::{self, CoverageOut, Totals, Viewer};
use climbid_engine_server::operator_http::Caller;
use climbid_engine_server::serve::{
    IdentifyResponse, ImageSize, Miss, PhotoStats, Server, Shaped, enrich, retake_hint, shape,
};
use climbid_engine_store::accounts::{Crags, Role, Who};
use climbid_engine_store::metrics::DAY;
use climbid_engine_topo::db::UserId;
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::Pack;
use climbid_engine_topo::photo::{PhotoFacts, check_pixels};
use climbid_engine_topo::store::Store;
use climbid_engine_topo::validate::{self, Issue};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, ListResourceTemplatesResult, ListResourcesResult,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
    Resource, ResourceContents, ResourceTemplate, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::OnceCell;

/// The identify contract and how-it-works page, as built: the agent reads the
/// thresholds and the answer's shape from the same text the server was built with.
const IDENTIFY_CONTRACT: &str = include_str!("../../../contracts/identify-v1.yaml");
const HOW_IT_WORKS: &str = include_str!("../../../docs/how-it-works.md");

/// The longest side of the photo `identify_photo` sends back.
pub const IMAGE_MAX_SIDE: u32 = 1024;
/// At most this many candidates in a trace, best first.
pub const TRACE_CANDIDATES: usize = 10;
/// At most this many climbs `lookup_climb` lists.
pub const LOOKUP_LIMIT: usize = 20;
/// Weeks of reports per wall in `health`.
const REPORT_WEEKS: i64 = 8;
/// The largest photo a tool takes as `photo_base64`, decoded. A phone's JPEG
/// is 2 to 6 MB.
pub const PHOTO_MAX_BYTES: usize = 8 * 1024 * 1024;
/// [`PHOTO_MAX_BYTES`] as base64.
pub const PHOTO_MAX_BASE64: usize = PHOTO_MAX_BYTES.div_ceil(3) * 4;

/// The MCP server: the config, and the data once a tool first needs it.
#[derive(Clone)]
pub struct Operator {
    config: Arc<Config>,
    opened: Arc<OnceCell<Arc<Opened>>>,
    /// Served at `/mcp` from inside `serve`: the caller comes with each
    /// request, and paths on the caller's machine can't be read.
    http: bool,
    tool_router: ToolRouter<Self>,
}

/// A tool's failure, as the agent sees it.
fn fail(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

/// A tool's JSON answer: structured, and as text for clients that read only text.
fn answer(value: &impl Serialize) -> CallToolResult {
    match serde_json::to_value(value) {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => fail(format!("couldn't encode the answer: {e}")),
    }
}

/// [`log`]s `r` and gives it back.
fn logged(tool: &str, r: CallToolResult) -> CallToolResult {
    log(tool, &r);
    r
}

/// Logs which tool ran and how it ended: no paths, locations or photo data.
fn log(tool: &str, r: &CallToolResult) {
    let how = if r.is_error == Some(true) {
        "error"
    } else {
        "ok"
    };
    eprintln!("climbid mcp: {tool} {how}");
}

/// Runs blocking work (SQLite, the matcher) off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .context("the work panicked")?
}

// ---- Inputs ----

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IdentifyIn {
    /// A JPEG on this machine (stdio only). Give this or `photo_base64`.
    pub path: Option<String>,
    /// The JPEG itself, base64, at most 8 MB before encoding. Over HTTP this
    /// is the only way to send a photo; it is never kept.
    pub photo_base64: Option<String>,
    /// Where it was taken. Without both lat and lng, the photo's own EXIF GPS is used.
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    /// How sure the phone was of its location, in metres (changes only the retake hint).
    pub accuracy_m: Option<f64>,
    /// Send the photo back with the inliers and lines drawn on it. Default true.
    pub image: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExplainIn {
    /// A JPEG on this machine (stdio only). The server keeps neither photos nor
    /// traces of identify requests, so a past request id can't be explained:
    /// run it on the photo instead. Give this or `photo_base64`.
    pub path: Option<String>,
    /// The JPEG itself, base64, at most 8 MB before encoding (the only way
    /// over HTTP). Never kept.
    pub photo_base64: Option<String>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct EvalIn {
    /// labels.json: which references' rock each unannotated field photo shows.
    pub labels: Option<String>,
    /// A folder of JPEGs that show no reference rock (`scripts/fetch_negatives.sh`).
    pub negatives: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CragIn {
    /// A crag (or wall): its `OpenBeta` uuid, or part of its name. Omit for every crag.
    pub crag: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct HealthIn {
    /// hour, day (default) or week.
    pub window: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IdIn {
    /// The suggestion's id, from `pending_suggestions`.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LookupIn {
    /// Part of the climb's name, any case.
    pub name: String,
    /// Only climbs in (or below) this area: its uuid, or part of its name.
    pub area: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SidecarIn {
    /// A route-line sidecar on this machine, `<photo-id>.json` (stdio only).
    /// Give this or `sidecar_json`.
    pub path: Option<String>,
    /// The sidecar's JSON itself (the only way over HTTP).
    pub sidecar_json: Option<String>,
    /// Its photo on this machine, to check size and hash (stdio only).
    /// Default: `<photo-id>.jpg` beside `path`, if there.
    pub photo: Option<String>,
    /// Its photo as base64, at most 8 MB before encoding, to check size and hash.
    pub photo_base64: Option<String>,
}

// ---- Outputs ----

#[derive(Debug, Serialize)]
struct CandidateOut {
    reference: String,
    wall: String,
    distance_m: Option<f64>,
    matches: usize,
    inliers: usize,
    inlier_ratio: f64,
    spread: f64,
    warp: Option<climbid_engine_matcher::Warp>,
    /// Passed every check: an answer.
    verified: bool,
    /// Worth naming in a "not sure".
    plausible: bool,
}

#[derive(Debug, Serialize)]
struct Trace {
    references_compared: usize,
    out_of_range: usize,
    fell_back: bool,
    /// The photo had a location (given, or in its EXIF). The location itself
    /// isn't echoed back.
    had_location: bool,
    /// Keypoints found in the photo.
    features: usize,
    candidates: Vec<CandidateOut>,
    /// Walls other than the answer's that came closest, best first.
    runner_up_walls: Vec<String>,
}

#[derive(Debug, Serialize)]
struct IdentifyOut {
    /// match, `not_sure` or `no_match`.
    verdict: &'static str,
    /// The answer as `/v1/identify` would give it (contract identify-v1).
    answer: IdentifyResponse,
    trace: Trace,
    why: Explanation,
}

#[derive(Debug, Serialize)]
struct EvalOut {
    summary: Summary,
    /// The newest report in the eval folder, and how this run differs from it.
    latest: Option<LatestOut>,
}

#[derive(Debug, Serialize)]
struct LatestOut {
    file: String,
    summary: Option<Summary>,
    diff: Option<Diff>,
}

#[derive(Debug, Serialize)]
struct HealthOut {
    window: &'static str,
    identify: climbid_engine_store::metrics::Window,
    /// Day by day, oldest first (week only).
    #[serde(skip_serializing_if = "Option::is_none")]
    days: Option<Vec<climbid_engine_server::health::Day>>,
    /// Climbers' reports per wall, last 8 weeks.
    reports: Option<climbid_engine_server::health::ReportsOut>,
    references: usize,
    desk_photos: Option<usize>,
    /// The counters are written by the running server once a minute.
    note: &'static str,
}

#[derive(Debug, Serialize)]
struct ClimbOut {
    uuid: String,
    name: String,
    grade: Option<String>,
    area_uuid: String,
    area: Option<String>,
    /// The area's parent: the crag.
    crag: Option<String>,
    mountain_project_url: Option<String>,
}

#[derive(Debug, Serialize)]
struct SidecarOut {
    ok: bool,
    lines: usize,
    issues: Vec<Issue>,
    /// What the sidecar was checked against beyond itself.
    checked_photo: bool,
    checked_pack: bool,
}

#[derive(Debug, Serialize)]
struct Decided {
    id: String,
    state: &'static str,
}

// ---- Helpers ----

fn verdict_word(v: &Verdict) -> &'static str {
    match v {
        Verdict::Match { .. } => "match",
        Verdict::Unsure { .. } => "not_sure",
        Verdict::NoMatch => "no_match",
    }
}

/// A photo a tool was given: a path on the operator's machine (stdio only),
/// or the bytes themselves.
pub enum Photo {
    Path(String),
    Bytes(Vec<u8>),
}

impl Photo {
    /// The photo from a tool's `path` and `photo_base64`: at most one of them,
    /// never a path over HTTP, and no more than [`PHOTO_MAX_BYTES`]. None when
    /// neither was given.
    pub fn from_input(
        http: bool,
        path: Option<String>,
        base64: Option<&str>,
        path_name: &str,
    ) -> Result<Option<Self>> {
        match (path, base64) {
            (Some(_), Some(_)) => {
                anyhow::bail!("give {path_name} or photo_base64, not both")
            }
            (Some(_), None) if http => anyhow::bail!(
                "{path_name} is a file on your machine, which the server can't read: \
                 send the photo as photo_base64"
            ),
            (Some(p), None) => Ok(Some(Self::Path(p))),
            (None, Some(b)) => {
                let b = b.trim();
                anyhow::ensure!(
                    b.len() <= PHOTO_MAX_BASE64,
                    "photo_base64 is too large: the photo must be at most {} MB",
                    PHOTO_MAX_BYTES >> 20
                );
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b)
                    .context("photo_base64 isn't base64")?;
                Ok(Some(Self::Bytes(bytes)))
            }
            (None, None) => Ok(None),
        }
    }

    /// What messages call it: the path, or "the photo".
    fn name(&self) -> &str {
        match self {
            Self::Path(p) => p,
            Self::Bytes(_) => "the photo",
        }
    }

    fn bytes(self) -> Result<Vec<u8>> {
        match self {
            Self::Path(p) => std::fs::read(&p).with_context(|| format!("reading {p}")),
            Self::Bytes(b) => Ok(b),
        }
    }
}

/// The photo, refused as the API refuses an upload.
fn read_jpeg(photo: Photo) -> Result<(Vec<u8>, PhotoFacts, String)> {
    let name = photo.name().to_string();
    let bytes = photo.bytes()?;
    anyhow::ensure!(
        bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "{name} isn't a JPEG"
    );
    let facts =
        PhotoFacts::from_bytes(&bytes).with_context(|| format!("{name} isn't a readable JPEG"))?;
    check_pixels(facts.raw_width, facts.raw_height)?;
    Ok((bytes, facts, name))
}

/// Runs identify on the photo, as the server does.
fn run_identify(
    opened: &Opened,
    photo: Photo,
    lat: Option<f64>,
    lng: Option<f64>,
) -> Result<(Identification, Extracted, PhotoFacts, Option<[f64; 2]>)> {
    let (bytes, facts, name) = read_jpeg(photo)?;
    let query =
        Extracted::from_bytes(&bytes).with_context(|| format!("{name} isn't a readable JPEG"))?;
    let gps = lat.zip(lng).map(|(a, b)| [a, b]).or(facts.gps);
    let st = &opened.server;
    let index = st
        .index
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id = identify(&index, &query, gps, &[], st.radius_m, &st.params);
    Ok((id, query, facts, gps))
}

fn trace(
    id: &Identification,
    features: usize,
    had_location: bool,
    p: &climbid_engine_matcher::transfer::Params,
) -> Trace {
    let answer_wall = id.best().map(|c| c.wall().to_string());
    let mut runner_up_walls: Vec<String> = Vec::new();
    for c in &id.candidates {
        let w = c.wall().to_string();
        if Some(&w) != answer_wall.as_ref() && !runner_up_walls.contains(&w) {
            runner_up_walls.push(w);
        }
        if runner_up_walls.len() == 3 {
            break;
        }
    }
    Trace {
        references_compared: id.candidates.len(),
        out_of_range: id.out_of_range,
        fell_back: id.fell_back,
        had_location,
        features,
        candidates: id
            .candidates
            .iter()
            .take(TRACE_CANDIDATES)
            .map(|c| CandidateOut {
                reference: c.reference.clone(),
                wall: c.wall().to_string(),
                distance_m: c.distance_m,
                matches: c.matches,
                inliers: c.inliers,
                inlier_ratio: c.inlier_ratio,
                spread: c.spread,
                warp: c.warp,
                verified: c.verified(p),
                plausible: c.plausible(p),
            })
            .collect(),
        runner_up_walls,
    }
}

/// The photo at working size, with the inliers of the answer (or of the
/// closest reference when there is none) and the carried lines drawn, as a
/// base64 JPEG no larger than [`IMAGE_MAX_SIDE`].
fn overlay(opened: &Opened, id: &Identification, query: &Extracted) -> Result<String> {
    let st = &opened.server;
    let best = id.best().or(id.candidates.first());
    let inliers = match best {
        Some(c) => {
            let index = st
                .index
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            index
                .references
                .iter()
                .find(|r| r.id == c.reference)
                .map_or_else(Vec::new, |r| query_inliers(r, query, &st.params))
        }
        None => vec![],
    };
    let lines: Vec<Projected> = id.lines.iter().map(|l| l.line.clone()).collect();
    let img = render_overlay(query, &inliers, &lines)?;
    let img = image::DynamicImage::ImageRgb8(img);
    let img = if img.width().max(img.height()) > IMAGE_MAX_SIDE {
        img.resize(
            IMAGE_MAX_SIDE,
            IMAGE_MAX_SIDE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let mut jpeg = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut jpeg),
        image::ImageFormat::Jpeg,
    )?;
    Ok(base64::engine::general_purpose::STANDARD.encode(jpeg))
}

/// Who reads the review queues and coverage: the operator's account, or with
/// none, everything (the operator has the database file anyway). Never used to
/// write.
fn reader(who: Option<&Who>) -> Who {
    who.cloned().unwrap_or_else(|| Who {
        id: UserId(0),
        sub: String::new(),
        email: "operator".into(),
        role: Role::SuperAdmin,
        areas: vec![],
    })
}

/// Areas `q` names: a uuid in the pack, else every area whose name contains it.
fn areas_named(pack: Option<&Pack>, q: &str) -> Vec<String> {
    let q = q.trim();
    let Some(pack) = pack else {
        return vec![q.to_string()];
    };
    if pack.areas.contains_key(q) {
        return vec![q.to_string()];
    }
    let lower = q.to_lowercase();
    let mut v: Vec<String> = pack
        .areas
        .values()
        .filter(|a| a.name.to_lowercase().contains(&lower))
        .map(|a| a.uuid.clone())
        .collect();
    v.sort();
    v
}

/// Whether `area` is in (or below) one of `areas`.
fn within(pack: Option<&Pack>, area: Option<&str>, areas: &[String]) -> bool {
    Crags::Within(areas.to_vec()).allows(pack, area)
}

/// A record as JSON without where the climber stood.
fn without_location(v: Value) -> Value {
    match v {
        Value::Object(mut m) => {
            for k in ["lat", "lng", "accuracy_m", "gps"] {
                m.remove(k);
            }
            Value::Object(m)
        }
        other => other,
    }
}

// ---- The tools ----

/// What a tool needs of an HTTP caller, beyond the crag admin role the gate
/// already checked. Over stdio the operator reads everything (or their `--as`
/// account's crags).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    /// Crag admin or super admin, scoped to their crags.
    Read,
    /// Super admin: the server-wide counters.
    SuperAdmin,
    /// Crag admin or super admin, plus one of their identify allowance and an
    /// identify slot, as the identify API takes.
    Identify,
}

/// An upload permit and an identify slot, held while an HTTP identify runs.
type Permits = (
    tokio::sync::OwnedSemaphorePermit,
    tokio::sync::OwnedSemaphorePermit,
);

/// The signed-in caller of an HTTP request, as the gate left it.
fn http_caller(ctx: &RequestContext<RoleServer>) -> Option<Who> {
    ctx.extensions
        .get::<axum::http::request::Parts>()
        .and_then(|p| p.extensions.get::<Caller>())
        .map(|c| c.0.clone())
}

#[tool_router]
impl Operator {
    pub fn new(config: Config) -> Self {
        Self {
            config: Arc::new(config),
            opened: Arc::new(OnceCell::new()),
            http: false,
            tool_router: Self::tool_router(),
        }
    }

    /// The tools on the running server's own state, for one HTTP request
    /// (see [`crate::http`]). Writes act as the caller, within their crags.
    pub fn live(server: Arc<Server>) -> Self {
        let opened = OnceCell::new_with(Some(Arc::new(Opened { server, who: None })));
        Self {
            config: Arc::new(Config::served()),
            opened: Arc::new(opened),
            http: true,
            tool_router: Self::tool_router(),
        }
    }

    /// The data, opened on first use (building the index can take a while the
    /// first time; features are cached after that).
    pub async fn opened(&self) -> Result<Arc<Opened>> {
        let config = self.config.clone();
        self.opened
            .get_or_try_init(|| async move {
                blocking(move || Opened::open(&config).map(Arc::new)).await
            })
            .await
            .cloned()
    }

    /// Whether an HTTP caller may use the tools at all: a crag admin or super
    /// admin, as the gate checked. Always over stdio.
    fn http_gate(&self, ctx: &RequestContext<RoleServer>) -> Result<Option<Who>, CallToolResult> {
        if !self.http {
            return Ok(None);
        }
        match http_caller(ctx) {
            Some(who) if who.can_edit() => Ok(Some(who)),
            Some(_) => Err(fail("the MCP tools are for crag admins and super admins")),
            None => Err(fail("not signed in")),
        }
    }

    /// The data, who reads it, and for identify the permits to hold while it runs.
    async fn access(
        &self,
        ctx: &RequestContext<RoleServer>,
        need: Need,
    ) -> Result<(Arc<Opened>, Who, Option<Permits>), CallToolResult> {
        let caller = self.http_gate(ctx)?;
        let o = self.opened().await.map_err(|e| fail(format!("{e:#}")))?;
        let Some(who) = caller else {
            let who = reader(o.who.as_ref());
            return Ok((o, who, None));
        };
        if need == Need::SuperAdmin && !who.is_super_admin() {
            return Err(fail("only super admins can see server health"));
        }
        let permits = match need {
            Need::Identify => Some(
                o.server
                    .operator_identify(&who)
                    .await
                    .map_err(|e| fail(e.message().to_string()))?,
            ),
            _ => None,
        };
        Ok((o, who, permits))
    }

    async fn with_opened(
        &self,
        tool: &str,
        ctx: &RequestContext<RoleServer>,
        need: Need,
        f: impl FnOnce(Arc<Opened>, Who) -> Result<CallToolResult> + Send + 'static,
    ) -> CallToolResult {
        let r = match self.access(ctx, need).await {
            Ok((o, who, permits)) => blocking(move || {
                let _permits = permits;
                f(o, who)
            })
            .await
            .unwrap_or_else(|e| fail(format!("{e:#}"))),
            Err(r) => r,
        };
        log(tool, &r);
        r
    }

    /// The pack: the live server's over HTTP, else the data folder's file
    /// (without opening the rest of the data).
    async fn pack(&self) -> Result<Option<Arc<Pack>>> {
        if self.http {
            return Ok(self.opened().await?.pack());
        }
        let path = self.config.pack.clone();
        blocking(move || Ok(path.as_deref().map(Pack::open).transpose()?.map(Arc::new))).await
    }

    #[tool(
        description = "Run the real identify on a JPEG on this machine. Returns the verdict (match, not_sure or no_match), the answer as /v1/identify gives it (wall, climbs with tier and lines, retake hint), the trace (references compared, inliers, ratio, spread and homography per candidate, which check failed, runner-up walls) and why in plain words. Unless image is false, also the photo with the inliers (cyan) and carried lines drawn: green solid, yellow dashed, red legend only."
    )]
    async fn identify_photo(
        &self,
        Parameters(i): Parameters<IdentifyIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let photo = match self.photo(i.path.clone(), i.photo_base64.as_deref()) {
            Ok(p) => p,
            Err(r) => return Ok(logged("identify_photo", r)),
        };
        Ok(self
            .with_opened("identify_photo", &ctx, Need::Identify, move |o, _| {
                let (id, query, facts, gps) = run_identify(&o, photo, i.lat, i.lng)?;
                let st = &o.server;
                let shaped = shape(&id, st.radius_m, &st.params);
                let retake = retake_hint(&Miss::of(
                    &id,
                    &shaped,
                    PhotoStats::of(&query),
                    gps,
                    i.accuracy_m,
                ));
                let Shaped {
                    status,
                    new_view,
                    area_uuid,
                    climbs,
                    suggestions,
                } = shaped;
                let mut resp = IdentifyResponse {
                    request_id: "local".into(),
                    status,
                    image: ImageSize {
                        width: facts.width,
                        height: facts.height,
                    },
                    area_uuid,
                    area_name: None,
                    climbs,
                    also_on_boulder: vec![],
                    suggestions,
                    retake,
                    new_view,
                    photo_kept: false,
                    keep_later_days: None,
                    coach_left: None,
                };
                if let Some(pack) = o.pack() {
                    enrich(&mut resp, &pack);
                }
                let out = IdentifyOut {
                    verdict: verdict_word(&id.verdict),
                    trace: trace(&id, query.len(), gps.is_some(), &st.params),
                    why: explain(&id, &st.params),
                    answer: resp,
                };
                let mut r = answer(&out);
                if i.image.unwrap_or(true) {
                    r.content
                        .push(ContentBlock::image(overlay(&o, &id, &query)?, "image/jpeg"));
                }
                Ok(r)
            })
            .await)
    }

    #[tool(
        description = "Say in plain words why a photo got not sure or no match: the closest references (one per wall), each check a match needs (inliers, inlier ratio, spread, and the homography's fold, scale and stretch), which ones failed and by how much. Runs identify on a JPEG on this machine; the server keeps no photos or traces, so past request ids can't be explained."
    )]
    async fn explain_abstain(
        &self,
        Parameters(i): Parameters<ExplainIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let photo = match self.photo(i.path.clone(), i.photo_base64.as_deref()) {
            Ok(p) => p,
            Err(r) => return Ok(logged("explain_abstain", r)),
        };
        Ok(self
            .with_opened("explain_abstain", &ctx, Need::Identify, move |o, _| {
                let (id, ..) = run_identify(&o, photo, i.lat, i.lng)?;
                Ok(answer(&explain(&id, &o.server.params)))
            })
            .await)
    }

    #[tool(
        description = "Run eval-identify over the reference photos (each held out in turn, plus labelled and negative photos if given) with the current thresholds. Returns precision when answering, answer rate on reference rock, false matches on other rock and the strongest chance agreement, and how they moved since the newest report in the eval folder. Writes nothing. Slow: it identifies every reference photo."
    )]
    async fn run_eval_identify(
        &self,
        Parameters(i): Parameters<EvalIn>,
    ) -> Result<CallToolResult, ErrorData> {
        if self.http {
            return Ok(logged(
                "run_eval_identify",
                fail(
                    "run_eval_identify isn't served over HTTP: it identifies every reference \
                     photo, minutes of the server's CPU. Run `climbid-engine mcp` on a copy of \
                     the data instead.",
                ),
            ));
        }
        let config = self.config.clone();
        let r = blocking(move || {
            // Only the photo folder: the eval reads each reference's photo from it.
            let folder = Folder::open(&config.photos)?;
            let store = Store::open_any(&config.db)?;
            let index = Index::build_from(&folder, &store, &config.cache)?;
            let labels: Labels = match &i.labels {
                Some(p) => serde_json::from_str(
                    &std::fs::read_to_string(p).with_context(|| format!("reading {p}"))?,
                )
                .with_context(|| format!("{p} isn't a labels file"))?,
                None => Labels::default(),
            };
            let report = eval_identify::run(
                &index,
                &config.photos,
                &labels,
                i.negatives.as_deref().map(Path::new),
                &config.cache,
                config.radius_m,
                &climbid_engine_matcher::transfer::Params::default(),
                None, // no phone features: the server's own extraction only
            )?;
            let summary = Summary::of(&report);
            let latest = latest_report(&config.eval_dir).map(|f| {
                let before = std::fs::read_to_string(&f)
                    .ok()
                    .and_then(|md| Summary::parse(&md));
                LatestOut {
                    file: f.file_name().unwrap_or_default().to_string_lossy().into(),
                    diff: before.as_ref().map(|b| diff(b, &summary)),
                    summary: before,
                }
            });
            Ok(answer(&EvalOut { summary, latest }))
        })
        .await
        .unwrap_or_else(|e| fail(format!("{e:#}")));
        log("run_eval_identify", &r);
        Ok(r)
    }

    #[tool(
        description = "Which walls have reference photos with lines (identify can answer there), photos only, or nothing, as /coverage shows them, with counts. For crags the operator can edit, also the climbs still without a line and the help-draw queue (which desk photo to draw each on). Use it to plan a capture trip."
    )]
    async fn coverage(
        &self,
        Parameters(i): Parameters<CragIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(self
            .with_opened("coverage", &ctx, Need::Read, move |o, who| {
                let mut out: CoverageOut = coverage::for_viewer(&o.server, &Viewer::of(&who));
                if let Some(q) = &i.crag {
                    let pack = o.pack();
                    let areas = areas_named(pack.as_deref(), q);
                    if areas.is_empty() {
                        return Ok(fail(format!("no area in the pack is named like {q:?}")));
                    }
                    out.walls.retain(|w| {
                        within(pack.as_deref(), Some(&w.uuid), &areas)
                            || areas.contains(&w.crag_uuid)
                    });
                    let mut totals = Totals::default();
                    for w in &out.walls {
                        match w.status {
                            coverage::Status::Lines => totals.lines += 1,
                            coverage::Status::Photos => totals.photos += 1,
                            coverage::Status::None => totals.none += 1,
                        }
                    }
                    out.totals = totals;
                    out.more = 0;
                    if let Some(h) = out.help_draw.as_mut() {
                        h.retain(|x| within(pack.as_deref(), Some(&x.wall_uuid), &areas));
                    }
                }
                Ok(answer(&out))
            })
            .await)
    }

    #[tool(
        description = "Identify's answer, no-match, no-coverage and busy rates and p50/p95 time over the last hour, day (default) or week, from the server's hourly counters only (no photos, locations or accounts), plus climbers' reports per wall over the last 8 weeks."
    )]
    async fn health(
        &self,
        Parameters(i): Parameters<HealthIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(self
            .with_opened("health", &ctx, Need::SuperAdmin, move |o, _| {
                let window = match i.window.as_deref().map(str::trim) {
                    None | Some("" | "day") => "day",
                    Some("hour") => "hour",
                    Some("week") => "week",
                    Some(w) => return Ok(fail(format!("window {w:?}: use hour, day or week"))),
                };
                let st = &o.server;
                let now = climbid_engine_store::clock::now_unix();
                let metrics = st.metrics();
                let hours = metrics.hours_since(now - climbid_engine_server::health::DAYS_SHOWN * DAY)?;
                let (hour, day, week, days, _) = climbid_engine_server::health::summarise(&hours, now);
                let pack = o.pack();
                let reports = match st.reports() {
                    Some(r) => {
                        let since = now - REPORT_WEEKS * 7 * DAY + 1;
                        let rows = r.weekly_by_area(since)?;
                        Some(climbid_engine_server::health::reports_per_wall(&rows, since, |a| {
                            pack.as_deref().and_then(|p| p.areas.get(a)).map(|x| x.name.clone())
                        }))
                    }
                    None => None,
                };
                let (identify, days) = match window {
                    "hour" => (hour, None),
                    "week" => (week, Some(days.into_iter().rev().take(7).rev().collect())),
                    _ => (day, None),
                };
                Ok(answer(&HealthOut {
                    window,
                    identify,
                    days,
                    reports,
                    references: st
                        .index
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .references
                        .len(),
                    desk_photos: st.desk().map(|d| d.photo_count()),
                    note: "counts reach the database once a minute, so the last minute may be missing",
                }))
            })
            .await)
    }

    #[tool(
        description = "Climbers' unresolved \"this is wrong\" reports for the crag admin's review queue, newest first, with wall and climb names. Scoped to the operator account's crags (--as), or every crag without one. Locations are left out."
    )]
    async fn pending_reports(
        &self,
        Parameters(i): Parameters<CragIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(self
            .with_opened("pending_reports", &ctx, Need::Read, move |o, who| {
                let st = &o.server;
                let Some(reports) = st.reports() else {
                    return Ok(fail("reports are off"));
                };
                let mut list = climbid_engine_server::reports::for_crags(st, reports, &who, false)?;
                if let Some(q) = &i.crag {
                    let pack = o.pack();
                    let areas = areas_named(pack.as_deref(), q);
                    list.retain(|r| within(pack.as_deref(), r.area_uuid.as_deref(), &areas));
                }
                let list: Vec<Value> = list
                    .iter()
                    .map(|r| serde_json::to_value(r).map(without_location))
                    .collect::<Result<_, _>>()?;
                Ok(answer(&json!({ "reports": list })))
            })
            .await)
    }

    #[tool(
        description = "Lines climbers suggested that wait for a crag admin's approval, newest first, with the wall, the lines and which ones the climber drew. Scoped to the operator account's crags (--as), or every crag without one."
    )]
    async fn pending_suggestions(
        &self,
        Parameters(i): Parameters<CragIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(self
            .with_opened("pending_suggestions", &ctx, Need::Read, move |o, who| {
                let st = &o.server;
                let Some(suggestions) = st.suggestions() else {
                    return Ok(fail(
                        "suggestions are off: the data folder has no captures folder",
                    ));
                };
                let mut list =
                    climbid_engine_server::suggest::for_crags(st, suggestions, &who, false)?;
                if let Some(q) = &i.crag {
                    let pack = o.pack();
                    let areas = areas_named(pack.as_deref(), q);
                    list.retain(|s| within(pack.as_deref(), s.area_uuid.as_deref(), &areas));
                }
                Ok(answer(&json!({ "suggestions": list })))
            })
            .await)
    }

    #[tool(
        description = "WRITE. Approve a pending suggestion: its photo becomes a reference photo with its lines, and the lines the climber drew spread to other photos of those climbs, exactly as on the review page. Needs the crag admin role on the suggestion's crag: over stdio, --allow-writes and an operator account (--as) with it; at /mcp, the signed-in caller. At /mcp identify sees the new reference at once; over stdio a running server picks it up when it restarts."
    )]
    async fn approve_suggestion(
        &self,
        Parameters(i): Parameters<IdIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let r = match self.writer(&ctx).await {
            Err(r) => r,
            Ok((o, who)) => {
                match climbid_engine_server::suggest::approve_as(&o.server, &who, &i.id).await {
                    Ok(()) => {
                        o.server.settle().await;
                        answer(&Decided {
                            id: i.id,
                            state: "approved",
                        })
                    }
                    Err(e) => fail(e.to_string()),
                }
            }
        };
        log("approve_suggestion", &r);
        Ok(r)
    }

    #[tool(
        description = "WRITE. Reject a pending suggestion and delete its photo. Needs the crag admin role on the suggestion's crag: over stdio, --allow-writes and an operator account (--as) with it; at /mcp, the signed-in caller."
    )]
    async fn reject_suggestion(
        &self,
        Parameters(i): Parameters<IdIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let r = match self.writer(&ctx).await {
            Err(r) => r,
            Ok((o, who)) => {
                let id = i.id.clone();
                let done = blocking(move || {
                    Ok(
                        climbid_engine_server::suggest::reject_as(&o.server, &who, &id)
                            .map_err(|e| e.to_string()),
                    )
                })
                .await;
                match done {
                    Ok(Ok(())) => answer(&Decided {
                        id: i.id,
                        state: "rejected",
                    }),
                    Ok(Err(e)) => fail(e),
                    Err(e) => fail(format!("{e:#}")),
                }
            }
        };
        log("reject_suggestion", &r);
        Ok(r)
    }

    #[tool(
        description = "Find a climb in climbid-data's pack.db by part of its name (and optionally an area uuid or name): uuid, grade, wall, crag and Mountain Project link, for tagging photos and drawing lines. At most 20."
    )]
    async fn lookup_climb(
        &self,
        Parameters(i): Parameters<LookupIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(r) = self.http_gate(&ctx) {
            return Ok(logged("lookup_climb", r));
        }
        let pack = match self.pack().await {
            Ok(p) => p,
            Err(e) => return Ok(logged("lookup_climb", fail(format!("{e:#}")))),
        };
        let r = blocking(move || {
            let Some(pack) = pack else {
                return Ok(fail("no pack.db in the data folder (or --pack)"));
            };
            let areas = i.area.as_deref().map(|a| areas_named(Some(&pack), a));
            if areas.as_ref().is_some_and(Vec::is_empty) {
                return Ok(fail(format!(
                    "no area in the pack is named like {:?}",
                    i.area.unwrap_or_default()
                )));
            }
            let found: Vec<ClimbOut> = pack
                .search(&i.name, usize::MAX)
                .into_iter()
                .filter(|c| {
                    areas
                        .as_ref()
                        .is_none_or(|a| within(Some(&pack), Some(&c.area_uuid), a))
                })
                .take(LOOKUP_LIMIT)
                .map(|c| {
                    let area = pack.areas.get(&c.area_uuid);
                    let crag = area
                        .and_then(|a| a.parent_uuid.as_deref())
                        .and_then(|p| pack.areas.get(p));
                    ClimbOut {
                        uuid: c.uuid.clone(),
                        name: c.name.clone(),
                        grade: c.grade.clone(),
                        area_uuid: c.area_uuid.clone(),
                        area: area.map(|a| a.name.clone()),
                        crag: crag.map(|a| a.name.clone()),
                        mountain_project_url: pack.climb_url(&c.uuid),
                    }
                })
                .collect();
            Ok(answer(&json!({ "climbs": found })))
        })
        .await
        .unwrap_or_else(|e| fail(format!("{e:#}")));
        log("lookup_climb", &r);
        Ok(r)
    }

    #[tool(
        description = "Check one route-line sidecar (<photo-id>.json) the way `climbid-engine check` does: the format, every line, the photo's size and hash when the photo is at hand, and climb ids against the pack. Returns ok and each issue with where it is."
    )]
    async fn check_sidecar(
        &self,
        Parameters(i): Parameters<SidecarIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(r) = self.http_gate(&ctx) {
            return Ok(logged("check_sidecar", r));
        }
        let given = match Photo::from_input(
            self.http,
            i.photo.clone(),
            i.photo_base64.as_deref(),
            "photo",
        ) {
            Ok(p) => p,
            Err(e) => return Ok(logged("check_sidecar", fail(format!("{e:#}")))),
        };
        let path = match (&i.path, &i.sidecar_json) {
            (Some(_), Some(_)) => Err("give path or sidecar_json, not both"),
            (None, None) => Err("give the sidecar: path or sidecar_json"),
            (Some(_), None) if self.http => Err(
                "path is a file on your machine, which the server can't read: \
                 send the sidecar as sidecar_json",
            ),
            (p, _) => Ok(p.as_ref().map(PathBuf::from)),
        };
        let path = match path {
            Ok(p) => p,
            Err(e) => return Ok(logged("check_sidecar", fail(e))),
        };
        let pack = match self.pack().await {
            Ok(p) => p,
            Err(e) => return Ok(logged("check_sidecar", fail(format!("{e:#}")))),
        };
        let r = blocking(move || {
            let text = match (&path, i.sidecar_json) {
                (Some(path), _) => std::fs::read_to_string(path)
                    .with_context(|| format!("reading {}", path.display()))?,
                (None, Some(t)) => t,
                (None, None) => unreachable!("checked above"),
            };
            let sidecar = match Sidecar::from_json(&text) {
                Ok(s) => s,
                Err(e) => {
                    return Ok(answer(&SidecarOut {
                        ok: false,
                        lines: 0,
                        issues: vec![Issue {
                            level: validate::Level::Error,
                            at: "(file)".into(),
                            message: e.to_string(),
                        }],
                        checked_photo: false,
                        checked_pack: false,
                    }));
                }
            };
            let stem = path
                .as_ref()
                .and_then(|p| p.file_stem())
                .and_then(|s| s.to_str())
                .map(str::to_string);
            // The photo given, else `<photo-id>.jpg` beside the sidecar.
            let photo = given.or_else(|| {
                let (path, stem) = (path.as_ref()?, stem.as_ref()?);
                let beside = path.with_file_name(format!("{stem}.jpg"));
                beside
                    .is_file()
                    .then(|| Photo::Path(beside.to_string_lossy().into()))
            });
            let facts = match photo {
                Some(p) => {
                    let name = p.name().to_string();
                    let bytes = p.bytes()?;
                    Some(
                        PhotoFacts::from_bytes(&bytes)
                            .with_context(|| format!("{name} isn't a readable JPEG"))?,
                    )
                }
                None => None,
            };
            let issues = validate::validate(
                &sidecar,
                &validate::Context {
                    file_stem: stem.as_deref(),
                    photo: facts.as_ref(),
                    pack: pack.as_deref(),
                },
            );
            Ok(answer(&SidecarOut {
                ok: !validate::has_errors(&issues),
                lines: sidecar.lines.len(),
                issues,
                checked_photo: facts.is_some(),
                checked_pack: pack.is_some(),
            }))
        })
        .await
        .unwrap_or_else(|e| fail(format!("{e:#}")));
        log("check_sidecar", &r);
        Ok(r)
    }
}

impl Operator {
    /// The photo from a tool's inputs, or the tool's refusal.
    fn photo(&self, path: Option<String>, base64: Option<&str>) -> Result<Photo, CallToolResult> {
        match Photo::from_input(self.http, path, base64, "path") {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Err(fail("give the photo: path or photo_base64")),
            Err(e) => Err(fail(format!("{e:#}"))),
        }
    }

    /// The data and the operator's account, when writes are allowed: else the
    /// tool's refusal. Over HTTP, the caller: the suggestion's crag must be
    /// theirs, which deciding it checks.
    async fn writer(
        &self,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<(Arc<Opened>, Who), CallToolResult> {
        if let Some(who) = self.http_gate(ctx)? {
            let o = self.opened().await.map_err(|e| fail(format!("{e:#}")))?;
            return Ok((o, who));
        }
        if !self.config.allow_writes {
            return Err(fail(
                "writes are off: start the server with --allow-writes (and --as <your email>)",
            ));
        }
        let o = self.opened().await.map_err(|e| fail(format!("{e:#}")))?;
        let Some(who) = o.who.clone() else {
            return Err(fail(
                "writes need an operator account: start the server with --as <your email>",
            ));
        };
        if !who.can_edit() {
            return Err(fail(format!(
                "{} is a {}: only crag admins and super admins decide suggestions",
                who.email, who.role
            )));
        }
        Ok((o, who))
    }
}

// ---- Resources ----

pub const CONTRACT_URI: &str = "climbid://contracts/identify-v1";
pub const EVAL_URI: &str = "climbid://eval/latest";
pub const HOW_URI: &str = "climbid://docs/how-it-works";
pub const CRAG_TEMPLATE: &str = "climbid://crag/{id}/coverage";

// The macro's tool listing is async with nothing to await, as the trait asks.
#[allow(clippy::unused_async_trait_impl)]
#[tool_handler(router = self.tool_router)]
impl ServerHandler for Operator {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(rmcp::model::Implementation::new(
            "climbid",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(if self.http {
            "ClimbID operator tools on the live server: run and debug identify \
             (identify_photo, explain_abstain; send photos as photo_base64), see coverage and \
             health, review reports and suggested lines in your crags, look up climbs and \
             check sidecars (sidecar_json). Read climbid://docs/how-it-works for the \
             thresholds. Approving or rejecting needs the crag admin role on that crag; an \
             approval reaches identify at once."
        } else {
            "ClimbID operator tools: run and debug identify (identify_photo, explain_abstain, \
             run_eval_identify), see coverage and health, review reports and suggested lines, \
             look up climbs and check sidecars. Read climbid://docs/how-it-works for the \
             thresholds. Approving or rejecting needs --allow-writes and --as."
        })
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListResourcesResult, ErrorData>> + Send + '_ {
        let mut all = vec![
            Resource::new(CONTRACT_URI, "identify-v1")
                .with_description("The identify API contract (OpenAPI), contracts/identify-v1.yaml")
                .with_mime_type("application/yaml"),
            Resource::new(HOW_URI, "how-it-works")
                .with_description(
                    "How identify works, every threshold and why: docs/how-it-works.md",
                )
                .with_mime_type("text/markdown"),
        ];
        // The eval folder is on the operator's machine, not the server.
        if !self.http {
            all.insert(
                1,
                Resource::new(EVAL_URI, "eval-latest")
                    .with_description("The newest eval-identify report in the eval folder")
                    .with_mime_type("text/markdown"),
            );
        }
        std::future::ready(Ok(ListResourcesResult::with_all_items(all)))
    }

    fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListResourceTemplatesResult, ErrorData>> + Send + '_ {
        std::future::ready(Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new(CRAG_TEMPLATE, "crag-coverage")
                .with_description("Coverage for one crag: its OpenBeta uuid")
                .with_mime_type("application/json"),
        ])))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri.as_str();
        let text = |t: String, mime: &str| {
            Ok(
                ReadResourceResult::new(vec![ResourceContents::text(t, uri).with_mime_type(mime)])
                    .into(),
            )
        };
        match uri {
            CONTRACT_URI => text(IDENTIFY_CONTRACT.into(), "application/yaml"),
            HOW_URI => text(HOW_IT_WORKS.into(), "text/markdown"),
            EVAL_URI if self.http => Err(ErrorData::resource_not_found(
                "the eval reports are on the operator's machine, not served over HTTP",
                None,
            )),
            EVAL_URI => {
                let f = latest_report(&self.config.eval_dir).ok_or_else(|| {
                    ErrorData::resource_not_found(
                        format!("no report-*.md in {}", self.config.eval_dir.display()),
                        None,
                    )
                })?;
                let md = std::fs::read_to_string(&f).map_err(|e| {
                    ErrorData::internal_error(format!("reading the report: {e}"), None)
                })?;
                text(md, "text/markdown")
            }
            _ => {
                let Some(id) = uri
                    .strip_prefix("climbid://crag/")
                    .and_then(|r| r.strip_suffix("/coverage"))
                    .filter(|id| !id.is_empty() && !id.contains('/'))
                else {
                    return Err(ErrorData::resource_not_found(
                        format!("no resource {uri}"),
                        None,
                    ));
                };
                let r = self
                    .coverage(
                        Parameters(CragIn {
                            crag: Some(id.to_string()),
                        }),
                        context,
                    )
                    .await?;
                if r.is_error == Some(true) {
                    return Err(ErrorData::resource_not_found(format!("no crag {id}"), None));
                }
                let v = r.structured_content.unwrap_or_default();
                text(
                    serde_json::to_string_pretty(&v).unwrap_or_default(),
                    "application/json",
                )
            }
        }
    }
}
