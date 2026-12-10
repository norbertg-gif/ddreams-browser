use super::ValueCount;
use super::filters::{next_date, valid_date_sql};
use rusqlite::{Connection, functions::FunctionFlags, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct SearchCriteria {
    pub mode: SearchMode,
    pub scope: SearchScope,
    #[cfg_attr(test, ts(optional = nullable))]
    pub folder_path: Option<String>,
    pub folders: Vec<String>,
    pub rules: Vec<SearchRule>,
}

impl<'de> Deserialize<'de> for SearchCriteria {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Input {
            mode: SearchMode,
            scope: String,
            folder_path: Option<String>,
            #[serde(default)]
            folders: Vec<String>,
            rules: Vec<SearchRule>,
        }
        let input = Input::deserialize(deserializer)?;
        let (scope, folders) = match input.scope.as_str() {
            "catalog" => (SearchScope::Catalog, input.folders),
            "folders" => (SearchScope::Folders, input.folders),
            "folder" => (SearchScope::Folders, input.folder_path.into_iter().collect()),
            other => {
                return Err(serde::de::Error::unknown_variant(
                    other,
                    &["catalog", "folders", "folder"],
                ));
            }
        };
        Ok(Self {
            mode: input.mode,
            scope,
            folder_path: None,
            folders,
            rules: input.rules,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub enum SearchMode {
    All,
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub enum SearchScope {
    Catalog,
    Folders,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct SearchRule {
    pub field: String,
    pub op: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub value: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub value2: Option<String>,
}

pub(crate) fn register_search_functions(conn: &Connection) -> rusqlite::Result<()> {
    // SQLite's built-in lower() only handles ASCII.
    conn.create_scalar_function(
        "ddreams_search_lower",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|value| value.to_lowercase())),
    )
}

fn exif_attached(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM auto_exif.sqlite_master WHERE type='table' AND name='exif_index')",
        [],
        |r| r.get(0),
    )
    .unwrap_or(false)
}

pub(super) fn add_search_filter(
    conn: &Connection,
    criteria: Option<&SearchCriteria>,
    sql: &mut String,
    args: &mut Vec<Value>,
) {
    let Some(criteria) = criteria.filter(|criteria| criteria.scope == SearchScope::Catalog) else {
        sql.push_str(" AND 0");
        return;
    };
    add_rules(conn, criteria, sql, args);
}

/// Listing has already limited these IDs to files observed on disk.
pub(crate) fn matching_search_ids(
    conn: &Connection,
    criteria: &SearchCriteria,
    ids: &[i64],
) -> rusqlite::Result<HashSet<i64>> {
    if ids.is_empty() || criteria.rules.is_empty() {
        return Ok(ids.iter().copied().collect());
    }
    let marks = vec!["?"; ids.len()].join(",");
    let mut sql = format!("SELECT a.id FROM assets a WHERE a.id IN ({marks})");
    let mut args = ids.iter().copied().map(Value::from).collect();
    add_rules(conn, criteria, &mut sql, &mut args);
    conn.prepare(&sql)?
        .query_map(params_from_iter(args.iter()), |row| row.get(0))?
        .collect()
}

fn add_rules(conn: &Connection, criteria: &SearchCriteria, sql: &mut String, args: &mut Vec<Value>) {
    if criteria.rules.is_empty() {
        return;
    }
    let attached = criteria.rules.iter().any(|rule| exif_column(&rule.field).is_some()) && exif_attached(conn);
    let join = match criteria.mode {
        SearchMode::All => " AND ",
        SearchMode::Any => " OR ",
    };
    let rules = criteria
        .rules
        .iter()
        .map(|rule| rule_sql(rule, attached, args).unwrap_or_else(|| "0".into()))
        .collect::<Vec<_>>();
    sql.push_str(&format!(" AND ({})", rules.join(join)));
}

fn exif_column(field: &str) -> Option<&'static str> {
    Some(match field {
        "camera" => "camera",
        "lens" => "lens",
        "iso" => "iso",
        "aperture" => "aperture",
        "exposure" => "exposure",
        "focal" => "focal",
        "gps" => "gps",
        _ => return None,
    })
}

fn rule_sql(rule: &SearchRule, attached: bool, args: &mut Vec<Value>) -> Option<String> {
    let (field, op) = (rule.field.as_str(), rule.op.as_str());
    if let Some(column) = exif_column(field) {
        if !attached {
            return Some((if op == "empty" && field != "gps" { "1" } else { "0" }).into());
        }
        let predicate = match field {
            "camera" | "lens" => text_rule(&[column], rule, args)?,
            "gps" => bool_rule("coalesce(gps,0)=1", op)?,
            _ => number_rule(column, rule, args)?,
        };
        if op == "empty" {
            return Some(format!(
                "a.id NOT IN (SELECT asset_id FROM auto_exif.exif_index WHERE NOT ({predicate}))"
            ));
        }
        return Some(format!(
            "a.id IN (SELECT asset_id FROM auto_exif.exif_index WHERE {predicate})"
        ));
    }

    match field {
        "size" => number_rule("a.size", rule, args),
        "width" => number_rule("a.width", rule, args),
        "height" => number_rule("a.height", rule, args),
        "rating" => number_rule("coalesce(a.rating,0)", rule, args),
        "modified" => date_rule("a.file_modified", rule, args),
        "taken" => date_rule("a.exif_date", rule, args),
        "name" => text_rule(&["a.name"], rule, args),
        "ext" => text_rule(&["a.ext_lower"], rule, args),
        "path" => text_rule(&["a.path"], rule, args),
        "label" => text_rule(&["a.label"], rule, args),
        "description" => text_rule(&["a.caption", "a.notes"], rule, args),
        "orientation" => {
            let comparison = match (op, rule.value.as_deref()?) {
                ("eq", "landscape") => ">",
                ("eq", "portrait") => "<",
                ("eq", "square") => "=",
                ("ne", "landscape") => "<=",
                ("ne", "portrait") => ">=",
                ("ne", "square") => "<>",
                _ => return None,
            };
            Some(format!("(a.width>0 AND a.height>0 AND a.width{comparison}a.height)"))
        }
        "tagged" => bool_rule("coalesce(a.tagged,0)<>0", op),
        "category" => assignment_rule("categories", "asset_categories", "category_id", rule, args),
        "keyword" => assignment_rule("keywords", "asset_keywords", "keyword_id", rule, args),
        _ => None,
    }
}

fn bool_rule(predicate: &str, op: &str) -> Option<String> {
    match op {
        "yes" => Some(format!("({predicate})")),
        "no" => Some(format!("NOT ({predicate})")),
        _ => None,
    }
}

fn number_rule(column: &str, rule: &SearchRule, args: &mut Vec<Value>) -> Option<String> {
    let parse = |value: &str| search_number(&rule.field, value);
    let operator = match rule.op.as_str() {
        "empty" => return Some(format!("{column} IS NULL")),
        "eq" => "=",
        "ne" => "<>",
        "gt" => ">",
        "lt" => "<",
        "between" => {
            let first = parse(rule.value.as_deref()?)?;
            let last = parse(rule.value2.as_deref()?)?;
            if first > last {
                return None;
            }
            args.extend([first.into(), last.into()]);
            return Some(format!("{column} BETWEEN ? AND ?"));
        }
        _ => return None,
    };
    args.push(parse(rule.value.as_deref()?)?.into());
    Some(format!("{column}{operator}?"))
}

pub(crate) fn search_number(field: &str, value: &str) -> Option<f64> {
    let value = value.trim();
    let number = match (field, value.split_once('/')) {
        ("exposure", Some((n, d))) => n.trim().parse::<f64>().ok()? / d.trim().parse::<f64>().ok()?,
        ("size", _) => value.parse::<f64>().ok()? * (1024.0 * 1024.0),
        _ => value.parse::<f64>().ok()?,
    };
    number.is_finite().then_some(number)
}

fn date_rule(column: &str, rule: &SearchRule, args: &mut Vec<Value>) -> Option<String> {
    let valid = valid_date_sql(column);
    if rule.op == "empty" {
        return Some(format!("CASE WHEN {valid} THEN 0 ELSE 1 END=1"));
    }
    let day = rule.value.as_deref()?;
    if !day.is_ascii() {
        return None;
    }
    let next = next_date(day)?;
    let comparison = match rule.op.as_str() {
        "on" => {
            args.extend([day.to_owned().into(), next.into()]);
            format!("{column}>=? AND {column}<?")
        }
        "before" => {
            args.push(day.to_owned().into());
            format!("{column}<?")
        }
        "after" => {
            args.push(next.into());
            format!("{column}>=?")
        }
        "between" => {
            let last = rule.value2.as_deref().filter(|last| last.is_ascii() && *last >= day)?;
            let end = next_date(last)?;
            args.extend([day.to_owned().into(), end.into()]);
            format!("{column}>=? AND {column}<?")
        }
        _ => return None,
    };
    Some(format!("({valid} AND {comparison})"))
}

fn text_rule(columns: &[&str], rule: &SearchRule, args: &mut Vec<Value>) -> Option<String> {
    let op = rule.op.as_str();
    if op == "empty" {
        let empty = columns
            .iter()
            .map(|column| format!("coalesce({column},'')=''"))
            .collect::<Vec<_>>();
        return Some(format!("({})", empty.join(" AND ")));
    }
    let negative = matches!(op, "ne" | "notContains");
    let value = rule.value.as_deref()?.to_lowercase();
    let predicates = columns
        .iter()
        .map(|column| {
            let comparison = match op {
                "eq" | "ne" => format!("ddreams_search_lower({column})=?"),
                "contains" | "notContains" => format!("instr(ddreams_search_lower({column}),?)>0"),
                _ => return None,
            };
            args.push(value.clone().into());
            Some(format!("(coalesce({column},'')<>'' AND {comparison})"))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(format!(
        "{}({})",
        if negative { "NOT " } else { "" },
        predicates.join(" OR ")
    ))
}

fn assignment_rule(
    tree_table: &str,
    link_table: &str,
    key: &str,
    rule: &SearchRule,
    args: &mut Vec<Value>,
) -> Option<String> {
    let operator = match rule.op.as_str() {
        "has" => "IN",
        "hasNot" => "NOT IN",
        _ => return None,
    };
    args.push(rule.value.as_deref()?.parse::<i64>().ok()?.into());
    Some(format!(
        "a.id {operator} (WITH RECURSIVE tree(id) AS (
            SELECT id FROM {tree_table} WHERE id=?
            UNION SELECT n.id FROM {tree_table} n JOIN tree t ON n.parent_id=t.id
        ) SELECT asset_id FROM {link_table} WHERE {key} IN (SELECT id FROM tree) AND asset_id IS NOT NULL)"
    ))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct SavedSearch {
    pub id: i64,
    pub name: String,
    pub criteria: SearchCriteria,
    pub created: String,
    pub updated: String,
}

fn saved_search_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SavedSearch> {
    let json: String = row.get(2)?;
    let criteria = serde_json::from_str(&json)
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(error)))?;
    Ok(SavedSearch {
        id: row.get(0)?,
        name: row.get(1)?,
        criteria,
        created: row.get(3)?,
        updated: row.get(4)?,
    })
}

