use std::path::PathBuf;

use gpui::{AnyElement, Context, Entity, IntoElement, Styled, div, prelude::*, px};
use uuid::Uuid;

use crate::domain::{AuthKind, LargeFileWarning, ProviderKind, format_bytes};
use crate::ui::app_view::GitDriveApp;
use crate::ui::icons::icon;
use crate::ui::text_input::TextInput;
use crate::ui::theme::Theme;

/// Result status displayed inside the "Conectar unidad" wizard.
#[derive(Debug, Clone)]
pub enum ConnectionTestState {
    Idle,
    Testing,
    Success(String),
    Failed(String),
}

/// Strictly typed active modal state (only one modal can be open at a time).
pub enum ActiveModal {
    ConnectDrive {
        name_input: Entity<TextInput>,
        url_input: Entity<TextInput>,
        username_input: Entity<TextInput>,
        token_input: Entity<TextInput>,
        ssh_key_input: Entity<TextInput>,
        auth_kind: AuthKind,
        test_state: ConnectionTestState,
        connecting: bool,
    },
    NewFolder {
        input: Entity<TextInput>,
        error: Option<String>,
    },
    RenameEntry {
        rel_path: String,
        input: Entity<TextInput>,
        error: Option<String>,
    },
    MoveEntry {
        rel_path: String,
        folders: Vec<String>,
        selected_target: String,
    },
    LargeFilesWarning {
        warnings: Vec<LargeFileWarning>,
        pending_sources: Vec<PathBuf>,
        enabling_lfs: bool,
    },
    ConfirmDisconnect {
        drive_id: Uuid,
        drive_name: String,
        delete_local_files: bool,
    },
}

