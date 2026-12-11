use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::rename::key;
use super::sources::{sidecar_candidates, sidecar_pairs};
use super::{FileManager, Plan};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct OverwriteTarget {
    pub path: PathBuf,
    pub canonical: PathBuf,
    size: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

impl OverwriteTarget {
    fn read(path: &Path) -> Result<Option<Self>, String> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        #[cfg(windows)]
        let reparse = {
            use std::os::windows::fs::MetadataExt;
            metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
        };
        #[cfg(not(windows))]
        let reparse = metadata.is_symlink();
        if !metadata.is_file() || reparse {
            return Err(format!("Cieľ nie je obyčajný súbor: {}", path.display()));
        }
        Ok(Some(Self {
            path: path.to_owned(),
            canonical: fs::canonicalize(path).map_err(|error| error.to_string())?,
            size: metadata.len(),
            modified: metadata.modified().map_err(|error| error.to_string())?,
            created: metadata.created().ok(),
        }))
    }

    pub fn check(&self) -> Result<(), String> {
        if Self::read(&self.path)?.as_ref() != Some(self) {
            return Err(format!("Cieľ sa pred prepísaním zmenil: {}", self.path.display()));
        }
        Ok(())
    }
}

impl FileManager {
    pub(super) fn overwrite_targets(
        &self,
        plan: &Plan,
        inputs: &HashSet<String>,
        reserved: &HashSet<String>,
    ) -> Result<Option<Vec<OverwriteTarget>>, String> {
        let mut targets = Vec::new();
        let mut seen = HashSet::new();
        for pair in &plan.pairs {
            if reserved.contains(&key(&pair.to)) {
                return Ok(None);
            }
            if self.fs.is_dir(&pair.to) || self.fs.is_symlink(&pair.to) {
                return Ok(None);
            }
            if fs::symlink_metadata(&pair.to).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            for existing in sidecar_pairs(&pair.to, &pair.to)? {
                if reserved.contains(&key(&existing.from)) {
                    return Ok(None);
                }
                if seen.insert(key(&existing.from)) {
                    let Some(target) = OverwriteTarget::read(&existing.from)? else {
                        continue;
                    };
                    if inputs.contains(&key(&target.canonical)) {
                        return Ok(None);
                    }
                    targets.push(target);
                }
            }
        }
        // A stem-based XMP can belong to a second photo in the target directory.
        // An explicitly selected XMP is itself the file being replaced.
        let sidecars = targets
            .iter()
            .filter(|target| key(&target.path) != key(&plan.target))
            .map(|target| key(&target.path))
            .collect::<HashSet<_>>();
        if !sidecars.is_empty() {
            let folder = plan.target.parent().ok_or("Chýba cieľový priečinok")?;
            for path in self.fs.read_dir(folder).map_err(|error| error.to_string())? {
                if key(&path) != key(&plan.target)
                    && !self.fs.is_dir(&path)
                    && sidecar_candidates(&path)
                        .iter()
                        .any(|sidecar| sidecars.contains(&key(sidecar)))
                {
                    return Ok(None);
                }
            }
        }
        Ok(Some(targets))
    }
}
