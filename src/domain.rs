use std::fmt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Cloud provider automatically detected from a remote URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    GitHub,
    GitLab,
    Gitea,
    Forgejo,
    Bitbucket,
    Generic,
}

impl ProviderKind {
    pub fn detect_from_url(url: &str) -> Self {
        let lower = url.to_lowercase();
        if lower.contains("github.com") {
            Self::GitHub
        } else if lower.contains("gitlab.com") || lower.contains("gitlab.") {
            Self::GitLab
        } else if lower.contains("codeberg.org") || lower.contains("forgejo") {
            Self::Forgejo
        } else if lower.contains("gitea") {
            Self::Gitea
        } else if lower.contains("bitbucket.org") {
            Self::Bitbucket
        } else {
            Self::Generic
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea",
            Self::Forgejo => "Forgejo",
            Self::Bitbucket => "Bitbucket",
            Self::Generic => "Servidor privado",
        }
    }

    pub fn default_token_username(self) -> &'static str {
        match self {
            Self::GitHub => "x-access-token",
            Self::GitLab => "oauth2",
            Self::Bitbucket => "x-token-auth",
            Self::Gitea | Self::Forgejo | Self::Generic => "git",
        }
    }

    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Gitea => "gitea",
            Self::Forgejo => "forgejo",
            Self::Bitbucket => "bitbucket",
            Self::Generic => "generic",
        }
    }

    pub fn from_db_str(raw: &str) -> Self {
        match raw {
            "github" => Self::GitHub,
            "gitlab" => Self::GitLab,
            "gitea" => Self::Gitea,
            "forgejo" => Self::Forgejo,
            "bitbucket" => Self::Bitbucket,
            _ => Self::Generic,
        }
    }
}

/// Authentication kind persisted in non-sensitive metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    None,
    PersonalAccessToken,
    SshKey,
}

impl AuthKind {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::PersonalAccessToken => "pat",
            Self::SshKey => "ssh",
        }
    }

    pub fn from_db_str(raw: &str) -> Self {
        match raw {
            "pat" => Self::PersonalAccessToken,
            "ssh" => Self::SshKey,
            _ => Self::None,
        }
    }
}

/// Strictly typed authentication credentials. Never prints secrets in Debug logs.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthMethod {
    None,
    PersonalAccessToken {
        username: Option<String>,
        #[serde(with = "serde_zeroizing_string")]
        token: Zeroizing<String>,
    },
    SshKey {
        key_path: PathBuf,
    },
}

mod serde_zeroizing_string {
    use serde::{Deserialize, Deserializer, Serializer};
    use zeroize::Zeroizing;

    pub fn serialize<S>(value: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(value.as_str())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Zeroizing<String>, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(Zeroizing::new)
    }
}

impl AuthMethod {
    pub fn kind(&self) -> AuthKind {
        match self {
            Self::None => AuthKind::None,
            Self::PersonalAccessToken { .. } => AuthKind::PersonalAccessToken,
            Self::SshKey { .. } => AuthKind::SshKey,
        }
    }
}

impl fmt::Debug for AuthMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => write!(f, "AuthMethod::None"),
            Self::PersonalAccessToken { username, .. } => f
                .debug_struct("AuthMethod::PersonalAccessToken")
                .field("username", username)
                .field("token", &"[REDACTED]")
                .finish(),
            Self::SshKey { key_path } => f
                .debug_struct("AuthMethod::SshKey")
                .field("key_path", key_path)
                .finish(),
        }
    }
}

/// Explicit synchronization state so invalid UI states cannot exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncState {
    Synced { last_synced: Option<DateTime<Utc>> },
    Syncing { detail: String },
    Uploading { pending_count: usize },
    Offline { reason: String },
    Error { message: String },
}

impl SyncState {
    pub fn status_label(&self) -> String {
        match self {
            Self::Synced { .. } => "Sincronizado".to_string(),
            Self::Syncing { detail } => detail.clone(),
            Self::Uploading { pending_count } if *pending_count > 1 => {
                format!("Guardando {pending_count} cambios en la nube...")
            }
            Self::Uploading { .. } => "Guardando en la nube...".to_string(),
            Self::Offline { .. } => "Sin conexión".to_string(),
            Self::Error { .. } => "Error de conexión".to_string(),
        }
    }
}

/// Connected drive configuration.
#[derive(Debug, Clone)]
pub struct DriveConfig {
    pub id: Uuid,
    pub name: String,
    pub provider: ProviderKind,
    pub remote_url: String,
    pub branch: String,
    pub local_path: PathBuf,
    pub auth_kind: AuthKind,
    pub lfs_enabled: bool,
    pub created_at: DateTime<Utc>,
    pub last_synced_at: Option<DateTime<Utc>>,
}

