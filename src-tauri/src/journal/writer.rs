use rusqlite::{Connection, OptionalExtension, Statement, Transaction, TransactionBehavior};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::folders::{ensure_folder, load_folder_paths, load_folder_roots, normalize_fs_path};
use super::history::record_change;
use super::values::{AssetValueState, read_asset_values, slovak_count};
use super::{CatalogWriter, ChangeHook, NewCatalogAsset};

#[derive(Clone, Debug)]
pub struct ListedAsset {
    pub temporary_id: i64,
    pub name: String,
    pub ext: String,
    pub size: Option<f64>,
    pub file_modified: Option<String>,
    pub path: String,
    pub folder_path: String,
}

pub(crate) struct FileMetadataRefresh {
    id: i64,
    folder_id: Option<i64>,
    path: Option<String>,
    previous_size: Option<f64>,
    previous_modified: Option<String>,
    size: f64,
    observed_modified: Option<SystemTime>,
}

impl FileMetadataRefresh {
    pub(crate) fn from_asset(
        asset: &crate::db::Asset,
        size: f64,
        observed_modified: Option<SystemTime>,
        disk_iso: Option<&str>,
    ) -> Option<Self> {
        // An exact canonical match already represents the same second.
        let observed_modified = observed_modified.filter(|_| disk_iso != asset.file_modified.as_deref());
        if asset.size == Some(size) && observed_modified.is_none() {
            return None;
        }
        Some(Self {
            id: asset.id,
            folder_id: asset.folder_id,
            path: asset.path.clone(),
            previous_size: asset.size,
            previous_modified: asset.file_modified.clone(),
            size,
            observed_modified,
        })
    }
}

// SQLite parses the calendar fields and any explicit offset. On Windows the
// local offset comes from Win32, independently of the C runtime's TZ setting.
const PARSE_MODIFIED_SQL: &str =
    "SELECT CASE WHEN date(substr(?1,1,10), '+0 days') = substr(?1,1,10)
                 THEN unixepoch(?1, 'subsec') END";
const MODIFIED_TOLERANCE_SECONDS: f64 = 2.0;

#[cfg(windows)]
fn local_offset_seconds(_conn: &Connection, utc_seconds: i64) -> Option<i64> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(file_time: *const FILETIME, system_time: *mut SYSTEMTIME) -> i32;
        fn SystemTimeToTzSpecificLocalTimeEx(
            time_zone: *const std::ffi::c_void,
            utc: *const SYSTEMTIME,
            local: *mut SYSTEMTIME,
        ) -> i32;
        fn SystemTimeToFileTime(system_time: *const SYSTEMTIME, file_time: *mut FILETIME) -> i32;
    }

    const FILETIME_UNIX_EPOCH: i64 = 11_644_473_600;
    const TICKS_PER_SECOND: u64 = 10_000_000;
    let seconds = u64::try_from(utc_seconds.checked_add(FILETIME_UNIX_EPOCH)?).ok()?;
    let ticks = seconds.checked_mul(TICKS_PER_SECOND)?;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut local_file_time = FILETIME::default();
    // All pointers refer to correctly initialized Win32 structures. A null
    // timezone selects Windows' active zone and the rules for the given date.
    unsafe {
        if FileTimeToSystemTime(&file_time, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) == 0
            || SystemTimeToFileTime(&local, &mut local_file_time) == 0
        {
            return None;
        }
    }
    let local_ticks = u64::from(local_file_time.dwHighDateTime) << 32
        | u64::from(local_file_time.dwLowDateTime);
    Some((local_ticks / TICKS_PER_SECOND) as i64 - seconds as i64)
}

#[cfg(not(windows))]
fn local_offset_seconds(conn: &Connection, utc_seconds: i64) -> Option<i64> {
    conn.query_row(
        "SELECT unixepoch(?1, 'unixepoch', 'localtime') - ?1",
        [utc_seconds],
        |row| row.get::<_, Option<i64>>(0),
    ).ok().flatten()
}

