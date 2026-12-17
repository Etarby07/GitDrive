use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use tracing::info;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::error::{GitDriveError, Result};
use crate::git::path_guard::{is_hidden_entry, safe_resolve_path};

/// Exports a single file directly or compresses a folder into a clean `.zip` archive.
pub fn export_entry(repo_root: &Path, rel_path: &str, destination: &Path) -> Result<PathBuf> {
    let source_abs = safe_resolve_path(repo_root, rel_path)?;
    if !source_abs.exists() {
        return Err(GitDriveError::NotFound(rel_path.to_string()));
    }

    if source_abs.is_file() {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&source_abs, destination)?;
        info!(source = %rel_path, dest = %destination.display(), "exported file");
        return Ok(destination.to_path_buf());
    }

    // Export directory as `.zip`
    let zip_dest = if destination
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        destination.to_path_buf()
    } else {
        destination.with_extension("zip")
    };

    if let Some(parent) = zip_dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let file = File::create(&zip_dest)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    for entry in WalkDir::new(&source_abs).into_iter().filter_map(std::result::Result::ok) {
        let entry_path = entry.path();
        if entry_path == source_abs {
            continue;
        }

        // Skip internal hidden GitDrive/Git files
        let contains_hidden = entry_path
            .strip_prefix(&source_abs)
            .ok()
            .into_iter()
            .flat_map(|rel| rel.components())
            .any(|c| {
                c.as_os_str()
                    .to_str()
                    .is_some_and(is_hidden_entry)
            });
        if contains_hidden {
            continue;
        }

        let rel = entry_path
            .strip_prefix(&source_abs)
            .map_err(|_| GitDriveError::PathTraversal)?;
        let zip_name = rel.to_string_lossy().replace('\\', "/");

        if entry.file_type().is_dir() {
            let dir_name = if zip_name.ends_with('/') {
                zip_name
            } else {
                format!("{zip_name}/")
            };
            writer
                .add_directory(dir_name, options)
                .map_err(|e| GitDriveError::Zip(e.to_string()))?;
        } else if entry.file_type().is_file() {
            writer
                .start_file(zip_name, options)
                .map_err(|e| GitDriveError::Zip(e.to_string()))?;
            let mut src_file = File::open(entry_path)?;
            io::copy(&mut src_file, &mut writer)?;
        }
    }

    writer
        .finish()
        .map_err(|e| GitDriveError::Zip(e.to_string()))?;

    info!(source = %rel_path, dest = %zip_dest.display(), "exported folder as zip");
    Ok(zip_dest)
}
