//! A folder of field photos, and where their sidecars live.
//!
//! Two layouts are understood:
//! - An unzipped climbid `field_export.zip`, or a hand-made dump, with `inventory.json`:
//!   each photo's Edit Mode tags give its area and the climbs on it.
//!   The format is `docs/field-export.md`, with its schema in
//!   `contracts/field-export-inventory-v1.schema.json` and an example.
//!   Version 1 has `format`/`formatVersion`; the 2026-12-02 East Rampart copy
//!   predates them and reads as version 0 (same photo fields, no capture data).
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
    /// Where the phone was and which way it faced, from a version 1 inventory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<Capture>,
}

/// The phone's own reading when the photo was taken (climbid Edit Mode).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Capture {
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub accuracy_m: Option<f64>,
    pub fix_age_ms: Option<i64>,
    pub heading_deg: Option<f64>,
    /// `magnetic` or `true`: what 0 degrees means for `heading_deg`.
    pub heading_reference: String,
    /// `wide`, `base`, `up` or `test`.
    pub shot_type: Option<String>,
}

/// The `format` string of a version 1+ inventory.
pub const INVENTORY_FORMAT: &str = "climbid/field-export";
/// The same format from app builds made before the rename; still read.
pub const LEGACY_INVENTORY_FORMATS: &[&str] = &["crag-map/field-export"];
/// Inventory format versions this reader understands. 0 is the pre-contract shape.
pub const INVENTORY_FORMAT_VERSIONS: &[u32] = &[0, 1];

#[derive(Debug, Clone)]
pub struct Folder {
    pub root: PathBuf,
    /// By id, sorted.
    pub photos: BTreeMap<String, PhotoEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Inventory {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    format_version: Option<u32>,
    #[serde(default)]
    heading_reference: Option<String>,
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
    #[serde(default)]
    lat: Option<f64>,
    #[serde(default)]
    lng: Option<f64>,
    #[serde(default)]
    accuracy_meters: Option<f64>,
    #[serde(default)]
    fix_age_millis: Option<i64>,
    #[serde(default)]
    heading_degrees: Option<f64>,
    #[serde(default)]
    shot_type: Option<String>,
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

    /// Opens `first` and then each of `more` that exists, merged into one set.
    /// The server keeps imported field photos in one folder and web captures in
    /// another. On an id clash the earlier folder's photo wins.
    pub fn open_all(first: &Path, more: &[&Path]) -> Result<Self> {
        let mut folder = Self::open(first)?;
        for root in more.iter().filter(|r| r.is_dir()) {
            for (id, entry) in Self::open(root)?.photos {
                folder.photos.entry(id).or_insert(entry);
            }
        }
        Ok(folder)
    }
}

/// The field exports imported into `imports`, one subfolder each (an unzipped
/// `field_export.zip`), in name order. A subfolder that doesn't read is left out
/// with a note, so one bad import never stops the server. A missing `imports`
/// folder has none.
pub fn import_folders(imports: &Path) -> (Vec<PathBuf>, Vec<String>) {
    let mut dirs: Vec<PathBuf> = match std::fs::read_dir(imports) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            // deploy/import-field-export.sh copies into `<name>.tmp` and renames.
            .filter(|p| p.extension().is_none_or(|e| e != "tmp"))
            .collect(),
        Err(_) => return (vec![], vec![]),
    };
    dirs.sort();
    let mut notes = vec![];
    dirs.retain(|d| match Folder::open(d) {
        Ok(_) if !d.join("inventory.json").is_file() => {
            notes.push(format!("{}: no inventory.json, skipped", d.display()));
            false
        }
        Ok(_) => true,
        Err(e) => {
            notes.push(format!("{}: {e:#}, skipped", d.display()));
            false
        }
    });
    (dirs, notes)
}

fn from_inventory(root: &Path, inv: &Path) -> Result<BTreeMap<String, PhotoEntry>> {
    let text =
        std::fs::read_to_string(inv).with_context(|| format!("reading {}", inv.display()))?;
    let path = inv;
    let inv: Inventory =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let version = inventory_version(&inv).with_context(|| format!("reading {}", path.display()))?;
    let heading_reference = inv
        .heading_reference
        .clone()
        .unwrap_or_else(|| "magnetic".to_string());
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
        let capture = (version >= 1).then(|| Capture {
            lat: p.lat,
            lng: p.lng,
            accuracy_m: p.accuracy_meters,
            fix_age_ms: p.fix_age_millis,
            heading_deg: p.heading_degrees,
            heading_reference: heading_reference.clone(),
            shot_type: p.shot_type,
        });
        out.insert(
            id.clone(),
            PhotoEntry {
                id,
                path,
                rel: p.local_path,
                captured_at: p.captured_at,
                area,
                tagged_climbs,
                capture,
            },
        );
    }
    Ok(out)
}