pub fn render_active_modal(
    modal: &ActiveModal,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    let dialog_content = match modal {
        ActiveModal::ConnectDrive {
            name_input,
            url_input,
            username_input,
            token_input,
            ssh_key_input,
            auth_kind,
            test_state,
            connecting,
        } => render_connect_drive_modal(
            name_input,
            url_input,
            username_input,
            token_input,
            ssh_key_input,
            *auth_kind,
            test_state,
            *connecting,
            theme,
            cx,
        ),
        ActiveModal::NewFolder { input, error } => {
            render_new_folder_modal(input, error.as_deref(), theme, cx)
        }
        ActiveModal::RenameEntry {
            rel_path,
            input,
            error,
        } => render_rename_modal(rel_path, input, error.as_deref(), theme, cx),
        ActiveModal::MoveEntry {
            rel_path,
            folders,
            selected_target,
        } => render_move_modal(rel_path, folders, selected_target, theme, cx),
        ActiveModal::LargeFilesWarning {
            warnings,
            enabling_lfs,
            ..
        } => render_large_files_modal(warnings, *enabling_lfs, theme, cx),
        ActiveModal::ConfirmDisconnect {
            drive_id,
            drive_name,
            delete_local_files,
        } => render_disconnect_modal(*drive_id, drive_name, *delete_local_files, theme, cx),
    };

    div()
        .id("modal-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.bg_backdrop)
        .on_click(cx.listener(|this, _, _, cx| {
            this.close_modal(cx);
        }))
        .child(
            div()
                .id("modal-card")
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(dialog_content),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_connect_drive_modal(
    name_input: &Entity<TextInput>,
    url_input: &Entity<TextInput>,
    username_input: &Entity<TextInput>,
    token_input: &Entity<TextInput>,
    ssh_key_input: &Entity<TextInput>,
    auth_kind: AuthKind,
    test_state: &ConnectionTestState,
    connecting: bool,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    let url_val = url_input.read(cx).text().to_string();
    let provider = ProviderKind::detect_from_url(&url_val);

    div()
        .w(px(520.0))
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .rounded_xl()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border_strong)
        .shadow_lg()
        // Header
        .child(modal_header(
            "Conectar nueva unidad",
            "Vincula un espacio de almacenamiento (GitHub, GitLab, Gitea, Forgejo o Bitbucket).",
            theme,
            cx,
        ))
        // Name field
        .child(labeled_field(
            "Nombre de la unidad",
            None,
            input_shell(name_input.clone(), theme),
            theme,
        ))
        // URL field with live provider badge
        .child(labeled_field(
            "Dirección del espacio en la nube (URL)",
            if url_val.trim().is_empty() {
                None
            } else {
                Some(provider.display_name())
            },
            input_shell(url_input.clone(), theme),
            theme,
        ))
        // Auth method selector
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text_secondary)
                        .child("Método de acceso"),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(auth_pill(
                            "auth-pat",
                            "Token de acceso",
                            auth_kind == AuthKind::PersonalAccessToken,
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.set_wizard_auth_kind(AuthKind::PersonalAccessToken, cx);
                            }),
                        ))
                        .child(auth_pill(
                            "auth-ssh",
                            "Clave SSH",
                            auth_kind == AuthKind::SshKey,
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.set_wizard_auth_kind(AuthKind::SshKey, cx);
                            }),
                        ))
                        .child(auth_pill(
                            "auth-none",
                            "Espacio público",
                            auth_kind == AuthKind::None,
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.set_wizard_auth_kind(AuthKind::None, cx);
                            }),
                        )),
                ),
        )
        // Credential inputs depending on auth kind
        .when(auth_kind == AuthKind::PersonalAccessToken, |this| {
            this.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(labeled_field(
                        "Token personal (cifrado con AES-256 en este equipo)",
                        None,
                        input_shell(token_input.clone(), theme),
                        theme,
                    ))
                    .child(labeled_field(
                        "Usuario (opcional, se detecta automáticamente)",
                        None,
                        input_shell(username_input.clone(), theme),
                        theme,
                    )),
            )
        })
        .when(auth_kind == AuthKind::SshKey, |this| {
            this.child(labeled_field(
                "Ruta de la clave privada SSH",
                None,
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().child(input_shell(ssh_key_input.clone(), theme)))
                    .child(
                        div()
                            .id("browse-ssh-key")
                            .px_3()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .bg(theme.bg_surface_hover)
                            .border_1()
                            .border_color(theme.border_strong)
                            .text_xs()
                            .text_color(theme.text_primary)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.bg_surface_active))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_ssh_key_path(window, cx);
                            }))
                            .child("Examinar..."),
                    ),
                theme,
            ))
        })
        // Connection test feedback banner
        .when(!matches!(test_state, ConnectionTestState::Idle), |this| {
            let (bg, fg, icon_name, text) = match test_state {
                ConnectionTestState::Idle => (
                    theme.bg_badge,
                    theme.text_secondary,
                    "cloud",
                    String::new(),
                ),
                ConnectionTestState::Testing => (
                    theme.accent_soft,
                    theme.accent,
                    "refresh-cw",
                    "Comprobando conexión con la nube...".to_string(),
                ),
                ConnectionTestState::Success(msg) => {
                    (theme.success_soft, theme.success, "check", msg.clone())
                }
                ConnectionTestState::Failed(msg) => (
                    theme.danger_soft,
                    theme.danger,
                    "alert-triangle",
                    msg.clone(),
                ),
            };
            this.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(bg)
                    .text_xs()
                    .text_color(fg)
                    .child(icon(icon_name, 14.0, fg))
                    .child(div().flex_1().child(text)),
            )
        })
        // Footer buttons
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pt_2()
                .child(
                    div()
                        .id("wizard-test-conn")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(theme.bg_app)
                        .border_1()
                        .border_color(theme.border_strong)
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.bg_surface_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.test_wizard_connection(cx);
                        }))
                        .child(icon("shield-check", 14.0, theme.accent))
                        .child("Probar conexión"),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(secondary_button(
                            "wizard-cancel",
                            "Cancelar",
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.close_modal(cx);
                            }),
                        ))
                        .child(primary_button(
                            "wizard-submit",
                            if connecting {
                                "Conectando..."
                            } else {
                                "Añadir unidad"
                            },
                            theme,
                            cx.listener(|this, _, _, cx| {
                                this.submit_connect_drive(cx);
                            }),
                        )),
                ),
        )
        .into_any_element()
}

