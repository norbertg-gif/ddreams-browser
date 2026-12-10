use crate::{
    db::{self, Asset, AssetFilter, AssetPage, Db, SearchCriteria, SearchMode, SearchRule, SearchScope},
    exif_index::{self, IndexValues},
    formats::FormatTable,
    journal::normalize_fs_path,
    listing::ListingService,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};
use tauri::{AppHandle, Emitter};

const RESULT_LIMIT: usize = 3;
const SQL_BATCH: usize = 500;
const EXIF_BATCH: usize = 200;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Serialize)]
struct Progress<'a> {
    token: &'a str,
    phase: &'static str,
    done: usize,
    total: usize,
    found: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

#[derive(Default)]
struct Jobs {
    active: Option<(String, Arc<AtomicBool>)>,
    recent: VecDeque<StoredResult>,
}

struct StoredResult {
    token: Option<String>,
    criteria: SearchCriteria,
    rows: Arc<SearchRows>,
}

struct OrderedRows {
    positions: Vec<usize>,
    total_size: f64,
}

pub(crate) struct SearchRows {
    rows: Vec<Asset>,
    temporary_positions: HashMap<i64, usize>,
    ordered: Mutex<Option<(String, Arc<OrderedRows>)>>,
}

impl SearchRows {
    fn new(rows: Vec<Asset>) -> Self {
        let temporary_positions = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.id < 0)
            .map(|(index, row)| (row.id, index))
            .collect();
        Self {
            rows,
            temporary_positions,
            ordered: Mutex::new(None),
        }
    }

    pub(crate) fn asset(&self, id: i64) -> Option<&Asset> {
        self.temporary_positions.get(&id).map(|index| &self.rows[*index])
    }

    fn ordered(&self, filter: &AssetFilter, formats: &FormatTable) -> Result<Arc<OrderedRows>, String> {
        let mut key = filter.clone();
        key.offset = 0;
        key.limit = 0;
        key.include_categories = false;
        key.include_keywords = false;
        key.criteria = None;
        key.search_token = None;
        let key = serde_json::to_string(&key).map_err(|error| error.to_string())?;
        let mut cache = self.ordered.lock().map_err(|error| error.to_string())?;
        if let Some((_, rows)) = cache.as_ref().filter(|(cached, _)| cached == &key) {
            return Ok(rows.clone());
        }
        let query = filter
            .query
            .as_deref()
            .filter(|q| !q.trim().is_empty())
            .map(str::to_lowercase);
        let mut positions = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, asset)| {
                db::asset_filter_matches(asset, filter, formats)
                    && query.as_deref().is_none_or(|query| {
                        [
                            &asset.name[..],
                            asset.caption.as_deref().unwrap_or(""),
                            asset.notes.as_deref().unwrap_or(""),
                        ]
                        .iter()
                        .any(|text| text.to_lowercase().contains(query))
                    })
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        positions.sort_by(|&a, &b| db::compare_assets(&self.rows[a], &self.rows[b], &filter.sort, filter.descending));
        let total_size = positions
            .iter()
            .map(|&index| self.rows[index].size.unwrap_or(0.0))
            .sum();
        let ordered = Arc::new(OrderedRows { positions, total_size });
        *cache = Some((key, ordered.clone()));
        Ok(ordered)
    }
}

struct DiskExif {
    index: IndexValues,
    width: Option<i64>,
    height: Option<i64>,
    taken: Option<String>,
}

impl DiskExif {
    fn from_record(value: &Value) -> Self {
        let dimension = |tags: &[&str]| tags.iter().find_map(|tag| value.get(tag)?.as_i64().filter(|&n| n > 0));
        Self {
            index: exif_index::index_values(value),
            width: dimension(&["ImageWidth", "ExifImageWidth"]),
            height: dimension(&["ImageHeight", "ExifImageHeight"]),
            taken: ["DateTimeOriginal", "CreateDate"]
                .iter()
                .find_map(|tag| crate::incoming::catalog_capture_date(value.get(tag)?.as_str()?)),
        }
    }
}

type ExifStamp = (u64, SystemTime);
type ExifCache = HashMap<String, (ExifStamp, Option<Arc<DiskExif>>)>;

