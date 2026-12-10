use super::*;
use crate::listing::system_time_iso;
use rusqlite::Connection;
use serde_json::json;
use std::fs::{self, File, FileTimes};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ddreams-disk-search-{}-{}",
            std::process::id(),
            NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn child(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rule(field: &str, op: &str, value: &str) -> SearchRule {
    SearchRule {
        field: field.into(),
        op: op.into(),
        value: Some(value.into()),
        value2: None,
    }
}

fn range(field: &str, first: &str, last: &str) -> SearchRule {
    SearchRule {
        value2: Some(last.into()),
        ..rule(field, "between", first)
    }
}

fn criteria(mode: SearchMode, folders: Vec<String>, rules: Vec<SearchRule>) -> SearchCriteria {
    SearchCriteria {
        mode,
        scope: SearchScope::Folders,
        folder_path: None,
        folders,
        rules,
    }
}

#[test]
fn nested_selected_folders_are_deduplicated_without_excluding_similar_names() {
    let temp = TestDir::new();
    let parent = temp.child("Fotky");
    let nested = parent.join("Výlet");
    fs::create_dir(&nested).unwrap();
    let similar = temp.child("Fotky2");
    let selections = vec![
        nested.to_string_lossy().into_owned(),
        parent.to_string_lossy().into_owned(),
        similar.to_string_lossy().into_owned(),
        parent.to_string_lossy().to_uppercase(),
    ];
    let selected = selected_roots(&selections);
    assert_eq!(selected.len(), 2);
    assert!(selected.contains(&parent));
    assert!(selected.contains(&similar));
}

#[test]
fn disk_rules_use_file_metadata_unicode_and_empty_catalog_values() {
    let temp = TestDir::new();
    let path = temp.0.join("Ľudia.JPG");
    fs::write(&path, [0; 32]).unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_923_199)))
        .unwrap();
    let metadata = fs::metadata(&path).unwrap();
    let mut asset: Asset = serde_json::from_value(json!({
        "id": -1, "name": "Ľudia.JPG", "ext": "jpg", "path": path, "size": metadata.len(),
        "fileModified": system_time_iso(metadata.modified().unwrap()),
    }))
    .unwrap();
    let rules = [
        rule("size", "gt", "0.00002"),
        range("size", "0.00003", "0.00004"),
        range("modified", "2019-12-31", "2020-01-01"),
        rule("name", "contains", "ľudia"),
        rule("ext", "eq", "JPG"),
        rule("rating", "eq", "0"),
        rule("category", "hasNot", "1"),
        rule("tagged", "no", ""),
        rule("description", "empty", ""),
    ];
    for rule in &rules {
        assert!(disk_rule(&asset, None, rule), "{rule:?}");
    }
    let misses = [
        rule("rating", "gt", "0"),
        rule("category", "has", "1"),
        rule("modified", "after", "2020-01-01"),
    ];
    for rule in &misses {
        assert!(!disk_rule(&asset, None, rule), "{rule:?}");
    }
    let mut mixed = criteria(SearchMode::All, vec![], vec![rules[0].clone(), misses[0].clone()]);
    let evaluate = |rule: &SearchRule| Some(disk_rule(&asset, None, rule));
    assert_eq!(match_rules(&mixed, evaluate), Some(false));
    mixed.mode = SearchMode::Any;
    assert_eq!(match_rules(&mixed, evaluate), Some(true));
    mixed.rules.clear();
    assert_eq!(match_rules(&mixed, evaluate), Some(true));

    asset.file_modified = Some("1899-12-31T12:00:00".into());
    assert!(disk_rule(&asset, None, &rule("modified", "empty", "")));
}

#[test]
fn cheap_rules_short_circuit_exif_and_metadata_uses_index_parsing() {
    let asset: Asset = serde_json::from_value(json!({ "id": -1, "name": "Ľudia.jpg", "ext": "jpg" })).unwrap();
    let raw = json!({
        "Make": "Canon", "Model": "Canon R5", "ExposureTime": 0.004,
        "ImageWidth": 6000, "ImageHeight": 4000, "DateTimeOriginal": "2021:06:30 18:20:00",
    });
    let exif = DiskExif::from_record(&raw);
    assert_eq!(exif.width.zip(exif.height), Some((6000, 4000)));
    assert_eq!(exif.taken.as_deref(), Some("2021-06-30T18:20:00"));
    let mut criteria = criteria(
        SearchMode::Any,
        vec![],
        vec![rule("exposure", "eq", "1/250"), rule("name", "contains", "ľudia")],
    );
    let cheap = |rule: &SearchRule| (!requires_exif(rule)).then(|| disk_rule(&asset, None, rule));
    assert_eq!(match_rules(&criteria, cheap), Some(true));
    criteria.mode = SearchMode::All;
    assert_eq!(match_rules(&criteria, cheap), None);
    assert_eq!(
        match_rules(&criteria, |rule| Some(disk_rule(&asset, Some(&exif), rule))),
        Some(true)
    );
    criteria.rules.push(rule("ext", "eq", "png"));
    assert_eq!(match_rules(&criteria, cheap), Some(false));
}

