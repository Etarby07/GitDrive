# GitDrive

**GitDrive** es un gestor de archivos en la nube nativo, ligero y multiplataforma (Windows y Linux) al estilo Google Drive, construido íntegramente en **Rust** con **GPUI** (`gpui.rs`), que utiliza repositorios Git como motor de almacenamiento completamente invisible.

Guarda, organiza y sincroniza wallpapers, dotfiles, configuraciones, documentos y recursos de forma visual y rápida, sin ver nunca comandos ni jerga de Git.

---

## Características principales

- **Interfaz nativa ultrarrápida (sin WebView ni Electron):** Renderizado por GPU con [GPUI](https://gpui.rs), iconos vectoriales **Lucide** embebidos en el binario y modo oscuro/claro inspirado en Linear, Raycast y Google Drive.
- **Unidades multi-proveedor:** Conecta uno o varios espacios en **GitHub, GitLab, Gitea, Forgejo, Bitbucket** o cualquier servidor privado como si fueran discos en la barra lateral, con prueba de conexión guiada.
- **Experiencia de gestor en la nube:**
  - Vista en **cuadrícula** (con miniaturas reales para imágenes y wallpapers) y vista en **lista detallada**.
  - Navegación por *breadcrumbs*, buscador instantáneo y filtros por categoría (*Imágenes*, *Código y Config*, *Documentos*, *Otros*).
  - **Drag & Drop** directo desde el explorador de archivos del sistema o selector nativo de archivos y carpetas.
  - Descarga directa de archivos y exportación automática de carpetas completas en `.zip`.
  - Carpetas vacías soportadas de forma transparente y **papelera de recuperación** integrada.
- **Vista previa integrada e historial de versiones:**
  - Visor nativo para imágenes, texto plano, archivos de configuración y Markdown.
  - Botón *Abrir con aplicación del sistema* para PDF, vídeo, audio y binarios.
  - Pestaña **Historial de versiones** por archivo con fecha/hora legible y restauración en un clic.
- **Sincronización automática y segura:**
  - Cola asíncrona por unidad (`tokio::sync::mpsc`) para evitar colisiones al subir muchos archivos.
  - Resolución automática de conflictos conservando ambas versiones (`archivo (copia en conflicto).ext`) sin mostrar errores técnicos.
  - Detección de archivos >95 MB con activación guiada de **Git LFS** si está instalado.
- **Seguridad desde el diseño:**
  - Credenciales (tokens y claves SSH) cifradas en reposo con **AES-256-GCM** y clave maestra protegida en el llavero del sistema operativo (`keyring`).
  - Prevención estricta de *Path Traversal* y *Command Injection* (invocación directa por array de argumentos, sin shell).

---

## Requisitos

Para ejecutar el binario ya compilado **no necesitas tener Rust instalado**. Solo necesitas:

- **[Git](https://git-scm.com/)** instalado en el sistema.
- *(Opcional)* **[Git LFS](https://git-lfs.com/)** si deseas subir archivos mayores de 95 MB (vídeos, backups, assets pesados).

---

## Descargar ejecutable (Windows y Linux)

1. Ve a la sección **[Releases](../../releases)** de este repositorio.
2. Descarga el binario correspondiente a tu sistema:
   - **Windows:** `gitdrive-windows-x86_64.exe` (o `gitdrive-windows-x86_64.zip`). Ejecútalo directamente.
   - **Linux:** `gitdrive-linux-x86_64` (o `gitdrive-linux-x86_64.tar.gz`). Dale permisos de ejecución con `chmod +x gitdrive-linux-x86_64` y ejecútalo.

---

## Compilar desde el código fuente

### Prerrequisitos

- Rust estable (`rustup` con edición 2024).
- En **Linux** (Ubuntu/Debian), instala las librerías gráficas de GPUI:

```bash
sudo apt-get update && sudo apt-get install -y \
  pkg-config libxkbcommon-dev libxkbcommon-x11-dev \
  libvulkan-dev libwayland-dev libxcb1-dev libxcb-xkb-dev \
  libfontconfig1-dev libssl-dev libasound2-dev libzstd-dev
```

### Compilar y ejecutar

```bash
cargo run --release
```

### Ejecutar tests y análisis estático

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

---

## Arquitectura del proyecto

```text
src/
├── main.rs            # Inicialización de logging (tracing), Tokio, SQLite y ventana GPUI
├── lib.rs             # Raíz de librería (#![deny(clippy::unwrap_used, clippy::expect_used)])
├── domain.rs          # Tipos de dominio estrictos (SyncState, AuthMethod, DriveEntry, ...)
├── error.rs           # Errores tipados con thiserror y traducción humana de errores de Git
├── assets.rs          # Iconos SVG Lucide embebidos con rust-embed
├── crypto/            # Bóveda AES-256-GCM + llavero del sistema operativo (keyring)
├── storage/           # Persistencia SQLite (sqlx) con consultas parametrizadas
├── git/               # Motor Git asíncrono, guardián anti Path Traversal, papelera, ZIP y LFS
├── sync/              # Colas serializadas por unidad (mpsc) y sincronización periódica
└── ui/                # Interfaz nativa en GPUI 0.3 (tema, inputs, vistas, visor y modales)
```

---

## Licencia

MIT