pub(crate) struct DiskSearch {
    db: Db,
    listing: Arc<ListingService>,
    formats: Arc<FormatTable>,
    exif_tool: PathBuf,
    exif_cache: Mutex<ExifCache>,
    jobs: Mutex<Jobs>,
    fallback: Mutex<()>,
}

impl DiskSearch {
    pub(crate) fn new(db: Db, listing: Arc<ListingService>, formats: Arc<FormatTable>, exif_tool: PathBuf) -> Self {
        Self {
            db,
            listing,
            formats,
            exif_tool,
            exif_cache: Mutex::default(),
            jobs: Mutex::default(),
            fallback: Mutex::default(),
        }
    }

    pub(crate) fn start(self: &Arc<Self>, app: AppHandle, criteria: SearchCriteria) -> Result<String, String> {
        if criteria.scope != SearchScope::Folders || selected_roots(&criteria.folders).is_empty() {
            return Err("Vyberte aspoň jeden priečinok.".into());
        }
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let token = format!("{now}-{}", NEXT_TOKEN.fetch_add(1, Ordering::Relaxed));
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut jobs = self.jobs.lock().map_err(|error| error.to_string())?;
        if jobs.active.is_some() {
            return Err("Hľadanie v priečinkoch už prebieha.".into());
        }
        jobs.active = Some((token.clone(), cancelled.clone()));
        let service = self.clone();
        let job_token = token.clone();
        if let Err(error) = std::thread::Builder::new().name("folder-search".into()).spawn(move || {
            let mut last_update = None;
            let mut progress = Progress {
                token: &job_token,
                phase: "walk",
                done: 0,
                total: 0,
                found: 0,
                message: None,
            };
            let result = service.scan(&criteria, &cancelled, |phase, done, total, found| {
                progress.phase = phase;
                progress.done = done;
                progress.total = total;
                progress.found = found;
                let now = Instant::now();
                if last_update.is_none_or(|last| now.duration_since(last) >= PROGRESS_INTERVAL) {
                    last_update = Some(now);
                    let _ = app.emit("folder-search-progress", &progress);
                }
            });
            let mut jobs = service.jobs.lock().unwrap_or_else(|error| error.into_inner());
            match result {
                Ok((rows, warning)) => {
                    progress.found = rows.len();
                    progress.phase = if cancelled.load(Ordering::Relaxed) {
                        "cancelled"
                    } else {
                        "done"
                    };
                    progress.message = warning;
                    service.store(&mut jobs, Some(job_token.clone()), criteria, rows);
                }
                Err(error) => {
                    progress.phase = "error";
                    progress.message = Some(error);
                }
            }
            jobs.active = None;
            drop(jobs);
            let _ = app.emit("folder-search-progress", &progress);
        }) {
            jobs.active = None;
            return Err(error.to_string());
        }
        Ok(token)
    }

