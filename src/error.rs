use thiserror::Error;

/// Unified domain error type for GitDrive.
/// Every variant produces a clear, human-friendly Spanish message with zero Git jargon.
#[derive(Debug, Error)]
pub enum GitDriveError {
    #[error("No se encontró Git instalado en este equipo. Instala Git desde https://git-scm.com y reinicia GitDrive.")]
    GitNotInstalled,

    #[error("No se pudo verificar tu acceso. Comprueba que el token o la clave SSH sean correctos y tengan permisos de escritura.")]
    AuthenticationFailed,

    #[error("No se encontró la unidad en esa dirección. Verifica la URL y que tengas permiso para acceder.")]
    RemoteNotFound,

    #[error("Sin conexión a internet o el servidor no responde. Tus cambios quedan guardados localmente y se subirán al recuperar la conexión.")]
    NetworkUnavailable,

    #[error("El archivo supera el límite permitido por el servidor (95 MB). Activa el soporte para archivos grandes e inténtalo de nuevo.")]
    FileTooLarge,

    #[error("La ruta indicada no es válida o apunta fuera de la unidad.")]
    PathTraversal,

    #[error("El nombre «{0}» no es válido. Evita barras, caracteres especiales o nombres reservados.")]
    InvalidName(String),

    #[error("Ya existe un elemento con el nombre «{0}» en esta carpeta.")]
    AlreadyExists(String),

    #[error("No se encontró el archivo o carpeta solicitado: {0}")]
    NotFound(String),

    #[error("No se pudo proteger o recuperar tus credenciales de forma segura: {0}")]
    Crypto(String),

    #[error("No se pudo acceder a la base de datos local: {0}")]
    Storage(String),

    #[error("No se pudo completar la operación con la nube: {0}")]
    SyncOperation(String),

    #[error("Error de lectura o escritura en disco: {0}")]
    Io(#[from] std::io::Error),

    #[error("No se pudo comprimir la carpeta para descargarla: {0}")]
    Zip(String),
}

pub type Result<T> = std::result::Result<T, GitDriveError>;

impl GitDriveError {
    /// Translates raw Git stderr output into a clear, actionable human message.
    pub fn from_git_stderr(action_context: &str, stderr: &str) -> Self {
        let lower = stderr.to_lowercase();

        if lower.contains("authentication failed")
            || lower.contains("could not read username")
            || lower.contains("could not read password")
            || lower.contains("permission denied (publickey)")
            || lower.contains("invalid username or password")
            || lower.contains("401")
            || lower.contains("403")
            || lower.contains("terminal prompts disabled")
            || lower.contains("access denied")
        {
            return Self::AuthenticationFailed;
        }

        if lower.contains("repository not found")
            || lower.contains("does not appear to be a git repository")
            || lower.contains("404")
        {
            return Self::RemoteNotFound;
        }

        if lower.contains("could not resolve host")
            || lower.contains("unable to access")
            || lower.contains("connection timed out")
            || lower.contains("connection refused")
            || lower.contains("network is unreachable")
            || lower.contains("failed to connect")
            || lower.contains("name or service not known")
        {
            return Self::NetworkUnavailable;
        }

        if lower.contains("exceeds github's file size limit")
            || lower.contains("large files detected")
            || lower.contains("file size limit")
        {
            return Self::FileTooLarge;
        }

        let summary = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("Error inesperado al sincronizar.");

        Self::SyncOperation(format!("{action_context}: {summary}"))
    }
}