fn render_new_folder_modal(
    input: &Entity<TextInput>,
    error: Option<&str>,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    div()
        .w(px(400.0))
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .rounded_xl()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border_strong)
        .shadow_lg()
        .child(modal_header(
            "Nueva carpeta",
            "Organiza tus archivos en carpetas sincronizadas automáticamente.",
            theme,
            cx,
        ))
        .child(labeled_field(
            "Nombre de la carpeta",
            None,
            input_shell(input.clone(), theme),
            theme,
        ))
        .when_some(error, |this, err| {
            this.child(
                div()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(err.to_string()),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(secondary_button(
                    "new-folder-cancel",
                    "Cancelar",
                    theme,
                    cx.listener(|this, _, _, cx| this.close_modal(cx)),
                ))
                .child(primary_button(
                    "new-folder-create",
                    "Crear carpeta",
                    theme,
                    cx.listener(|this, _, _, cx| this.submit_new_folder(cx)),
                )),
        )
        .into_any_element()
}

fn render_rename_modal(
    rel_path: &str,
    input: &Entity<TextInput>,
    error: Option<&str>,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    div()
        .w(px(400.0))
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .rounded_xl()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border_strong)
        .shadow_lg()
        .child(modal_header(
            "Renombrar elemento",
            &format!("Ubicación actual: /{rel_path}"),
            theme,
            cx,
        ))
        .child(labeled_field(
            "Nuevo nombre",
            None,
            input_shell(input.clone(), theme),
            theme,
        ))
        .when_some(error, |this, err| {
            this.child(
                div()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(err.to_string()),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(secondary_button(
                    "rename-cancel",
                    "Cancelar",
                    theme,
                    cx.listener(|this, _, _, cx| this.close_modal(cx)),
                ))
                .child(primary_button(
                    "rename-save",
                    "Guardar nombre",
                    theme,
                    cx.listener(|this, _, _, cx| this.submit_rename_entry(cx)),
                )),
        )
        .into_any_element()
}

fn render_move_modal(
    rel_path: &str,
    folders: &[String],
    selected_target: &str,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    div()
        .w(px(420.0))
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .rounded_xl()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border_strong)
        .shadow_lg()
        .child(modal_header(
            "Mover a carpeta",
            &format!("Selecciona el destino para «{rel_path}»"),
            theme,
            cx,
        ))
        .child(
            div()
                .id("move-folder-list")
                .max_h(px(240.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_lg()
                .bg(theme.bg_app)
                .border_1()
                .border_color(theme.border)
                .children(folders.iter().enumerate().map(|(idx, folder)| {
                    let is_selected = folder == selected_target;
                    let label = if folder.is_empty() {
                        "Raíz de la unidad (/)".to_string()
                    } else {
                        format!("/{folder}")
                    };
                    let target_clone = folder.clone();
                    div()
                        .id(("move-target", idx))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if is_selected {
                            theme.accent_soft
                        } else {
                            gpui::transparent_black()
                        })
                        .hover(move |s| s.bg(theme.bg_surface_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_move_target(target_clone.clone(), cx);
                        }))
                        .child(icon("folder", 15.0, gpui::rgb(0x60a5fa).into()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(if is_selected {
                                    theme.accent
                                } else {
                                    theme.text_primary
                                })
                                .child(label),
                        )
                })),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(secondary_button(
                    "move-cancel",
                    "Cancelar",
                    theme,
                    cx.listener(|this, _, _, cx| this.close_modal(cx)),
                ))
                .child(primary_button(
                    "move-confirm",
                    "Mover aquí",
                    theme,
                    cx.listener(|this, _, _, cx| this.submit_move_entry(cx)),
                )),
        )
        .into_any_element()
}

fn render_large_files_modal(
    warnings: &[LargeFileWarning],
    enabling_lfs: bool,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    let lfs_installed = warnings.first().is_some_and(|w| w.lfs_installed);
    let is_github = warnings
        .first()
        .is_some_and(|w| w.provider == ProviderKind::GitHub);

    let subtitle = if is_github {
        "GitHub bloquea archivos de más de 100 MB si no se activa el soporte para archivos grandes (Git LFS)."
    } else {
        "Uno o más archivos superan los 95 MB. Activar el soporte para archivos grandes (Git LFS) mantiene tu unidad rápida."
    };

    div()
        .w(px(480.0))
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .rounded_xl()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.warning)
        .shadow_lg()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(icon("alert-triangle", 22.0, theme.warning))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child("Archivo grande detectado (>95 MB)"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .child(subtitle),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .rounded_lg()
                .bg(theme.bg_app)
                .border_1()
                .border_color(theme.border)
                .children(warnings.iter().map(|w| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .child(
                            div()
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(w.file_name.clone()),
                        )
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.warning)
                                .child(format_bytes(w.size_bytes)),
                        )
                })),
        )
        .when(!lfs_installed, |this| {
            this.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(theme.warning_soft)
                    .text_xs()
                    .text_color(theme.warning)
                    .child("Git LFS no está instalado en este equipo. Puedes instalarlo gratis desde https://git-lfs.com para subir archivos grandes."),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(secondary_button(
                    "lfs-cancel",
                    "Cancelar",
                    theme,
                    cx.listener(|this, _, _, cx| this.close_modal(cx)),
                ))
                .when(!is_github, |this| {
                    this.child(secondary_button(
                        "lfs-upload-anyway",
                        "Subir igualmente",
                        theme,
                        cx.listener(|this, _, _, cx| this.confirm_large_upload_without_lfs(cx)),
                    ))
                })
                .when(lfs_installed, |this| {
                    this.child(primary_button(
                        "lfs-enable-and-upload",
                        if enabling_lfs {
                            "Activando..."
                        } else {
                            "Activar soporte LFS y subir"
                        },
                        theme,
                        cx.listener(|this, _, _, cx| this.enable_lfs_and_upload(cx)),
                    ))
                }),
        )
        .into_any_element()
}

