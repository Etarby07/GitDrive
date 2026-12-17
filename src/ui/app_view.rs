use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use gpui::{
    AnyElement, App, Context, Entity, ExternalPaths, FocusHandle, Focusable, IntoElement,
    ObjectFit, PathPromptOptions, SharedString, Styled, Window, div, img, prelude::*, px,
};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::oneshot;
use tracing::{error, info, warn};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::SecretVault;
use crate::domain::{
    AppSettings, AuthKind, AuthMethod, DriveConfig, DriveEntry, FileCategory, FileVersion,
    PreviewKind, ProviderKind, SyncState, ThemeMode, TrashItem, ViewMode, format_bytes,
};
use crate::git::export::export_entry;
use crate::git::lfs;
use crate::git::trash;
use crate::storage::Storage;
use crate::sync::{DriveTask, SyncEvent, SyncManager};
use crate::ui::icons::{entry_icon_and_color, icon};
use crate::ui::modals::{ActiveModal, ConnectionTestState, render_active_modal};
use crate::ui::preview::{format_local_datetime, load_text_preview, render_inspector_panel};
use crate::ui::text_input::{TextInput, TextInputEvent};
use crate::ui::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    Preview,
    History,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveSection {
    DriveFiles,
    Trash,
}

#[derive(Debug, Clone)]
struct ToastNotice {
    message: String,
    is_error: bool,
}

/// Core shared services injected into the GPUI application root view.
#[derive(Clone)]
pub struct AppServices {
    pub tokio: TokioHandle,
    pub storage: Storage,
    pub vault: Arc<SecretVault>,
    pub sync: SyncManager,
    pub drives_root: PathBuf,
}

/// Root GPUI view for the GitDrive desktop application.
pub struct GitDriveApp {
    services: AppServices,
    focus_handle: FocusHandle,
    settings: AppSettings,
    drives: Vec<DriveConfig>,
    active_drive_id: Option<Uuid>,
    section: ActiveSection,
    current_dir: String,
    entries: Vec<DriveEntry>,
    all_entries: Vec<DriveEntry>,
    trash_items: Vec<TrashItem>,
    selected_rel_path: Option<String>,
    inspector_tab: InspectorTab,
    text_preview: Option<(String, bool)>,
    file_versions: Vec<FileVersion>,
    loading_versions: bool,
    category_filter: FileCategory,
    search_input: Entity<TextInput>,
    search_query: String,
    sync_states: HashMap<Uuid, SyncState>,
    modal: Option<ActiveModal>,
    toast: Option<ToastNotice>,
}