#[test]
fn disk_search_pages_excluded_files_and_uses_the_catalog_for_matched_ids() {
    let temp = TestDir::new();
    let folder = temp.child("Catalog");
    let excluded = temp.child("Excluded");
    fs::write(folder.join("known.jpg"), [0; 8]).unwrap();
    fs::write(excluded.join("fresh.jpg"), [0; 16]).unwrap();
    fs::write(excluded.join(".hidden.jpg"), [0; 32]).unwrap();
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE folders(id INTEGER PRIMARY KEY,path TEXT);
         CREATE TABLE assets(id INTEGER PRIMARY KEY,folder_id INTEGER,name TEXT,ext TEXT,ext_lower TEXT,is_listed INTEGER,
             size REAL,width INTEGER,height INTEGER,bpp INTEGER,caption TEXT,notes TEXT,author TEXT,rating INTEGER,
             tagged INTEGER,label TEXT,file_modified TEXT,exif_date TEXT,acdsee_date TEXT,md_dirty REAL,is_orphan INTEGER,path TEXT);
         CREATE TABLE asset_categories(asset_id INTEGER,category_id INTEGER);
         CREATE TABLE asset_keywords(asset_id INTEGER,keyword_id INTEGER);
         INSERT INTO assets (id,folder_id,name,ext,ext_lower,is_listed,size,rating) VALUES (9,1,'known.jpg','jpg','jpg',1,71303168,4);",
    ).unwrap();
    conn.execute("INSERT INTO folders VALUES(1,?)", [folder.to_str().unwrap()])
        .unwrap();
    crate::db::register_search_functions(&conn).unwrap();
    conn.pragma_update(None, "query_only", "ON").unwrap();
    let db = Arc::new(Mutex::new(conn));
    let formats = FormatTable::load_selected(None);
    let writer = Arc::new(crate::journal::CatalogWriter::new(db.clone(), true));
    let listing = ListingService::with_writer(db.clone(), formats.clone(), writer);
    let search = DiskSearch::new(db.clone(), listing.clone(), formats, PathBuf::new());
    let request = criteria(
        SearchMode::Any,
        vec![temp.0.to_string_lossy().into_owned()],
        vec![rule("size", "gt", "50"), rule("name", "contains", "fresh")],
    );
    let mut filter: AssetFilter = serde_json::from_value(json!({
        "kind": "search", "criteria": request, "searchToken": "unknown", "sort": "size",
        "descending": true, "offset": 0, "limit": 1,
    }))
    .unwrap();
    let first = search.page(&filter).unwrap();
    assert_eq!((first.total, first.total_size), (2, 24.0));
    let disk_id = first.items[0].id;
    assert!(disk_id < 0 && listing.asset(disk_id).is_some());
    assert_eq!(search.ids(&filter, 0, 10).unwrap(), [disk_id, 9]);
    assert_eq!(search.locate(&filter, 9).unwrap(), Some(1));
    filter.query = Some("known".into());
    filter.rating_mode = Some("atLeast".into());
    filter.rating_value = Some(3);
    let overlay = search.page(&filter).unwrap();
    assert_eq!((overlay.total, overlay.total_size, overlay.items[0].id), (1, 8.0, 9));
    let stored_size: f64 = db
        .lock()
        .unwrap()
        .query_row("SELECT size FROM assets WHERE id=9", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored_size, 71_303_168.0);

    fs::write(excluded.join("second.jpg"), [0; 8]).unwrap();
    let only_excluded = criteria(SearchMode::All, vec![excluded.to_string_lossy().into_owned()], vec![]);
    let stopped = Arc::new(AtomicBool::new(false));
    let (partial, warning) = search
        .scan(&only_excluded, &stopped, |phase, _, _, found| {
            if phase == "walk" && found == 1 {
                stopped.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert!(stopped.load(Ordering::Relaxed));
    assert_eq!(partial.len(), 1);
    assert!(warning.is_none());
}
