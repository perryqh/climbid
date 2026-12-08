//! Reference photos taken from the web app's capture page (web Edit Mode).
//!
//! They land in their own folder, laid out like an unzipped field export: the
//! JPEGs under `photos/` and an `inventory.json` in the field-export format v1
//! (`contracts/field-export-inventory-v1.schema.json`). So the folder reads
//! back like any field export, on restart and with every existing tool.
//!
//! A capture's id is `web_<capturedAtMillis>_<clientId>`. The page makes the id
//! up before it uploads, so a retry after a dropped connection finds the photo
//! already there and changes nothing.

use anyhow::{Context, Result};
use climbid_engine_topo::folder::{self, Folder, INVENTORY_FORMAT, PhotoEntry};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const SHOT_TYPES: &[&str] = &["wide", "base", "up", "test"];
/// Tags one capture may carry. Edit Mode tags an area and a few climbs.
pub const MAX_TARGETS: usize = 30;

/// What the page sends with a photo. Checked by [`NewCapture::check`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewCapture {
    /// The browser's own random id, 8 to 32 of `[a-z0-9]`.
    pub client_id: String,
    pub captured_at_millis: i64,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub accuracy_m: Option<f64>,
    pub fix_age_ms: Option<i64>,
    pub heading_deg: Option<f64>,
    /// The phone's front-to-back tilt (DeviceOrientation `beta`), -180 to 180.
    /// 90 is upright facing the horizon in portrait; more is looking up.
    pub pitch_deg: Option<f64>,
    /// The phone's side-to-side tilt (DeviceOrientation `gamma`), -90 to 90.
    /// In landscape this is the axis that says how far up the camera points.
    pub roll_deg: Option<f64>,
    pub shot_type: Option<String>,
    pub targets: Vec<Target>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub uuid: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
}

impl NewCapture {
    pub fn id(&self) -> String {
        format!("web_{}_{}", self.captured_at_millis, self.client_id)
    }

    /// Checks everything that ends up in a file name or the inventory.
    /// `now_millis` bounds the capture time: no earlier than 2020, and no more
    /// than a day ahead (a phone's clock can be off).
    pub fn check(&self, now_millis: i64) -> Result<(), String> {
        let c = &self.client_id;
        if !(8..=32).contains(&c.len())
            || !c
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err("client_id must be 8 to 32 lowercase letters or digits".into());
        }
        const JAN_2020: i64 = 1_577_836_800_000;
        if self.captured_at_millis < JAN_2020 || self.captured_at_millis > now_millis + 86_400_000 {
            return Err("captured_at_millis is not a plausible time".into());
        }
        if self.lat.is_some() != self.lng.is_some() {
            return Err("send lat and lng together".into());
        }
        let range = |name: &str, v: Option<f64>, min: f64, max: f64| match v {
            Some(v) if !v.is_finite() || v < min || v > max => {
                Err(format!("{name} must be between {min} and {max}"))
            }
            _ => Ok(()),
        };
        range("lat", self.lat, -90.0, 90.0)?;
        range("lng", self.lng, -180.0, 180.0)?;
        range("accuracy_m", self.accuracy_m, 0.0, 1e7)?;
        range("heading_deg", self.heading_deg, 0.0, 360.0)?;
        range("pitch_deg", self.pitch_deg, -180.0, 180.0)?;
        range("roll_deg", self.roll_deg, -90.0, 90.0)?;
        if self.fix_age_ms.is_some_and(|a| a < 0) {
            return Err("fix_age_ms must not be negative".into());
        }
        if let Some(s) = &self.shot_type
            && !SHOT_TYPES.contains(&s.as_str())
        {
            return Err(format!("shot_type must be one of {SHOT_TYPES:?}"));
        }
        if self.targets.len() > MAX_TARGETS {
            return Err(format!("at most {MAX_TARGETS} targets"));
        }
        for t in &self.targets {
            if t.uuid.trim().is_empty() || t.uuid.len() > 64 || t.name.len() > 200 {
                return Err("each target needs a uuid (up to 64) and a name (up to 200)".into());
            }
            if t.kind != "area" && t.kind != "climb" {
                return Err("a target's type is area or climb".into());
            }
        }
        if self.targets.iter().filter(|t| t.kind == "area").count() > 1 {
            return Err("at most one area target".into());
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub enum Saved {
    /// A new photo, as the folder now reads it.
    Created(PhotoEntry),
    /// The same photo was already there (a retry).
    Again(PhotoEntry),
}

#[derive(Debug)]
pub enum SaveError {
    /// The id is taken by a different photo.
    Conflict,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for SaveError {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e)
    }
}

pub struct Store {
    dir: PathBuf,
    /// One writer at a time for the inventory.
    lock: Mutex<()>,
    app_version: String,
}

impl Store {
    /// Opens (creating if needed) a captures folder with an empty inventory.
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir.join("photos"))
            .with_context(|| format!("creating {}", dir.join("photos").display()))?;
        let store = Self {
            dir: dir.to_path_buf(),
            lock: Mutex::default(),
            app_version: format!("climbid-engine web {}", env!("CARGO_PKG_VERSION")),
        };
        if !store.inventory_path().is_file() {
            store.write_inventory(vec![], now_millis())?;
        }
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn inventory_path(&self) -> PathBuf {
        self.dir.join("inventory.json")
    }

