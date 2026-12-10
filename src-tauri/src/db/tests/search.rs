use super::AssetFilter;
use super::filters::catalog_asset_filter;
use super::search::{
    SearchCriteria, SearchMode, SearchRule, SearchScope, delete_saved_search, list_saved_searches,
    register_search_functions, save_search, search_exif_values,
};
use crate::formats::FormatTable;
use rusqlite::{Connection, params_from_iter};
use serde_json::json;

fn fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    register_search_functions(&conn).unwrap();
    conn.execute_batch(
        r"CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE folders(id INTEGER PRIMARY KEY,path TEXT);
        INSERT INTO folders VALUES (1,'D:\Žilina'),(2,'d:/žilina/Výlet'),(3,'D:\Žilina2');
        CREATE TABLE assets(
            id INTEGER PRIMARY KEY, folder_id INTEGER, name TEXT, ext_lower TEXT, is_listed INTEGER, size REAL,
            file_modified TEXT, exif_date TEXT, acdsee_date TEXT, notes TEXT, caption TEXT, rating INTEGER, label TEXT
        );
        INSERT INTO assets (id,folder_id,name,ext_lower,is_listed,size,file_modified,exif_date,notes,caption,rating,label) VALUES
            (1,1,'Čaj.jpg','jpg',1,25*1048576,'2019-12-31T23:59:59.999','2021-03-10T12:00:00',NULL,'Čaj',1,'Červený'),
            (2,2,'Hory.jpg','jpg',1,50*1048576,'2020-01-01T10:00:00','1899-12-31T00:00:00','Slnečný deň','',3,'Modrý'),
            (3,3,'More.jpg','jpg',1,75*1048576,'2020-01-02T23:59:59.999','2021-03-11T00:00:00',NULL,NULL,4,'Modrý'),
            (4,3,'Bez dátumu.jpg','jpg',1,NULL,NULL,NULL,'','',NULL,NULL),
            (5,1,'x'' OR 1=1 -- %_.jpg','jpg',1,100000000,'2020-01-03T00:00:00','2021-03-12T00:00:00','','poznámka',5,'Červený'),
            (6,2,'Nezobrazená.jpg','jpg',0,60000000,NULL,NULL,NULL,NULL,NULL,NULL),
            (7,2,'Poškodená.jpg','jpg',1,10000000,'junk','2021-02-31T00:00:00',NULL,NULL,NULL,NULL);
        CREATE TABLE categories(id INTEGER PRIMARY KEY,parent_id INTEGER);
        INSERT INTO categories VALUES (10,NULL),(11,10),(12,11),(20,NULL);
        CREATE TABLE asset_categories(asset_id INTEGER,category_id INTEGER);
        INSERT INTO asset_categories VALUES (1,10),(2,12),(3,20),(NULL,11);
        CREATE TABLE keywords(id INTEGER PRIMARY KEY,parent_id INTEGER);
        INSERT INTO keywords VALUES (30,NULL),(31,30);
        CREATE TABLE asset_keywords(asset_id INTEGER,keyword_id INTEGER);
        INSERT INTO asset_keywords VALUES (3,31);",
    ).unwrap();
    conn
}

fn rule(field: &str, op: &str, value: &str) -> SearchRule {
    SearchRule {
        field: field.into(),
        op: op.into(),
        value: Some(value.into()),
        value2: None,
    }
}

fn between(field: &str, first: &str, last: &str) -> SearchRule {
    SearchRule {
        value2: Some(last.into()),
        ..rule(field, "between", first)
    }
}

fn criteria(rules: Vec<SearchRule>) -> SearchCriteria {
    SearchCriteria {
        mode: SearchMode::All,
        scope: SearchScope::Catalog,
        folder_path: None,
        folders: Vec::new(),
        rules,
    }
}

