use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use tokio::process::Command;
use tracing::{debug, info, warn};
use walkdir::WalkDir;

use crate::domain::{AuthMethod, DriveEntry, FileCategory, FileVersion, PreviewKind, ProviderKind};
use crate::error::{GitDriveError, Result};
use crate::git::path_guard::{
    GITKEEP_NAME, build_conflict_copy_path, deduplicate_path, is_hidden_entry, normalize_rel_path,
    safe_resolve_path, validate_entry_name,
};

/// Resolves the system `git` binary robustly, even when Windows `PATH` contains
/// stray quotes or standard Git for Windows installation paths.
pub fn resolve_git_binary() -> &'static Path {
    static GIT_BIN: OnceLock<PathBuf> = OnceLock::new();
    GIT_BIN
        .get_or_init(|| {
            let exe_name = if cfg!(windows) { "git.exe" } else { "git" };

            if let Some(path_var) = std::env::var_os("PATH") {
                let raw = path_var.to_string_lossy();
                let sep = if cfg!(windows) { ';' } else { ':' };
                for segment in raw.split(sep) {
                    let cleaned = segment.trim().trim_matches('"');
                    if cleaned.is_empty() {
                        continue;
                    }
                    let candidate = PathBuf::from(cleaned).join(exe_name);
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }

            #[cfg(windows)]
            {
                let mut fallbacks = vec![
                    PathBuf::from(r"C:\Program Files\Git\cmd\git.exe"),
                    PathBuf::from(r"C:\Program Files\Git\bin\git.exe"),
                    PathBuf::from(r"C:\Program Files (x86)\Git\cmd\git.exe"),
                ];
                if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
                    fallbacks.push(
                        PathBuf::from(local_app_data)
                            .join("Programs")
                            .join("Git")
                            .join("cmd")
                            .join("git.exe"),
                    );
                }
                for candidate in fallbacks {
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }

            PathBuf::from("git")
        })
        .as_path()
}

/// Result of synchronizing a local drive with its cloud remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    UpToDate,
    Updated,
    ResolvedConflicts(Vec<String>),
}

/// Raw stdout/stderr result of a single Git invocation.
struct GitOutput {
    success: bool,
    stdout: Vec<u8>,
    stderr: String,
}

/// Asynchronous Git storage engine invoking the system `git` binary with array arguments only.
#[derive(Debug, Clone, Default)]
pub struct GitEngine;

impl GitEngine {
    pub fn new() -> Self {
        Self
    }