    fn write_inventory(&self, photos: Vec<Value>, at_millis: i64) -> Result<()> {
        let inv = json!({
            "format": INVENTORY_FORMAT,
            "formatVersion": 1,
            "exportedAtMillis": at_millis,
            "exportedAt": folder::rfc3339(at_millis.div_euclid(1000)),
            "appVersion": self.app_version,
            // iPhone's compass and Chrome's absolute orientation both read magnetic north.
            "headingReference": "magnetic",
            "photos": photos,
            "pins": [],
        });
        folder::write_atomic(&self.inventory_path(), &serde_json::to_string_pretty(&inv)?)
    }

    /// Saves `photo` (an already checked JPEG) and lists it in the inventory.
    /// Saving the same id and bytes again is a no-op.
    pub fn save(&self, c: &NewCapture, photo: &[u8]) -> Result<Saved, SaveError> {
        let id = c.id();
        let file_name = format!("{id}.jpg");
        let path = self.dir.join("photos").join(&file_name);
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());

        let text = std::fs::read_to_string(self.inventory_path())
            .with_context(|| format!("reading {}", self.inventory_path().display()))?;
        let inv: Value = serde_json::from_str(&text).context("parsing the captures inventory")?;
        let mut photos = inv["photos"].as_array().cloned().unwrap_or_default();
        let listed = photos.iter().any(|p| p["fileName"] == file_name.as_str());

        if path.is_file() {
            let old =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            if Sha256::digest(&old) != Sha256::digest(photo) {
                return Err(SaveError::Conflict);
            }
            if listed {
                return Ok(Saved::Again(self.entry(&id)?));
            }
            // The photo landed but the inventory write didn't: finish the job below.
        } else {
            let tmp = path.with_extension("jpg.tmp");
            std::fs::write(&tmp, photo).with_context(|| format!("writing {}", tmp.display()))?;
            std::fs::rename(&tmp, &path)
                .with_context(|| format!("renaming into {}", path.display()))?;
        }