/// The inventory's format version: 0 for the pre-contract shape, else `formatVersion`.
fn is_inventory_format(f: &str) -> bool {
    f == INVENTORY_FORMAT || LEGACY_INVENTORY_FORMATS.contains(&f)
}

fn inventory_version(inv: &Inventory) -> Result<u32> {
    let version = match (&inv.format, inv.format_version) {
        (None, None) => 0,
        (Some(f), Some(v)) if is_inventory_format(f) => v,
        (Some(f), _) if !is_inventory_format(f) => {
            bail!("inventory format is {f:?}, expected {INVENTORY_FORMAT:?}")
        }
        _ => bail!("inventory has only one of format and formatVersion"),
    };
    if !INVENTORY_FORMAT_VERSIONS.contains(&version) {
        bail!(
            "inventory formatVersion {version} is not supported (this reader knows {INVENTORY_FORMAT_VERSIONS:?}); \
             update climbid-engine to the new climbid field export format"
        );
    }
    Ok(version)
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
                        capture: None,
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
            // The photo's own EXIF position, else where the phone said it was. Edit
            // Mode and the web capture page record the fix beside the photo, and a
            // browser can strip EXIF.
            gps: facts.gps.or_else(|| {
                let c = entry.capture.as_ref()?;
                c.lat.zip(c.lng).map(|(lat, lng)| [lat, lng])
            }),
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

/// UTC time `secs` after the epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn rfc3339(secs: i64) -> String {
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

    /// Lays out the files an inventory lists, as an unzipped export would have them.
    fn export_dir(inventory: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let v: serde_json::Value = serde_json::from_str(inventory).unwrap();
        for p in v["photos"].as_array().unwrap() {
            let path = dir.path().join(p["localPath"].as_str().unwrap());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, crate::photo::testing::jpeg(8, 6, None)).unwrap();
        }
        std::fs::write(dir.path().join("inventory.json"), inventory).unwrap();
        dir
    }

    #[test]
    fn reads_the_published_field_export_example() {
        // contracts/examples/field-export-inventory.json: the format's example.
        let text = include_str!("../../../contracts/examples/field-export-inventory.json");
        let dir = export_dir(text);
        let f = Folder::open(dir.path()).unwrap();
        assert_eq!(f.photos.len(), 2);
        let p = &f.photos["2a82b15c-6cae-57d6-a74f-d83fd841eac0_1796228341498"];
        assert_eq!(
            p.area.as_ref().unwrap().uuid,
            "2a82b15c-6cae-57d6-a74f-d83fd841eac0"
        );
        assert_eq!(p.tagged_climbs.len(), 2);
        assert_eq!(p.captured_at.as_deref(), Some("2026-12-02T16:19:23.614Z"));
        let c = p.capture.as_ref().unwrap();
        assert_eq!((c.lat, c.lng), (Some(43.41363), Some(-89.71238)));
        assert_eq!(c.heading_deg, Some(97.5));
        assert_eq!(c.heading_reference, "magnetic");
        assert_eq!(c.shot_type.as_deref(), Some("wide"));
        let legacy = &f.photos["legacy_1796228000000"];
        assert!(legacy.area.is_none());
        assert_eq!(legacy.capture.as_ref().unwrap().lat, None);
    }

    #[test]
    fn pinned_schema_is_the_version_this_reader_knows() {
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../contracts/field-export-inventory-v1.schema.json"
        ))
        .unwrap();
        assert_eq!(schema["properties"]["format"]["const"], INVENTORY_FORMAT);
        let v = schema["properties"]["formatVersion"]["const"]
            .as_u64()
            .unwrap();
        assert!(INVENTORY_FORMAT_VERSIONS.contains(&(v as u32)));
    }

    #[test]
    fn rejects_an_unknown_inventory_version() {
        let dir =
            export_dir(r#"{"format": "climbid/field-export", "formatVersion": 2, "photos": []}"#);
        let err = format!("{:#}", Folder::open(dir.path()).unwrap_err());
        assert!(err.contains("formatVersion 2 is not supported"), "{err}");
    }

    #[test]
    fn reads_the_pre_rename_format_name() {
        let dir =
            export_dir(r#"{"format": "crag-map/field-export", "formatVersion": 1, "photos": []}"#);
        Folder::open(dir.path()).unwrap();
    }

    #[test]
    fn rejects_a_different_format() {
        let dir = export_dir(r#"{"format": "something-else", "formatVersion": 1, "photos": []}"#);
        let err = format!("{:#}", Folder::open(dir.path()).unwrap_err());
        assert!(err.contains("expected \"climbid/field-export\""), "{err}");
    }

    #[test]
    fn a_pre_contract_inventory_has_no_capture() {
        let dir =
            export_dir(r#"{"photos": [{"localPath": "files/photos/a_1.jpg", "targets": []}]}"#);
        let f = Folder::open(dir.path()).unwrap();
        assert_eq!(f.photos["a_1"].capture, None);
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

    #[test]
    fn template_takes_exif_gps_first_then_the_recorded_fix() {
        let facts = |gps| PhotoFacts {
            gps,
            ..PhotoFacts::from_bytes(&crate::photo::testing::jpeg(8, 8, None)).unwrap()
        };
        let mut entry = PhotoEntry {
            id: "x".into(),
            path: "x.jpg".into(),
            rel: "x.jpg".into(),
            captured_at: None,
            area: None,
            tagged_climbs: vec![],
            capture: None,
        };
        assert_eq!(template(&entry, &facts(None)).photo.gps, None);
        assert_eq!(
            template(&entry, &facts(Some([1.0, 2.0]))).photo.gps,
            Some([1.0, 2.0])
        );
        let capture = |lat, lng| Capture {
            lat,
            lng,
            accuracy_m: Some(8.0),
            fix_age_ms: Some(0),
            heading_deg: None,
            heading_reference: "magnetic".into(),
            shot_type: None,
        };
        entry.capture = Some(capture(Some(43.4), Some(-89.7)));
        assert_eq!(
            template(&entry, &facts(None)).photo.gps,
            Some([43.4, -89.7])
        );
        // EXIF wins when both are there.
        assert_eq!(
            template(&entry, &facts(Some([1.0, 2.0]))).photo.gps,
            Some([1.0, 2.0])
        );
        // Half a fix is no fix.
        entry.capture = Some(capture(Some(43.4), None));
        assert_eq!(template(&entry, &facts(None)).photo.gps, None);
    }

    #[test]
    fn import_folders_lists_good_exports_and_skips_the_rest() {
        let imports = tempfile::tempdir().unwrap();
        let text = include_str!("../../../contracts/examples/field-export-inventory.json");
        for name in ["b-second", "a-first", "half.tmp"] {
            let d = imports.path().join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("inventory.json"), text).unwrap();
        }
        let bad = imports.path().join("c-bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(
            bad.join("inventory.json"),
            r#"{"format": "other", "formatVersion": 1, "photos": []}"#,
        )
        .unwrap();
        let loose = imports.path().join("d-loose");
        std::fs::create_dir_all(&loose).unwrap();
        std::fs::write(loose.join("x.jpg"), crate::photo::testing::jpeg(8, 8, None)).unwrap();
        std::fs::write(imports.path().join("stray.json"), "{}").unwrap();

        let (dirs, notes) = import_folders(imports.path());
        assert_eq!(
            dirs,
            [
                imports.path().join("a-first"),
                imports.path().join("b-second")
            ]
        );
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(
            notes[0].contains("c-bad") && notes[1].contains("d-loose"),
            "{notes:?}"
        );

        let (none, notes) = import_folders(&imports.path().join("not-there"));
        assert!(none.is_empty() && notes.is_empty());
    }

    #[test]
    fn open_all_merges_folders_and_skips_missing_ones() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(
            a.path().join("one.jpg"),
            crate::photo::testing::jpeg(8, 8, None),
        )
        .unwrap();
        std::fs::write(
            a.path().join("same.jpg"),
            crate::photo::testing::jpeg(8, 8, None),
        )
        .unwrap();
        std::fs::write(
            b.path().join("two.jpg"),
            crate::photo::testing::jpeg(8, 8, None),
        )
        .unwrap();
        std::fs::write(
            b.path().join("same.jpg"),
            crate::photo::testing::jpeg(8, 8, None),
        )
        .unwrap();
        let missing = a.path().join("not-there");
        let f = Folder::open_all(a.path(), &[b.path(), &missing]).unwrap();
        assert_eq!(f.photos.keys().collect::<Vec<_>>(), ["one", "same", "two"]);
        assert!(
            f.photos["same"].path.starts_with(a.path()),
            "first folder wins"
        );
        assert!(f.photos["two"].path.starts_with(b.path()));
    }
}