    /// Verifies that the system `git` binary is installed and returns its version string.
    pub async fn check_git_installed(&self) -> Result<String> {
        let out = self
            .run_git(None, &["--version"], None, &AuthMethod::None, "check_git")
            .await?;
        if !out.success {
            return Err(GitDriveError::GitNotInstalled);
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Tests connectivity and credentials against a remote repository without cloning it.
    pub async fn test_connection(&self, remote_url: &str, auth: &AuthMethod) -> Result<String> {
        validate_remote_url(remote_url)?;
        let out = self
            .run_git(
                None,
                &["ls-remote", "--heads", remote_url],
                Some(remote_url),
                auth,
                "test_connection",
            )
            .await?;

        if !out.success {
            return Err(GitDriveError::from_git_stderr(
                "No se pudo conectar con la unidad",
                &out.stderr,
            ));
        }

        let stdout = String::from_utf8_lossy(&out.stdout);
        let default_branch = parse_default_branch_from_ls_remote(&stdout)
            .unwrap_or_else(|| "main".to_string());
        Ok(default_branch)
    }

    /// Clones a remote repository into `local_path` and returns its active branch name.
    pub async fn clone_drive(
        &self,
        remote_url: &str,
        local_path: &Path,
        auth: &AuthMethod,
    ) -> Result<String> {
        validate_remote_url(remote_url)?;
        if let Some(parent) = local_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let dest_str = local_path.to_string_lossy().to_string();
        let out = self
            .run_git(
                None,
                &["clone", "--", remote_url, &dest_str],
                Some(remote_url),
                auth,
                "clone_drive",
            )
            .await?;

        if !out.success {
            return Err(GitDriveError::from_git_stderr(
                "No se pudo descargar la unidad inicial",
                &out.stderr,
            ));
        }

        self.ensure_local_identity(local_path).await?;
        let branch = self.detect_current_branch(local_path).await?;
        Ok(branch)
    }

    /// Ensures the local repository has a fallback commit identity so auto-saves never fail
    /// on machines where the user has never configured Git globally.
    pub async fn ensure_local_identity(&self, repo_path: &Path) -> Result<()> {
        let name_out = self
            .run_git(
                Some(repo_path),
                &["config", "user.name"],
                None,
                &AuthMethod::None,
                "check_user_name",
            )
            .await?;

        if !name_out.success || String::from_utf8_lossy(&name_out.stdout).trim().is_empty() {
            let _ = self
                .run_git(
                    Some(repo_path),
                    &["config", "user.name", "GitDrive User"],
                    None,
                    &AuthMethod::None,
                    "set_user_name",
                )
                .await?;
        }

        let email_out = self
            .run_git(
                Some(repo_path),
                &["config", "user.email"],
                None,
                &AuthMethod::None,
                "check_user_email",
            )
            .await?;

        if !email_out.success || String::from_utf8_lossy(&email_out.stdout).trim().is_empty() {
            let _ = self
                .run_git(
                    Some(repo_path),
                    &["config", "user.email", "gitdrive@local.invalid"],
                    None,
                    &AuthMethod::None,
                    "set_user_email",
                )
                .await?;
        }

        Ok(())
    }

    /// Detects the repository's current branch name, defaulting to `main`.
    pub async fn detect_current_branch(&self, repo_path: &Path) -> Result<String> {
        let out = self
            .run_git(
                Some(repo_path),
                &["symbolic-ref", "--short", "HEAD"],
                None,
                &AuthMethod::None,
                "detect_branch",
            )
            .await?;

        let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.success && !branch.is_empty() {
            Ok(branch)
        } else {
            Ok("main".to_string())
        }
    }

    /// Lists visible files and folders inside `rel_dir`, hiding `.git`, `.gitkeep`,
    /// `.gitattributes`, and `.gitdrive-trash`.
    pub fn list_entries(&self, repo_path: &Path, rel_dir: &str) -> Result<Vec<DriveEntry>> {
        let dir_abs = safe_resolve_path(repo_path, rel_dir)?;
        if !dir_abs.is_dir() {
            return Err(GitDriveError::NotFound(rel_dir.to_string()));
        }

        let canonical_root = repo_path.canonicalize()?;
        let mut entries = Vec::new();

        for item in fs::read_dir(&dir_abs)? {
            let item = item?;
            let file_name = item.file_name().to_string_lossy().to_string();
            if is_hidden_entry(&file_name) {
                continue;
            }

            let abs_path = item.path();
            let meta = match item.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let is_dir = meta.is_dir();
            let size_bytes = if is_dir { 0 } else { meta.len() };
            let modified_at = meta
                .modified()
                .ok()
                .map(system_time_to_utc)
                .unwrap_or_else(Utc::now);

            let rel_path = abs_path
                .strip_prefix(&canonical_root)
                .unwrap_or(&abs_path)
                .to_string_lossy()
                .replace('\\', "/");

            entries.push(DriveEntry {
                category: FileCategory::classify(&abs_path, is_dir),
                preview_kind: if is_dir {
                    PreviewKind::ExternalOnly
                } else {
                    PreviewKind::detect(&abs_path)
                },
                name: file_name,
                rel_path,
                abs_path,
                is_dir,
                size_bytes,
                modified_at,
            });
        }

        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        Ok(entries)
    }

    /// Recursively lists all visible entries across the whole drive (for instant global search
    /// and SQLite metadata caching).
    pub fn list_all_entries(&self, repo_path: &Path) -> Result<Vec<DriveEntry>> {
        let canonical_root = repo_path.canonicalize()?;
        let mut entries = Vec::new();

        let walker = WalkDir::new(&canonical_root).into_iter().filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !is_hidden_entry(&name)
        });

        for item in walker.filter_map(std::result::Result::ok) {
            if item.depth() == 0 {
                continue;
            }
            let abs_path = item.path().to_path_buf();
            let file_name = item.file_name().to_string_lossy().to_string();
            let meta = match item.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let is_dir = meta.is_dir();
            let size_bytes = if is_dir { 0 } else { meta.len() };
            let modified_at = meta
                .modified()
                .ok()
                .map(system_time_to_utc)
                .unwrap_or_else(Utc::now);

            let rel_path = abs_path
                .strip_prefix(&canonical_root)
                .unwrap_or(&abs_path)
                .to_string_lossy()
                .replace('\\', "/");

            entries.push(DriveEntry {
                category: FileCategory::classify(&abs_path, is_dir),
                preview_kind: if is_dir {
                    PreviewKind::ExternalOnly
                } else {
                    PreviewKind::detect(&abs_path)
                },
                name: file_name,
                rel_path,
                abs_path,
                is_dir,
                size_bytes,
                modified_at,
            });
        }

        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        Ok(entries)
    }

