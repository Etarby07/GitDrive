use std::fs;
use std::path::Path;

use chrono::Utc;
use tracing::info;
use uuid::Uuid;
use walkdir::WalkDir;

use crate::domain::TrashItem;
use crate::error::{GitDriveError, Result};
use crate::git::path_guard::{
    deduplicate_path, normalize_rel_path, safe_resolve_path, safe_resolve_trash_path,
};

const MANIFEST_FILE: &str = "manifest.json";

/// Moves a file or folder into the hidden `.gitdrive-trash` folder with recovery metadata.
pub fn move_to_trash(repo_root: &Path, rel_path: &str) -> Result<TrashItem> {
    let normalized = normalize_rel_path(rel_path)?;
    if normalized.is_empty() {
        return Err(GitDriveError::PathTraversal);
    }

    let source_abs = safe_resolve_path(repo_root, &normalized)?;
    if !source_abs.exists() {
        return Err(GitDriveError::NotFound(normalized));
    }

    let is_dir = source_abs.is_dir();
    let size_bytes = compute_size(&source_abs);
    let display_name = source_abs
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("elemento")
        .to_string();

    let trash_root = safe_resolve_trash_path(repo_root, None)?;
    fs::create_dir_all(&trash_root)?;

    let trash_id = Uuid::new_v4().to_string();
    let dest_abs = safe_resolve_trash_path(repo_root, Some(&trash_id))?;
    fs::rename(&source_abs, &dest_abs)?;

    let item = TrashItem {
        trash_id,
        original_rel_path: normalized,
        display_name,
        is_dir,
        size_bytes,
        deleted_at: Utc::now(),
    };

    let mut manifest = load_manifest(repo_root)?;
    manifest.push(item.clone());
    save_manifest(repo_root, &manifest)?;

    info!(
        repo = %repo_root.display(),
        original = %item.original_rel_path,
        "moved entry to trash"
    );
    Ok(item)
}

/// Lists all items currently in the drive's hidden trash folder.
pub fn list_trash(repo_root: &Path) -> Result<Vec<TrashItem>> {
    let mut items = load_manifest(repo_root)?;
    // Keep only items whose payload still exists in `.gitdrive-trash`
    items.retain(|item| {
        safe_resolve_trash_path(repo_root, Some(&item.trash_id))
            .map(|p| p.exists())
            .unwrap_or(false)
    });
    items.sort_by_key(|a| std::cmp::Reverse(a.deleted_at));
    Ok(items)
}

/// Restores a deleted item from `.gitdrive-trash` back to its original location
/// (deduplicating the filename if another item now occupies that path).
pub fn restore_from_trash(repo_root: &Path, trash_id: &str) -> Result<String> {
    let mut manifest = load_manifest(repo_root)?;
    let idx = manifest
        .iter()
        .position(|item| item.trash_id == trash_id)
        .ok_or_else(|| GitDriveError::NotFound(trash_id.to_string()))?;

    let item = manifest[idx].clone();
    let trash_payload = safe_resolve_trash_path(repo_root, Some(&item.trash_id))?;
    if !trash_payload.exists() {
        manifest.remove(idx);
        save_manifest(repo_root, &manifest)?;
        return Err(GitDriveError::NotFound(item.display_name));
    }

    let desired_abs = safe_resolve_path(repo_root, &item.original_rel_path)?;
    let parent = desired_abs
        .parent()
        .ok_or(GitDriveError::PathTraversal)?;
    fs::create_dir_all(parent)?;

    let final_abs = if desired_abs.exists() {
        let name = desired_abs
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&item.display_name);
        deduplicate_path(parent, name)
    } else {
        desired_abs
    };

    fs::rename(&trash_payload, &final_abs)?;
    manifest.remove(idx);
    save_manifest(repo_root, &manifest)?;

    let canonical_root = repo_root.canonicalize()?;
    let restored_rel = final_abs
        .strip_prefix(&canonical_root)
        .unwrap_or(&final_abs)
        .to_string_lossy()
        .replace('\\', "/");

    info!(
        repo = %repo_root.display(),
        restored = %restored_rel,
        "restored item from trash"
    );
    Ok(restored_rel)
}

/// Permanently deletes a single item from the trash.
pub fn delete_permanently(repo_root: &Path, trash_id: &str) -> Result<()> {
    let mut manifest = load_manifest(repo_root)?;
    let payload = safe_resolve_trash_path(repo_root, Some(trash_id))?;

    if payload.exists() {
        if payload.is_dir() {
            fs::remove_dir_all(&payload)?;
        } else {
            fs::remove_file(&payload)?;
        }
    }

    manifest.retain(|item| item.trash_id != trash_id);
    save_manifest(repo_root, &manifest)?;
    Ok(())
}

/// Empties all items inside `.gitdrive-trash`.
pub fn empty_trash(repo_root: &Path) -> Result<()> {
    let trash_root = safe_resolve_trash_path(repo_root, None)?;
    if trash_root.exists() {
        fs::remove_dir_all(&trash_root)?;
    }
    Ok(())
}

fn load_manifest(repo_root: &Path) -> Result<Vec<TrashItem>> {
    let manifest_path = safe_resolve_trash_path(repo_root, Some(MANIFEST_FILE))?;
    if !manifest_path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&manifest_path)?;
    let items: Vec<TrashItem> = serde_json::from_str(&raw).unwrap_or_default();
    Ok(items)
}

fn save_manifest(repo_root: &Path, items: &[TrashItem]) -> Result<()> {
    let trash_root = safe_resolve_trash_path(repo_root, None)?;
    if items.is_empty() {
        let manifest_path = safe_resolve_trash_path(repo_root, Some(MANIFEST_FILE))?;
        if manifest_path.exists() {
            fs::remove_file(manifest_path)?;
        }
        return Ok(());
    }

    fs::create_dir_all(&trash_root)?;
    let manifest_path = safe_resolve_trash_path(repo_root, Some(MANIFEST_FILE))?;
    let json = serde_json::to_string_pretty(items)
        .map_err(|e| GitDriveError::Storage(format!("manifiesto de papelera: {e}")))?;
    fs::write(manifest_path, json)?;
    Ok(())
}

fn compute_size(path: &Path) -> u64 {
    if path.is_file() {
        return fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    WalkDir::new(path)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}
