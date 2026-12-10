//! Reading the annotations database in tests, through a second connection.

use climbid_engine_topo::store::Store;
use std::path::Path;

pub fn db(path: &Path) -> Store {
    Store::open(path).unwrap()
}

/// Photo `id`'s stored sidecar; panics when it has none.
pub fn text(path: &Path, id: &str) -> String {
    db(path)
        .sidecar_json(id)
        .unwrap()
        .unwrap_or_else(|| panic!("no sidecar for {id}"))
}

pub fn has(path: &Path, id: &str) -> bool {
    db(path).sidecar_json(id).unwrap().is_some()
}

/// Photo `id`'s earlier versions, oldest first.
pub fn history(path: &Path, id: &str) -> Vec<String> {
    db(path)
        .history(id)
        .unwrap()
        .into_iter()
        .map(|v| v.json)
        .collect()
}
