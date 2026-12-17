use std::path::{Path, PathBuf};

use tokio::process::Command;
use tracing::{info, warn};
use walkdir::WalkDir;

use crate::domain::{LargeFileWarning, ProviderKind};
use crate::error::{GitDriveError, Result};
use crate::git::ops::resolve_git_binary;

/// Warn before uploading files larger than 95 MiB (GitHub enforces a hard 100 MiB block).
pub const LARGE_FILE_WARN_BYTES: u64 = 95 * 1024 * 1024;

/// Checks whether `git-lfs` is available on the user's system.
pub async fn is_lfs_installed() -> bool {
    let mut cmd = Command::new(resolve_git_binary());
    cmd.args(["lfs", "version"]);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.output().await {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

/// Scans candidate files/folders for any file larger than 95 MiB.
pub async fn scan_large_files(
    paths: &[PathBuf],
    provider: ProviderKind,
) -> Result<Vec<LargeFileWarning>> {
    let mut oversized = Vec::new();

    for source in paths {
        if source.is_file() {
            let meta = std::fs::metadata(source)?;
            if meta.len() > LARGE_FILE_WARN_BYTES {
                oversized.push((source.clone(), meta.len()));
            }
        } else if source.is_dir() {
            for entry in WalkDir::new(source).into_iter().filter_map(std::result::Result::ok) {
                if entry.file_type().is_file()
                    && let Ok(meta) = entry.metadata()
                    && meta.len() > LARGE_FILE_WARN_BYTES
                {
                    oversized.push((entry.into_path(), meta.len()));
                }
            }
        }
    }

    if oversized.is_empty() {
        return Ok(Vec::new());
    }

    let lfs_installed = is_lfs_installed().await;
    let warnings = oversized
        .into_iter()
        .map(|(source_path, size_bytes)| {
            let file_name = source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("archivo")
                .to_string();
            let extension_pattern = source_path
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| !e.is_empty())
                .map(|e| format!("*.{e}"))
                .unwrap_or_else(|| file_name.clone());

            LargeFileWarning {
                source_path,
                file_name,
                size_bytes,
                extension_pattern,
                provider,
                lfs_installed,
            }
        })
        .collect();

    Ok(warnings)
}

/// Enables Git LFS locally in `repo_path` and registers file patterns in `.gitattributes`.
pub async fn enable_lfs_for_patterns(repo_path: &Path, patterns: &[String]) -> Result<()> {
    if !is_lfs_installed().await {
        return Err(GitDriveError::SyncOperation(
            "El complemento para archivos grandes (Git LFS) no está instalado. Instálalo desde https://git-lfs.com y reinicia GitDrive.".to_string(),
        ));
    }

    run_git_lfs(repo_path, &["lfs", "install", "--local"]).await?;

    for pattern in patterns {
        let cleaned = pattern.trim();
        if cleaned.is_empty() || cleaned.contains('\0') {
            continue;
        }
        if let Err(err) = run_git_lfs(repo_path, &["lfs", "track", cleaned]).await {
            warn!(pattern = %cleaned, error = %err, "failed to track LFS pattern");
            return Err(err);
        }
    }

    info!(repo = %repo_path.display(), count = patterns.len(), "enabled Git LFS tracking");
    Ok(())
}

async fn run_git_lfs(repo_path: &Path, args: &[&str]) -> Result<()> {
    let mut cmd = Command::new(resolve_git_binary());
    cmd.current_dir(repo_path).args(args);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            GitDriveError::GitNotInstalled
        } else {
            GitDriveError::Io(err)
        }
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(GitDriveError::from_git_stderr(
            "No se pudo activar el soporte para archivos grandes",
            &stderr,
        ));
    }

    Ok(())
}