fn local_candidate(conn: &Connection, wall_seconds: f64, offset: i64) -> Option<f64> {
    let candidate = wall_seconds - offset as f64;
    (local_offset_seconds(conn, candidate.floor() as i64) == Some(offset)).then_some(candidate)
}

fn modified_update(
    conn: &Connection,
    compare: &mut Statement<'_>,
    stored: Option<&str>,
    observed: SystemTime,
) -> rusqlite::Result<Option<String>> {
    let disk_iso = crate::listing::system_time_iso(observed);
    let Some(stored) = stored.map(str::trim).filter(|value| {
        matches!(value.as_bytes().get(10), Some(b'T' | b' '))
    }) else {
        return Ok(Some(disk_iso));
    };
    let disk_seconds = observed.duration_since(UNIX_EPOCH)
        .map_or_else(|error| -error.duration().as_secs_f64(), |age| age.as_secs_f64());
    let format = if stored.as_bytes()[10] == b' ' { "%Y-%m-%d %H:%M:%S" } else { "%Y-%m-%dT%H:%M:%S" };
    let suffix = stored.get(11..).and_then(|time| {
        time.find(['+', '-']).map(|index| &time[index..])
    });
    let mut normalized = None;
    let zone = if let Some(offset) = suffix {
        // SQLite accepts ±HH:MM; keep the original spelling when writing.
        normalized = match offset.as_bytes() {
            [_, hour1, hour2] if hour1.is_ascii_digit() && hour2.is_ascii_digit() => {
                Some(format!("{offset}:00"))
            }
            [_, h1, h2, m1, m2] if [h1, h2, m1, m2].into_iter().all(u8::is_ascii_digit) => {
                Some(format!("{}:{}", &offset[..3], &offset[3..]))
            }
            _ => None,
        };
        Some(normalized.as_deref().unwrap_or(offset))
    } else {
        stored.ends_with('Z').then_some("Z")
    };
    let parse_value = normalized.as_ref().zip(suffix)
        .map(|(zone, suffix)| format!("{}{zone}", &stored[..stored.len() - suffix.len()]));
    let Some(stored_seconds) = compare.query_row(
        [parse_value.as_deref().unwrap_or(stored)], |row| row.get::<_, Option<f64>>(0),
    )? else {
        return Ok(Some(disk_iso));
    };
    if let Some(zone) = zone {
        if (stored_seconds - disk_seconds).abs() <= MODIFIED_TOLERANCE_SECONDS {
            return Ok(None);
        }
        return match suffix {
            Some(suffix) => conn.query_row(
                "SELECT strftime(?1, ?2, ?3) || ?4",
                (format, disk_iso, zone, suffix), |row| row.get(0),
            ),
            None => Ok(Some(disk_iso)),
        };
    }

    let disk_whole = disk_seconds.floor() as i64;
    let Some(offset) = local_offset_seconds(conn, disk_whole) else {
        return Ok(None);
    };
    let matches_offset = |offset| {
        let candidate = stored_seconds - offset as f64;
        (candidate - disk_seconds).abs() <= MODIFIED_TOLERANCE_SECONDS
            && (candidate.floor() as i64 == disk_whole || local_candidate(conn, stored_seconds, offset).is_some())
    };
    // Check both offsets if the tolerance window straddles a DST transition.
    if matches_offset(offset)
        || [-MODIFIED_TOLERANCE_SECONDS, MODIFIED_TOLERANCE_SECONDS].into_iter()
            .filter_map(|delta| local_offset_seconds(conn, (disk_seconds + delta).floor() as i64))
            .filter(|&edge_offset| edge_offset != offset)
            .any(matches_offset)
    {
        return Ok(None);
    }

    // A wall time skipped during a clock change has no corresponding instant.
    let stored_whole = stored_seconds.floor() as i64;
    if ![stored_whole - 86_400, stored_whole + 86_400].into_iter()
        .filter_map(|nearby| local_offset_seconds(conn, nearby))
        .any(|offset| local_candidate(conn, stored_seconds, offset).is_some())
    {
        return Ok(Some(disk_iso));
    }
    let shift = Duration::from_secs(offset.unsigned_abs());
    let local_time = if offset < 0 { observed.checked_sub(shift) } else { observed.checked_add(shift) };
    Ok(local_time.map(|local_time| {
        let mut local_iso = crate::listing::system_time_iso(local_time);
        local_iso.pop(); // The shifted clock reading is stored without a zone.
        if stored.as_bytes()[10] == b' ' {
            local_iso = local_iso.replacen('T', " ", 1);
        }
        local_iso
    }))
}

