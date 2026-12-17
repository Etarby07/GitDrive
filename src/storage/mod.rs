use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tracing::{debug, info};
use uuid::Uuid;

use crate::crypto::SecretVault;
use crate::domain::{
    AppSettings, AuthKind, AuthMethod, DriveConfig, DriveEntry, FileCategory, PreviewKind,
    ProviderKind,
};
use crate::error::{GitDriveError, Result};

const SETTINGS_KEY: &str = "app_settings";

/// Local SQLite persistence layer using strictly parameterized queries.
#[derive(Clone)]
pub struct Storage {
    pool: SqlitePool,
}

impl Storage {
    /// Opens or creates the SQLite database at `db_path` and initializes the schema.
    pub async fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        let storage = Self { pool };
        storage.migrate().await?;
        info!(path = %db_path.display(), "SQLite storage initialized");
        Ok(storage)
    }

    /// Creates an isolated in-memory SQLite database (ideal for automated tests).
    pub async fn open_in_memory() -> Result<Self> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| GitDriveError::Storage(e.to_string()))?
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        let storage = Self { pool };
        storage.migrate().await?;
        Ok(storage)
    }

    async fn migrate(&self) -> Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS drives (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                provider TEXT NOT NULL,
                remote_url TEXT NOT NULL,
                branch TEXT NOT NULL,
                local_path TEXT NOT NULL,
                auth_kind TEXT NOT NULL,
                encrypted_auth TEXT NOT NULL,
                lfs_enabled INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                last_synced_at TEXT
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS entry_cache (
                drive_id TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                name TEXT NOT NULL,
                is_dir INTEGER NOT NULL,
                size_bytes INTEGER NOT NULL,
                modified_at TEXT NOT NULL,
                category TEXT NOT NULL,
                cached_at TEXT NOT NULL,
                PRIMARY KEY (drive_id, rel_path),
                FOREIGN KEY (drive_id) REFERENCES drives(id) ON DELETE CASCADE
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        Ok(())
    }

    pub async fn load_settings(&self) -> Result<AppSettings> {
        let row = sqlx::query("SELECT value FROM settings WHERE key = ?")
            .bind(SETTINGS_KEY)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        match row {
            Some(row) => {
                let raw: String = row
                    .try_get("value")
                    .map_err(|e| GitDriveError::Storage(e.to_string()))?;
                serde_json::from_str(&raw).map_err(|e| GitDriveError::Storage(e.to_string()))
            }
            None => Ok(AppSettings::default()),
        }
    }

    pub async fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(settings)
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(SETTINGS_KEY)
        .bind(json)
        .execute(&self.pool)
        .await
        .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        Ok(())
    }

    pub async fn save_drive(
        &self,
        drive: &DriveConfig,
        auth: &AuthMethod,
        vault: &SecretVault,
    ) -> Result<()> {
        let encrypted_auth = vault.encrypt_auth(auth)?;
        let last_synced = drive.last_synced_at.map(|dt| dt.to_rfc3339());

        sqlx::query(
            "INSERT INTO drives (
                id, name, provider, remote_url, branch, local_path,
                auth_kind, encrypted_auth, lfs_enabled, created_at, last_synced_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                provider = excluded.provider,
                remote_url = excluded.remote_url,
                branch = excluded.branch,
                local_path = excluded.local_path,
                auth_kind = excluded.auth_kind,
                encrypted_auth = excluded.encrypted_auth,
                lfs_enabled = excluded.lfs_enabled,
                last_synced_at = excluded.last_synced_at",
        )
        .bind(drive.id.to_string())
        .bind(&drive.name)
        .bind(drive.provider.as_db_str())
        .bind(&drive.remote_url)
        .bind(&drive.branch)
        .bind(drive.local_path.to_string_lossy().as_ref())
        .bind(drive.auth_kind.as_db_str())
        .bind(encrypted_auth)
        .bind(i64::from(drive.lfs_enabled))
        .bind(drive.created_at.to_rfc3339())
        .bind(last_synced)
        .execute(&self.pool)
        .await
        .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        debug!(drive_id = %drive.id, drive_name = %drive.name, "saved drive record");
        Ok(())
    }

    pub async fn list_drives(&self) -> Result<Vec<DriveConfig>> {
        let rows = sqlx::query(
            "SELECT id, name, provider, remote_url, branch, local_path,
                    auth_kind, lfs_enabled, created_at, last_synced_at
             FROM drives ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        let mut drives = Vec::with_capacity(rows.len());
        for row in rows {
            let id_raw: String = row
                .try_get("id")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let id = Uuid::parse_str(&id_raw)
                .map_err(|e| GitDriveError::Storage(format!("UUID inválido: {e}")))?;

            let created_raw: String = row
                .try_get("created_at")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let created_at = DateTime::parse_from_rfc3339(&created_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());

            let last_synced_raw: Option<String> = row
                .try_get("last_synced_at")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let last_synced_at = last_synced_raw.and_then(|s| {
                DateTime::parse_from_rfc3339(&s)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc))
            });

            let provider_raw: String = row
                .try_get("provider")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let auth_kind_raw: String = row
                .try_get("auth_kind")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let local_path_raw: String = row
                .try_get("local_path")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let lfs_int: i64 = row
                .try_get("lfs_enabled")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;

            drives.push(DriveConfig {
                id,
                name: row
                    .try_get("name")
                    .map_err(|e| GitDriveError::Storage(e.to_string()))?,
                provider: ProviderKind::from_db_str(&provider_raw),
                remote_url: row
                    .try_get("remote_url")
                    .map_err(|e| GitDriveError::Storage(e.to_string()))?,
                branch: row
                    .try_get("branch")
                    .map_err(|e| GitDriveError::Storage(e.to_string()))?,
                local_path: PathBuf::from(local_path_raw),
                auth_kind: AuthKind::from_db_str(&auth_kind_raw),
                lfs_enabled: lfs_int != 0,
                created_at,
                last_synced_at,
            });
        }

        Ok(drives)
    }

    pub async fn load_drive_auth(
        &self,
        drive_id: Uuid,
        vault: &SecretVault,
    ) -> Result<AuthMethod> {
        let row = sqlx::query("SELECT encrypted_auth FROM drives WHERE id = ?")
            .bind(drive_id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        match row {
            Some(row) => {
                let encrypted: String = row
                    .try_get("encrypted_auth")
                    .map_err(|e| GitDriveError::Storage(e.to_string()))?;
                vault.decrypt_auth(&encrypted)
            }
            None => Err(GitDriveError::NotFound(drive_id.to_string())),
        }
    }

    pub async fn update_drive_sync_timestamp(
        &self,
        drive_id: Uuid,
        synced_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query("UPDATE drives SET last_synced_at = ? WHERE id = ?")
            .bind(synced_at.to_rfc3339())
            .bind(drive_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;
        Ok(())
    }

    pub async fn set_drive_lfs_enabled(&self, drive_id: Uuid, enabled: bool) -> Result<()> {
        sqlx::query("UPDATE drives SET lfs_enabled = ? WHERE id = ?")
            .bind(i64::from(enabled))
            .bind(drive_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;
        Ok(())
    }

    pub async fn delete_drive(&self, drive_id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM drives WHERE id = ?")
            .bind(drive_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Replaces cached metadata for a drive inside a single transaction.
    pub async fn replace_entry_cache(
        &self,
        drive_id: Uuid,
        entries: &[DriveEntry],
    ) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        let drive_id_str = drive_id.to_string();
        sqlx::query("DELETE FROM entry_cache WHERE drive_id = ?")
            .bind(&drive_id_str)
            .execute(&mut *tx)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        let now = Utc::now().to_rfc3339();
        for entry in entries {
            sqlx::query(
                "INSERT INTO entry_cache (
                    drive_id, rel_path, name, is_dir, size_bytes, modified_at, category, cached_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&drive_id_str)
            .bind(&entry.rel_path)
            .bind(&entry.name)
            .bind(i64::from(entry.is_dir))
            .bind(entry.size_bytes as i64)
            .bind(entry.modified_at.to_rfc3339())
            .bind(entry.category.as_db_str())
            .bind(&now)
            .execute(&mut *tx)
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;
        }

        tx.commit()
            .await
            .map_err(|e| GitDriveError::Storage(e.to_string()))?;
        Ok(())
    }

    pub async fn load_cached_entries(
        &self,
        drive_id: Uuid,
        local_root: &Path,
    ) -> Result<Vec<DriveEntry>> {
        let rows = sqlx::query(
            "SELECT rel_path, name, is_dir, size_bytes, modified_at, category
             FROM entry_cache WHERE drive_id = ?
             ORDER BY is_dir DESC, LOWER(name) ASC",
        )
        .bind(drive_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| GitDriveError::Storage(e.to_string()))?;

        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let rel_path: String = row
                .try_get("rel_path")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let name: String = row
                .try_get("name")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let is_dir_int: i64 = row
                .try_get("is_dir")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let is_dir = is_dir_int != 0;
            let size_bytes: i64 = row
                .try_get("size_bytes")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let modified_raw: String = row
                .try_get("modified_at")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;
            let category_raw: String = row
                .try_get("category")
                .map_err(|e| GitDriveError::Storage(e.to_string()))?;

            let abs_path = local_root.join(&rel_path);
            let modified_at = DateTime::parse_from_rfc3339(&modified_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());

            entries.push(DriveEntry {
                name,
                rel_path,
                preview_kind: if is_dir {
                    PreviewKind::ExternalOnly
                } else {
                    PreviewKind::detect(&abs_path)
                },
                abs_path,
                is_dir,
                size_bytes: size_bytes.max(0) as u64,
                modified_at,
                category: FileCategory::from_db_str(&category_raw),
            });
        }

        Ok(entries)
    }
}