pub fn list_saved_searches(conn: &Connection) -> rusqlite::Result<Vec<SavedSearch>> {
    if !conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ddreams_saved_searches')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(Vec::new());
    }
    conn.prepare("SELECT id,name,criteria,created,updated FROM ddreams_saved_searches ORDER BY name COLLATE NOCASE")?
        .query_map([], saved_search_row)?
        .collect()
}

pub fn save_search(conn: &Connection, name: &str, criteria: &SearchCriteria) -> rusqlite::Result<SavedSearch> {
    let json =
        serde_json::to_string(criteria).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    conn.query_row(
        "INSERT INTO ddreams_saved_searches(name,criteria,created,updated)
         VALUES (?1,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now'),strftime('%Y-%m-%dT%H:%M:%fZ','now'))
         ON CONFLICT(name) DO UPDATE SET name=excluded.name, criteria=excluded.criteria, updated=excluded.updated
         RETURNING id,name,criteria,created,updated",
        (name, json),
        saved_search_row,
    )
}

pub fn delete_saved_search(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM ddreams_saved_searches WHERE id=?", [id])?;
    Ok(())
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct SearchExifValues {
    pub indexed: i64,
    pub cameras: Vec<ValueCount>,
    pub lenses: Vec<ValueCount>,
}

pub fn search_exif_values(conn: &Connection) -> rusqlite::Result<SearchExifValues> {
    if !exif_attached(conn) {
        return Ok(SearchExifValues {
            indexed: 0,
            cameras: Vec::new(),
            lenses: Vec::new(),
        });
    }
    let values = |column: &str| -> rusqlite::Result<Vec<ValueCount>> {
        conn.prepare(&format!(
            "SELECT {column},count(*) FROM auto_exif.exif_index WHERE trim({column})<>''
             GROUP BY {column} ORDER BY {column} COLLATE NOCASE"
        ))?
        .query_map([], |row| {
            Ok(ValueCount {
                value: row.get(0)?,
                count: row.get(1)?,
            })
        })?
        .collect()
    };
    Ok(SearchExifValues {
        indexed: conn.query_row("SELECT count(*) FROM auto_exif.exif_index", [], |row| row.get(0))?,
        cameras: values("camera")?,
        lenses: values("lens")?,
    })
}
