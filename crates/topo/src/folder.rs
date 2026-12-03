//! A folder of field photos, and where their sidecars live.
//!
//! Two layouts are understood:
//! - A crag-map field dump with `inventory.json` (the 2026-12-02 East Rampart copy):
//!   each photo's Edit Mode tags give its area and the climbs on it.
//! - Any folder of `.jpg` / `.jpeg` files, searched recursively, with no tags.

use crate::format::{Photo, Role, Sidecar};
use crate::photo::PhotoFacts;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tag {
    pub uuid: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PhotoEntry {
    /// File name without extension. Also the sidecar's name.
    pub id: String,
    #[serde(skip)]
    pub path: PathBuf,
    /// Path relative to the folder, for display.
    pub rel: String,
    pub captured_at: Option<String>,
    pub area: Option<Tag>,
    /// Climbs Edit Mode tagged on this photo, in the order they were tagged.
    pub tagged_climbs: Vec<Tag>,
}

#[derive(Debug, Clone)]
pub struct Folder {
    pub root: PathBuf,
    /// By id, sorted.
    pub photos: BTreeMap<String, PhotoEntry>,
}

#[derive(Deserialize)]
struct Inventory {
    photos: Vec<InvPhoto>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InvPhoto {
    local_path: String,
    #[serde(default)]
    captured_at: Option<String>,
    #[serde(default)]
    targets: Vec<InvTarget>,
}

#[derive(Deserialize)]
struct InvTarget {
    uuid: String,
    #[serde(rename = "type")]
    kind: String,
    name: String,
}

impl Folder {
    pub fn open(root: &Path) -> Result<Self> {
        if !root.is_dir() {
            bail!("{} is not a folder", root.display());
        }
        let inv = root.join("inventory.json");
        let photos = if inv.is_file() {
            from_inventory(root, &inv)?
        } else {
            scan(root)?
        };
        Ok(Self {
            root: root.to_path_buf(),
            photos,
        })
    }
}

fn from_inventory(root: &Path, inv: &Path) -> Result<BTreeMap<String, PhotoEntry>> {
    let text =
        std::fs::read_to_string(inv).with_context(|| format!("reading {}", inv.display()))?;
    let inv: Inventory =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", inv.display()))?;
    let mut out = BTreeMap::new();
    for p in inv.photos {
        let path = root.join(&p.local_path);
        if !path.is_file() {
            continue; // listed in the app's database but the file wasn't copied
        }
        let id = stem(&path);
        let area = p.targets.iter().find(|t| t.kind == "area").map(|t| Tag {
            uuid: t.uuid.clone(),
            name: t.name.clone(),
        });
        let tagged_climbs = p
            .targets
            .iter()
            .filter(|t| t.kind == "climb")
            .map(|t| Tag {
                uuid: t.uuid.clone(),
                name: t.name.clone(),
            })
            .collect();
        out.insert(
            id.clone(),
            PhotoEntry {
                id,
                path,
                rel: p.local_path,
                captured_at: p.captured_at,
                area,
                tagged_climbs,
            },
        );
    }
    Ok(out)
}

fn scan(root: &Path) -> Result<BTreeMap<String, PhotoEntry>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))? {
            let path = e?.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_jpeg(&path) {
                let id = stem(&path);
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned();
                out.insert(
                    id.clone(),
                    PhotoEntry {
                        id,
                        path,
                        rel,
                        captured_at: None,
                        area: None,
                        tagged_climbs: vec![],
                    },
                );
            }
        }
    }
    Ok(out)
}

fn is_jpeg(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Where a photo's sidecar lives.
pub fn sidecar_path(annotations: &Path, id: &str) -> PathBuf {
    annotations.join(format!("{id}.json"))
}

/// A fresh sidecar for a photo with no lines yet.
pub fn template(entry: &PhotoEntry, facts: &PhotoFacts) -> Sidecar {
    Sidecar::new(
        Photo {
            id: entry.id.clone(),
            sha256: Some(facts.sha256.clone()),
            width: facts.width,
            height: facts.height,
            captured_at: entry.captured_at.clone(),
            gps: facts.gps,
            area_uuid: entry.area.as_ref().map(|a| a.uuid.clone()),
            role: Role::Reference,
        },
        now_rfc3339(),
    )
}

/// Writes through a temporary file and a rename, so a crash never leaves half a sidecar.
pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}

/// Current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    rfc3339(secs)
}

fn rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_796_228_363), "2026-12-02T16:19:23Z");
    }

    #[test]
    fn reads_an_inventory_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("files/photos")).unwrap();
        std::fs::write(
            dir.path().join("files/photos/a_1.jpg"),
            crate::photo::testing::jpeg(8, 6, None),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("inventory.json"),
            r#"{"photos": [
                {"localPath": "files/photos/a_1.jpg", "capturedAt": "2026-12-02T16:19:23Z",
                 "targets": [{"uuid": "u-area", "type": "area", "name": "4. Flatiron"},
                             {"uuid": "u-c1", "type": "climb", "name": "Big Flat Iron"}]},
                {"localPath": "files/photos/missing.jpg", "targets": []}
            ]}"#,
        )
        .unwrap();
        let f = Folder::open(dir.path()).unwrap();
        assert_eq!(f.photos.len(), 1);
        let p = &f.photos["a_1"];
        assert_eq!(p.area.as_ref().unwrap().name, "4. Flatiron");
        assert_eq!(
            p.tagged_climbs,
            [Tag {
                uuid: "u-c1".into(),
                name: "Big Flat Iron".into()
            }]
        );
    }

    #[test]
    fn scans_a_plain_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/x.JPG"), b"").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"").unwrap();
        let f = Folder::open(dir.path()).unwrap();
        assert_eq!(f.photos.keys().collect::<Vec<_>>(), ["x"]);
    }
}
