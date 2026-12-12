//! `climbid-engine identify-check`: sends a few of the server's own photos to a
//! running server's `POST /v1/identify` and checks the answers, so a new build
//! is tried on real rock before it goes out. Staging runs it after installing
//! each build (deploy/staging/box-autoupdate.sh); a failure puts the old build
//! back, and production waits for staging.
//!
//! Two kinds of photo, both already on the server, so nothing leaves it:
//!
//! - **Reference photos** (the gate). Each is in the index, so identify must
//!   answer `match` on its wall with at least one of its own climbs. Picked one
//!   per wall first, so a build that breaks one wall's matching shows up.
//! - **Gold test photos** (reported, not a gate). Held out of matching, with
//!   hand-drawn lines; matching one to its wall is real accuracy. A miss is
//!   printed but doesn't fail the check, since the gold set measures quality
//!   and the nightly eval tracks it.
//!
//! It reads a snapshot of the database, never the live file, and sends no
//! location: identify then compares with every reference photo.

use crate::cli::IdentifyCheckArgs;
use anyhow::{Context, Result};
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::format::{Role, Sidecar};
use climbid_engine_topo::store::Store;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One photo to send, and what a right answer has.
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub id: String,
    pub path: PathBuf,
    pub role: Role,
    /// The wall it's tagged with, if any.
    pub area_uuid: Option<String>,
    /// Climbs with a drawn line on it.
    pub climbs: Vec<String>,
}

/// Whether an identify answer is right for `pick`, and why not.
pub fn judge(pick: &Pick, answer: &Value) -> Result<(), String> {
    let status = answer["status"].as_str().unwrap_or("?");
    if status != "match" {
        return Err(format!("answered {status}"));
    }
    let area = answer["area_uuid"].as_str();
    if let Some(want) = &pick.area_uuid
        && area != Some(want.as_str())
    {
        return Err(format!(
            "matched {} instead of its wall {want}",
            area.unwrap_or("no wall")
        ));
    }
    let named: HashSet<&str> = answer["climbs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["climb_uuid"].as_str())
        .collect();
    if !pick.climbs.iter().any(|c| named.contains(c.as_str())) {
        return Err("none of its climbs in the answer".into());
    }
    Ok(())
}

/// Up to `n` photos of `role` with a drawn line, one per wall first (photos
/// with no wall count as one wall), then the rest, each group in id order so
/// a run is repeatable.
pub fn pick(candidates: &[Pick], role: Role, n: usize) -> Vec<Pick> {
    let mut by_wall: BTreeMap<Option<&str>, Vec<&Pick>> = BTreeMap::new();
    for p in candidates.iter().filter(|p| p.role == role) {
        by_wall.entry(p.area_uuid.as_deref()).or_default().push(p);
    }
    for photos in by_wall.values_mut() {
        photos.sort_by(|a, b| a.id.cmp(&b.id));
    }
    let mut out = Vec::new();
    let mut round = 0;
    while out.len() < n {
        let before = out.len();
        for photos in by_wall.values() {
            if let Some(p) = photos.get(round)
                && out.len() < n
            {
                out.push((*p).clone());
            }
        }
        if out.len() == before {
            break;
        }
        round += 1;
    }
    out
}

/// Every photo with a sidecar that has a drawn line, from a database snapshot.
fn candidates(store: &Store, folder: &Folder, deleted: &HashSet<String>) -> Result<Vec<Pick>> {
    let mut out = Vec::new();
    for (id, entry) in &folder.photos {
        if deleted.contains(id) {
            continue;
        }
        let Some(Sidecar { photo, lines, .. }) = store.sidecar(id)? else {
            continue;
        };
        let climbs: Vec<String> = lines
            .iter()
            .filter(|l| l.points.len() >= 2)
            .map(|l| l.climb_uuid.clone())
            .collect();
        if climbs.is_empty() {
            continue;
        }
        out.push(Pick {
            id: id.clone(),
            path: entry.path.clone(),
            role: photo.role,
            area_uuid: photo.area_uuid,
            climbs,
        });
    }
    Ok(out)
}

/// A multipart body with the photo alone, and its content type.
fn form(photo: &[u8]) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "climbid-identify-check-7d4f1a";
    let mut body = Vec::with_capacity(photo.len() + 200);
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"photo.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(photo);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={BOUNDARY}"), body)
}

async fn identify(client: &reqwest::Client, url: &str, key: &str, photo: &Path) -> Result<Value> {
    let bytes = std::fs::read(photo).with_context(|| format!("reading {}", photo.display()))?;
    let (content_type, body) = form(&bytes);
    let res = client
        .post(format!("{}/v1/identify", url.trim_end_matches('/')))
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .bearer_auth(key)
        .body(body)
        .send()
        .await?;
    let status = res.status();
    let text = res.text().await?;
    anyhow::ensure!(status.is_success(), "HTTP {status}: {text}");
    Ok(serde_json::from_str(&text)?)
}