    /// Lists all visible folder relative paths (including `""` for the root) for the Move dialog.
    pub fn list_all_folders(&self, repo_path: &Path) -> Result<Vec<String>> {
        let mut folders = vec![String::new()];
        for entry in self.list_all_entries(repo_path)? {
            if entry.is_dir {
                folders.push(entry.rel_path);
            }
        }
        folders.sort();
        Ok(folders)
    }

    /// Creates a new folder with an internal `.gitkeep` file so Git tracks empty directories.
    pub fn create_folder(
        &self,
        repo_path: &Path,
        parent_rel: &str,
        folder_name: &str,
    ) -> Result<String> {
        validate_entry_name(folder_name)?;
        let parent_norm = normalize_rel_path(parent_rel)?;
        let new_rel = if parent_norm.is_empty() {
            folder_name.to_string()
        } else {
            format!("{parent_norm}/{folder_name}")
        };

        let folder_abs = safe_resolve_path(repo_path, &new_rel)?;
        if folder_abs.exists() {
            return Err(GitDriveError::AlreadyExists(folder_name.to_string()));
        }

        fs::create_dir_all(&folder_abs)?;
        fs::write(folder_abs.join(GITKEEP_NAME), b"")?;

        info!(repo = %repo_path.display(), folder = %new_rel, "created folder with .gitkeep");
        Ok(new_rel)
    }

    /// Imports files or entire folders from the user's filesystem into `target_rel_dir`.
    pub fn import_paths(
        &self,
        repo_path: &Path,
        target_rel_dir: &str,
        sources: &[PathBuf],
    ) -> Result<Vec<String>> {
        let target_dir_abs = safe_resolve_path(repo_path, target_rel_dir)?;
        if !target_dir_abs.is_dir() {
            return Err(GitDriveError::NotFound(target_rel_dir.to_string()));
        }

        let canonical_root = repo_path.canonicalize()?;
        let mut imported = Vec::new();

        for source in sources {
            if !source.exists() {
                continue;
            }
            let raw_name = source
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| GitDriveError::InvalidName(source.display().to_string()))?;

            if is_hidden_entry(raw_name) {
                continue;
            }

            let dest_abs = deduplicate_path(&target_dir_abs, raw_name);
            if source.is_file() {
                fs::copy(source, &dest_abs)?;
            } else if source.is_dir() {
                copy_dir_recursive(source, &dest_abs)?;
            }

            let rel = dest_abs
                .strip_prefix(&canonical_root)
                .unwrap_or(&dest_abs)
                .to_string_lossy()
                .replace('\\', "/");
            imported.push(rel);
        }