impl GitDriveApp {
    pub fn new(
        services: AppServices,
        initial_settings: AppSettings,
        initial_drives: Vec<DriveConfig>,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = Theme::for_mode(initial_settings.theme);
        let search_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Buscar archivos o carpetas...", false);
            input.set_colors(
                theme.text_primary,
                theme.text_muted,
                theme.accent,
                theme.accent_soft,
            );
            input
        });

        cx.subscribe(&search_input, |this, _, event: &TextInputEvent, cx| {
            if let TextInputEvent::Changed(query) = event {
                this.search_query = query.clone();
                cx.notify();
            }
        })
        .detach();

        let active_drive_id = initial_settings
            .last_drive_id
            .filter(|id| initial_drives.iter().any(|d| d.id == *id))
            .or_else(|| initial_drives.first().map(|d| d.id));

        let mut sync_states = HashMap::new();
        for drive in &initial_drives {
            sync_states.insert(
                drive.id,
                SyncState::Synced {
                    last_synced: drive.last_synced_at,
                },
            );
        }

        let mut app = Self {
            services,
            focus_handle: cx.focus_handle(),
            settings: initial_settings,
            drives: initial_drives,
            active_drive_id,
            section: ActiveSection::DriveFiles,
            current_dir: String::new(),
            entries: Vec::new(),
            all_entries: Vec::new(),
            trash_items: Vec::new(),
            selected_rel_path: None,
            inspector_tab: InspectorTab::Preview,
            text_preview: None,
            file_versions: Vec::new(),
            loading_versions: false,
            category_filter: FileCategory::All,
            search_input,
            search_query: String::new(),
            sync_states,
            modal: None,
            toast: None,
        };

        app.reload_active_drive_contents();
        app.start_event_listener(cx);
        app
    }

    fn theme(&self) -> Theme {
        Theme::for_mode(self.settings.theme)
    }

    fn active_drive(&self) -> Option<&DriveConfig> {
        let id = self.active_drive_id?;
        self.drives.iter().find(|d| d.id == id)
    }

    fn selected_entry(&self) -> Option<&DriveEntry> {
        let rel = self.selected_rel_path.as_deref()?;
        self.entries
            .iter()
            .find(|e| e.rel_path == rel)
            .or_else(|| self.all_entries.iter().find(|e| e.rel_path == rel))
    }

    fn start_event_listener(&self, cx: &mut Context<Self>) {
        let mut rx = self.services.sync.subscribe();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            loop {
                let next_event = tokio_handle
                    .spawn(async move {
                        let ev = rx.recv().await;
                        (ev, rx)
                    })
                    .await;

                let (event_res, returned_rx) = match next_event {
                    Ok(pair) => pair,
                    Err(_) => break,
                };
                rx = returned_rx;

                match event_res {
                    Ok(event) => {
                        let should_continue = this
                            .update(cx, |app, cx| {
                                app.handle_sync_event(event, cx);
                            })
                            .is_ok();
                        if !should_continue {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    fn handle_sync_event(&mut self, event: SyncEvent, cx: &mut Context<Self>) {
        match event {
            SyncEvent::StateChanged { drive_id, state } => {
                self.sync_states.insert(drive_id, state);
                cx.notify();
            }
            SyncEvent::ContentsChanged { drive_id } => {
                if self.active_drive_id == Some(drive_id) {
                    self.reload_active_drive_contents();
                    if self.inspector_tab == InspectorTab::History
                        && let Some(rel) = self.selected_rel_path.clone()
                    {
                        self.load_versions_for(rel, cx);
                    }
                    cx.notify();
                }
            }
            SyncEvent::Notification {
                message, is_error, ..
            } => {
                self.set_toast(message, is_error, cx);
            }
        }
    }

    fn reload_active_drive_contents(&mut self) {
        let Some(drive) = self.active_drive().cloned() else {
            self.entries.clear();
            self.all_entries.clear();
            self.trash_items.clear();
            return;
        };

        let engine = self.services.sync.engine();
        self.all_entries = engine
            .list_all_entries(&drive.local_path)
            .unwrap_or_default();

        match engine.list_entries(&drive.local_path, &self.current_dir) {
            Ok(list) => self.entries = list,
            Err(_) => {
                self.current_dir.clear();
                self.entries = engine.list_entries(&drive.local_path, "").unwrap_or_default();
            }
        }

        self.trash_items = trash::list_trash(&drive.local_path).unwrap_or_default();

        // Keep text preview fresh if a text file is currently selected
        if let Some(entry) = self.selected_entry().cloned() {
            if matches!(entry.preview_kind, PreviewKind::Text | PreviewKind::Markdown) {
                self.text_preview = load_text_preview(&entry.abs_path);
            } else {
                self.text_preview = None;
            }
        } else {
            self.selected_rel_path = None;
            self.text_preview = None;
        }
    }

    fn visible_entries(&self) -> Vec<DriveEntry> {
        let query = self.search_query.trim().to_lowercase();
        let source = if !query.is_empty() || self.category_filter != FileCategory::All {
            &self.all_entries
        } else {
            &self.entries
        };

        source
            .iter()
            .filter(|entry| {
                if !query.is_empty() && !entry.name.to_lowercase().contains(&query) {
                    return false;
                }
                match self.category_filter {
                    FileCategory::All => true,
                    cat => !entry.is_dir && entry.category == cat,
                }
            })
            .cloned()
            .collect()
    }

    fn persist_settings(&self) {
        let storage = self.services.storage.clone();
        let settings = self.settings.clone();
        self.services.tokio.spawn(async move {
            if let Err(err) = storage.save_settings(&settings).await {
                warn!(error = %err, "failed to persist app settings");
            }
        });
    }

    fn sync_input_theme_colors(&mut self, cx: &mut Context<Self>) {
        let theme = self.theme();
        self.search_input.update(cx, |input, cx| {
            input.set_colors(
                theme.text_primary,
                theme.text_muted,
                theme.accent,
                theme.accent_soft,
            );
            cx.notify();
        });
    }

    fn set_toast(&mut self, message: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        let msg = message.into();
        self.toast = Some(ToastNotice {
            message: msg.clone(),
            is_error,
        });
        cx.notify();

        let tokio_handle = self.services.tokio.clone();
        cx.spawn(async move |this, cx| {
            let _ = tokio_handle
                .spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.toast.as_ref().is_some_and(|t| t.message == msg) {
                    app.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.settings.theme = match self.settings.theme {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        };
        self.sync_input_theme_colors(cx);
        self.persist_settings();
        cx.notify();
    }

    pub fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.settings.view_mode = mode;
        self.persist_settings();
        cx.notify();
    }

    pub fn select_drive(&mut self, drive_id: Uuid, cx: &mut Context<Self>) {
        self.active_drive_id = Some(drive_id);
        self.settings.last_drive_id = Some(drive_id);
        self.section = ActiveSection::DriveFiles;
        self.current_dir.clear();
        self.selected_rel_path = None;
        self.text_preview = None;
        self.file_versions.clear();
        self.category_filter = FileCategory::All;
        self.search_query.clear();
        self.search_input.update(cx, |input, cx| input.clear(cx));
        self.persist_settings();
        self.reload_active_drive_contents();
        cx.notify();
    }

    pub fn open_trash_section(&mut self, cx: &mut Context<Self>) {
        self.section = ActiveSection::Trash;
        self.selected_rel_path = None;
        self.reload_active_drive_contents();
        cx.notify();
    }

    pub fn navigate_to(&mut self, rel_dir: String, cx: &mut Context<Self>) {
        self.section = ActiveSection::DriveFiles;
        self.current_dir = rel_dir;
        self.selected_rel_path = None;
        self.text_preview = None;
        self.file_versions.clear();
        self.search_query.clear();
        self.search_input.update(cx, |input, cx| input.clear(cx));
        self.category_filter = FileCategory::All;
        self.reload_active_drive_contents();
        cx.notify();
    }

    pub fn select_entry(&mut self, entry: &DriveEntry, cx: &mut Context<Self>) {
        self.selected_rel_path = Some(entry.rel_path.clone());
        self.inspector_tab = InspectorTab::Preview;
        self.file_versions.clear();
        self.text_preview = if !entry.is_dir
            && matches!(entry.preview_kind, PreviewKind::Text | PreviewKind::Markdown)
        {
            load_text_preview(&entry.abs_path)
        } else {
            None
        };
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected_rel_path = None;
        self.text_preview = None;
        self.file_versions.clear();
        cx.notify();
    }

    pub fn set_inspector_tab(&mut self, tab: InspectorTab, cx: &mut Context<Self>) {
        self.inspector_tab = tab;
        if tab == InspectorTab::History
            && let Some(rel) = self.selected_rel_path.clone()
        {
            self.load_versions_for(rel, cx);
        }
        cx.notify();
    }

    fn load_versions_for(&mut self, rel_path: String, cx: &mut Context<Self>) {
        let Some(drive) = self.active_drive().cloned() else {
            return;
        };
        self.loading_versions = true;
        cx.notify();

        let engine = self.services.sync.engine().clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move { engine.file_history(&drive.local_path, &rel_path, 40).await })
                .await;

            let versions = result.ok().and_then(std::result::Result::ok).unwrap_or_default();
            let _ = this.update(cx, |app, cx| {
                app.file_versions = versions;
                app.loading_versions = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn trigger_manual_sync(&mut self, _cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let sync = self.services.sync.clone();
        self.services.tokio.spawn(async move {
            let _ = sync.enqueue(drive_id, DriveTask::SyncNow { reply: None }).await;
        });
    }

    pub fn open_with_system_app(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Err(err) = open::that_detached(path) {
            warn!(error = %err, path = %path.display(), "open crate failed, falling back to GPUI");
            cx.open_with_system(path);
        }
    }

    pub fn export_entry_prompt(
        &mut self,
        rel_path: String,
        entry_name: String,
        is_dir: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drive) = self.active_drive().cloned() else {
            return;
        };

        let suggested = if is_dir {
            format!("{entry_name}.zip")
        } else {
            entry_name
        };

        let default_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));

        let rx = cx.prompt_for_new_path(&default_dir, Some(&suggested));
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest_path))) = rx.await else {
                return;
            };

            let repo_root = drive.local_path.clone();
            let export_res = tokio_handle
                .spawn_blocking(move || export_entry(&repo_root, &rel_path, &dest_path))
                .await;

            let _ = this.update(cx, |app, cx| match export_res {
                Ok(Ok(final_path)) => {
                    app.set_toast(
                        format!("Guardado en {}", final_path.display()),
                        false,
                        cx,
                    );
                }
                Ok(Err(err)) => app.set_toast(err.to_string(), true, cx),
                Err(_) => app.set_toast("No se pudo exportar el archivo.", true, cx),
            });
        })
        .detach();
    }

    pub fn prompt_upload_files(
        &mut self,
        directories_only: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_drive_id.is_none() {
            self.set_toast("Conecta primero una unidad para subir archivos.", true, cx);
            return;
        }

        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !directories_only,
            directories: directories_only,
            multiple: true,
            prompt: Some(SharedString::from(if directories_only {
                "Seleccionar carpetas para subir"
            } else {
                "Seleccionar archivos para subir"
            })),
        });

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let _ = this.update(cx, |app, cx| {
                app.handle_incoming_upload_paths(paths, cx);
            });
        })
        .detach();
    }

    fn handle_incoming_upload_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(drive) = self.active_drive().cloned() else {
            self.set_toast("Conecta una unidad antes de soltar archivos.", true, cx);
            return;
        };

        let provider = drive.provider;
        let lfs_already_enabled = drive.lfs_enabled;
        let tokio_handle = self.services.tokio.clone();
        let scan_paths = paths.clone();

        cx.spawn(async move |this, cx| {
            let warnings = tokio_handle
                .spawn(async move { lfs::scan_large_files(&scan_paths, provider).await })
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .unwrap_or_default();

            let _ = this.update(cx, |app, cx| {
                if !warnings.is_empty() && !lfs_already_enabled {
                    app.modal = Some(ActiveModal::LargeFilesWarning {
                        warnings,
                        pending_sources: paths,
                        enabling_lfs: false,
                    });
                    cx.notify();
                } else {
                    app.dispatch_import_paths(paths, cx);
                }
            });
        })
        .detach();
    }

    fn dispatch_import_paths(&mut self, sources: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let target_dir = self.current_dir.clone();
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(
                        drive_id,
                        DriveTask::ImportPaths {
                            target_rel_dir: target_dir,
                            sources,
                            reply: tx,
                        },
                    )
                    .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "Se interrumpió la subida.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(items)) => {
                    app.reload_active_drive_contents();
                    app.set_toast(
                        if items.len() == 1 {
                            "1 elemento añadido y sincronizando...".to_string()
                        } else {
                            format!("{} elementos añadidos y sincronizando...", items.len())
                        },
                        false,
                        cx,
                    );
                }
                Ok(Err(err)) => app.set_toast(err.to_string(), true, cx),
                Err(_) => app.set_toast("No se pudieron importar los archivos.", true, cx),
            });
        })
        .detach();
    }

    pub fn enable_lfs_and_upload(&mut self, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };

        let (patterns, pending_sources) = match self.modal.as_mut() {
            Some(ActiveModal::LargeFilesWarning {
                warnings,
                pending_sources,
                enabling_lfs,
            }) => {
                if *enabling_lfs {
                    return;
                }
                *enabling_lfs = true;
                let mut patterns: Vec<String> =
                    warnings.iter().map(|w| w.extension_pattern.clone()).collect();
                patterns.sort();
                patterns.dedup();
                (patterns, pending_sources.clone())
            }
            _ => return,
        };
        cx.notify();

        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(drive_id, DriveTask::EnableLfs { patterns, reply: tx })
                        .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "Se interrumpió la activación de archivos grandes.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(())) => {
                    if let Some(d) = app.drives.iter_mut().find(|d| d.id == drive_id) {
                        d.lfs_enabled = true;
                    }
                    app.modal = None;
                    app.set_toast("Soporte para archivos grandes activado.", false, cx);
                    app.dispatch_import_paths(pending_sources, cx);
                }
                Ok(Err(err)) => {
                    app.modal = None;
                    app.set_toast(err.to_string(), true, cx);
                }
                Err(_) => {
                    app.modal = None;
                    app.set_toast("No se pudo activar Git LFS.", true, cx);
                }
            });
        })
        .detach();
    }

    pub fn confirm_large_upload_without_lfs(&mut self, cx: &mut Context<Self>) {
        let pending = match self.modal.take() {
            Some(ActiveModal::LargeFilesWarning {
                pending_sources, ..
            }) => pending_sources,
            other => {
                self.modal = other;
                return;
            }
        };
        self.dispatch_import_paths(pending, cx);
        cx.notify();
    }

    // --- Modal helpers & actions ---

    fn new_styled_input(
        &self,
        placeholder: &'static str,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let theme = self.theme();
        cx.new(|cx| {
            let mut input = TextInput::new(cx, placeholder, masked);
            input.set_colors(
                theme.text_primary,
                theme.text_muted,
                theme.accent,
                theme.accent_soft,
            );
            input
        })
    }

    pub fn open_connect_drive_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name_input = self.new_styled_input("Ej: Mis Wallpapers, Dotfiles...", false, cx);
        let url_input = self.new_styled_input(
            "https://github.com/usuario/mi-nube.git",
            false,
            cx,
        );
        let username_input = self.new_styled_input("Opcional (ej: tu-usuario)", false, cx);
        let token_input = self.new_styled_input("ghp_... / glpat-...", true, cx);
        let ssh_key_input = self.new_styled_input("~/.ssh/id_ed25519", false, cx);

        cx.subscribe(&url_input, |_, _, _: &TextInputEvent, cx| {
            cx.notify();
        })
        .detach();

        let focus = name_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);

        self.modal = Some(ActiveModal::ConnectDrive {
            name_input,
            url_input,
            username_input,
            token_input,
            ssh_key_input,
            auth_kind: AuthKind::PersonalAccessToken,
            test_state: ConnectionTestState::Idle,
            connecting: false,
        });
        cx.notify();
    }

    pub fn set_wizard_auth_kind(&mut self, kind: AuthKind, cx: &mut Context<Self>) {
        if let Some(ActiveModal::ConnectDrive { auth_kind, .. }) = self.modal.as_mut() {
            *auth_kind = kind;
            cx.notify();
        }
    }

    pub fn pick_ssh_key_path(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from("Seleccionar clave privada SSH")),
        });

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(first) = paths.into_iter().next() else {
                return;
            };
            let path_str = first.to_string_lossy().to_string();
            let _ = this.update(cx, |app, cx| {
                if let Some(ActiveModal::ConnectDrive { ssh_key_input, .. }) = &app.modal {
                    ssh_key_input.update(cx, |input, cx| input.set_text(path_str, cx));
                }
            });
        })
        .detach();
    }

    fn extract_wizard_fields(&self, cx: &App) -> Option<(String, String, AuthMethod)> {
        let Some(ActiveModal::ConnectDrive {
            name_input,
            url_input,
            username_input,
            token_input,
            ssh_key_input,
            auth_kind,
            ..
        }) = &self.modal
        else {
            return None;
        };

        let name = name_input.read(cx).text().trim().to_string();
        let url = url_input.read(cx).text().trim().to_string();
        let auth = match auth_kind {
            AuthKind::None => AuthMethod::None,
            AuthKind::PersonalAccessToken => {
                let user = username_input.read(cx).text().trim().to_string();
                let token = token_input.read(cx).text().trim().to_string();
                AuthMethod::PersonalAccessToken {
                    username: (!user.is_empty()).then_some(user),
                    token: Zeroizing::new(token),
                }
            }
            AuthKind::SshKey => AuthMethod::SshKey {
                key_path: PathBuf::from(ssh_key_input.read(cx).text().trim()),
            },
        };
        Some((name, url, auth))
    }

    pub fn test_wizard_connection(&mut self, cx: &mut Context<Self>) {
        let Some((_, url, auth)) = self.extract_wizard_fields(cx) else {
            return;
        };
        if url.is_empty() {
            if let Some(ActiveModal::ConnectDrive { test_state, .. }) = self.modal.as_mut() {
                *test_state =
                    ConnectionTestState::Failed("Introduce la dirección URL de tu unidad.".into());
            }
            cx.notify();
            return;
        }

        if let Some(ActiveModal::ConnectDrive { test_state, .. }) = self.modal.as_mut() {
            *test_state = ConnectionTestState::Testing;
        }
        cx.notify();

        let engine = self.services.sync.engine().clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move { engine.test_connection(&url, &auth).await })
                .await;

            let _ = this.update(cx, |app, cx| {
                if let Some(ActiveModal::ConnectDrive { test_state, .. }) = app.modal.as_mut() {
                    *test_state = match res {
                        Ok(Ok(_)) => ConnectionTestState::Success(
                            "Conexión verificada correctamente. Listo para añadir.".into(),
                        ),
                        Ok(Err(err)) => ConnectionTestState::Failed(err.to_string()),
                        Err(_) => {
                            ConnectionTestState::Failed("Error al comprobar la conexión.".into())
                        }
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn submit_connect_drive(&mut self, cx: &mut Context<Self>) {
        let Some((raw_name, url, auth)) = self.extract_wizard_fields(cx) else {
            return;
        };
        if url.is_empty() {
            if let Some(ActiveModal::ConnectDrive { test_state, .. }) = self.modal.as_mut() {
                *test_state =
                    ConnectionTestState::Failed("La dirección URL es obligatoria.".into());
            }
            cx.notify();
            return;
        }

        if let Some(ActiveModal::ConnectDrive {
            connecting,
            test_state,
            ..
        }) = self.modal.as_mut()
        {
            if *connecting {
                return;
            }
            *connecting = true;
            *test_state = ConnectionTestState::Testing;
        }
        cx.notify();

        let drive_name = if raw_name.is_empty() {
            infer_drive_name_from_url(&url)
        } else {
            raw_name
        };

        let drive_id = Uuid::new_v4();
        let local_path = self.services.drives_root.join(drive_id.to_string());
        let provider = ProviderKind::detect_from_url(&url);

        let engine = self.services.sync.engine().clone();
        let storage = self.services.storage.clone();
        let vault = self.services.vault.clone();
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let branch = engine.clone_drive(&url, &local_path, &auth).await?;
                    let now = Utc::now();
                    let config = DriveConfig {
                        id: drive_id,
                        name: drive_name,
                        provider,
                        remote_url: url,
                        branch,
                        local_path,
                        auth_kind: auth.kind(),
                        lfs_enabled: false,
                        created_at: now,
                        last_synced_at: Some(now),
                    };
                    storage.save_drive(&config, &auth, &vault).await?;
                    sync.register_drive(config.clone()).await;
                    Ok::<DriveConfig, crate::error::GitDriveError>(config)
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(drive)) => {
                    let id = drive.id;
                    let name = drive.name.clone();
                    app.drives.push(drive);
                    app.sync_states.insert(
                        id,
                        SyncState::Synced {
                            last_synced: Some(Utc::now()),
                        },
                    );
                    app.modal = None;
                    app.select_drive(id, cx);
                    app.set_toast(format!("Unidad «{name}» conectada."), false, cx);
                }
                Ok(Err(err)) => {
                    if let Some(ActiveModal::ConnectDrive {
                        connecting,
                        test_state,
                        ..
                    }) = app.modal.as_mut()
                    {
                        *connecting = false;
                        *test_state = ConnectionTestState::Failed(err.to_string());
                        cx.notify();
                    }
                }
                Err(_) => {
                    if let Some(ActiveModal::ConnectDrive {
                        connecting,
                        test_state,
                        ..
                    }) = app.modal.as_mut()
                    {
                        *connecting = false;
                        *test_state =
                            ConnectionTestState::Failed("No se pudo añadir la unidad.".into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn open_new_folder_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_drive_id.is_none() {
            return;
        }
        let input = self.new_styled_input("Ej: Wallpapers, Documentos...", false, cx);
        cx.subscribe(&input, |this, _, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Submitted(_)) {
                this.submit_new_folder(cx);
            }
        })
        .detach();

        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.modal = Some(ActiveModal::NewFolder { input, error: None });
        cx.notify();
    }

    pub fn submit_new_folder(&mut self, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let folder_name = match &self.modal {
            Some(ActiveModal::NewFolder { input, .. }) => input.read(cx).text().trim().to_string(),
            _ => return,
        };
        if folder_name.is_empty() {
            if let Some(ActiveModal::NewFolder { error, .. }) = self.modal.as_mut() {
                *error = Some("Escribe un nombre para la carpeta.".to_string());
                cx.notify();
            }
            return;
        }

        let parent_rel = self.current_dir.clone();
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(
                        drive_id,
                        DriveTask::CreateFolder {
                            parent_rel,
                            folder_name,
                            reply: tx,
                        },
                    )
                    .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "No se pudo crear la carpeta.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(_)) => {
                    app.modal = None;
                    app.reload_active_drive_contents();
                    app.set_toast("Carpeta creada y guardando en la nube.", false, cx);
                }
                Ok(Err(err)) => {
                    if let Some(ActiveModal::NewFolder { error, .. }) = app.modal.as_mut() {
                        *error = Some(err.to_string());
                        cx.notify();
                    }
                }
                Err(_) => app.set_toast("Error al crear la carpeta.", true, cx),
            });
        })
        .detach();
    }

    pub fn open_rename_modal(
        &mut self,
        rel_path: String,
        current_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.new_styled_input("Nuevo nombre...", false, cx);
        input.update(cx, |i, cx| i.set_text(current_name, cx));
        cx.subscribe(&input, |this, _, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Submitted(_)) {
                this.submit_rename_entry(cx);
            }
        })
        .detach();

        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.modal = Some(ActiveModal::RenameEntry {
            rel_path,
            input,
            error: None,
        });
        cx.notify();
    }

    pub fn submit_rename_entry(&mut self, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let (rel_path, new_name) = match &self.modal {
            Some(ActiveModal::RenameEntry {
                rel_path, input, ..
            }) => (rel_path.clone(), input.read(cx).text().trim().to_string()),
            _ => return,
        };

        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(
                        drive_id,
                        DriveTask::RenameEntry {
                            rel_path,
                            new_name,
                            reply: tx,
                        },
                    )
                    .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "No se pudo renombrar el elemento.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(new_rel)) => {
                    app.modal = None;
                    app.selected_rel_path = Some(new_rel);
                    app.reload_active_drive_contents();
                    app.set_toast("Elemento renombrado.", false, cx);
                }
                Ok(Err(err)) => {
                    if let Some(ActiveModal::RenameEntry { error, .. }) = app.modal.as_mut() {
                        *error = Some(err.to_string());
                        cx.notify();
                    }
                }
                Err(_) => app.set_toast("Error al renombrar.", true, cx),
            });
        })
        .detach();
    }

    pub fn open_move_modal(&mut self, rel_path: String, cx: &mut Context<Self>) {
        let Some(drive) = self.active_drive() else {
            return;
        };
        let folders = self
            .services
            .sync
            .engine()
            .list_all_folders(&drive.local_path)
            .unwrap_or_else(|_| vec![String::new()]);

        self.modal = Some(ActiveModal::MoveEntry {
            rel_path,
            folders,
            selected_target: self.current_dir.clone(),
        });
        cx.notify();
    }

    pub fn select_move_target(&mut self, target: String, cx: &mut Context<Self>) {
        if let Some(ActiveModal::MoveEntry {
            selected_target, ..
        }) = self.modal.as_mut()
        {
            *selected_target = target;
            cx.notify();
        }
    }

    pub fn submit_move_entry(&mut self, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let (rel_path, target_dir_rel) = match &self.modal {
            Some(ActiveModal::MoveEntry {
                rel_path,
                selected_target,
                ..
            }) => (rel_path.clone(), selected_target.clone()),
            _ => return,
        };

        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(
                        drive_id,
                        DriveTask::MoveEntry {
                            rel_path,
                            target_dir_rel,
                            reply: tx,
                        },
                    )
                    .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation("No se pudo mover.".to_string())
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(_)) => {
                    app.modal = None;
                    app.selected_rel_path = None;
                    app.reload_active_drive_contents();
                    app.set_toast("Elemento movido correctamente.", false, cx);
                }
                Ok(Err(err)) => {
                    app.modal = None;
                    app.set_toast(err.to_string(), true, cx);
                }
                Err(_) => app.set_toast("Error al mover el elemento.", true, cx),
            });
        })
        .detach();
    }

    pub fn move_to_trash(&mut self, rel_path: String, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(drive_id, DriveTask::MoveToTrash { rel_path, reply: tx })
                        .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "No se pudo enviar a la papelera.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(())) => {
                    app.selected_rel_path = None;
                    app.reload_active_drive_contents();
                    app.set_toast("Movido a la papelera.", false, cx);
                }
                Ok(Err(err)) => app.set_toast(err.to_string(), true, cx),
                Err(_) => app.set_toast("Error al eliminar.", true, cx),
            });
        })
        .detach();
    }

    pub fn restore_from_trash(&mut self, trash_id: String, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(
                        drive_id,
                        DriveTask::RestoreFromTrash {
                            trash_id,
                            reply: tx,
                        },
                    )
                    .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "No se pudo restaurar.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(restored)) => {
                    app.reload_active_drive_contents();
                    app.set_toast(format!("Restaurado en /{restored}"), false, cx);
                }
                Ok(Err(err)) => app.set_toast(err.to_string(), true, cx),
                Err(_) => app.set_toast("Error al restaurar.", true, cx),
            });
        })
        .detach();
    }

    pub fn delete_trash_item_permanently(&mut self, trash_id: String, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(
                        drive_id,
                        DriveTask::DeleteFromTrashPermanently {
                            trash_id,
                            reply: tx,
                        },
                    )
                    .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "No se pudo eliminar definitivamente.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(())) => {
                    app.reload_active_drive_contents();
                    app.set_toast("Elemento eliminado definitivamente.", false, cx);
                }
                Ok(Err(err)) => app.set_toast(err.to_string(), true, cx),
                Err(_) => app.set_toast("Error al eliminar.", true, cx),
            });
        })
        .detach();
    }

    pub fn empty_trash(&mut self, cx: &mut Context<Self>) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(drive_id, DriveTask::EmptyTrash { reply: tx })
                        .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "No se pudo vaciar la papelera.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(())) => {
                    app.reload_active_drive_contents();
                    app.set_toast("Papelera vaciada.", false, cx);
                }
                Ok(Err(err)) => app.set_toast(err.to_string(), true, cx),
                Err(_) => app.set_toast("Error al vaciar la papelera.", true, cx),
            });
        })
        .detach();
    }

    pub fn restore_file_version(
        &mut self,
        rel_path: String,
        snapshot_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(drive_id) = self.active_drive_id else {
            return;
        };
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move {
                    let (tx, rx) = oneshot::channel();
                    sync.enqueue(
                        drive_id,
                        DriveTask::RestoreVersion {
                            rel_path,
                            snapshot_id,
                            reply: tx,
                        },
                    )
                    .await?;
                    rx.await.map_err(|_| {
                        crate::error::GitDriveError::SyncOperation(
                            "No se pudo restaurar la versión.".to_string(),
                        )
                    })?
                })
                .await;

            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(())) => {
                    app.reload_active_drive_contents();
                    app.set_toast("Versión anterior restaurada y guardada.", false, cx);
                }
                Ok(Err(err)) => app.set_toast(err.to_string(), true, cx),
                Err(_) => app.set_toast("Error al restaurar versión.", true, cx),
            });
        })
        .detach();
    }

    pub fn open_disconnect_modal(&mut self, drive_id: Uuid, drive_name: String, cx: &mut Context<Self>) {
        self.modal = Some(ActiveModal::ConfirmDisconnect {
            drive_id,
            drive_name,
            delete_local_files: false,
        });
        cx.notify();
    }

    pub fn toggle_disconnect_delete_local(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveModal::ConfirmDisconnect {
            delete_local_files, ..
        }) = self.modal.as_mut()
        {
            *delete_local_files = !*delete_local_files;
            cx.notify();
        }
    }

    pub fn confirm_disconnect_drive(
        &mut self,
        drive_id: Uuid,
        delete_local_files: bool,
        cx: &mut Context<Self>,
    ) {
        let local_path = self
            .drives
            .iter()
            .find(|d| d.id == drive_id)
            .map(|d| d.local_path.clone());

        let storage = self.services.storage.clone();
        let sync = self.services.sync.clone();
        let tokio_handle = self.services.tokio.clone();

        cx.spawn(async move |this, cx| {
            let _ = tokio_handle
                .spawn(async move {
                    sync.unregister_drive(drive_id).await;
                    if let Err(err) = storage.delete_drive(drive_id).await {
                        error!(error = %err, "failed to delete drive from SQLite");
                    }
                    if delete_local_files
                        && let Some(path) = local_path
                        && path.exists()
                        && let Err(err) = fs::remove_dir_all(&path)
                    {
                        warn!(error = %err, "failed to remove local drive directory");
                    }
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                app.modal = None;
                app.drives.retain(|d| d.id != drive_id);
                app.sync_states.remove(&drive_id);
                if app.active_drive_id == Some(drive_id) {
                    app.active_drive_id = app.drives.first().map(|d| d.id);
                    app.settings.last_drive_id = app.active_drive_id;
                    app.current_dir.clear();
                    app.selected_rel_path = None;
                    app.persist_settings();
                    app.reload_active_drive_contents();
                }
                app.set_toast("Unidad desconectada.", false, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn close_modal(&mut self, cx: &mut Context<Self>) {
        self.modal = None;
        cx.notify();
    }

    // --- Render methods ---

    fn render_sidebar(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = self.settings.theme == ThemeMode::Dark;
        let trash_count = self.trash_items.len();

        div()
            .w(px(244.0))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme.bg_sidebar)
            .border_r_1()
            .border_color(theme.border)
            // Brand header + theme toggle
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .size(px(28.0))
                                    .rounded_lg()
                                    .bg(theme.accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon("cloud", 16.0, theme.accent_text)),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.text_primary)
                                    .child("GitDrive"),
                            ),
                    )
                    .child(
                        div()
                            .id("toggle-theme")
                            .p_2()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.bg_surface_hover))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx)))
                            .child(icon(
                                if is_dark { "sun" } else { "moon" },
                                15.0,
                                theme.text_secondary,
                            )),
                    ),
            )
            // Primary Upload CTA
            .child(
                div()
                    .px_3()
                    .pb_3()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id("sidebar-upload-files")
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .py_2()
                            .px_3()
                            .rounded_lg()
                            .bg(theme.accent)
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.accent_text)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.accent_hover))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_upload_files(false, window, cx);
                            }))
                            .child(icon("upload", 14.0, theme.accent_text))
                            .child("Subir archivos"),
                    )
                    .child(
                        div()
                            .id("sidebar-upload-folder")
                            .p_2()
                            .rounded_lg()
                            .bg(theme.bg_surface)
                            .border_1()
                            .border_color(theme.border_strong)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.bg_surface_hover))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_upload_files(true, window, cx);
                            }))
                            .child(icon("folder-plus", 15.0, theme.text_primary)),
                    ),
            )
            // Drives section
            .child(
                div()
                    .id("sidebar-drives-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .px_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_2()
                            .py_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_muted)
                                    .child("MIS UNIDADES"),
                            )
                            .child(
                                div()
                                    .id("sidebar-add-drive-icon")
                                    .p_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(theme.bg_surface_hover))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_connect_drive_modal(window, cx);
                                    }))
                                    .child(icon("plus", 14.0, theme.text_secondary)),
                            ),
                    )
                    .children(self.drives.iter().enumerate().map(|(idx, drive)| {
                        let is_active = self.active_drive_id == Some(drive.id)
                            && self.section == ActiveSection::DriveFiles;
                        let drive_id = drive.id;
                        let drive_name = drive.name.clone();
                        let state = self.sync_states.get(&drive.id);
                        let dot_color = match state {
                            Some(SyncState::Syncing { .. } | SyncState::Uploading { .. }) => {
                                theme.accent
                            }
                            Some(SyncState::Offline { .. }) => theme.warning,
                            Some(SyncState::Error { .. }) => theme.danger,
                            _ => theme.success,
                        };

                        div()
                            .id(("drive-item", idx))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py_2()
                            .rounded_lg()
                            .cursor_pointer()
                            .bg(if is_active {
                                theme.bg_surface_active
                            } else {
                                gpui::transparent_black()
                            })
                            .hover(move |s| s.bg(theme.bg_surface_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_drive(drive_id, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .flex_1()
                                    .child(icon(
                                        "hard-drive",
                                        15.0,
                                        if is_active {
                                            theme.accent
                                        } else {
                                            theme.text_secondary
                                        },
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(theme.text_primary)
                                                    .truncate()
                                                    .child(drive.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.text_muted)
                                                    .child(drive.provider.display_name()),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().size(px(7.0)).rounded_full().bg(dot_color))
                                    .child(
                                        div()
                                            .id(("disconnect-drive", idx))
                                            .p_1()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(theme.danger_soft))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.open_disconnect_modal(
                                                    drive_id,
                                                    drive_name.clone(),
                                                    cx,
                                                );
                                            }))
                                            .child(icon("x", 12.0, theme.text_muted)),
                                    ),
                            )
                    }))
                    .child(
                        div()
                            .id("sidebar-connect-drive")
                            .mt_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_2()
                            .rounded_lg()
                            .border_1()
                            .border_dashed()
                            .border_color(theme.border_strong)
                            .text_xs()
                            .text_color(theme.text_secondary)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.bg_surface_hover))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_connect_drive_modal(window, cx);
                            }))
                            .child(icon("plus", 14.0, theme.accent))
                            .child("Conectar unidad"),
                    )
                    // Divider + Trash
                    .when(self.active_drive_id.is_some(), |this| {
                        let trash_active = self.section == ActiveSection::Trash;
                        this.child(div().h(px(1.0)).my_3().bg(theme.border)).child(
                            div()
                                .id("sidebar-trash")
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_2()
                                .rounded_lg()
                                .cursor_pointer()
                                .bg(if trash_active {
                                    theme.bg_surface_active
                                } else {
                                    gpui::transparent_black()
                                })
                                .hover(move |s| s.bg(theme.bg_surface_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_trash_section(cx);
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(icon(
                                            "trash-2",
                                            15.0,
                                            if trash_active {
                                                theme.danger
                                            } else {
                                                theme.text_secondary
                                            },
                                        ))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme.text_primary)
                                                .child("Papelera"),
                                        ),
                                )
                                .when(trash_count > 0, |this| {
                                    this.child(
                                        div()
                                            .px_2()
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(theme.bg_badge)
                                            .text_xs()
                                            .text_color(theme.text_secondary)
                                            .child(format!("{trash_count}")),
                                    )
                                }),
                        )
                    }),
            )
            // Bottom encryption badge
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon("shield-check", 14.0, theme.success))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.text_muted)
                            .child("Cifrado local AES-256"),
                    ),
            )
    }

    fn render_toolbar(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let drive_name = self
            .active_drive()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "GitDrive".to_string());

        let breadcrumb_segments: Vec<(String, String)> = if self.current_dir.is_empty() {
            Vec::new()
        } else {
            let mut acc = String::new();
            self.current_dir
                .split('/')
                .map(|part| {
                    if !acc.is_empty() {
                        acc.push('/');
                    }
                    acc.push_str(part);
                    (part.to_string(), acc.clone())
                })
                .collect()
        };

        let categories = [
            FileCategory::All,
            FileCategory::Images,
            FileCategory::CodeAndConfig,
            FileCategory::Documents,
            FileCategory::Other,
        ];

        div()
            .flex()
            .flex_col()
            .gap_3()
            .px_5()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.bg_app)
            // Row 1: Breadcrumbs + Search + Actions
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    // Breadcrumbs
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id("crumb-root")
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(theme.bg_surface_hover))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.navigate_to(String::new(), cx);
                                    }))
                                    .child(if self.section == ActiveSection::Trash {
                                        "Papelera".to_string()
                                    } else {
                                        drive_name
                                    }),
                            )
                            .when(self.section == ActiveSection::DriveFiles, |this| {
                                this.children(breadcrumb_segments.into_iter().enumerate().map(
                                    |(idx, (label, path))| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(icon("chevron-right", 14.0, theme.text_muted))
                                            .child(
                                                div()
                                                    .id(("crumb", idx))
                                                    .px_2()
                                                    .py_1()
                                                    .rounded_md()
                                                    .text_sm()
                                                    .text_color(theme.text_secondary)
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(theme.bg_surface_hover))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.navigate_to(path.clone(), cx);
                                                    }))
                                                    .child(label),
                                            )
                                    },
                                ))
                            }),
                    )
                    // Search + Action buttons
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(
                                self.active_drive_id.is_some()
                                    && self.section == ActiveSection::DriveFiles,
                                |this| {
                                    this.child(
                                        div()
                                            .w(px(240.0))
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .px_3()
                                            .py(px(5.0))
                                            .rounded_lg()
                                            .bg(theme.bg_input)
                                            .border_1()
                                            .border_color(theme.border_strong)
                                            .child(icon("search", 14.0, theme.text_muted))
                                            .child(div().flex_1().child(self.search_input.clone()))
                                            .when(!self.search_query.is_empty(), |this| {
                                                this.child(
                                                    div()
                                                        .id("clear-search")
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.search_query.clear();
                                                            this.search_input.update(cx, |i, cx| {
                                                                i.clear(cx);
                                                            });
                                                            cx.notify();
                                                        }))
                                                        .child(icon("x", 13.0, theme.text_muted)),
                                                )
                                            }),
                                    )
                                    .child(toolbar_btn(
                                        "btn-new-folder",
                                        "folder-plus",
                                        "Nueva carpeta",
                                        theme,
                                        cx.listener(|this, _, window, cx| {
                                            this.open_new_folder_modal(window, cx);
                                        }),
                                    ))
                                },
                            )
                            .when(self.active_drive_id.is_some(), |this| {
                                this.child(toolbar_btn(
                                    "btn-sync-now",
                                    "refresh-cw",
                                    "Sincronizar",
                                    theme,
                                    cx.listener(|this, _, _, cx| {
                                        this.trigger_manual_sync(cx);
                                    }),
                                ))
                            }),
                    ),
            )
            // Row 2: Filter pills + Grid/List toggle
            .when(
                self.active_drive_id.is_some() && self.section == ActiveSection::DriveFiles,
                |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().flex().items_center().gap_2().children(
                                categories.into_iter().enumerate().map(|(idx, cat)| {
                                    let active = self.category_filter == cat;
                                    div()
                                        .id(("filter-cat", idx))
                                        .px_3()
                                        .py_1()
                                        .rounded_full()
                                        .text_xs()
                                        .font_weight(if active {
                                            gpui::FontWeight::SEMIBOLD
                                        } else {
                                            gpui::FontWeight::NORMAL
                                        })
                                        .bg(if active {
                                            theme.accent_soft
                                        } else {
                                            theme.bg_surface
                                        })
                                        .border_1()
                                        .border_color(if active {
                                            theme.accent
                                        } else {
                                            theme.border
                                        })
                                        .text_color(if active {
                                            theme.accent
                                        } else {
                                            theme.text_secondary
                                        })
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(theme.bg_surface_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.category_filter = cat;
                                            cx.notify();
                                        }))
                                        .child(cat.label())
                                }),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .p(px(2.0))
                                    .rounded_lg()
                                    .bg(theme.bg_surface)
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(view_toggle_btn(
                                        "view-grid",
                                        "layout-grid",
                                        self.settings.view_mode == ViewMode::Grid,
                                        theme,
                                        cx.listener(|this, _, _, cx| {
                                            this.set_view_mode(ViewMode::Grid, cx);
                                        }),
                                    ))
                                    .child(view_toggle_btn(
                                        "view-list",
                                        "list",
                                        self.settings.view_mode == ViewMode::List,
                                        theme,
                                        cx.listener(|this, _, _, cx| {
                                            this.set_view_mode(ViewMode::List, cx);
                                        }),
                                    )),
                            ),
                    )
                },
            )
    }

    fn render_main_content(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.active_drive_id.is_none() {
            return self.render_welcome_empty_state(theme, cx).into_any_element();
        }

        if self.section == ActiveSection::Trash {
            return self.render_trash_view(theme, cx).into_any_element();
        }

        let entries = self.visible_entries();

        div()
            .id("file-drop-zone")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .p_5()
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style
                    .bg(theme.accent_soft)
                    .border_2()
                    .border_dashed()
                    .border_color(theme.accent)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let dropped: Vec<PathBuf> = paths.paths().to_vec();
                if !dropped.is_empty() {
                    info!(count = dropped.len(), "files dropped onto GitDrive window");
                    this.handle_incoming_upload_paths(dropped, cx);
                }
            }))
            .child(if entries.is_empty() {
                self.render_empty_folder_state(theme, cx).into_any_element()
            } else {
                match self.settings.view_mode {
                    ViewMode::Grid => self.render_grid_view(&entries, theme, cx).into_any_element(),
                    ViewMode::List => self.render_list_view(&entries, theme, cx).into_any_element(),
                }
            })
            .into_any_element()
    }

    fn render_welcome_empty_state(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .p_8()
            .child(
                div()
                    .size(px(64.0))
                    .rounded_2xl()
                    .bg(theme.accent_soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("sparkles", 30.0, theme.accent)),
            )
            .child(
                div()
                    .text_xl()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(theme.text_primary)
                    .child("Tu nube privada, rápida y tuya"),
            )
            .child(
                div()
                    .max_w(px(420.0))
                    .text_sm()
                    .text_center()
                    .text_color(theme.text_secondary)
                    .child(
                        "Conecta tu espacio en GitHub, GitLab, Gitea, Forgejo o Bitbucket para guardar wallpapers, configuraciones, documentos y recursos con sincronización automática.",
                    ),
            )
            .child(
                div()
                    .id("welcome-connect-btn")
                    .mt_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_3()
                    .rounded_lg()
                    .bg(theme.accent)
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.accent_text)
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.accent_hover))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_connect_drive_modal(window, cx);
                    }))
                    .child(icon("plus", 16.0, theme.accent_text))
                    .child("Conectar tu primera unidad"),
            )
    }

    fn render_empty_folder_state(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let is_filtering = !self.search_query.trim().is_empty()
            || self.category_filter != FileCategory::All;

        div()
            .w_full()
            .py_16()
            .rounded_xl()
            .border_1()
            .border_dashed()
            .border_color(theme.border_strong)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(icon(
                if is_filtering { "search" } else { "upload" },
                32.0,
                theme.text_muted,
            ))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text_primary)
                    .child(if is_filtering {
                        "No se encontraron archivos con ese filtro"
                    } else {
                        "Esta carpeta está vacía"
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child(if is_filtering {
                        "Prueba con otro término de búsqueda o cambia la categoría."
                    } else {
                        "Arrastra archivos o carpetas aquí desde tu equipo, o pulsa Subir archivos."
                    }),
            )
            .when(!is_filtering, |this| {
                this.child(
                    div()
                        .id("empty-upload-btn")
                        .mt_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .bg(theme.accent)
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.accent_text)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.accent_hover))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.prompt_upload_files(false, window, cx);
                        }))
                        .child(icon("upload", 14.0, theme.accent_text))
                        .child("Subir archivos"),
                )
            })
    }

    fn render_grid_view(
        &self,
        entries: &[DriveEntry],
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .gap_4()
            .children(entries.iter().enumerate().map(|(idx, entry)| {
                let is_selected = self.selected_rel_path.as_deref() == Some(&entry.rel_path);
                let (icon_name, icon_color) = entry_icon_and_color(entry);
                let entry_clone = entry.clone();
                let is_image = !entry.is_dir && entry.preview_kind == PreviewKind::Image;

                div()
                    .id(("grid-card", idx))
                    .w(px(188.0))
                    .flex()
                    .flex_col()
                    .rounded_xl()
                    .overflow_hidden()
                    .bg(if is_selected {
                        theme.bg_surface_active
                    } else {
                        theme.bg_surface
                    })
                    .border_1()
                    .border_color(if is_selected {
                        theme.accent
                    } else {
                        theme.border
                    })
                    .cursor_pointer()
                    .hover(move |s| s.border_color(theme.border_strong).bg(theme.bg_surface_hover))
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                        if entry_clone.is_dir && event.click_count() >= 2 {
                            this.navigate_to(entry_clone.rel_path.clone(), cx);
                        } else {
                            this.select_entry(&entry_clone, cx);
                        }
                    }))
                    // Thumbnail or icon header
                    .child(
                        div()
                            .w_full()
                            .h(px(118.0))
                            .bg(theme.bg_app)
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(if is_image {
                                img(entry.abs_path.clone())
                                    .w_full()
                                    .h_full()
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element()
                            } else {
                                icon(icon_name, 38.0, icon_color).into_any_element()
                            }),
                    )
                    // Card metadata footer
                    .child(
                        div()
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(icon(icon_name, 14.0, icon_color))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.text_primary)
                                            .truncate()
                                            .child(entry.name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child(if entry.is_dir {
                                        "Carpeta · Doble clic para abrir".to_string()
                                    } else {
                                        format!(
                                            "{} · {}",
                                            entry.category.label(),
                                            format_bytes(entry.size_bytes)
                                        )
                                    }),
                            ),
                    )
            }))
    }

    fn render_list_view(
        &self,
        entries: &[DriveEntry],
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .rounded_xl()
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .bg(theme.bg_surface)
            // Table header
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .py_2()
                    .bg(theme.bg_sidebar)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted)
                    .child(div().flex_1().child("Nombre"))
                    .child(div().w(px(120.0)).child("Tipo"))
                    .child(div().w(px(90.0)).child("Tamaño"))
                    .child(div().w(px(140.0)).child("Modificado"))
                    .child(div().w(px(110.0)).text_right().child("Acciones")),
            )
            // Rows
            .children(entries.iter().enumerate().map(|(idx, entry)| {
                let is_selected = self.selected_rel_path.as_deref() == Some(&entry.rel_path);
                let (icon_name, icon_color) = entry_icon_and_color(entry);
                let entry_clone = entry.clone();
                let rel_dl = entry.rel_path.clone();
                let name_dl = entry.name.clone();
                let is_dir = entry.is_dir;
                let rel_rename = entry.rel_path.clone();
                let name_rename = entry.name.clone();
                let rel_trash = entry.rel_path.clone();

                div()
                    .id(("list-row", idx))
                    .flex()
                    .items_center()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .bg(if is_selected {
                        theme.bg_surface_active
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(move |s| s.bg(theme.bg_surface_hover))
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                        if entry_clone.is_dir && event.click_count() >= 2 {
                            this.navigate_to(entry_clone.rel_path.clone(), cx);
                        } else {
                            this.select_entry(&entry_clone, cx);
                        }
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon(icon_name, 16.0, icon_color))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.text_primary)
                                    .truncate()
                                    .child(entry.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(120.0))
                            .text_xs()
                            .text_color(theme.text_secondary)
                            .child(if entry.is_dir {
                                "Carpeta"
                            } else {
                                entry.category.label()
                            }),
                    )
                    .child(
                        div()
                            .w(px(90.0))
                            .text_xs()
                            .text_color(theme.text_muted)
                            .child(if entry.is_dir {
                                "—".to_string()
                            } else {
                                format_bytes(entry.size_bytes)
                            }),
                    )
                    .child(
                        div()
                            .w(px(140.0))
                            .text_xs()
                            .text_color(theme.text_muted)
                            .child(format_local_datetime(entry.modified_at)),
                    )
                    .child(
                        div()
                            .w(px(110.0))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .child(row_icon_btn(
                                ("row-dl", idx),
                                "download",
                                theme.text_secondary,
                                theme.bg_surface_active,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.export_entry_prompt(
                                        rel_dl.clone(),
                                        name_dl.clone(),
                                        is_dir,
                                        window,
                                        cx,
                                    );
                                }),
                            ))
                            .child(row_icon_btn(
                                ("row-ren", idx),
                                "pencil",
                                theme.text_secondary,
                                theme.bg_surface_active,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_rename_modal(
                                        rel_rename.clone(),
                                        name_rename.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                            ))
                            .child(row_icon_btn(
                                ("row-del", idx),
                                "trash-2",
                                theme.danger,
                                theme.danger_soft,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.move_to_trash(rel_trash.clone(), cx);
                                }),
                            )),
                    )
            }))
    }

    fn render_trash_view(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("trash-scroll")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p_4()
                    .rounded_xl()
                    .bg(theme.bg_surface)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(icon("trash-2", 20.0, theme.danger))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.text_primary)
                                            .child("Papelera de recuperación"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.text_secondary)
                                            .child("Puedes restaurar cualquier archivo eliminado o vaciar la papelera para liberar espacio."),
                                    ),
                            ),
                    )
                    .when(!self.trash_items.is_empty(), |this| {
                        this.child(
                            div()
                                .id("empty-trash-btn")
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(theme.danger_soft)
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.danger)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.empty_trash(cx);
                                }))
                                .child("Vaciar papelera"),
                        )
                    }),
            )
            .child(if self.trash_items.is_empty() {
                div()
                    .py_16()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(icon("check", 28.0, theme.success))
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text_secondary)
                            .child("La papelera está vacía"),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(self.trash_items.iter().enumerate().map(|(idx, item)| {
                        let id_restore = item.trash_id.clone();
                        let id_delete = item.trash_id.clone();
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .p_3()
                            .rounded_lg()
                            .bg(theme.bg_surface)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(icon(
                                        if item.is_dir { "folder" } else { "file" },
                                        18.0,
                                        theme.text_secondary,
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(theme.text_primary)
                                                    .child(item.display_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.text_muted)
                                                    .child(format!(
                                                        "Original: /{} · {} · Eliminado {}",
                                                        item.original_rel_path,
                                                        format_bytes(item.size_bytes),
                                                        format_local_datetime(item.deleted_at)
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id(("trash-restore", idx))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.accent_soft)
                                            .text_xs()
                                            .text_color(theme.accent)
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.restore_from_trash(id_restore.clone(), cx);
                                            }))
                                            .child(icon("rotate-ccw", 12.0, theme.accent))
                                            .child("Restaurar"),
                                    )
                                    .child(
                                        div()
                                            .id(("trash-delete-perm", idx))
                                            .p_2()
                                            .rounded_md()
                                            .bg(theme.danger_soft)
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.delete_trash_item_permanently(
                                                    id_delete.clone(),
                                                    cx,
                                                );
                                            }))
                                            .child(icon("trash-2", 13.0, theme.danger)),
                                    ),
                            )
                    }))
                    .into_any_element()
            })
    }

    fn render_status_bar(&self, theme: Theme) -> impl IntoElement {
        let sync_state = self
            .active_drive_id
            .and_then(|id| self.sync_states.get(&id))
            .cloned()
            .unwrap_or(SyncState::Synced { last_synced: None });

        let (status_icon, status_color) = match &sync_state {
            SyncState::Synced { .. } => ("cloud", theme.success),
            SyncState::Syncing { .. } => ("refresh-cw", theme.accent),
            SyncState::Uploading { .. } => ("cloud-upload", theme.accent),
            SyncState::Offline { .. } => ("cloud-off", theme.warning),
            SyncState::Error { .. } => ("cloud-off", theme.danger),
        };

        let status_label = if self.active_drive_id.is_some() {
            sync_state.status_label()
        } else {
            "Sin unidades conectadas".to_string()
        };

        let visible_count = self.visible_entries().len();

        div()
            .h(px(32.0))
            .flex_shrink_0()
            .px_4()
            .flex()
            .items_center()
            .justify_between()
            .bg(theme.bg_sidebar)
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(status_icon, 14.0, status_color))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(status_color)
                            .child(status_label),
                    )
                    .when_some(self.toast.as_ref(), |this, toast| {
                        this.child(div().text_xs().text_color(theme.text_muted).child("·"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if toast.is_error {
                                        theme.danger
                                    } else {
                                        theme.text_secondary
                                    })
                                    .child(toast.message.clone()),
                            )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .when(self.active_drive_id.is_some(), |this| {
                        this.child(format!("{visible_count} elementos"))
                    })
                    .when_some(self.active_drive(), |this, drive| {
                        this.child(format!("Proveedor: {}", drive.provider.display_name()))
                    }),
            )
    }
}