/// Runs the check and prints a line per photo. Ok(true) when every reference
/// photo was matched right (or there were none to try).
pub fn run(args: &IdentifyCheckArgs) -> Result<bool> {
    let snapshot = tempfile::tempdir()?;
    let db = snapshot.path().join("climbid.db");
    climbid_engine_topo::store::snapshot(&args.db, &db)
        .with_context(|| format!("copying {}", args.db.display()))?;
    let store = Store::open(&db)?;
    let more: Vec<&Path> = args.captures.iter().map(PathBuf::as_path).collect();
    let folder = Folder::open_all(&args.photos, &more)?;
    let deleted = climbid_engine_server::desk::deleted_ids(&store)?;
    let all = candidates(&store, &folder, &deleted)?;
    let references = pick(&all, Role::Reference, args.references);
    let gold = pick(&all, Role::Test, args.gold);
    if references.is_empty() && gold.is_empty() {
        println!("No photos with lines yet: nothing to check.");
        return Ok(true);
    }
    let key = std::fs::read_to_string(&args.api_key_file)
        .with_context(|| format!("reading {}", args.api_key_file.display()))?;
    let key = key.lines().next().unwrap_or("").trim().to_string();
    anyhow::ensure!(
        !key.is_empty(),
        "{} has no key",
        args.api_key_file.display()
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?;
    let rt = tokio::runtime::Runtime::new()?;
    let mut failed = 0;
    let mut gold_right = 0;
    for p in references.iter().chain(&gold) {
        let started = Instant::now();
        let verdict = rt
            .block_on(identify(&client, &args.url, &key, &p.path))
            .map_err(|e| format!("{e:#}"))
            .and_then(|a| judge(p, &a));
        let kind = if p.role == Role::Test {
            "gold"
        } else {
            "reference"
        };
        let ms = started.elapsed().as_millis();
        match &verdict {
            Ok(()) => println!("ok   {kind} {} ({ms} ms)", p.id),
            Err(why) => println!("MISS {kind} {}: {why} ({ms} ms)", p.id),
        }
        match (p.role, verdict.is_ok()) {
            (Role::Reference, false) => failed += 1,
            (Role::Test, true) => gold_right += 1,
            _ => {}
        }
    }
    println!(
        "{} of {} reference photos matched their own wall; gold set: {gold_right} of {} matched",
        references.len() - failed,
        references.len(),
        gold.len()
    );
    Ok(failed == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(id: &str, role: Role, area: Option<&str>, climbs: &[&str]) -> Pick {
        Pick {
            id: id.into(),
            path: PathBuf::from(format!("{id}.jpg")),
            role,
            area_uuid: area.map(str::to_string),
            climbs: climbs.iter().map(|c| (*c).to_string()).collect(),
        }
    }

    #[test]
    fn a_match_on_its_wall_with_one_of_its_climbs_is_right() {
        let pick = p("a", Role::Reference, Some("wall-1"), &["c1", "c2"]);
        let answer = json!({"status": "match", "area_uuid": "wall-1",
            "climbs": [{"climb_uuid": "c2"}, {"climb_uuid": "c9"}]});
        assert_eq!(judge(&pick, &answer), Ok(()));
    }

    #[test]
    fn anything_else_says_what_was_wrong() {
        let pick = p("a", Role::Reference, Some("wall-1"), &["c1"]);
        let no = |a: Value| judge(&pick, &a).unwrap_err();
        assert_eq!(no(json!({"status": "no_match"})), "answered no_match");
        assert_eq!(no(json!({})), "answered ?");
        assert_eq!(
            no(json!({"status": "match", "area_uuid": "wall-2", "climbs": [{"climb_uuid": "c1"}]})),
            "matched wall-2 instead of its wall wall-1"
        );
        assert_eq!(
            no(json!({"status": "match", "area_uuid": "wall-1", "climbs": [{"climb_uuid": "c7"}]})),
            "none of its climbs in the answer"
        );
    }

    #[test]
    fn a_photo_with_no_wall_needs_only_its_climbs() {
        let pick = p("a", Role::Reference, None, &["local:x"]);
        let answer = json!({"status": "match", "climbs": [{"climb_uuid": "local:x"}]});
        assert_eq!(judge(&pick, &answer), Ok(()));
    }

    #[test]
    fn picks_one_per_wall_first_then_more_in_id_order() {
        let all = [
            p("b2", Role::Reference, Some("B"), &["c"]),
            p("a2", Role::Reference, Some("A"), &["c"]),
            p("a1", Role::Reference, Some("A"), &["c"]),
            p("b1", Role::Reference, Some("B"), &["c"]),
            p("n1", Role::Reference, None, &["c"]),
            p("g1", Role::Test, Some("A"), &["c"]),
        ];
        let ids = |v: Vec<Pick>| v.into_iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(pick(&all, Role::Reference, 3)), ["n1", "a1", "b1"]);
        assert_eq!(
            ids(pick(&all, Role::Reference, 4)),
            ["n1", "a1", "b1", "a2"]
        );
        assert_eq!(
            ids(pick(&all, Role::Reference, 99)),
            ["n1", "a1", "b1", "a2", "b2"]
        );
        assert_eq!(ids(pick(&all, Role::Test, 5)), ["g1"]);
        assert_eq!(pick(&all, Role::Reference, 0), vec![]);
    }

    #[test]
    fn the_form_carries_the_photo_bytes_whole() {
        let (ct, body) = form(b"\xff\xd8jpeg\r\n--not-the-boundary");
        let boundary = ct.split("boundary=").nth(1).unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("name=\"photo\""));
        assert!(text.ends_with(&format!("\r\n--{boundary}--\r\n")));
        assert!(body.windows(4).any(|w| w == b"jpeg"));
    }
}