        info!(
            repo = %repo_path.display(),
            target = %target_rel_dir,
            count = imported.len(),
            "imported paths into drive"
        );
        Ok(imported)
    }

    /// Renames a file or folder inside the same parent directory.
    pub fn rename_entry(
        &self,
        repo_path: &Path,
        rel_path: &str,
        new_name: &str,
    ) -> Result<String> {
        validate_entry_name(new_name)?;
        let norm_rel = normalize_rel_path(rel_path)?;
        if norm_rel.is_empty() {
            return Err(GitDriveError::PathTraversal);
        }

        let source_abs = safe_resolve_path(repo_path, &norm_rel)?;
        if !source_abs.exists() {
            return Err(GitDriveError::NotFound(norm_rel));
        }

        let new_rel = match norm_rel.rsplit_once('/') {
            Some((parent, _)) => format!("{parent}/{new_name}"),
            None => new_name.to_string(),
        };
        let dest_abs = safe_resolve_path(repo_path, &new_rel)?;
        if dest_abs.exists() {
            return Err(GitDriveError::AlreadyExists(new_name.to_string()));
        }

        fs::rename(&source_abs, &dest_abs)?;
        info!(repo = %repo_path.display(), from = %rel_path, to = %new_rel, "renamed entry");
        Ok(new_rel)
    }

    /// Moves a file or folder into `target_dir_rel`.
    pub fn move_entry(
        &self,
        repo_path: &Path,
        rel_path: &str,
        target_dir_rel: &str,
    ) -> Result<String> {
        let src_norm = normalize_rel_path(rel_path)?;
        let dst_dir_norm = normalize_rel_path(target_dir_rel)?;
        if src_norm.is_empty() {
            return Err(GitDriveError::PathTraversal);
        }

        // Prevent moving a folder into itself or one of its descendants
        if dst_dir_norm == src_norm || dst_dir_norm.starts_with(&format!("{src_norm}/")) {
            return Err(GitDriveError::InvalidName(
                "No puedes mover una carpeta dentro de sí misma".to_string(),
            ));
        }

        let source_abs = safe_resolve_path(repo_path, &src_norm)?;
        let target_dir_abs = safe_resolve_path(repo_path, &dst_dir_norm)?;
        if !source_abs.exists() {
            return Err(GitDriveError::NotFound(src_norm));
        }
        if !target_dir_abs.is_dir() {
            return Err(GitDriveError::NotFound(dst_dir_norm));
        }

        let name = source_abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(GitDriveError::PathTraversal)?;

        let new_rel = if dst_dir_norm.is_empty() {
            name.to_string()
        } else {
            format!("{dst_dir_norm}/{name}")
        };

        let dest_abs = safe_resolve_path(repo_path, &new_rel)?;
        if dest_abs == source_abs {
            return Ok(new_rel);
        }
        if dest_abs.exists() {
            return Err(GitDriveError::AlreadyExists(name.to_string()));
        }

        fs::rename(&source_abs, &dest_abs)?;
        info!(repo = %repo_path.display(), from = %src_norm, to = %new_rel, "moved entry");
        Ok(new_rel)
    }

    /// Stages all changes and creates a clean commit if the working tree has modifications.
    /// Returns `true` if a new commit was created.
    pub async fn commit_pending_changes(&self, repo_path: &Path, message: &str) -> Result<bool> {
        self.ensure_local_identity(repo_path).await?;

        let add_out = self
            .run_git(
                Some(repo_path),
                &["add", "-A"],
                None,
                &AuthMethod::None,
                "stage_all",
            )
            .await?;
        if !add_out.success {
            return Err(GitDriveError::from_git_stderr(
                "No se pudieron preparar los cambios",
                &add_out.stderr,
            ));
        }

        let status_out = self
            .run_git(
                Some(repo_path),
                &["status", "--porcelain"],
                None,
                &AuthMethod::None,
                "status_check",
            )
            .await?;

        if String::from_utf8_lossy(&status_out.stdout).trim().is_empty() {
            return Ok(false);
        }

        let commit_out = self
            .run_git(
                Some(repo_path),
                &["commit", "-m", message],
                None,
                &AuthMethod::None,
                "commit",
            )
            .await?;

        if !commit_out.success {
            return Err(GitDriveError::from_git_stderr(
                "No se pudo guardar el historial local",
                &commit_out.stderr,
            ));
        }

        Ok(true)
    }

    /// Commits pending local changes and pushes them to the remote.
    /// If the remote is ahead, automatically syncs (with automatic conflict resolution) and retries.
    pub async fn commit_and_push(
        &self,
        repo_path: &Path,
        remote_url: &str,
        branch: &str,
        auth: &AuthMethod,
        message: &str,
    ) -> Result<SyncOutcome> {
        self.commit_pending_changes(repo_path, message).await?;

        let push_out = self
            .run_git(
                Some(repo_path),
                &["push", "-u", "origin", branch],
                Some(remote_url),
                auth,
                "push",
            )
            .await?;

        if push_out.success {
            return Ok(SyncOutcome::Updated);
        }

        let lower = push_out.stderr.to_lowercase();
        if lower.contains("rejected")
            || lower.contains("non-fast-forward")
            || lower.contains("fetch first")
        {
            info!(repo = %repo_path.display(), "remote ahead on push, running automatic sync");
            return self
                .sync_with_remote(repo_path, remote_url, branch, auth)
                .await;
        }

        Err(GitDriveError::from_git_stderr(
            "No se pudo subir los cambios a la nube",
            &push_out.stderr,
        ))
    }

    /// Fetches from the remote and safely integrates changes.
    /// Any conflicting file is resolved automatically by preserving BOTH versions:
    /// the cloud version stays at the original name and the local version is saved as
    /// `nombre (copia en conflicto).ext`.
    pub async fn sync_with_remote(
        &self,
        repo_path: &Path,
        remote_url: &str,
        branch: &str,
        auth: &AuthMethod,
    ) -> Result<SyncOutcome> {
        self.commit_pending_changes(repo_path, "Guardado automático antes de sincronizar")
            .await?;

        let fetch_out = self
            .run_git(
                Some(repo_path),
                &["fetch", "origin"],
                Some(remote_url),
                auth,
                "fetch",
            )
            .await?;

        if !fetch_out.success {
            return Err(GitDriveError::from_git_stderr(
                "No se pudo comprobar novedades en la nube",
                &fetch_out.stderr,
            ));
        }

        let remote_ref = format!("refs/remotes/origin/{branch}");
        let remote_exists = self
            .run_git(
                Some(repo_path),
                &["rev-parse", "--verify", &remote_ref],
                None,
                &AuthMethod::None,
                "verify_remote_ref",
            )
            .await?
            .success;

        let local_head_exists = self
            .run_git(
                Some(repo_path),
                &["rev-parse", "--verify", "HEAD"],
                None,
                &AuthMethod::None,
                "verify_local_head",
            )
            .await?
            .success;

        if !remote_exists {
            if local_head_exists {
                let push_out = self
                    .run_git(
                        Some(repo_path),
                        &["push", "-u", "origin", branch],
                        Some(remote_url),
                        auth,
                        "push_initial_branch",
                    )
                    .await?;
                if !push_out.success {
                    return Err(GitDriveError::from_git_stderr(
                        "No se pudo subir la unidad",
                        &push_out.stderr,
                    ));
                }
                return Ok(SyncOutcome::Updated);
            }
            return Ok(SyncOutcome::UpToDate);
        }

        if !local_head_exists {
            let checkout_out = self
                .run_git(
                    Some(repo_path),
                    &["checkout", "-b", branch, &format!("origin/{branch}")],
                    None,
                    &AuthMethod::None,
                    "checkout_remote_branch",
                )
                .await?;
            if !checkout_out.success {
                return Err(GitDriveError::from_git_stderr(
                    "No se pudo inicializar el contenido de la unidad",
                    &checkout_out.stderr,
                ));
            }
            return Ok(SyncOutcome::Updated);
        }

        let before_head = self.head_oid(repo_path).await;
        let merge_target = format!("origin/{branch}");
        let merge_out = self
            .run_git(
                Some(repo_path),
                &["merge", "--no-edit", &merge_target],
                None,
                &AuthMethod::None,
                "merge_remote",
            )
            .await?;

        let outcome = if merge_out.success {
            let after_head = self.head_oid(repo_path).await;
            if before_head != after_head {
                SyncOutcome::Updated
            } else {
                SyncOutcome::UpToDate
            }
        } else {
            let conflict_copies = self.resolve_merge_conflicts_keeping_both(repo_path).await?;
            SyncOutcome::ResolvedConflicts(conflict_copies)
        };

        // Ensure any local or resolved commits are pushed back to the cloud
        let push_out = self
            .run_git(
                Some(repo_path),
                &["push", "-u", "origin", branch],
                Some(remote_url),
                auth,
                "push_after_sync",
            )
            .await?;

        if !push_out.success {
            return Err(GitDriveError::from_git_stderr(
                "No se pudo subir los cambios sincronizados",
                &push_out.stderr,
            ));
        }

        Ok(outcome)
    }

    async fn resolve_merge_conflicts_keeping_both(&self, repo_path: &Path) -> Result<Vec<String>> {
        let list_out = self
            .run_git(
                Some(repo_path),
                &["diff", "--name-only", "--diff-filter=U"],
                None,
                &AuthMethod::None,
                "list_conflicts",
            )
            .await?;

        let conflicted: Vec<String> = String::from_utf8_lossy(&list_out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        if conflicted.is_empty() {
            // Abort broken merge cleanly if it failed for a non-conflict reason
            let _ = self
                .run_git(
                    Some(repo_path),
                    &["merge", "--abort"],
                    None,
                    &AuthMethod::None,
                    "merge_abort",
                )
                .await;
            return Err(GitDriveError::SyncOperation(
                "No se pudieron combinar los cambios de la nube automáticamente.".to_string(),
            ));
        }

        let canonical_root = repo_path.canonicalize()?;
        let mut created_copies = Vec::new();

        for rel_path in &conflicted {
            let our_spec = format!(":2:{rel_path}");
            let their_spec = format!(":3:{rel_path}");

            let our_bytes = self
                .run_git(
                    Some(repo_path),
                    &["show", &our_spec],
                    None,
                    &AuthMethod::None,
                    "read_conflict_ours",
                )
                .await?;
            let their_bytes = self
                .run_git(
                    Some(repo_path),
                    &["show", &their_spec],
                    None,
                    &AuthMethod::None,
                    "read_conflict_theirs",
                )
                .await?;

            let target_abs = safe_resolve_path(repo_path, rel_path)?;
            if let Some(parent) = target_abs.parent() {
                fs::create_dir_all(parent)?;
            }

            if our_bytes.success && their_bytes.success {
                // Keep remote version at the original path and save local version as a conflict copy
                fs::write(&target_abs, &their_bytes.stdout)?;
                let copy_abs = build_conflict_copy_path(&target_abs);
                fs::write(&copy_abs, &our_bytes.stdout)?;

                let copy_rel = copy_abs
                    .strip_prefix(&canonical_root)
                    .unwrap_or(&copy_abs)
                    .to_string_lossy()
                    .replace('\\', "/");

                let _ = self
                    .run_git(
                        Some(repo_path),
                        &["add", "--", rel_path, &copy_rel],
                        None,
                        &AuthMethod::None,
                        "stage_conflict_pair",
                    )
                    .await?;
                created_copies.push(copy_rel);
            } else if our_bytes.success {
                // Local modified vs remote deleted -> keep local version safely
                fs::write(&target_abs, &our_bytes.stdout)?;
                let _ = self
                    .run_git(
                        Some(repo_path),
                        &["add", "--", rel_path],
                        None,
                        &AuthMethod::None,
                        "stage_conflict_ours",
                    )
                    .await?;
                created_copies.push(rel_path.clone());
            } else if their_bytes.success {
                // Local deleted vs remote modified -> keep remote version safely
                fs::write(&target_abs, &their_bytes.stdout)?;
                let _ = self
                    .run_git(
                        Some(repo_path),
                        &["add", "--", rel_path],
                        None,
                        &AuthMethod::None,
                        "stage_conflict_theirs",
                    )
                    .await?;
                created_copies.push(rel_path.clone());
            }
        }

        self.ensure_local_identity(repo_path).await?;
        let commit_out = self
            .run_git(
                Some(repo_path),
                &[
                    "commit",
                    "--no-edit",
                    "-m",
                    "Sincronización automática: se conservaron copias de archivos en conflicto",
                ],
                None,
                &AuthMethod::None,
                "commit_conflict_resolution",
            )
            .await?;

        if !commit_out.success {
            return Err(GitDriveError::from_git_stderr(
                "No se pudo guardar la resolución automática de conflictos",
                &commit_out.stderr,
            ));
        }

        info!(
            repo = %repo_path.display(),
            conflict_count = created_copies.len(),
            "automatically resolved conflicts keeping both versions"
        );
        Ok(created_copies)
    }

    /// Returns human-friendly version history entries for a specific file.
    pub async fn file_history(
        &self,
        repo_path: &Path,
        rel_path: &str,
        limit: usize,
    ) -> Result<Vec<FileVersion>> {
        let norm_rel = normalize_rel_path(rel_path)?;
        if norm_rel.is_empty() {
            return Ok(Vec::new());
        }

        let limit_str = limit.clamp(1, 200).to_string();
        let out = self
            .run_git(
                Some(repo_path),
                &[
                    "log",
                    "-n",
                    &limit_str,
                    "--follow",
                    "--format=%H%x1f%aI%x1f%an%x1f%s",
                    "--",
                    &norm_rel,
                ],
                None,
                &AuthMethod::None,
                "file_history",
            )
            .await?;

        if !out.success {
            return Ok(Vec::new());
        }

        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut versions = Vec::new();

        for line in stdout.lines() {
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 4 {
                continue;
            }
            let snapshot_id = parts[0].trim().to_string();
            let timestamp = DateTime::parse_from_rfc3339(parts[1].trim())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let author = parts[2].trim().to_string();
            let raw_summary = parts[3].trim();
            let summary = if raw_summary.is_empty() {
                "Versión guardada".to_string()
            } else {
                raw_summary.to_string()
            };

            versions.push(FileVersion {
                snapshot_id,
                timestamp,
                summary,
                author,
            });
        }

        Ok(versions)
    }

    /// Restores a previous version of a file safely using its opaque `snapshot_id`.
    pub async fn restore_file_version(
        &self,
        repo_path: &Path,
        rel_path: &str,
        snapshot_id: &str,
    ) -> Result<()> {
        if !(7..=64).contains(&snapshot_id.len())
            || !snapshot_id.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Err(GitDriveError::InvalidName(
                "Identificador de versión inválido".to_string(),
            ));
        }

        let norm_rel = normalize_rel_path(rel_path)?;
        let target_abs = safe_resolve_path(repo_path, &norm_rel)?;
        let spec = format!("{snapshot_id}:{norm_rel}");

        let out = self
            .run_git(
                Some(repo_path),
                &["show", &spec],
                None,
                &AuthMethod::None,
                "restore_file_version",
            )
            .await?;

        if !out.success {
            return Err(GitDriveError::NotFound(
                "No se pudo recuperar esa versión anterior del archivo".to_string(),
            ));
        }

        if let Some(parent) = target_abs.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target_abs, &out.stdout)?;
        info!(repo = %repo_path.display(), file = %norm_rel, "restored file version");
        Ok(())
    }

    async fn head_oid(&self, repo_path: &Path) -> Option<String> {
        let out = self
            .run_git(
                Some(repo_path),
                &["rev-parse", "HEAD"],
                None,
                &AuthMethod::None,
                "head_oid",
            )
            .await
            .ok()?;
        if out.success {
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            None
        }
    }

    async fn run_git(
        &self,
        cwd: Option<&Path>,
        args: &[&str],
        remote_url: Option<&str>,
        auth: &AuthMethod,
        operation: &str,
    ) -> Result<GitOutput> {
        let started = Instant::now();
        let mut cmd = Command::new(resolve_git_binary());

        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        cmd.args(args);
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("LC_ALL", "C");

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        apply_auth_env(&mut cmd, remote_url, auth)?;

        let output = cmd.output().await.map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                GitDriveError::GitNotInstalled
            } else {
                GitDriveError::Io(err)
            }
        })?;

        let duration_ms = started.elapsed().as_millis() as u64;
        let repo_label = cwd
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<global>".to_string());
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        if output.status.success() {
            debug!(
                operation,
                repo = %repo_label,
                duration_ms,
                "git command succeeded"
            );
        } else {
            warn!(
                operation,
                repo = %repo_label,
                duration_ms,
                exit_code = ?output.status.code(),
                "git command returned non-zero status"
            );
        }

        Ok(GitOutput {
            success: output.status.success(),
            stdout: output.stdout,
            stderr,
        })
    }
}