impl Focusable for GitDriveApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GitDriveApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let selected_entry = self.selected_entry().cloned();

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_app)
            .text_color(theme.text_primary)
            .track_focus(&self.focus_handle)
            // Main 3-column body
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(theme, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(self.render_toolbar(theme, cx))
                            .child(self.render_main_content(theme, cx)),
                    )
                    .when_some(selected_entry.as_ref(), |this, entry| {
                        this.child(render_inspector_panel(
                            entry,
                            self.inspector_tab,
                            self.text_preview.as_ref(),
                            &self.file_versions,
                            self.loading_versions,
                            theme,
                            cx,
                        ))
                    }),
            )
            // Status bar
            .child(self.render_status_bar(theme))
            // Active modal overlay
            .when_some(self.modal.as_ref(), |this, modal| {
                this.child(render_active_modal(modal, theme, cx))
            })
    }
}

fn toolbar_btn(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py(px(6.0))
        .rounded_lg()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border_strong)
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(move |s| s.bg(theme.bg_surface_hover))
        .on_click(on_click)
        .child(icon(icon_name, 14.0, theme.text_secondary))
        .child(label)
}

fn view_toggle_btn(
    id: &'static str,
    icon_name: &'static str,
    active: bool,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .p(px(5.0))
        .rounded_md()
        .cursor_pointer()
        .bg(if active {
            theme.accent_soft
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(theme.bg_surface_hover))
        .on_click(on_click)
        .child(icon(
            icon_name,
            14.0,
            if active {
                theme.accent
            } else {
                theme.text_secondary
            },
        ))
}

fn row_icon_btn(
    id: (&'static str, usize),
    icon_name: &'static str,
    color: gpui::Hsla,
    hover_bg: gpui::Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .p_1()
        .rounded_md()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .child(icon(icon_name, 14.0, color))
}

fn infer_drive_name_from_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    trimmed
        .rsplit(['/', ':'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("Mi Unidad")
        .to_string()
}