    pub(crate) fn cancel(&self, token: &str) -> Result<(), String> {
        let jobs = self.jobs.lock().map_err(|error| error.to_string())?;
        if let Some((_, cancelled)) = jobs.active.as_ref().filter(|(active, _)| active == token) {
            cancelled.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn store(
        &self,
        jobs: &mut Jobs,
        token: Option<String>,
        criteria: SearchCriteria,
        rows: Vec<Asset>,
    ) -> Arc<SearchRows> {
        let rows = Arc::new(SearchRows::new(rows));
        jobs.recent.push_front(StoredResult {
            token,
            criteria,
            rows: rows.clone(),
        });
        jobs.recent.truncate(RESULT_LIMIT);
        self.listing.remember_search_results(&rows);
        rows
    }

    fn results(&self, filter: &AssetFilter) -> Result<Arc<SearchRows>, String> {
        let criteria = filter.criteria.as_ref().ok_or("Chýbajú kritériá hľadania.")?;
        let token = filter.search_token.as_deref();
        let lookup = || -> Result<Option<Arc<SearchRows>>, String> {
            let jobs = self.jobs.lock().map_err(|error| error.to_string())?;
            Ok(jobs
                .recent
                .iter()
                .find(|job| job.token.as_deref() == token && job.criteria == *criteria)
                .map(|job| job.rows.clone()))
        };
        if let Some(rows) = lookup()? {
            return Ok(rows);
        }
        // Adjacent page requests can arrive together when an old result is evicted.
        let _fallback = self.fallback.lock().map_err(|error| error.to_string())?;
        if let Some(rows) = lookup()? {
            return Ok(rows);
        }
        let (rows, _) = self.scan(criteria, &Arc::new(AtomicBool::new(false)), |_, _, _, _| {})?;
        let mut jobs = self.jobs.lock().map_err(|error| error.to_string())?;
        Ok(self.store(&mut jobs, filter.search_token.clone(), criteria.clone(), rows))
    }

    pub(crate) fn page(&self, filter: &AssetFilter) -> Result<AssetPage, String> {
        let rows = self.results(filter)?;
        let ordered = rows.ordered(filter, &self.formats)?;
        let mut items = page_positions(&ordered, filter.offset, filter.limit)
            .map(|&index| rows.rows[index].clone())
            .collect::<Vec<_>>();
        db::attach_display_values(&self.db, &mut items, filter.include_categories, filter.include_keywords)
            .map_err(|error| error.to_string())?;
        Ok(AssetPage {
            items,
            total: ordered.positions.len() as i64,
            total_size: ordered.total_size,
        })
    }

    pub(crate) fn ordered_assets(&self, filter: &AssetFilter) -> Result<(Arc<Vec<Asset>>, f64), String> {
        let rows = self.results(filter)?;
        let ordered = rows.ordered(filter, &self.formats)?;
        let assets = ordered
            .positions
            .iter()
            .map(|&index| rows.rows[index].clone())
            .collect();
        Ok((Arc::new(assets), ordered.total_size))
    }

    pub(crate) fn ids(&self, filter: &AssetFilter, offset: i64, limit: i64) -> Result<Vec<i64>, String> {
        let rows = self.results(filter)?;
        let ordered = rows.ordered(filter, &self.formats)?;
        Ok(page_positions(&ordered, offset, limit)
            .map(|&index| rows.rows[index].id)
            .collect())
    }

    pub(crate) fn locate(&self, filter: &AssetFilter, id: i64) -> Result<Option<usize>, String> {
        let rows = self.results(filter)?;
        let ordered = rows.ordered(filter, &self.formats)?;
        Ok(ordered.positions.iter().position(|&index| rows.rows[index].id == id))
    }

    fn scan(
        &self,
        criteria: &SearchCriteria,
        cancelled: &Arc<AtomicBool>,
        mut progress: impl FnMut(&'static str, usize, usize, usize),
    ) -> Result<(Vec<Asset>, Option<String>), String> {
        let mut folders = selected_roots(&criteria.folders);
        if folders.is_empty() {
            return Err("Vyberte aspoň jeden priečinok.".into());
        }
        let catalog_folders = self.catalog_folders()?;
        let mut visited = HashSet::new();
        let mut found = Vec::new();
        let mut pending = Vec::new();
        let mut walked = 0;
        let mut opened = 0;
        let mut failures = 0;
        let mut warning = None;
        progress("walk", 0, 0, 0);
        while let Some(folder) = folders.pop() {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            let path = folder.to_string_lossy();
            let key = normalize_fs_path(&path);
            let folder_ids = catalog_folders.get(&key).map(Vec::as_slice).unwrap_or_default();
            if !visited.insert(key) {
                continue;
            }
            let (rows, stamps) = match self.listing.search_directory(&path, folder_ids, cancelled) {
                Ok(listing) => listing,
                Err(_) if cancelled.load(Ordering::Relaxed) => break,
                Err(error) => {
                    failures += 1;
                    warning.get_or_insert_with(|| format!("{path} · {error}"));
                    continue;
                }
            };
            opened += 1;
            let mut catalogued = Vec::new();
            for asset in rows.iter() {
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                if asset.is_directory {
                    if let Some(path) = &asset.path {
                        folders.push(PathBuf::from(path));
                    }
                } else if !asset.ext.is_empty() && !self.formats.is_hidden(&asset.ext) {
                    walked += 1;
                    if asset.id >= 0 {
                        catalogued.push(asset);
                        if catalogued.len() == SQL_BATCH {
                            self.match_catalog_batch(criteria, &catalogued, &mut found)?;
                            catalogued.clear();
                        }
                    } else {
                        match match_rules(criteria, |rule| {
                            (!requires_exif(rule)).then(|| disk_rule(asset, None, rule))
                        }) {
                            Some(true) => found.push(asset.clone()),
                            Some(false) => {}
                            None => pending.push((asset.clone(), stamps.get(&asset.id).copied())),
                        }
                    }
                    progress("walk", walked, 0, found.len());
                }
            }
            if !catalogued.is_empty() {
                self.match_catalog_batch(criteria, &catalogued, &mut found)?;
            }
        }
        if opened == 0 && !cancelled.load(Ordering::Relaxed) {
            return Err(format!(
                "Vybrané priečinky sa nepodarilo prečítať. {}",
                warning.unwrap_or_default()
            ));
        }
        let mut warning = warning.map(|first| format!("Nepodarilo sa prečítať {failures} priečinkov. {first}"));
        let total = pending.len();
        if total > 0 && !cancelled.load(Ordering::Relaxed) {
            progress("exif", 0, total, found.len());
            for (index, batch) in pending.chunks_mut(EXIF_BATCH).enumerate() {
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let (metadata, error) = self.exif_batch(batch, cancelled);
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(error) = error {
                    warning.get_or_insert_with(|| format!("Niektoré údaje EXIF sa nepodarilo načítať. {error}"));
                }
                for ((asset, _), metadata) in batch.iter_mut().zip(metadata) {
                    let exif = metadata.as_deref();
                    if let Some(exif) = exif {
                        asset.width = exif.width;
                        asset.height = exif.height;
                        asset.exif_date.clone_from(&exif.taken);
                    }
                    if match_rules(criteria, |rule| Some(disk_rule(asset, exif, rule))) == Some(true) {
                        found.push(asset.clone());
                    }
                }
                progress("exif", ((index + 1) * EXIF_BATCH).min(total), total, found.len());
            }
        }
        Ok((found, warning))
    }

    fn catalog_folders(&self) -> Result<HashMap<String, Vec<i64>>, String> {
        let conn = self.db.lock().map_err(|error| error.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id,path FROM folders WHERE path IS NOT NULL ORDER BY id")
            .map_err(|error| error.to_string())?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))
            .map_err(|error| error.to_string())?;
        let mut folders = HashMap::<_, Vec<_>>::new();
        for row in rows {
            let (id, path) = row.map_err(|error| error.to_string())?;
            folders.entry(normalize_fs_path(&path)).or_default().push(id);
        }
        Ok(folders)
    }

    fn match_catalog_batch(
        &self,
        criteria: &SearchCriteria,
        batch: &[&Asset],
        found: &mut Vec<Asset>,
    ) -> Result<(), String> {
        let ids = batch.iter().map(|asset| asset.id).collect::<Vec<_>>();
        let conn = self.db.lock().map_err(|error| error.to_string())?;
        let ids = db::matching_search_ids(&conn, criteria, &ids).map_err(|error| error.to_string())?;
        found.extend(batch.iter().copied().filter(|asset| ids.contains(&asset.id)).cloned());
        Ok(())
    }

    fn exif_batch(
        &self,
        batch: &[(Asset, Option<ExifStamp>)],
        cancelled: &AtomicBool,
    ) -> (Vec<Option<Arc<DiskExif>>>, Option<String>) {
        let mut values = vec![None; batch.len()];
        let mut missing = Vec::new();
        for (index, (asset, stamp)) in batch.iter().enumerate() {
            if cancelled.load(Ordering::Relaxed) {
                return (values, None);
            }
            let Some(path) = asset.path.as_deref() else {
                continue;
            };
            let key = normalize_fs_path(path);
            let cached = self.exif_cache.lock().ok().and_then(|cache| {
                cache
                    .get(&key)
                    .filter(|(cached, _)| Some(*cached) == *stamp)
                    .map(|(_, value)| value.clone())
            });
            if let Some(cached) = cached {
                values[index] = cached;
            } else {
                missing.push((index, PathBuf::from(path), key, *stamp));
            }
        }
        if missing.is_empty() {
            return (values, None);
        }
        let paths = missing.iter().map(|(_, path, _, _)| path.clone()).collect::<Vec<_>>();
        let tool = self.exif_tool.clone();
        let (send, receive) = mpsc::sync_channel(1);
        let spawn = std::thread::Builder::new()
            .name("folder-search-exif".into())
            .spawn(move || {
                let mut tags = exif_index::INDEX_TAGS.to_vec();
                tags.extend([
                    "ImageWidth",
                    "ImageHeight",
                    "ExifImageWidth",
                    "ExifImageHeight",
                    "DateTimeOriginal",
                    "CreateDate",
                ]);
                let _ = send.send(exif_index::read_exiftool(&tool, &paths, &tags));
            });
        if let Err(error) = spawn {
            return (values, Some(error.to_string()));
        }
        let records = loop {
            if cancelled.load(Ordering::Relaxed) {
                return (values, None);
            }
            match receive.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(records)) => break records,
                Ok(Err(error)) => return (values, Some(error)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => return (values, Some(error.to_string())),
            }
        };
        let mut parsed = records
            .into_iter()
            .filter_map(|record| {
                let key = normalize_fs_path(record.get("SourceFile")?.as_str()?);
                let value = record
                    .get("Error")
                    .is_none()
                    .then(|| Arc::new(DiskExif::from_record(&record)));
                Some((key, value))
            })
            .collect::<HashMap<_, _>>();
        let mut cache = self.exif_cache.lock().unwrap_or_else(|error| error.into_inner());
        for (index, _, key, stamp) in missing {
            if let Some(value) = parsed.remove(&key) {
                if let Some(stamp) = stamp {
                    cache.insert(key, (stamp, value.clone()));
                }
                values[index] = value;
            }
        }
        (values, None)
    }
}

fn page_positions(rows: &OrderedRows, offset: i64, limit: i64) -> impl Iterator<Item = &usize> {
    rows.positions
        .iter()
        .skip(usize::try_from(offset.max(0)).unwrap_or(usize::MAX))
        .take(limit.clamp(1, 500) as usize)
}

fn selected_roots(folders: &[String]) -> Vec<PathBuf> {
    let mut paths = folders
        .iter()
        .filter(|path| !path.trim().is_empty())
        .filter_map(|path| std::path::absolute(Path::new(path)).ok())
        .map(|path| (normalize_fs_path(&path.to_string_lossy()), path))
        .collect::<Vec<_>>();
    // Ancestors are always shorter than their descendants.
    paths.sort_by_key(|(key, _)| key.len());
    let mut roots = Vec::<(String, PathBuf)>::new();
    for (key, path) in paths {
        if !roots.iter().any(|(root, _)| {
            key == *root
                || key
                    .strip_prefix(root.as_str())
                    .is_some_and(|suffix| suffix.starts_with('\\'))
        }) {
            roots.push((key, path));
        }
    }
    roots.into_iter().map(|(_, path)| path).collect()
}

fn requires_exif(rule: &SearchRule) -> bool {
    matches!(
        rule.field.as_str(),
        "taken"
            | "width"
            | "height"
            | "orientation"
            | "camera"
            | "lens"
            | "iso"
            | "aperture"
            | "exposure"
            | "focal"
            | "gps"
    )
}

fn match_rules(criteria: &SearchCriteria, mut evaluate: impl FnMut(&SearchRule) -> Option<bool>) -> Option<bool> {
    if criteria.rules.is_empty() {
        return Some(true);
    }
    let decisive = criteria.mode == SearchMode::Any;
    let mut unresolved = false;
    for rule in &criteria.rules {
        match evaluate(rule) {
            Some(matched) if matched == decisive => return Some(decisive),
            None => unresolved = true,
            _ => {}
        }
    }
    (!unresolved).then_some(!decisive)
}

fn disk_rule(asset: &Asset, exif: Option<&DiskExif>, rule: &SearchRule) -> bool {
    let index = exif.map(|exif| &exif.index);
    match rule.field.as_str() {
        "size" => number(asset.size, rule),
        "width" => number(asset.width.map(|n| n as f64), rule),
        "height" => number(asset.height.map(|n| n as f64), rule),
        "rating" => number(Some(0.0), rule),
        "modified" => date(asset.file_modified.as_deref(), rule),
        "taken" => date(asset.exif_date.as_deref(), rule),
        "name" => text(Some(&asset.name), rule),
        "ext" => text(Some(&asset.ext), rule),
        "path" => text(asset.path.as_deref(), rule),
        "label" | "description" => text(None, rule),
        "tagged" => rule.op == "no",
        "category" | "keyword" => {
            rule.op == "hasNot" && rule.value.as_deref().is_some_and(|value| value.parse::<i64>().is_ok())
        }
        "camera" | "lens" => {
            let value = index.and_then(|index| {
                if rule.field == "camera" {
                    index.camera.as_deref()
                } else {
                    index.lens.as_deref()
                }
            });
            (index.is_some() || rule.op == "empty") && text(value, rule)
        }
        "iso" => number(index.and_then(|v| v.iso).map(|n| n as f64), rule),
        "aperture" => number(index.and_then(|v| v.aperture), rule),
        "exposure" => number(index.and_then(|v| v.exposure), rule),
        "focal" => number(index.and_then(|v| v.focal).map(|n| n as f64), rule),
        "gps" => index.is_some_and(|v| match rule.op.as_str() {
            "yes" => v.lat.is_some() && v.lon.is_some(),
            "no" => v.lat.is_none() || v.lon.is_none(),
            _ => false,
        }),
        "orientation" => {
            let Some((w, h)) = asset.width.zip(asset.height).filter(|&(w, h)| w > 0 && h > 0) else {
                return false;
            };
            let orientation = if w > h {
                "landscape"
            } else if w < h {
                "portrait"
            } else {
                "square"
            };
            match (rule.op.as_str(), rule.value.as_deref()) {
                ("eq", Some(value @ ("landscape" | "portrait" | "square"))) => orientation == value,
                ("ne", Some(value @ ("landscape" | "portrait" | "square"))) => orientation != value,
                _ => false,
            }
        }
        _ => false,
    }
}

fn number(actual: Option<f64>, rule: &SearchRule) -> bool {
    if rule.op == "empty" {
        return actual.is_none();
    }
    let Some((actual, value)) = actual.zip(
        rule.value
            .as_deref()
            .and_then(|value| db::search_number(&rule.field, value)),
    ) else {
        return false;
    };
    match rule.op.as_str() {
        "eq" => actual == value,
        "ne" => actual != value,
        "gt" => actual > value,
        "lt" => actual < value,
        "between" => rule
            .value2
            .as_deref()
            .and_then(|last| db::search_number(&rule.field, last))
            .is_some_and(|last| actual >= value && actual <= last),
        _ => false,
    }
}

fn date(actual: Option<&str>, rule: &SearchRule) -> bool {
    let actual = actual.and_then(|value| value.get(..10)).filter(|day| {
        day.is_ascii()
            && (db::next_date(day).is_some()
                || day
                    .strip_prefix("9999-")
                    .is_some_and(|end| db::next_date(&format!("9998-{end}")).is_some()))
    });
    if rule.op == "empty" {
        return actual.is_none();
    }
    let valid = |day: &str| day.is_ascii() && db::next_date(day).is_some();
    let Some((actual, value)) = actual.zip(rule.value.as_deref().filter(|day| valid(day))) else {
        return false;
    };
    match rule.op.as_str() {
        "on" => actual == value,
        "before" => actual < value,
        "after" => actual > value,
        "between" => rule
            .value2
            .as_deref()
            .filter(|last| valid(last))
            .is_some_and(|last| actual >= value && actual <= last),
        _ => false,
    }
}

fn text(actual: Option<&str>, rule: &SearchRule) -> bool {
    let actual = actual.filter(|value| !value.is_empty());
    if rule.op == "empty" {
        return actual.is_none();
    }
    let Some(value) = rule.value.as_deref().map(str::to_lowercase) else {
        return false;
    };
    let actual = actual.map(str::to_lowercase);
    match rule.op.as_str() {
        "eq" => actual.as_deref() == Some(value.as_str()),
        "ne" => actual.as_deref() != Some(value.as_str()),
        "contains" => actual.is_some_and(|text| text.contains(&value)),
        "notContains" => actual.is_none_or(|text| !text.contains(&value)),
        _ => false,
    }
}

#[cfg(test)]
#[path = "db/tests/disk_search.rs"]
mod tests;