fn render_disconnect_modal(
    drive_id: Uuid,
    drive_name: &str,
    delete_local_files: bool,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    div()
        .w(px(420.0))
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .rounded_xl()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border_strong)
        .shadow_lg()
        .child(modal_header(
            "Desconectar unidad",
            &format!(
                "«{drive_name}» dejará de aparecer en GitDrive. Tus archivos en la nube seguirán intactos."
            ),
            theme,
            cx,
        ))
        .child(
            div()
                .id("toggle-delete-local")
                .flex()
                .items_center()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(theme.bg_app)
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_disconnect_delete_local(cx);
                }))
                .child(
                    div()
                        .size(px(16.0))
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(if delete_local_files {
                            theme.accent
                        } else {
                            theme.border_strong
                        })
                        .bg(if delete_local_files {
                            theme.accent
                        } else {
                            gpui::transparent_black()
                        })
                        .when(delete_local_files, |this| {
                            this.child(icon("check", 11.0, theme.accent_text))
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.text_primary)
                        .child("Liberar también la copia local en este equipo"),
                ),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(secondary_button(
                    "disconnect-cancel",
                    "Cancelar",
                    theme,
                    cx.listener(|this, _, _, cx| this.close_modal(cx)),
                ))
                .child(
                    div()
                        .id("disconnect-confirm")
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .bg(theme.danger)
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui::white())
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm_disconnect_drive(drive_id, delete_local_files, cx);
                        }))
                        .child("Desconectar"),
                ),
        )
        .into_any_element()
}

fn modal_header(
    title: &str,
    subtitle: &str,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.text_secondary)
                        .child(subtitle.to_string()),
                ),
        )
        .child(
            div()
                .id("modal-close-x")
                .p_1()
                .rounded_md()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.bg_surface_hover))
                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx)))
                .child(icon("x", 15.0, theme.text_secondary)),
        )
}

fn labeled_field(
    label: &str,
    badge: Option<&str>,
    child: impl IntoElement,
    theme: Theme,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text_secondary)
                        .child(label.to_string()),
                )
                .when_some(badge, |this, b| {
                    this.child(
                        div()
                            .px_2()
                            .py(px(1.0))
                            .rounded_full()
                            .bg(theme.accent_soft)
                            .text_xs()
                            .text_color(theme.accent)
                            .child(b.to_string()),
                    )
                }),
        )
        .child(child)
}

fn input_shell(input: Entity<TextInput>, theme: Theme) -> impl IntoElement {
    div()
        .w_full()
        .px_3()
        .py(px(7.0))
        .rounded_md()
        .bg(theme.bg_input)
        .border_1()
        .border_color(theme.border_strong)
        .child(input)
}

fn auth_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .py_2()
        .px_3()
        .rounded_md()
        .text_center()
        .text_xs()
        .font_weight(if active {
            gpui::FontWeight::SEMIBOLD
        } else {
            gpui::FontWeight::NORMAL
        })
        .bg(if active {
            theme.accent_soft
        } else {
            theme.bg_app
        })
        .border_1()
        .border_color(if active { theme.accent } else { theme.border })
        .text_color(if active {
            theme.accent
        } else {
            theme.text_secondary
        })
        .cursor_pointer()
        .hover(move |s| s.bg(theme.bg_surface_hover))
        .on_click(on_click)
        .child(label)
}

fn primary_button(
    id: &'static str,
    label: &'static str,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_4()
        .py_2()
        .rounded_md()
        .bg(theme.accent)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.accent_text)
        .cursor_pointer()
        .hover(move |s| s.bg(theme.accent_hover))
        .on_click(on_click)
        .child(label)
}

fn secondary_button(
    id: &'static str,
    label: &'static str,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .bg(theme.bg_app)
        .border_1()
        .border_color(theme.border_strong)
        .text_xs()
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(move |s| s.bg(theme.bg_surface_hover))
        .on_click(on_click)
        .child(label)
}
