use crate::journal::{FileCatalogCopy, FileCatalogMove};
use base64::Engine;
use image::{ImageDecoder, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::filesystem::{FileSystemOps, OverwriteRecycle};
use super::overwrite::OverwriteTarget;
use super::rename::{key, path_eq};
use super::sources::sidecar_pairs;
use super::{FileManager, FileOperationResult, Plan, Source, Transfer};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub enum ConflictPolicy {
    Skip,
    KeepBoth,
    Overwrite,
    Cancel,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct FileConflictDetails {
    pub count: usize,
    pub pairs: Vec<FileConflictPair>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct FileConflictPair {
    pub source_path: String,
    pub target_path: String,
    pub source_size: Option<u64>,
    pub target_size: Option<u64>,
    pub source_modified: Option<String>,
    pub target_modified: Option<String>,
    pub source_preview: Option<ConflictImagePreview>,
    pub target_preview: Option<ConflictImagePreview>,
    pub target_present: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "./"))]
pub struct ConflictImagePreview {
    pub width: u32,
    pub height: u32,
    pub thumbnail: Option<String>,
}

fn conflict_metadata(path: &Path) -> Option<std::fs::Metadata> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    metadata.is_file().then_some(metadata)
}

fn conflict_image_preview(path: &Path, metadata: Option<&std::fs::Metadata>) -> Option<ConflictImagePreview> {
    if metadata?.len() > 32 * 1024 * 1024 {
        return None;
    }
    let format = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        _ => return None,
    };
    let reader = ImageReader::with_format(BufReader::new(std::fs::File::open(path).ok()?), format);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let thumbnail = (u64::from(width) * u64::from(height) <= 40_000_000)
        .then(|| {
            let orientation = decoder.orientation().ok();
            let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
            if let Some(orientation) = orientation {
                image.apply_orientation(orientation);
            }
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
                .encode_image(&image.thumbnail(144, 144).to_rgb8())
                .ok()?;
            Some(format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(jpeg)
            ))
        })
        .flatten();
    Some(ConflictImagePreview { width, height, thumbnail })
}

fn copy_transfers(fs: &dyn FileSystemOps, pairs: &[Transfer]) -> Result<Vec<Transfer>, String> {
    let mut done = Vec::<Transfer>::new();
    for pair in pairs {
        if let Err(error) = fs.copy_no_replace(&pair.from, &pair.to) {
            let rollback = remove_created(fs, &done.iter().map(|x| x.to.clone()).collect::<Vec<_>>());
            return Err(combine_error(format!("{}: {error}", pair.from.display()), rollback));
        }
        done.push(pair.clone());
    }
    Ok(done)
}

pub(super) fn move_transfers(fs: &dyn FileSystemOps, pairs: &[Transfer]) -> Result<Vec<Transfer>, String> {
    let mut done = Vec::<Transfer>::new();
    for pair in pairs {
        let result = if fs.same_volume(&pair.from, &pair.to) {
            move_case_safe(fs, &pair.from, &pair.to)
        } else {
            copy_then_remove(fs, &pair.from, &pair.to)
        };
        if let Err(error) = result {
            let rollback = rollback_moves(fs, &done);
            return Err(combine_error(format!("{}: {error}", pair.from.display()), rollback));
        }
        done.push(pair.clone());
    }
    Ok(done)
}

pub(super) fn move_case_safe(fs: &dyn FileSystemOps, source: &Path, target: &Path) -> io::Result<()> {
    if path_eq(source, target) && source != target {
        let temp = temporary_sibling(source);
        fs.move_no_replace(source, &temp)?;
        if let Err(error) = fs.move_no_replace(&temp, target) {
            let _ = fs.move_no_replace(&temp, source);
            return Err(error);
        }
        Ok(())
    } else {
        fs.move_no_replace(source, target)
    }
}

fn temporary_sibling(path: &Path) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".ddreams-rename-{}-{n}", std::process::id()))
}