fn validate_remote_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return Err(GitDriveError::InvalidName(
            "La dirección de la unidad no es válida".to_string(),
        ));
    }
    Ok(())
}

/// Injects credentials strictly via process environment variables (`GIT_CONFIG_COUNT`),
/// never writing secrets into `.git/config`, disk files, or CLI arguments.
fn apply_auth_env(
    cmd: &mut Command,
    remote_url: Option<&str>,
    auth: &AuthMethod,
) -> Result<()> {
    match auth {
        AuthMethod::None => Ok(()),
        AuthMethod::PersonalAccessToken { username, token } => {
            let provider = remote_url
                .map(ProviderKind::detect_from_url)
                .unwrap_or(ProviderKind::Generic);
            let user = username
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| provider.default_token_username());

            let raw_pair = format!("{user}:{}", token.as_str());
            let encoded = BASE64.encode(raw_pair.as_bytes());
            let header = format!("Authorization: Basic {encoded}");

            cmd.env("GIT_CONFIG_COUNT", "2");
            cmd.env("GIT_CONFIG_KEY_0", "http.extraHeader");
            cmd.env("GIT_CONFIG_VALUE_0", header);
            cmd.env("GIT_CONFIG_KEY_1", "credential.helper");
            cmd.env("GIT_CONFIG_VALUE_1", "");
            Ok(())
        }
        AuthMethod::SshKey { key_path } => {
            if !key_path.exists() {
                return Err(GitDriveError::NotFound(format!(
                    "Clave SSH no encontrada: {}",
                    key_path.display()
                )));
            }
            let canonical = key_path.canonicalize()?;
            let path_str = canonical.to_string_lossy().replace('\\', "/");

            // Reject shell metacharacters in SSH key path to prevent command injection
            if path_str
                .chars()
                .any(|c| matches!(c, '\0' | '\n' | '\r' | '\'' | '"' | '`' | '$' | ';' | '|' | '&'))
            {
                return Err(GitDriveError::InvalidName(
                    "La ruta de la clave SSH contiene caracteres no permitidos".to_string(),
                ));
            }

            let ssh_cmd = format!(
                "ssh -i '{path_str}' -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new"
            );
            cmd.env("GIT_CONFIG_COUNT", "1");
            cmd.env("GIT_CONFIG_KEY_0", "core.sshCommand");
            cmd.env("GIT_CONFIG_VALUE_0", ssh_cmd);
            Ok(())
        }
    }
}

fn parse_default_branch_from_ls_remote(stdout: &str) -> Option<String> {
    let mut first_branch = None;
    for line in stdout.lines() {
        let Some((_, ref_name)) = line.split_once('\t') else {
            continue;
        };
        if let Some(branch) = ref_name.strip_prefix("refs/heads/") {
            if branch == "main" || branch == "master" {
                return Some(branch.to_string());
            }
            if first_branch.is_none() {
                first_branch = Some(branch.to_string());
            }
        }
    }
    first_branch
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    let mut has_visible_children = false;

    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if is_hidden_entry(&name) {
            continue;
        }
        has_visible_children = true;
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if src_path.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }

    if !has_visible_children {
        fs::write(dst.join(GITKEEP_NAME), b"")?;
    }
    Ok(())
}

fn system_time_to_utc(time: SystemTime) -> DateTime<Utc> {
    DateTime::<Utc>::from(time)
}