/// User-facing category filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    All,
    Images,
    CodeAndConfig,
    Documents,
    Other,
}

impl FileCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Todos",
            Self::Images => "Imágenes",
            Self::CodeAndConfig => "Código y Config",
            Self::Documents => "Documentos",
            Self::Other => "Otros",
        }
    }

    pub fn classify(path: &Path, is_dir: bool) -> Self {
        if is_dir {
            return Self::Other;
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_lowercase();

        if matches!(
            file_name.as_str(),
            "dockerfile"
                | "makefile"
                | "justfile"
                | "cargo.lock"
                | ".bashrc"
                | ".zshrc"
                | ".vimrc"
                | ".tmux.conf"
                | ".gitconfig"
                | ".editorconfig"
                | ".env.example"
        ) {
            return Self::CodeAndConfig;
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_lowercase();

        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "avif" | "svg" => {
                Self::Images
            }
            "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "h" | "cpp" | "hpp"
            | "java" | "kt" | "swift" | "cs" | "rb" | "php" | "lua" | "vim" | "sh" | "bash"
            | "zsh" | "fish" | "ps1" | "bat" | "cmd" | "toml" | "yaml" | "yml" | "json"
            | "jsonc" | "ini" | "conf" | "cfg" | "nix" | "css" | "scss" | "html" | "xml"
            | "sql" | "graphql" | "proto" | "env" | "properties" => Self::CodeAndConfig,
            "md" | "markdown" | "txt" | "pdf" | "doc" | "docx" | "odt" | "rtf" | "csv"
            | "tsv" | "xlsx" | "xls" | "pptx" | "ppt" | "epub" | "org" | "rst" => {
                Self::Documents
            }
            _ => Self::Other,
        }
    }

    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Images => "images",
            Self::CodeAndConfig => "code_config",
            Self::Documents => "documents",
            Self::Other => "other",
        }
    }

    pub fn from_db_str(raw: &str) -> Self {
        match raw {
            "images" => Self::Images,
            "code_config" => Self::CodeAndConfig,
            "documents" => Self::Documents,
            "all" => Self::All,
            _ => Self::Other,
        }
    }
}

/// How the integrated previewer should display a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Markdown,
    Text,
    ExternalOnly,
}

impl PreviewKind {
    pub fn detect(path: &Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_lowercase();

        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" => Self::Image,
            "md" | "markdown" => Self::Markdown,
            "txt" | "log" | "csv" | "tsv" | "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go"
            | "c" | "h" | "cpp" | "hpp" | "java" | "kt" | "swift" | "cs" | "rb" | "php"
            | "lua" | "vim" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" | "toml"
            | "yaml" | "yml" | "json" | "jsonc" | "ini" | "conf" | "cfg" | "nix" | "css"
            | "scss" | "html" | "xml" | "sql" | "svg" | "org" | "rst" | "properties" => {
                Self::Text
            }
            _ => {
                // Dotfiles without extension (e.g. .zshrc, .bashrc, Dockerfile)
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                if file_name.starts_with('.')
                    || matches!(
                        file_name.to_lowercase().as_str(),
                        "dockerfile" | "makefile" | "justfile" | "license" | "readme"
                    )
                {
                    Self::Text
                } else {
                    Self::ExternalOnly
                }
            }
        }
    }
}

/// A single visible item (folder or file) inside a drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveEntry {
    pub name: String,
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_at: DateTime<Utc>,
    pub category: FileCategory,
    pub preview_kind: PreviewKind,
}

/// Human-friendly version history entry for a file (no hashes shown in UI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVersion {
    /// Internal snapshot identifier used only for restoration.
    pub snapshot_id: String,
    pub timestamp: DateTime<Utc>,
    pub summary: String,
    pub author: String,
}

/// An item stored inside the hidden `.gitdrive-trash` directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrashItem {
    pub trash_id: String,
    pub original_rel_path: String,
    pub display_name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub deleted_at: DateTime<Utc>,
}

/// Warning returned when a user tries to upload files exceeding the safe cloud limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeFileWarning {
    pub source_path: PathBuf,
    pub file_name: String,
    pub size_bytes: u64,
    pub extension_pattern: String,
    pub provider: ProviderKind,
    pub lfs_installed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub theme: ThemeMode,
    pub view_mode: ViewMode,
    pub sync_interval_secs: u64,
    pub last_drive_id: Option<Uuid>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            view_mode: ViewMode::Grid,
            sync_interval_secs: 60,
            last_drive_id: None,
        }
    }
}

/// Formats byte sizes into clean human-readable labels (B, KB, MB, GB).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
