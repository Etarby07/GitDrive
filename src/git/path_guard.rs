use std::path::{Component, Path, PathBuf};

use crate::error::{GitDriveError, Result};

/// Internal files and directories that must NEVER appear in the user interface.
pub const TRASH_DIR_NAME: &str = ".gitdrive-trash";
pub const GITKEEP_NAME: &str = ".gitkeep";
const HIDDEN_SYSTEM_NAMES: &[&str] = &[".git", GITKEEP_NAME, ".gitattributes", TRASH_DIR_NAME];

/// Returns true if an entry name is internal metadata that should be hidden in the UI.
pub fn is_hidden_entry(name: &str) -> bool {
    HIDDEN_SYSTEM_NAMES
        .iter()
        .any(|hidden| name.eq_ignore_ascii_case(hidden))
}

/// Validates a single file or folder name entered by the user.
pub fn validate_entry_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(GitDriveError::InvalidName(name.to_string()));
    }
    if trimmed != name {
        return Err(GitDriveError::InvalidName(name.to_string()));
    }
    if is_hidden_entry(trimmed) {
        return Err(GitDriveError::InvalidName(name.to_string()));
    }

    const FORBIDDEN_CHARS: &[char] = &['/', '\\', '\0', '<', '>', ':', '"', '|', '?', '*'];
    if trimmed
        .chars()
        .any(|c| c.is_control() || FORBIDDEN_CHARS.contains(&c))
    {
        return Err(GitDriveError::InvalidName(name.to_string()));
    }

    // Reject Windows reserved trailing dot/space
    if trimmed.ends_with('.') || trimmed.ends_with(' ') {
        return Err(GitDriveError::InvalidName(name.to_string()));
    }

    Ok(())
}

/// Normalizes a relative path inside a repository to forward slashes with no leading slash.
pub fn normalize_rel_path(rel_path: &str) -> Result<String> {
    if rel_path.contains('\0') {
        return Err(GitDriveError::PathTraversal);
    }

    let trimmed = rel_path.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed == "." {
        return Ok(String::new());
    }

    if trimmed.starts_with('/') {
        return Err(GitDriveError::PathTraversal);
    }

    let path = Path::new(&trimmed);
    let mut clean_parts = Vec::new();

    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let segment = part.to_str().ok_or(GitDriveError::PathTraversal)?;
                if segment.eq_ignore_ascii_case(".git") {
                    return Err(GitDriveError::PathTraversal);
                }
                clean_parts.push(segment);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GitDriveError::PathTraversal);
            }
        }
    }

    Ok(clean_parts.join("/"))
}

/// Safely resolves a relative path inside `repo_root`, preventing any Path Traversal
/// or symlink escape outside the repository boundary.
pub fn safe_resolve_path(repo_root: &Path, rel_path: &str) -> Result<PathBuf> {
    let canonical_root = repo_root.canonicalize().map_err(|_| GitDriveError::PathTraversal)?;
    let normalized = normalize_rel_path(rel_path)?;

    if normalized.is_empty() {
        return Ok(canonical_root);
    }

    let candidate = canonical_root.join(&normalized);

    // If the exact path already exists, canonicalize it directly to catch symlinks.
    if candidate.exists() {
        let canonical_target = candidate
            .canonicalize()
            .map_err(|_| GitDriveError::PathTraversal)?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(GitDriveError::PathTraversal);
        }
        return Ok(canonical_target);
    }

    // Otherwise verify the deepest existing ancestor stays inside `canonical_root`.
    let mut ancestor = candidate.as_path();
    while let Some(parent) = ancestor.parent() {
        if parent.exists() {
            let canonical_parent = parent
                .canonicalize()
                .map_err(|_| GitDriveError::PathTraversal)?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err(GitDriveError::PathTraversal);
            }
            let suffix = candidate
                .strip_prefix(parent)
                .map_err(|_| GitDriveError::PathTraversal)?;
            return Ok(canonical_parent.join(suffix));
        }
        ancestor = parent;
    }

    Err(GitDriveError::PathTraversal)
}

/// Safely resolves a path inside `.gitdrive-trash` for internal trash operations.
pub fn safe_resolve_trash_path(repo_root: &Path, child_name: Option<&str>) -> Result<PathBuf> {
    let canonical_root = repo_root.canonicalize().map_err(|_| GitDriveError::PathTraversal)?;
    let trash_root = canonical_root.join(TRASH_DIR_NAME);

    match child_name {
        None => Ok(trash_root),
        Some(name) => {
            if name.is_empty()
                || name.contains('/')
                || name.contains('\\')
                || name.contains('\0')
                || name == "."
                || name == ".."
            {
                return Err(GitDriveError::PathTraversal);
            }
            let target = trash_root.join(name);
            if target.exists() {
                let canonical = target
                    .canonicalize()
                    .map_err(|_| GitDriveError::PathTraversal)?;
                if !canonical.starts_with(&canonical_root) {
                    return Err(GitDriveError::PathTraversal);
                }
                Ok(canonical)
            } else {
                Ok(target)
            }
        }
    }
}

/// Computes a non-colliding conflict copy path like `foto (copia en conflicto).png`.
pub fn build_conflict_copy_path(original_abs: &Path) -> PathBuf {
    let parent = original_abs.parent().unwrap_or_else(|| Path::new(""));
    let stem = original_abs
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("archivo");
    let ext = original_abs.extension().and_then(|e| e.to_str());

    let format_name = |attempt: usize| -> String {
        let suffix = if attempt == 1 {
            " (copia en conflicto)".to_string()
        } else {
            format!(" (copia en conflicto {attempt})")
        };
        match ext {
            Some(ext) if !ext.is_empty() => format!("{stem}{suffix}.{ext}"),
            _ => format!("{stem}{suffix}"),
        }
    };

    for attempt in 1..10_000 {
        let candidate = parent.join(format_name(attempt));
        if !candidate.exists() {
            return candidate;
        }
    }

    parent.join(format!("{stem} (copia en conflicto)"))
}

/// Computes a unique non-colliding destination path inside `target_dir` for `desired_name`.
pub fn deduplicate_path(target_dir: &Path, desired_name: &str) -> PathBuf {
    let candidate = target_dir.join(desired_name);
    if !candidate.exists() {
        return candidate;
    }

    let path = Path::new(desired_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(desired_name);
    let ext = path.extension().and_then(|e| e.to_str());

    for n in 2..10_000 {
        let next_name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{stem} ({n})"),
        };
        let next_path = target_dir.join(next_name);
        if !next_path.exists() {
            return next_path;
        }
    }

    candidate
}