#[cfg(test)]
mod file_metadata_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn july_bratislava_mixed_batch_keeps_matching_local_mtime() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        const CHILD: &str = "DDREAMS_MTIME_TZ_REGRESSION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            if local_offset_seconds(&conn, 1_784_567_291) != Some(7_200) {
                // The supplied fixture assumes the Windows host observes CEST.
                return;
            }
            let test = concat!(module_path!(), "::july_bratislava_mixed_batch_keeps_matching_local_mtime")
                .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::")).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env(CHILD, "1")
                .env("TZ", "CET-1")
                .output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        assert_eq!(local_offset_seconds(&conn, 1_784_567_291), Some(7_200));
        conn.execute_batch(
            "CREATE TABLE assets(id INTEGER PRIMARY KEY, is_listed INTEGER, folder_id INTEGER,
                 path TEXT, size REAL, file_modified TEXT);
             CREATE TABLE modified_writes(asset_id INTEGER);
             CREATE TRIGGER count_modified_writes AFTER UPDATE OF file_modified ON assets
                 BEGIN INSERT INTO modified_writes VALUES(new.id); END;",
        ).unwrap();
        let cases = [
            (103_663, "2026-07-20T19:01:02+0200", 1_784_566_862, 24.0, 25.0),
            (103_664, "2026-07-20T19:08:11", 1_784_567_291, 100_717_804.0, 100_717_804.0),
            (103_665, "2026-07-20T17:08:00Z", 1_784_567_292, 41.0, 41.0),
            (103_666, "2026-07-20T19:01:02", 1_784_566_862, 19.0, 19.0),
            (103_667, "2026-07-20T19:08:00", 1_784_567_293, 51.0, 51.0),
        ];
        let refreshes = cases.map(|(id, stored, seconds, previous_size, size)| {
            let path = if id == 103_664 {
                "IMG_20260720_190811.dng".into()
            } else {
                format!("synthetic-{id}.dng")
            };
            conn.execute(
                "INSERT INTO assets VALUES(?1,1,1,?2,?3,?4)",
                (id, &path, previous_size, stored),
            ).unwrap();
            FileMetadataRefresh {
                id,
                folder_id: Some(1),
                path: Some(path),
                previous_size: Some(previous_size),
                previous_modified: Some(stored.into()),
                size,
                observed_modified: Some(UNIX_EPOCH + Duration::from_secs(seconds)),
            }
        });
        let db = Arc::new(Mutex::new(conn));
        CatalogWriter::new(db.clone(), true).refresh_file_metadata(&refreshes).unwrap();
        let conn = db.lock().unwrap();
        for (id, stored, _, _, size) in cases {
            let expected = match id {
                103_665 => "2026-07-20T17:08:12Z",
                103_667 => "2026-07-20T19:08:13",
                _ => stored,
            };
            let actual: (f64, String) = conn.query_row(
                "SELECT size,file_modified FROM assets WHERE id=?1", [id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(actual, (size, expected.into()), "asset {id}");
        }
        let writes: String = conn.query_row(
            "SELECT group_concat(asset_id) FROM (SELECT asset_id FROM modified_writes ORDER BY asset_id)",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(writes, "103665,103667");
    }

    #[test]
    fn modified_comparison_handles_offsets_rounding_and_invalid_values() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut compare = conn.prepare(PARSE_MODIFIED_SQL).unwrap();
        let observed = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for equivalent in [
            "2023-11-14T22:13:20Z",
            "2023-11-15T00:13:20+02:00",
            "2023-11-15T00:13:20+0200",
            "2023-11-14T17:13:18-05:00",
        ] {
            assert_eq!(modified_update(&conn, &mut compare, Some(equivalent), observed).unwrap(), None);
        }
        for (stored, expected) in [
            ("2023-11-14T22:13:17.999Z", "2023-11-14T22:13:20Z"),
            ("2023-11-15T00:13:17+02:00", "2023-11-15T00:13:20+02:00"),
            ("2023-11-15T00:13:17+0200", "2023-11-15T00:13:20+0200"),
            ("2023-02-30T12:00:00", "2023-11-14T22:13:20Z"),
            ("", "2023-11-14T22:13:20Z"),
        ] {
            assert_eq!(
                modified_update(&conn, &mut compare, Some(stored), observed).unwrap().as_deref(),
                Some(expected),
            );
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct AssetIdRemap {
    pub old_id: i64,
    pub new_id: i64,
}

pub(super) fn find_asset_by_path(transaction: &Transaction<'_>, path: &str) -> Result<Option<i64>, String> {
    transaction
        .query_row(
            "SELECT id FROM assets WHERE lower(rtrim(path,'/\\'))=lower(rtrim(?1,'/\\')) ORDER BY id LIMIT 1",
            [path],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
}

pub(super) fn insert_asset(transaction: &Transaction<'_>, asset: &NewCatalogAsset) -> Result<(), String> {
    transaction.execute(
        "INSERT INTO assets(id,folder_id,name,ext,ext_lower,is_listed,size,width,height,bpp,caption,notes,author,rating,tagged,label,file_modified,exif_date,acdsee_date,md_dirty,is_orphan,path) VALUES(?1,?2,?3,?4,?5,1,?6,NULL,NULL,NULL,NULL,NULL,NULL,?7,?8,?9,?10,?11,NULL,NULL,NULL,?12)",
        (asset.id, asset.folder_id, &asset.name, &asset.ext, asset.ext.to_lowercase(), asset.size, asset.rating, i64::from(asset.tagged), &asset.label, &asset.file_modified, &asset.exif_date, &asset.path),
    ).map_err(|e| e.to_string())?;
    Ok(())
}

fn track_incoming(tx: &Transaction<'_>, id: i64, path: &str, folder: &str) -> Result<(), String> {
    if folder.is_empty() {
        return Ok(());
    }
    if crate::incoming::is_inside(path, folder) {
        tx.execute(
            "UPDATE assets SET incoming_seen_at=?2 WHERE id=?1 AND incoming_seen_at IS NULL",
            (id, crate::quarantine::now()),
        )
        .map_err(|e| e.to_string())?;
    } else {
        tx.execute(
            "UPDATE assets SET incoming_seen_at=NULL WHERE id=?1 AND incoming_seen_at IS NOT NULL",
            [id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn fulfil_edit_with_sibling(tx: &Transaction<'_>, folder_id: i64, candidate: &ListedAsset) -> Result<(), String> {
    let Some(modified) = candidate.file_modified.as_deref() else {
        return Ok(());
    };
    let Some(stem) = Path::new(&candidate.name).file_stem() else {
        return Ok(());
    };
    let stem = stem.to_string_lossy().to_lowercase();
    let mut select = tx
        .prepare_cached(
            "SELECT id,name,ext_lower FROM assets
        WHERE folder_id=?1 AND is_listed=1 AND edit_pending_since IS NOT NULL AND edit_pending_since<unixepoch(?2)",
        )
        .map_err(|e| e.to_string())?;
    let matches = select
        .query_map((folder_id, modified), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    let mut clear = tx
        .prepare_cached("UPDATE assets SET edit_pending_since=NULL WHERE id=?1")
        .map_err(|e| e.to_string())?;
    for (id, name, ext) in matches {
        if !ext.is_empty()
            && !ext.eq_ignore_ascii_case(&candidate.ext)
            && Path::new(&name)
                .file_stem()
                .is_some_and(|name| name.to_string_lossy().to_lowercase() == stem)
        {
            clear.execute([id]).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn reconcile_incoming(tx: &Transaction<'_>, root: &str, scanned_folder: Option<&str>) -> Result<(), String> {
    let available = Path::new(root).is_dir();
    let now = crate::quarantine::now();
    let filter = if scanned_folder.is_some() {
        "folder_id IN (SELECT id FROM folders WHERE lower(rtrim(replace(path,'/','\\'),'\\'))=?1)"
    } else {
        "(incoming_seen_at IS NOT NULL OR (is_listed=1 AND path IS NOT NULL))"
    };
    let mut select = tx.prepare(&format!(
        "SELECT id,coalesce(path,''),incoming_seen_at,is_listed=1,edit_pending_since FROM assets WHERE {filter} ORDER BY id"
    )).map_err(|e| e.to_string())?;
    let mut update = tx
        .prepare("UPDATE assets SET incoming_seen_at=?2 WHERE id=?1")
        .map_err(|e| e.to_string())?;
    let mut clear = tx
        .prepare("UPDATE assets SET edit_pending_since=NULL WHERE id=?1")
        .map_err(|e| e.to_string())?;
    let mut fulfilled = 0;
    if let Some(folder) = scanned_folder {
        select
            .raw_bind_parameter(1, normalize_fs_path(folder))
            .map_err(|e| e.to_string())?;
    }
    let mut rows = select.raw_query();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let id: i64 = row.get(0).map_err(|e| e.to_string())?;
        let path: String = row.get(1).map_err(|e| e.to_string())?;
        let seen: Option<i64> = row.get(2).map_err(|e| e.to_string())?;
        let listed: Option<bool> = row.get(3).map_err(|e| e.to_string())?;
        let pending: Option<i64> = row.get(4).map_err(|e| e.to_string())?;
        let next = if listed != Some(true) || !crate::incoming::is_inside(&path, root) {
            None
        } else if !available {
            seen
        } else {
            match std::fs::metadata(&path) {
                Ok(info) if info.is_file() => {
                    if scanned_folder.is_none()
                        && pending.is_some_and(|since| {
                            info.modified()
                                .ok()
                                .is_some_and(|mtime| crate::quarantine::modified_after_mark(mtime, since))
                        })
                    {
                        fulfilled += clear.execute([id]).map_err(|e| e.to_string())?;
                    }
                    seen.or(Some(now))
                }
                Ok(_) => None,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => seen,
            }
        };
        if next != seen {
            update.execute((id, next)).map_err(|e| e.to_string())?;
        }
    }
    if fulfilled > 0 {
        record_change(
            tx,
            "fulfil_pending_edits",
            &format!("Úpravy zistené v súboroch · {fulfilled}"),
        )?;
    }
    Ok(())
}

pub(super) fn resolve_write_assets(
    tx: &Transaction<'_>,
    asset_ids: &[i64],
    listed: &[ListedAsset],
    insert_missing: bool,
    require_temporary_id: bool,
    track: impl Fn(&Transaction<'_>, i64, &str) -> Result<(), String>,
) -> Result<(Vec<AssetValueState>, Vec<AssetIdRemap>, usize), String> {
    let mut ids = asset_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let candidates: HashMap<_, _> = listed.iter().map(|asset| (asset.temporary_id, asset)).collect();
    let mut folders = None;
    let mut next_asset_id = None;
    let mut states = Vec::new();
    let mut remapped = Vec::new();
    let mut resolved = std::collections::HashSet::new();
    let mut inserted = 0;
    for requested in ids {
        let id = if requested >= 0 {
            requested
        } else {
            let Some(candidate) = candidates.get(&requested) else {
                if require_temporary_id {
                    return Err(format!("Listed file {requested} is no longer available"));
                }
                continue;
            };
            if candidate.ext.trim().is_empty() {
                continue;
            }
            let id = match find_asset_by_path(tx, &candidate.path)? {
                Some(id) => id,
                None if insert_missing => {
                    if folders.is_none() {
                        folders = Some((load_folder_paths(tx)?, load_folder_roots(tx)?));
                    }
                    let (paths, roots) = folders.as_mut().unwrap();
                    let folder_id = ensure_folder(tx, &candidate.folder_path, paths, roots)?;
                    let id = match next_asset_id {
                        Some(id) => id,
                        None => next_id(tx, "assets")?,
                    };
                    next_asset_id = Some(id.checked_add(1).ok_or("Asset ID limit reached")?);
                    insert_asset(
                        tx,
                        &NewCatalogAsset {
                            id,
                            folder_id,
                            name: candidate.name.clone(),
                            ext: candidate.ext.clone(),
                            size: candidate.size,
                            file_modified: candidate.file_modified.clone(),
                            path: candidate.path.clone(),
                            rating: None,
                            label: None,
                            tagged: false,
                            exif_date: None,
                        },
                    )?;
                    track(tx, id, &candidate.path)?;
                    inserted += 1;
                    id
                }
                None => continue,
            };
            remapped.push(AssetIdRemap {
                old_id: requested,
                new_id: id,
            });
            id
        };
        if resolved.insert(id) {
            if let Some(state) = read_asset_values(tx, id)? {
                states.push(state);
            }
        }
    }
    Ok((states, remapped, inserted))
}

pub(super) fn table_exists(tx: &Transaction<'_>, table: &str) -> Result<bool, String> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())
}

// Deleted IDs can still be present in the AI index and in listing caches.
pub(crate) fn remember_id(tx: &Transaction<'_>, table: &str, id: i64) -> Result<(), String> {
    let key = format!("ddreams_last_deleted_{table}_id");
    tx.execute("INSERT INTO meta(key,value) VALUES(?1,CAST(?2 AS TEXT)) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE CAST(meta.value AS INTEGER) < ?2",
        (key, id)).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn next_id(tx: &Transaction<'_>, table: &str) -> Result<i64, String> {
    let key = format!("ddreams_last_deleted_{table}_id");
    let (live, deleted): (i64, i64) = tx.query_row(
        &format!("SELECT coalesce((SELECT max(id) FROM {table}),0), coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key=?1),0)"),
        [key], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(|e| e.to_string())?;
    live.max(deleted)
        .checked_add(1)
        .ok_or_else(|| format!("ID limit reached for {table}"))
}

impl CatalogWriter {
    pub fn new(db: Arc<Mutex<rusqlite::Connection>>, writable: bool) -> Self {
        Self {
            db,
            writable,
            change_hook: Mutex::new(None),
            rules: crate::folder_rules::FolderRules::default(),
            incoming: Mutex::new(String::new()),
        }
    }

    pub(crate) fn sync_incoming(&self, folder: &str) -> Result<(), String> {
        self.require_write()?;
        let mut conn = self.db.lock().map_err(|e| e.to_string())?;
        let mut incoming = self.incoming.lock().map_err(|e| e.to_string())?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        reconcile_incoming(&tx, folder, None)?;
        tx.commit().map_err(|e| e.to_string())?;
        *incoming = folder.to_owned();
        Ok(())
    }

    pub(crate) fn observe_incoming_folder(&self, folder: &str) -> Result<(), String> {
        if !self.writable {
            return Ok(());
        }
        let mut conn = self.db.lock().map_err(|e| e.to_string())?;
        let incoming = self.incoming.lock().map_err(|e| e.to_string())?;
        if !crate::incoming::contains_folder(folder, &incoming) || !Path::new(folder).is_dir() {
            return Ok(());
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        reconcile_incoming(&tx, &incoming, Some(folder))?;
        tx.commit().map_err(|e| e.to_string())
    }

    pub(super) fn track_incoming(&self, tx: &Transaction<'_>, id: i64, path: &str) -> Result<(), String> {
        let folder = self.incoming.lock().map_err(|e| e.to_string())?;
        track_incoming(tx, id, path, &folder)
    }

    pub(super) fn track_incoming_move(
        &self,
        tx: &Transaction<'_>,
        id: i64,
        from: Option<&str>,
        to: &str,
    ) -> Result<(), String> {
        let folder = self.incoming.lock().map_err(|e| e.to_string())?;
        track_incoming(tx, id, to, &folder)?;
        if !folder.is_empty()
            && from.is_some_and(|path| crate::incoming::is_inside(path, &folder))
            && !crate::incoming::is_inside(to, &folder)
        {
            tx.execute(
                "UPDATE assets SET delete_suggestion=NULL WHERE id=?1 AND delete_suggestion IS NOT NULL",
                [id],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn set_change_hook(&self, hook: ChangeHook) {
        *self.change_hook.lock().unwrap() = Some(hook);
    }

    pub(super) fn notify_labels_changed(&self, kinds: &[&str]) {
        let hook = self.change_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(kinds);
        }
    }

    /// Adds files found in an included folder in a single catalogue transaction.
    /// Files already catalogued (by path) are skipped. Returns listing id → new catalogue id.
    pub fn catalog_listed_assets(&self, listed: &[ListedAsset]) -> Result<Vec<AssetIdRemap>, String> {
        self.catalog_listed_assets_with_dates(listed, &Default::default())
    }

    pub(crate) fn is_writable(&self) -> bool {
        self.writable
    }

    pub(crate) fn refresh_file_metadata(&self, refreshes: &[FileMetadataRefresh]) -> Result<(), String> {
        if refreshes.is_empty() || !self.is_writable() {
            return Ok(());
        }
        let mut conn = self.db.try_lock().map_err(|error| error.to_string())?;
        let changes = (|| -> rusqlite::Result<Vec<_>> {
            let mut compare = conn.prepare_cached(PARSE_MODIFIED_SQL)?;
            let mut changes = Vec::new();
            for file in refreshes {
                let modified = match file.observed_modified {
                    Some(observed) => modified_update(&conn, &mut compare, file.previous_modified.as_deref(), observed)?,
                    None => None,
                };
                if file.previous_size != Some(file.size) || modified.is_some() {
                    changes.push((file, modified));
                }
            }
            Ok(changes)
        })().map_err(|error| error.to_string())?;
        if changes.is_empty() {
            return Ok(());
        }
        // Avoid holding up a listing for the catalog's normal SQLite busy timeout.
        let timeout: u32 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        conn.busy_timeout(std::time::Duration::ZERO).map_err(|error| error.to_string())?;
        let result = (|| -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                // Skip rows that moved or changed since the listing loaded its catalog snapshot.
                let predicate = "WHERE id=?2 AND is_listed=1 AND folder_id IS ?3 AND path IS ?4
                                       AND size IS ?5 AND file_modified IS ?6";
                let mut update_size = tx.prepare(&format!("UPDATE assets SET size=?1 {predicate}"))?;
                let mut update_both = tx.prepare(&format!(
                    "UPDATE assets SET size=?1, file_modified=?7 {predicate}"
                ))?;
                for (file, modified) in changes {
                    let path = file.path.as_deref();
                    let old_modified = file.previous_modified.as_deref();
                    if let Some(modified) = modified {
                        update_both.execute((
                            file.size, file.id, file.folder_id, path, file.previous_size, old_modified, modified,
                        ))?;
                    } else {
                        update_size.execute((
                            file.size, file.id, file.folder_id, path, file.previous_size, old_modified,
                        ))?;
                    }
                }
            }
            // Catalog caches detect this commit through total_changes and main.data_version.
            tx.commit()
        })();
        conn.busy_timeout(std::time::Duration::from_millis(u64::from(timeout)))
            .map_err(|error| error.to_string())?;
        result.map_err(|error| error.to_string())
    }

    pub(crate) fn catalog_listed_assets_with_dates(
        &self,
        listed: &[ListedAsset],
        dates: &std::collections::HashMap<i64, String>,
    ) -> Result<Vec<AssetIdRemap>, String> {
        self.require_write()?;
        if listed.is_empty() {
            return Ok(Vec::new());
        }
        let mut connection = self.db.lock().map_err(|_| "catalog lock poisoned")?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let mut folder_paths = load_folder_paths(&tx)?;
        let mut folder_roots = load_folder_roots(&tx)?;
        let mut remaps = Vec::new();
        let has_edit_pending = crate::schema::has_asset_column(&tx, "edit_pending_since").map_err(|e| e.to_string())?;
        for candidate in listed {
            if candidate.ext.trim().is_empty() || find_asset_by_path(&tx, &candidate.path)?.is_some() {
                continue;
            }
            let folder_id = ensure_folder(&tx, &candidate.folder_path, &mut folder_paths, &mut folder_roots)?;
            let id = next_id(&tx, "assets")?;
            insert_asset(
                &tx,
                &NewCatalogAsset {
                    id,
                    folder_id,
                    name: candidate.name.clone(),
                    ext: candidate.ext.clone(),
                    size: candidate.size,
                    file_modified: candidate.file_modified.clone(),
                    path: candidate.path.clone(),
                    rating: None,
                    label: None,
                    tagged: false,
                    exif_date: dates.get(&candidate.temporary_id).cloned(),
                },
            )?;
            self.track_incoming(&tx, id, &candidate.path)?;
            if has_edit_pending {
                fulfil_edit_with_sibling(&tx, folder_id, candidate)?;
            }
            remaps.push(AssetIdRemap {
                old_id: candidate.temporary_id,
                new_id: id,
            });
        }
        if remaps.is_empty() {
            return Ok(remaps);
        }
        let summary = format!(
            "Pridané do katalógu: {} {}",
            remaps.len(),
            slovak_count(remaps.len(), "súbor", "súbory", "súborov")
        );
        record_change(&tx, "auto_catalog", &summary)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(remaps)
    }

    pub(crate) fn backfill_capture_dates(
        &self,
        dates: &std::collections::HashMap<i64, String>,
    ) -> Result<usize, String> {
        self.require_write()?;
        if dates.is_empty() {
            return Ok(0);
        }
        let mut conn = self.db.lock().map_err(|_| "catalog lock poisoned")?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let mut count = 0;
        {
            let mut update = tx
                .prepare(
                    "UPDATE assets SET exif_date=?2
                WHERE id=?1 AND is_listed=1 AND (exif_date IS NULL OR exif_date='')",
                )
                .map_err(|e| e.to_string())?;
            for (id, date) in dates {
                count += update.execute((id, date)).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(count)
    }

    pub(crate) fn fulfil_edits_from_listing(&self, assets: &[crate::db::Asset]) -> Result<usize, String> {
        if !self.writable {
            return Ok(0);
        }
        let mut modified = assets
            .iter()
            .filter_map(|asset| {
                (asset.id > 0 && !asset.is_directory && !asset.offline && asset.edit_pending_since.is_some())
                    .then_some(asset.file_modified.as_deref())
                    .flatten()
                    .map(|mtime| (asset.id, mtime))
            })
            .peekable();
        if modified.peek().is_none() {
            return Ok(0);
        }
        let mut conn = self.db.lock().map_err(|e| e.to_string())?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let mut count = 0;
        {
            let mut update = tx
                .prepare(
                    "UPDATE assets SET edit_pending_since=NULL
                WHERE id=?1 AND is_listed=1 AND unixepoch(?2)>edit_pending_since+?3",
                )
                .map_err(|e| e.to_string())?;
            for (id, mtime) in modified {
                count += update
                    .execute((id, mtime, crate::quarantine::EDIT_MTIME_GRACE))
                    .map_err(|e| e.to_string())?;
            }
        }
        if count > 0 {
            record_change(
                &tx,
                "fulfil_pending_edits",
                &format!("Úpravy zistené v súboroch · {count}"),
            )?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(count)
    }

    pub(super) fn require_write(&self) -> Result<(), String> {
        if self.writable {
            Ok(())
        } else {
            Err("Catalog is in strict read-only mode".into())
        }
    }
}