fn ids(conn: &Connection, criteria: SearchCriteria, overlay: serde_json::Value) -> Vec<i64> {
    let mut filter = json!({
        "kind": "search", "sort": "name", "descending": false, "offset": 0, "limit": 500, "criteria": criteria,
    });
    filter
        .as_object_mut()
        .unwrap()
        .extend(overlay.as_object().unwrap().clone());
    let filter: AssetFilter = serde_json::from_value(filter).unwrap();
    let formats = FormatTable::parse(include_str!("../../../formats.json")).unwrap();
    let parts = catalog_asset_filter(conn, &filter, &formats).unwrap();
    let sql = format!(
        "{} SELECT a.id FROM {} WHERE {} ORDER BY a.id",
        parts.with_sql, parts.from_sql, parts.where_sql
    );
    conn.prepare(&sql)
        .unwrap()
        .query_map(params_from_iter(parts.args.iter()), |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn matches(conn: &Connection, rule: SearchRule) -> Vec<i64> {
    ids(conn, criteria(vec![rule]), json!({}))
}

#[test]
fn size_converts_megabytes_and_supports_inclusive_ranges() {
    let conn = fixture();
    assert_eq!(matches(&conn, rule("size", "gt", "50")), [3, 5]);
    assert_eq!(matches(&conn, between("size", "25", "75")), [1, 2, 3]);
    assert!(matches(&conn, between("size", "75", "25")).is_empty());
}

#[test]
fn date_rules_use_whole_days_and_treat_invalid_values_as_empty() {
    let conn = fixture();
    assert_eq!(matches(&conn, rule("modified", "before", "2020-01-01")), [1]);
    assert_eq!(matches(&conn, between("modified", "2020-01-01", "2020-01-02")), [2, 3]);
    assert_eq!(matches(&conn, rule("modified", "empty", "")), [4, 7]);
    assert_eq!(matches(&conn, rule("taken", "before", "2021-03-11")), [1]);
    assert_eq!(matches(&conn, between("taken", "2021-03-10", "2021-03-11")), [1, 3]);
    assert_eq!(matches(&conn, rule("taken", "empty", "")), [2, 4, 7]);
    assert_eq!(matches(&conn, rule("taken", "on", "2021-03-10")), [1]);
    assert_eq!(matches(&conn, rule("taken", "after", "2021-03-11")), [5]);
    assert!(matches(&conn, rule("modified", "before", "20Č-01-01")).is_empty());
}

#[test]
fn text_rules_search_both_description_columns_and_bind_literals() {
    let conn = fixture();
    assert_eq!(matches(&conn, rule("description", "contains", "ČAJ")), [1]);
    assert_eq!(matches(&conn, rule("description", "contains", "SLNEČNÝ")), [2]);
    assert_eq!(
        matches(&conn, rule("description", "notContains", "čaj")),
        [2, 3, 4, 5, 7]
    );
    assert_eq!(matches(&conn, rule("description", "empty", "")), [3, 4, 7]);
    assert_eq!(matches(&conn, rule("label", "ne", "ČERVENÝ")), [2, 3, 4, 7]);
    assert_eq!(matches(&conn, rule("name", "contains", "' OR 1=1 -- %_")), [5]);
    assert!(matches(&conn, rule("name", "' OR 1=1 --", "Čaj")).is_empty());
}

#[test]
fn exif_rules_distinguish_missing_index_data_from_indexed_assets() {
    let conn = fixture();
    for op in ["yes", "no", "empty"] {
        assert!(matches(&conn, rule("gps", op, "")).is_empty());
    }
    assert!(matches(&conn, rule("camera", "notContains", "Canon")).is_empty());
    assert_eq!(matches(&conn, rule("camera", "empty", "")), [1, 2, 3, 4, 5, 7]);
    assert_eq!(search_exif_values(&conn).unwrap().indexed, 0);
    conn.execute_batch(
        "ATTACH DATABASE ':memory:' AS auto_exif;
         CREATE TABLE auto_exif.exif_index(asset_id INTEGER PRIMARY KEY,gps INTEGER,camera TEXT,lens TEXT,exposure REAL);
         INSERT INTO auto_exif.exif_index VALUES (1,1,'Canon','50 mm',0.004),(2,0,'Canon','',2),
             (3,NULL,'','50 mm',NULL),(7,0,NULL,NULL,NULL);",
    ).unwrap();
    assert_eq!(matches(&conn, rule("gps", "yes", "")), [1]);
    assert_eq!(matches(&conn, rule("gps", "no", "")), [2, 3, 7]);
    assert_eq!(matches(&conn, rule("camera", "empty", "")), [3, 4, 5, 7]);
    assert_eq!(matches(&conn, rule("camera", "notContains", "Canon")), [3, 7]);
    assert_eq!(matches(&conn, rule("exposure", "eq", "1/250")), [1]);
    let values = search_exif_values(&conn).unwrap();
    assert_eq!(values.indexed, 4);
    assert_eq!(
        (values.cameras[0].value.as_str(), values.cameras[0].count),
        ("Canon", 2)
    );
    assert_eq!((values.lenses[0].value.as_str(), values.lenses[0].count), ("50 mm", 2));
}

#[test]
fn assignment_rules_include_descendants_and_exclude_missing_links_for_has() {
    let conn = fixture();
    assert_eq!(matches(&conn, rule("category", "has", "10")), [1, 2]);
    assert_eq!(matches(&conn, rule("category", "hasNot", "10")), [3, 4, 5, 7]);
    assert_eq!(matches(&conn, rule("keyword", "has", "30")), [3]);
}

#[test]
fn rules_are_grouped_under_the_scope_and_regular_filters() {
    let conn = fixture();
    let mut search = criteria(vec![rule("size", "gt", "25"), rule("name", "contains", "hory")]);
    assert_eq!(ids(&conn, search.clone(), json!({})), [2]);
    search.mode = SearchMode::Any;
    assert_eq!(ids(&conn, search, json!({})), [2, 3, 5]);
    let search = SearchCriteria {
        mode: SearchMode::Any,
        rules: vec![rule("size", "gt", "45"), rule("label", "eq", "červený")],
        ..criteria(vec![])
    };
    assert_eq!(
        ids(
            &conn,
            search,
            json!({
                "query": "hory", "ratingMode": "atLeast", "ratingValue": 2, "labelFilter": "Modrý",
            })
        ),
        [2]
    );
    assert_eq!(ids(&conn, criteria(vec![]), json!({})), [1, 2, 3, 4, 5, 7]);
    assert!(matches(&conn, rule("unknown", "empty", "")).is_empty());
}

#[test]
fn legacy_folder_scope_loads_as_a_folder_list() {
    let criteria: SearchCriteria = serde_json::from_value(json!({
        "mode": "all", "scope": "folder", "folderPath": "D:/Žilina", "rules": [],
    }))
    .unwrap();
    assert_eq!(criteria.scope, SearchScope::Folders);
    assert_eq!(criteria.folders, ["D:/Žilina"]);
    assert!(criteria.folder_path.is_none());
    let modern: SearchCriteria = serde_json::from_value(json!({
        "mode": "any", "scope": "folders", "folderPath": "D:/Ignorovať", "rules": [],
    }))
    .unwrap();
    assert!(modern.folders.is_empty());
}

#[test]
fn disk_search_uses_catalog_rules_only_for_passed_ids() {
    let conn = fixture();
    let search = SearchCriteria {
        scope: SearchScope::Folders,
        folders: vec!["D:/Žilina".into()],
        ..criteria(vec![rule("size", "gt", "50")])
    };
    assert_eq!(
        super::matching_search_ids(&conn, &search, &[1, 3]).unwrap(),
        std::collections::HashSet::from([3])
    );
    assert!(ids(&conn, search, json!({})).is_empty());
}

#[test]
fn saved_searches_migrate_overwrite_by_name_and_delete() {
    let mut conn = fixture();
    conn.execute_batch(
        "CREATE TABLE ddreams_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO ddreams_meta VALUES('schema_version','1');",
    )
    .unwrap();
    assert!(list_saved_searches(&conn).unwrap().is_empty());
    crate::schema::migrate_catalog(&mut conn).unwrap();
    let first = save_search(&conn, "Prvy", &criteria(vec![])).unwrap();
    let updated = SearchCriteria {
        scope: SearchScope::Folders,
        folders: vec!["D:/Žilina".into(), "C:/Fotky".into()],
        ..criteria(vec![rule("category", "hasNot", "10")])
    };
    let second = save_search(&conn, "PRVY", &updated).unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(second.created, first.created);
    assert!(second.updated >= first.updated);
    crate::schema::migrate_catalog(&mut conn).unwrap();
    let listed = list_saved_searches(&conn).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "PRVY");
    assert_eq!(listed[0].criteria, updated);
    delete_saved_search(&conn, first.id).unwrap();
    assert!(list_saved_searches(&conn).unwrap().is_empty());
}