pub(super) fn copy_then_remove(fs: &dyn FileSystemOps, source: &Path, target: &Path) -> io::Result<()> {
    let before = fs.metadata(source)?;
    let before_modified = before.modified()?;
    fs.copy_no_replace(source, target)?;
    let result = (|| {
        let copied = fs.metadata(target)?;
        let copied_modified = copied.modified()?;
        let source_after = fs.metadata(source)?;
        let after_modified = source_after.modified()?;
        let time_difference = before_modified
            .duration_since(copied_modified)
            .unwrap_or_else(|error| error.duration());
        if before.len() != copied.len()
            || before.len() != source_after.len()
            || before_modified != after_modified
            || time_difference > std::time::Duration::from_secs(2)
        {
            return Err(io::Error::other("copy verification failed"));
        }
        fs.remove_file(source)
    })();
    if let Err(error) = result {
        if let Err(cleanup) = fs.remove_file(target) {
            return Err(io::Error::other(format!(
                "{error}; novú kópiu {} sa nepodarilo odstrániť: {cleanup}", target.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

pub(super) fn rollback_moves(fs: &dyn FileSystemOps, done: &[Transfer]) -> Result<(), String> {
    let reverse = done
        .iter()
        .rev()
        .map(|x| Transfer {
            from: x.to.clone(),
            to: x.from.clone(),
        })
        .collect::<Vec<_>>();
    let mut restored = Vec::<Transfer>::new();
    for pair in &reverse {
        let result = if fs.same_volume(&pair.from, &pair.to) {
            move_case_safe(fs, &pair.from, &pair.to)
        } else {
            copy_then_remove(fs, &pair.from, &pair.to)
        };
        if let Err(error) = result {
            let redo = restored
                .iter()
                .rev()
                .map(|x| Transfer {
                    from: x.to.clone(),
                    to: x.from.clone(),
                })
                .collect::<Vec<_>>();
            let _ = move_transfers(fs, &redo);
            return Err(format!("Rollback failed for {}: {error}", pair.from.display()));
        }
        restored.push(pair.clone());
    }
    Ok(())
}

fn remove_created(fs: &dyn FileSystemOps, paths: &[PathBuf]) -> Result<(), String> {
    let mut errors = Vec::new();
    for path in paths.iter().rev() {
        if let Err(error) = fs.remove_file(path) {
            if error.kind() != io::ErrorKind::NotFound {
                errors.push(format!("Nepodarilo sa odstrániť čiastočnú kópiu {}: {error}", path.display()));
            }
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join(" · ")) }
}

pub(super) fn combine_error(error: impl ToString, rollback: Result<(), String>) -> String {
    match rollback {
        Ok(()) => error.to_string(),
        Err(rollback) => format!("{}; {}", error.to_string(), rollback),
    }
}

pub(super) fn slovak_files(n: usize) -> &'static str {
    if n == 1 {
        "súbor"
    } else if (2..=4).contains(&n) {
        "súbory"
    } else {
        "súborov"
    }
}

impl FileManager {
    pub fn preview_conflicts(&self, ids: &[i64], target: &str, rename_base: Option<&str>) -> Result<usize, String> {
        Ok(self.conflicting_plans(ids, target, rename_base)?.len())
    }

    fn conflicting_plans(&self, ids: &[i64], target: &str, rename_base: Option<&str>) -> Result<Vec<Plan>, String> {
        let folder = self.validate_folder(target)?;
        let sources = self.resolve_sources(ids)?;
        Ok(self.plan(&sources, &folder, rename_base)?
            .into_iter()
            .filter(|p| !path_eq(p.source.path.parent().unwrap_or(Path::new("")), &folder) && p.conflict)
            .collect())
    }

    pub(crate) fn file_conflict_details(&self, ids: &[i64], target: &str) -> Result<FileConflictDetails, String> {
        let plans = self.conflicting_plans(ids, target, None)?;
        let count = plans.len();
        let pairs = plans
            .iter()
            .take(8)
            .map(|plan| {
                // Show the actual blocking pair if only an XMP sidecar collides.
                let existing = plan.pairs.iter().find(|pair| self.fs.exists(&pair.to));
                let pair = existing.unwrap_or(&plan.pairs[0]);
                let source = conflict_metadata(&pair.from);
                let target = conflict_metadata(&pair.to);
                let modified = |metadata: Option<&std::fs::Metadata>| {
                    metadata?.modified().ok().map(crate::listing::system_time_iso)
                };
                FileConflictPair {
                    source_path: pair.from.to_string_lossy().into_owned(),
                    target_path: pair.to.to_string_lossy().into_owned(),
                    source_size: source.as_ref().map(std::fs::Metadata::len),
                    target_size: target.as_ref().map(std::fs::Metadata::len),
                    source_modified: modified(source.as_ref()),
                    target_modified: modified(target.as_ref()),
                    source_preview: conflict_image_preview(&pair.from, source.as_ref()),
                    target_preview: conflict_image_preview(&pair.to, target.as_ref()),
                    target_present: existing.is_some(),
                }
            })
            .collect();
        Ok(FileConflictDetails { count, pairs })
    }

    pub fn uncategorized_photos_for_move(
        &self,
        ids: &[i64],
        target: &str,
        policy: ConflictPolicy,
        formats: &crate::formats::FormatTable,
    ) -> Result<usize, String> {
        let folder = self.validate_folder(target)?;
        let sources = self.resolve_sources(ids)?;
        let mut candidates = Vec::new();
        for plan in self.plan(&sources, &folder, None)? {
            if path_eq(plan.source.path.parent().unwrap_or(Path::new("")), &folder)
                || (policy == ConflictPolicy::Skip && plan.conflict)
                || (policy == ConflictPolicy::Overwrite && plan.conflict && !self.fs.has_recycle_bin(&plan.target))
            {
                continue;
            }
            let ext = plan
                .source
                .path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            if matches!(formats.group(&ext), Some("image" | "raw")) {
                candidates.push(plan.source.id);
            }
        }
        let conn = self.db.lock().map_err(|_| "catalog lock poisoned")?;
        let mut assigned = conn
            .prepare("SELECT EXISTS(SELECT 1 FROM asset_categories WHERE asset_id=?1)")
            .map_err(|e| e.to_string())?;
        let mut count = 0;
        for id in candidates {
            if id < 0
                || !assigned
                    .query_row([id], |row| row.get::<_, bool>(0))
                    .map_err(|e| e.to_string())?
            {
                count += 1;
            }
        }
        Ok(count)
    }

    pub fn move_files<F>(
        &self,
        ids: &[i64],
        target: &str,
        policy: ConflictPolicy,
        mut progress: F,
    ) -> Result<FileOperationResult, String>
    where
        F: FnMut(usize, usize),
    {
        self.run_copy_move(ids, target, policy, false, &mut progress)
    }

    pub fn copy_files<F>(
        &self,
        ids: &[i64],
        target: &str,
        policy: ConflictPolicy,
        mut progress: F,
    ) -> Result<FileOperationResult, String>
    where
        F: FnMut(usize, usize),
    {
        self.run_copy_move(ids, target, policy, true, &mut progress)
    }

    pub(super) fn run_copy_move<F>(
        &self,
        ids: &[i64],
        target: &str,
        policy: ConflictPolicy,
        copy: bool,
        progress: &mut F,
    ) -> Result<FileOperationResult, String>
    where
        F: FnMut(usize, usize),
    {
        let _operation = self.lock_operation()?;
        self.writable()?;
        let folder = self.validate_folder(target)?;
        let sources = self.resolve_sources(ids)?;
        if sources.is_empty() {
            return Err("Nie sú vybrané žiadne súbory".into());
        }
        let mut plans = self.plan(&sources, &folder, None)?;
        let overwrite = policy == ConflictPolicy::Overwrite;
        // Include inputs omitted by the same-folder check. Another selected file
        // must never recycle one of those files or its sidecars.
        let source_paths = if overwrite {
            plans.iter().flat_map(|plan| &plan.pairs)
                .map(|pair| std::fs::canonicalize(&pair.from).map(|path| key(&path))
                    .map_err(|error| format!("{}: {error}", pair.from.display())))
                .collect::<Result<HashSet<_>, _>>()?
        } else {
            HashSet::new()
        };
        let same_folder_count = plans
            .iter()
            .filter(|plan| path_eq(plan.source.path.parent().unwrap_or(Path::new("")), &folder))
            .count();
        plans.retain(|plan| !path_eq(plan.source.path.parent().unwrap_or(Path::new("")), &folder));
        if same_folder_count == sources.len() {
            return Ok(FileOperationResult {
                change_id: None,
                summary: "Súbory už sú v tomto priečinku".into(),
                changed_count: 0,
                skipped_count: if overwrite { same_folder_count } else { 0 },
                remapped_ids: Vec::new(),
                affected_ids: Vec::new(),
                affected_folder_paths: Vec::new(),
            });
        }
        let conflicts = plans.iter().filter(|p| p.conflict).count();
        if conflicts > 0 && policy == ConflictPolicy::Cancel {
            return Err("Operácia bola zrušená".into());
        }
        let mut skipped = if overwrite { same_folder_count } else { 0 };
        let mut skipped_no_bin = 0usize;
        let mut reserved = HashSet::new();
        let mut selected = Vec::new();
        for mut plan in plans.drain(..) {
            if plan.conflict && policy == ConflictPolicy::Skip {
                skipped += 1;
                continue;
            }
            if policy == ConflictPolicy::KeepBoth {
                plan = self.number_conflict(plan, &folder, &reserved)?;
            }
            let replacements = if overwrite {
                let Some(targets) = self.overwrite_targets(&plan, &source_paths, &reserved)? else {
                    skipped += 1;
                    continue;
                };
                if targets.iter().any(|target| !self.fs.has_recycle_bin(&target.path)) {
                    skipped += 1;
                    skipped_no_bin += 1;
                    continue;
                }
                for target in &targets {
                    reserved.insert(key(&target.path));
                }
                targets
            } else {
                Vec::new()
            };
            if !overwrite && plan
                .pairs
                .iter()
                .any(|pair| self.fs.exists(&pair.to) || reserved.contains(&key(&pair.to)))
            {
                if policy == ConflictPolicy::Skip {
                    skipped += 1;
                    continue;
                }
                return Err(format!("V cieli už existuje súbor: {}", plan.target.display()));
            }
            for pair in &plan.pairs {
                reserved.insert(key(&pair.to));
            }
            selected.push((plan, replacements));
        }
        let total = selected.len();
        let mut applied = Vec::<Transfer>::new();
        let mut recycled = Vec::<OverwriteRecycle>::new();
        let mut replaced_paths = Vec::<String>::new();
        let mut overwritten = 0;
        let mut moved_catalog = Vec::new();
        let mut copied_catalog = Vec::new();
        let mut source_ids = Vec::new();
        for (index, (plan, replacements)) in selected.iter().enumerate() {
            progress(index + 1, total);
            let result = (|| {
                let first_recycled = recycled.len();
                for replacement in replacements {
                    replacement.check()?;
                    let Some(receipt) = self.fs.recycle_overwrite(&replacement.path)? else {
                        let originals = recycled.split_off(first_recycled);
                        self.restore_overwrites(&originals)?;
                        return Ok(None);
                    };
                    recycled.push(receipt);
                }
                if copy {
                    copy_transfers(self.fs.as_ref(), &plan.pairs).map(Some)
                } else {
                    move_transfers(self.fs.as_ref(), &plan.pairs).map(Some)
                }
            })();
            match result {
                Ok(None) => {
                    skipped += 1;
                    skipped_no_bin += 1;
                }
                Ok(Some(done)) => {
                    applied.extend(done);
                    overwritten += usize::from(!replacements.is_empty());
                    for replacement in replacements {
                        replaced_paths.push(replacement.path.to_string_lossy().into_owned());
                        let physical = replacement.canonical.to_string_lossy();
                        replaced_paths.push(physical.strip_prefix(r"\\?\").unwrap_or(&physical).to_owned());
                        replaced_paths.push(physical.into_owned());
                    }
                    source_ids.push(plan.source.id);
                    if plan.source.id > 0 {
                        if copy {
                            copied_catalog.push(FileCatalogCopy {
                                source_asset_id: plan.source.id,
                                target_path: plan.target.to_string_lossy().to_string(),
                                target_folder_path: folder.to_string_lossy().to_string(),
                                name: plan
                                    .target
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_string(),
                                ext: plan
                                    .target
                                    .extension()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_string(),
                                size: plan.source.size as f64,
                                file_modified: Some(crate::listing::system_time_iso(plan.source.modified)),
                            });
                        } else {
                            moved_catalog.push(FileCatalogMove {
                                asset_id: plan.source.id,
                                target_path: plan.target.to_string_lossy().to_string(),
                                target_folder_path: folder.to_string_lossy().to_string(),
                                name: plan
                                    .target
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_string(),
                                ext: plan
                                    .target
                                    .extension()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_string(),
                                size: plan.source.size as f64,
                                file_modified: Some(crate::listing::system_time_iso(plan.source.modified)),
                            });
                        }
                    }
                }
                Err(error) => {
                    return Err(self.transfer_error(error, copy, &applied, &recycled));
                }
            }
        }

        if source_ids.is_empty() {
            let mut result = self.no_change_result(skipped, if copy { "Kopírovanie" } else { "Presun" });
            add_no_bin_summary(&mut result.summary, skipped_no_bin);
            return Ok(result);
        }
        let count = source_ids.len();
        let noun = slovak_files(count);
        let past = if copy {
            if count == 1 {
                "Skopírovaný"
            } else if count <= 4 {
                "Skopírované"
            } else {
                "Skopírovaných"
            }
        } else if count == 1 {
            "Presunutý"
        } else if count <= 4 {
            "Presunuté"
        } else {
            "Presunutých"
        };
        let destination = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy();
        let mut summary = format!("{past} {count} {noun} do {destination}");
        if overwritten > 0 {
            summary.push_str(&format!(" · Prepísané: {overwritten}, originály sú v Koši"));
        }
        if overwrite && skipped > 0 {
            summary.push_str(&format!(" · Preskočené: {skipped}"));
        }
        add_no_bin_summary(&mut summary, skipped_no_bin);
        let recorded = if replaced_paths.is_empty() {
            self.writer.record_file_change(
                if copy { "copy_files" } else { "move_files" },
                &summary,
                &moved_catalog,
                &copied_catalog,
                &[],
            )
        } else {
            self.writer.record_file_overwrite(copy, &summary, &moved_catalog, &copied_catalog, &replaced_paths)
        };
        let (change_id, remapped_ids) = match recorded {
            Ok(v) => v,
            Err(error) => {
                return Err(self.transfer_error(error, copy, &applied, &recycled));
            }
        };
        self.invalidate_plans(&selected, &folder);
        let mut affected_folder_paths = vec![folder.to_string_lossy().to_string()];
        for (plan, _) in &selected {
            if let Some(parent) = plan.source.path.parent() {
                let path = parent.to_string_lossy().to_string();
                if !affected_folder_paths
                    .iter()
                    .any(|item| path_eq(Path::new(item), Path::new(&path)))
                {
                    affected_folder_paths.push(path);
                }
            }
        }
        Ok(FileOperationResult {
            change_id,
            summary,
            changed_count: source_ids.len(),
            skipped_count: skipped,
            remapped_ids,
            affected_ids: source_ids,
            affected_folder_paths,
        })
    }

    pub(super) fn plan(
        &self,
        sources: &[Source],
        folder: &Path,
        rename_base: Option<&str>,
    ) -> Result<Vec<Plan>, String> {
        let mut plans = Vec::new();
        let mut reserved = HashSet::new();
        for source in sources {
            let main = if let Some(base) = rename_base {
                let ext = source.path.extension().map(|e| e.to_string_lossy().to_string());
                folder.join(ext.map(|e| format!("{base}.{e}")).unwrap_or_else(|| base.to_string()))
            } else {
                folder.join(&source.name)
            };
            let pairs = sidecar_pairs(&source.path, &main)?;
            let conflict = pairs
                .iter()
                .any(|p| self.fs.exists(&p.to) || reserved.contains(&key(&p.to)));
            for pair in &pairs {
                reserved.insert(key(&pair.to));
            }
            plans.push(Plan {
                source: source.clone(),
                target: main,
                pairs,
                conflict,
            });
        }
        Ok(plans)
    }

    fn number_conflict(&self, plan: Plan, folder: &Path, reserved: &HashSet<String>) -> Result<Plan, String> {
        self.number_conflict_with(plan, folder, |path| reserved.contains(&key(path)))
    }

    pub(super) fn number_conflict_with(
        &self,
        plan: Plan,
        folder: &Path,
        reserved: impl Fn(&Path) -> bool,
    ) -> Result<Plan, String> {
        if !plan.conflict {
            return Ok(plan);
        }
        let original = plan.target.file_stem().unwrap_or_default().to_string_lossy();
        let ext = plan.target.extension().map(|e| e.to_string_lossy());
        for n in 2..100_000u32 {
            let base = format!("{original} ({n})");
            let target = folder.join(ext.as_ref().map(|e| format!("{base}.{e}")).unwrap_or(base));
            let pairs = sidecar_pairs(&plan.source.path, &target)?;
            if pairs
                .iter()
                .all(|pair| !self.fs.exists(&pair.to) && !reserved(&pair.to))
            {
                return Ok(Plan {
                    source: plan.source,
                    target,
                    pairs,
                    conflict: false,
                });
            }
        }
        Err("Nenašlo sa voľné číslo pre názov súboru".into())
    }

    fn transfer_error(&self, error: String, copy: bool, applied: &[Transfer], recycled: &[OverwriteRecycle]) -> String {
        let rollback = if copy {
            remove_created(self.fs.as_ref(), &applied.iter().map(|pair| pair.to.clone()).collect::<Vec<_>>())
        } else {
            rollback_moves(self.fs.as_ref(), applied)
        };
        let error = combine_error(error, rollback);
        combine_error(error, self.restore_overwrites(recycled))
    }

    fn restore_overwrites(&self, recycled: &[OverwriteRecycle]) -> Result<(), String> {
        let errors = recycled.iter().rev()
            .filter_map(|item| self.fs.restore_overwrite(item).err()
                .map(|error| format!("{}: {error}", item.original.display())))
            .collect::<Vec<_>>();
        if errors.is_empty() { Ok(()) } else { Err(errors.join(" · ")) }
    }

    fn invalidate_plans(&self, plans: &[(Plan, Vec<OverwriteTarget>)], folder: &Path) {
        let _ = self.listing.invalidate_path(&folder.to_string_lossy());
        for (plan, _) in plans {
            if let Some(parent) = plan.source.path.parent() {
                let _ = self.listing.invalidate_path(&parent.to_string_lossy());
            }
        }
    }

    pub(super) fn no_change_result(&self, skipped: usize, operation: &str) -> FileOperationResult {
        FileOperationResult {
            change_id: None,
            summary: if skipped > 0 {
                format!("{operation}: preskočené {skipped} {}", slovak_files(skipped))
            } else {
                format!("{operation}: bez zmien")
            },
            changed_count: 0,
            skipped_count: skipped,
            remapped_ids: Vec::new(),
            affected_ids: Vec::new(),
            affected_folder_paths: Vec::new(),
        }
    }
}

fn add_no_bin_summary(summary: &mut String, skipped: usize) {
    if skipped > 0 {
        summary.push_str(&format!(" · Na disku bez Koša sa neprepisuje ({skipped})"));
    }
}