        photos.retain(|p| p["fileName"] != file_name.as_str());
        photos.push(json!({
            "fileName": file_name,
            "localPath": format!("photos/{file_name}"),
            "capturedAtMillis": c.captured_at_millis,
            "capturedAt": folder::rfc3339(c.captured_at_millis.div_euclid(1000)),
            "lat": c.lat,
            "lng": c.lng,
            "accuracyMeters": c.accuracy_m,
            "fixAgeMillis": c.fix_age_ms,
            "headingDegrees": c.heading_deg,
            "pitchDegrees": c.pitch_deg,
            "rollDegrees": c.roll_deg,
            "shotType": c.shot_type,
            "targets": c.targets,
        }));
        self.write_inventory(photos, now_millis())?;
        Ok(Saved::Created(self.entry(&id)?))
    }

    /// The photo as the folder reads it back, exactly as after a restart.
    fn entry(&self, id: &str) -> Result<PhotoEntry> {
        Folder::open(&self.dir)?
            .photos
            .remove(id)
            .with_context(|| format!("{id} is not in the captures inventory"))
    }
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_topo::photo::testing::jpeg;

    const NOW: i64 = 1_764_806_400_000; // 2025-12-04
    const AREA: &str = "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10";

    fn capture() -> NewCapture {
        NewCapture {
            client_id: "k3x9q2m7".into(),
            captured_at_millis: NOW - 60_000,
            lat: Some(43.4136),
            lng: Some(-89.7124),
            accuracy_m: Some(12.0),
            fix_age_ms: Some(800),
            heading_deg: Some(245.5),
            pitch_deg: Some(112.5),
            roll_deg: Some(-3.0),
            shot_type: Some("base".into()),
            targets: vec![
                Target {
                    uuid: AREA.into(),
                    kind: "area".into(),
                    name: "East Rampart".into(),
                },
                Target {
                    uuid: "c1".into(),
                    kind: "climb".into(),
                    name: "Pedestal Crack".into(),
                },
            ],
        }
    }

    fn inventory(dir: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join("inventory.json")).unwrap()).unwrap()
    }

    fn assert_fits_contract(v: &Value) {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../contracts/field-export-inventory-v1.schema.json"
        ))
        .unwrap();
        let validator = jsonschema::draft202012::new(&schema).unwrap();
        let errs: Vec<String> = validator
            .iter_errors(v)
            .map(|e| format!("{e} at {}", e.instance_path()))
            .collect();
        assert!(errs.is_empty(), "{errs:?}\n{v:#}");
    }

    #[test]
    fn a_new_folder_has_an_empty_inventory_that_fits_the_contract() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("captures");
        Store::open(&root).unwrap();
        let inv = inventory(&root);
        assert_fits_contract(&inv);
        assert_eq!(inv["photos"], json!([]));
        assert!(root.join("photos").is_dir());
        assert!(Folder::open(&root).unwrap().photos.is_empty());
    }

    #[test]
    fn opening_again_keeps_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save(&capture(), &jpeg(16, 12, None)).unwrap();
        drop(store);
        Store::open(dir.path()).unwrap();
        assert_eq!(inventory(dir.path())["photos"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn save_writes_the_photo_and_an_inventory_entry_that_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let photo = jpeg(16, 12, None);
        let c = capture();
        let Saved::Created(entry) = store.save(&c, &photo).unwrap() else {
            panic!("expected a new photo");
        };
        let id = format!("web_{}_k3x9q2m7", NOW - 60_000);
        assert_eq!(entry.id, id);
        assert_eq!(std::fs::read(&entry.path).unwrap(), photo);
        assert_eq!(
            entry.path,
            dir.path().join("photos").join(format!("{id}.jpg"))
        );
        assert_eq!(entry.area.as_ref().unwrap().uuid, AREA);
        assert_eq!(entry.tagged_climbs.len(), 1);
        assert_eq!(entry.tagged_climbs[0].name, "Pedestal Crack");
        let cap = entry.capture.as_ref().unwrap();
        assert_eq!((cap.lat, cap.lng), (Some(43.4136), Some(-89.7124)));
        assert_eq!(cap.accuracy_m, Some(12.0));
        assert_eq!(cap.fix_age_ms, Some(800));
        assert_eq!(cap.heading_deg, Some(245.5));
        assert_eq!(cap.heading_reference, "magnetic");
        assert_eq!(cap.pitch_deg, Some(112.5), "tilt is kept beside heading");
        assert_eq!(cap.roll_deg, Some(-3.0));
        assert_eq!(cap.shot_type.as_deref(), Some("base"));
        assert_eq!(entry.captured_at.as_deref(), Some("2025-12-03T23:59:00Z"));

        let inv = inventory(dir.path());
        assert_fits_contract(&inv);
        assert_eq!(inv["photos"][0]["localPath"], format!("photos/{id}.jpg"));
        assert_eq!(inv["photos"][0]["capturedAtMillis"], NOW - 60_000);
        assert_eq!(inv["photos"][0]["pitchDegrees"], 112.5);
        assert_eq!(inv["photos"][0]["rollDegrees"], -3.0);
        // No temporary files left behind.
        let names: Vec<String> = std::fs::read_dir(dir.path().join("photos"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [format!("{id}.jpg")]);
    }

    #[test]
    fn a_capture_with_no_fix_or_tags_still_fits_the_contract() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let c = NewCapture {
            client_id: "abcdefgh".into(),
            captured_at_millis: NOW,
            ..Default::default()
        };
        let Saved::Created(entry) = store.save(&c, &jpeg(8, 8, None)).unwrap() else {
            panic!()
        };
        assert_fits_contract(&inventory(dir.path()));
        assert_eq!(entry.area, None);
        let cap = entry.capture.unwrap();
        assert_eq!(
            (cap.lat, cap.heading_deg, cap.shot_type),
            (None, None, None)
        );
        assert_eq!((cap.pitch_deg, cap.roll_deg), (None, None));
        let inv = inventory(dir.path());
        assert_eq!(inv["photos"][0]["pitchDegrees"], Value::Null);
    }

    #[test]
    fn a_retry_with_the_same_photo_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let photo = jpeg(16, 12, None);
        let Saved::Created(first) = store.save(&capture(), &photo).unwrap() else {
            panic!()
        };
        let before = std::fs::read_to_string(dir.path().join("inventory.json")).unwrap();
        assert_eq!(store.save(&capture(), &photo).unwrap(), Saved::Again(first));
        let after = std::fs::read_to_string(dir.path().join("inventory.json")).unwrap();
        assert_eq!(before, after, "the inventory isn't rewritten");
    }

    #[test]
    fn a_different_photo_under_the_same_id_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save(&capture(), &jpeg(16, 12, None)).unwrap();
        assert!(matches!(
            store.save(&capture(), &jpeg(12, 16, None)),
            Err(SaveError::Conflict)
        ));
        let entry = &Folder::open(dir.path()).unwrap().photos[&capture().id()];
        assert_eq!(
            std::fs::read(&entry.path).unwrap(),
            jpeg(16, 12, None),
            "the first stays"
        );
    }

    #[test]
    fn a_photo_whose_inventory_write_was_lost_is_listed_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let photo = jpeg(16, 12, None);
        // As if the server died between the photo's rename and the inventory's.
        std::fs::write(
            dir.path()
                .join("photos")
                .join(format!("{}.jpg", capture().id())),
            &photo,
        )
        .unwrap();
        assert!(Folder::open(dir.path()).unwrap().photos.is_empty());
        assert!(matches!(
            store.save(&capture(), &photo).unwrap(),
            Saved::Created(_)
        ));
        assert_eq!(inventory(dir.path())["photos"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn many_captures_at_once_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let store = store.clone();
                std::thread::spawn(move || {
                    let c = NewCapture {
                        client_id: format!("client{i:02}"),
                        ..capture()
                    };
                    store.save(&c, &jpeg(8 + i, 8, None)).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_fits_contract(&inventory(dir.path()));
        assert_eq!(Folder::open(dir.path()).unwrap().photos.len(), 8);
    }

    #[test]
    fn check_refuses_what_could_escape_or_corrupt_the_folder() {
        assert_eq!(capture().check(NOW), Ok(()));
        type Bad = fn(&mut NewCapture);
        let cases: Vec<(&str, Bad)> = vec![
            ("path in client id", |c| c.client_id = "../../etc".into()),
            ("slash", |c| c.client_id = "abcd/efgh".into()),
            ("upper case", |c| c.client_id = "ABCDEFGH".into()),
            ("short", |c| c.client_id = "abc".into()),
            ("long", |c| c.client_id = "a".repeat(33)),
            ("before 2020", |c| c.captured_at_millis = 0),
            ("far future", |c| {
                c.captured_at_millis = NOW + 2 * 86_400_000
            }),
            ("lat alone", |c| c.lng = None),
            ("lat range", |c| c.lat = Some(91.0)),
            ("lng range", |c| c.lng = Some(-181.0)),
            ("nan", |c| c.lat = Some(f64::NAN)),
            ("heading", |c| c.heading_deg = Some(361.0)),
            ("pitch above", |c| c.pitch_deg = Some(180.5)),
            ("pitch below", |c| c.pitch_deg = Some(-181.0)),
            ("pitch nan", |c| c.pitch_deg = Some(f64::NAN)),
            ("pitch infinite", |c| c.pitch_deg = Some(f64::INFINITY)),
            ("roll above", |c| c.roll_deg = Some(90.5)),
            ("roll below", |c| c.roll_deg = Some(-91.0)),
            ("accuracy", |c| c.accuracy_m = Some(-1.0)),
            ("fix age", |c| c.fix_age_ms = Some(-5)),
            ("shot type", |c| c.shot_type = Some("selfie".into())),
            ("target type", |c| c.targets[1].kind = "boulder".into()),
            ("empty uuid", |c| c.targets[1].uuid = " ".into()),
            ("two areas", |c| {
                let a = c.targets[0].clone();
                c.targets.push(a)
            }),
            ("too many", |c| {
                let t = c.targets[1].clone();
                c.targets = vec![t; MAX_TARGETS + 1]
            }),
        ];
        for (what, bad) in cases {
            let mut c = capture();
            bad(&mut c);
            assert!(c.check(NOW).is_err(), "{what}");
        }
        // A phone clock a little ahead is fine.
        let c = NewCapture {
            captured_at_millis: NOW + 3_600_000,
            ..capture()
        };
        assert_eq!(c.check(NOW), Ok(()));
    }

    #[test]
    fn tilt_at_the_edges_of_its_range_is_fine() {
        for (pitch, roll) in [(-180.0, -90.0), (180.0, 90.0), (0.0, 0.0), (90.0, 45.5)] {
            let c = NewCapture {
                pitch_deg: Some(pitch),
                roll_deg: Some(roll),
                ..capture()
            };
            assert_eq!(c.check(NOW), Ok(()), "{pitch} {roll}");
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let c = NewCapture {
            pitch_deg: Some(-180.0),
            roll_deg: Some(90.0),
            ..capture()
        };
        store.save(&c, &jpeg(8, 8, None)).unwrap();
        assert_fits_contract(&inventory(dir.path()));
    }
}
