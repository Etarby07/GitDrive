use std::fs;
use std::path::Path;

use chrono::{DateTime, Local, Utc};
use gpui::{
    AnyElement, Context, IntoElement, ObjectFit, Styled, div, img, prelude::*, px,
};

use crate::domain::{DriveEntry, FileVersion, PreviewKind, format_bytes};
use crate::ui::app_view::{GitDriveApp, InspectorTab};
use crate::ui::icons::{entry_icon_and_color, icon};
use crate::ui::theme::Theme;

/// Maximum text preview payload (192 KB) so huge log files never stall 120 FPS rendering.
const MAX_TEXT_PREVIEW_BYTES: usize = 192 * 1024;

/// Loads text content safely for preview, returning `(content, truncated)`.
pub fn load_text_preview(path: &Path) -> Option<(String, bool)> {
    let bytes = fs::read(path).ok()?;
    if bytes.iter().take(4096).any(|&b| b == 0) {
        return None;
    }
    let truncated = bytes.len() > MAX_TEXT_PREVIEW_BYTES;
    let slice = if truncated {
        &bytes[..MAX_TEXT_PREVIEW_BYTES]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice).into_owned();
    Some((text, truncated))
}

/// Renders the right-hand Inspector & Preview drawer for the currently selected item.
pub fn render_inspector_panel(
    entry: &DriveEntry,
    active_tab: InspectorTab,
    text_preview: Option<&(String, bool)>,
    versions: &[FileVersion],
    loading_versions: bool,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    let (icon_name, icon_color) = entry_icon_and_color(entry);
    let rel_path = entry.rel_path.clone();
    let abs_path = entry.abs_path.clone();
    let entry_name = entry.name.clone();
    let is_dir = entry.is_dir;

    div()
        .w(px(370.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme.bg_sidebar)
        .border_l_1()
        .border_color(theme.border)
        // Header
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .flex_1()
                        .child(icon(icon_name, 16.0, icon_color))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(entry.name.clone()),
                        ),
                )
                .child(
                    div()
                        .id("close-inspector")
                        .p_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.bg_surface_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.clear_selection(cx);
                        }))
                        .child(icon("x", 15.0, theme.text_secondary)),
                ),
        )
        // Tabs: Vista previa | Historial de versiones (for files)
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.border)
                .child(tab_button(
                    "tab-preview",
                    "eye",
                    "Vista previa",
                    active_tab == InspectorTab::Preview,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.set_inspector_tab(InspectorTab::Preview, cx);
                    }),
                ))
                .when(!is_dir, |this| {
                    this.child(tab_button(
                        "tab-history",
                        "history",
                        "Historial de versiones",
                        active_tab == InspectorTab::History,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.set_inspector_tab(InspectorTab::History, cx);
                        }),
                    ))
                }),
        )
        // Body
        .child(
            div()
                .id("inspector-scroll")
                .flex_1()
                .overflow_y_scroll()
                .p_4()
                .child(match active_tab {
                    InspectorTab::Preview => {
                        render_preview_body(entry, text_preview, theme, cx)
                    }
                    InspectorTab::History => {
                        render_history_body(&rel_path, versions, loading_versions, theme, cx)
                    }
                }),
        )
        // Action bar footer
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.bg_surface)
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(action_chip(
                            "insp-export",
                            "download",
                            if is_dir { "Descargar .zip" } else { "Descargar" },
                            theme,
                            false,
                            cx.listener({
                                let rel = rel_path.clone();
                                let name = entry_name.clone();
                                move |this, _, window, cx| {
                                    this.export_entry_prompt(rel.clone(), name.clone(), is_dir, window, cx);
                                }
                            }),
                        ))
                        .child(action_chip(
                            "insp-open-sys",
                            "external-link",
                            "Abrir fuera",
                            theme,
                            false,
                            cx.listener({
                                let abs = abs_path.clone();
                                move |this, _, _, cx| {
                                    this.open_with_system_app(&abs, cx);
                                }
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(action_chip(
                            "insp-rename",
                            "pencil",
                            "Renombrar",
                            theme,
                            false,
                            cx.listener({
                                let rel = rel_path.clone();
                                let name = entry_name.clone();
                                move |this, _, window, cx| {
                                    this.open_rename_modal(rel.clone(), name.clone(), window, cx);
                                }
                            }),
                        ))
                        .child(action_chip(
                            "insp-move",
                            "folder-input",
                            "Mover",
                            theme,
                            false,
                            cx.listener({
                                let rel = rel_path.clone();
                                move |this, _, _, cx| {
                                    this.open_move_modal(rel.clone(), cx);
                                }
                            }),
                        ))
                        .child(action_chip(
                            "insp-trash",
                            "trash-2",
                            "Papelera",
                            theme,
                            true,
                            cx.listener({
                                let rel = rel_path;
                                move |this, _, _, cx| {
                                    this.move_to_trash(rel.clone(), cx);
                                }
                            }),
                        )),
                ),
        )
        .into_any_element()
}

fn render_preview_body(
    entry: &DriveEntry,
    text_preview: Option<&(String, bool)>,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    let modified = format_local_datetime(entry.modified_at);
    let abs_path = entry.abs_path.clone();

    let preview_widget: AnyElement = if entry.is_dir {
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .py_8()
            .rounded_lg()
            .bg(theme.bg_surface)
            .border_1()
            .border_color(theme.border)
            .child(icon("folder", 48.0, gpui::rgb(0x60a5fa).into()))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.text_secondary)
                    .child("Carpeta"),
            )
            .child(
                div()
                    .id("insp-open-folder")
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(theme.accent)
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.accent_text)
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.accent_hover))
                    .on_click(cx.listener({
                        let rel = entry.rel_path.clone();
                        move |this, _, _, cx| {
                            this.navigate_to(rel.clone(), cx);
                        }
                    }))
                    .child("Abrir carpeta"),
            )
            .into_any_element()
    } else {
        match entry.preview_kind {
            PreviewKind::Image => div()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(px(260.0))
                .rounded_lg()
                .overflow_hidden()
                .bg(theme.bg_app)
                .border_1()
                .border_color(theme.border)
                .child(
                    img(entry.abs_path.clone())
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),

            PreviewKind::Markdown => match text_preview {
                Some((content, truncated)) => render_markdown_preview(content, *truncated, theme),
                None => render_external_card(entry, abs_path, theme, cx),
            },

            PreviewKind::Text => match text_preview {
                Some((content, truncated)) => render_text_code_preview(content, *truncated, theme),
                None => render_external_card(entry, abs_path, theme, cx),
            },

            PreviewKind::ExternalOnly => render_external_card(entry, abs_path, theme, cx),
        }
    };

    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(preview_widget)
        // Metadata card
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .bg(theme.bg_surface)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text_muted)
                        .child("DETALLES"),
                )
                .child(meta_row(
                    "Tipo",
                    if entry.is_dir {
                        "Carpeta"
                    } else {
                        entry.category.label()
                    },
                    theme,
                ))
                .when(!entry.is_dir, |this| {
                    this.child(meta_row("Tamaño", &format_bytes(entry.size_bytes), theme))
                })
                .child(meta_row("Modificado", &modified, theme))
                .child(meta_row("Ubicación", &format!("/{}", entry.rel_path), theme)),
        )
        .into_any_element()
}

fn render_external_card(
    entry: &DriveEntry,
    abs_path: std::path::PathBuf,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    let (icon_name, icon_color) = entry_icon_and_color(entry);
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .py_8()
        .px_4()
        .rounded_lg()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border)
        .child(icon(icon_name, 42.0, icon_color))
        .child(
            div()
                .text_xs()
                .text_color(theme.text_secondary)
                .text_center()
                .child("Este formato se abre mejor con tu aplicación predeterminada."),
        )
        .child(
            div()
                .id("preview-open-external")
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(theme.accent)
                .text_xs()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.accent_text)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.accent_hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_with_system_app(&abs_path, cx);
                }))
                .child(icon("external-link", 14.0, theme.accent_text))
                .child("Abrir con aplicación del sistema"),
        )
        .into_any_element()
}

fn render_text_code_preview(content: &str, truncated: bool, theme: Theme) -> AnyElement {
    let lines: Vec<String> = content.lines().take(250).map(ToOwned::to_owned).collect();

    div()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .rounded_lg()
        .bg(theme.bg_app)
        .border_1()
        .border_color(theme.border)
        .children(lines.into_iter().enumerate().map(|(idx, line)| {
            div()
                .flex()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .w(px(28.0))
                        .flex_shrink_0()
                        .text_right()
                        .text_color(theme.text_muted)
                        .child(format!("{}", idx + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme.text_primary)
                        .child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line
                        }),
                )
        }))
        .when(truncated || content.lines().count() > 250, |this| {
            this.child(
                div()
                    .pt_2()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child("Vista previa resumida. Pulsa «Abrir fuera» para ver el archivo completo."),
            )
        })
        .into_any_element()
}

fn render_markdown_preview(content: &str, truncated: bool, theme: Theme) -> AnyElement {
    let mut elements: Vec<AnyElement> = Vec::new();
    let mut in_code_block = false;
    let mut code_lines: Vec<String> = Vec::new();

    for raw_line in content.lines().take(300) {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            if in_code_block {
                let code_text = code_lines.join("\n");
                elements.push(
                    div()
                        .p_2()
                        .my_1()
                        .rounded_md()
                        .bg(theme.bg_app)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(theme.text_secondary)
                        .child(code_text)
                        .into_any_element(),
                );
                code_lines.clear();
            }
            in_code_block = !in_code_block;
            continue;
        }

        if in_code_block {
            code_lines.push(raw_line.to_string());
            continue;
        }

        if trimmed.is_empty() {
            elements.push(div().h(px(6.0)).into_any_element());
        } else if let Some(h1) = trimmed.strip_prefix("# ") {
            elements.push(
                div()
                    .text_base()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(theme.text_primary)
                    .pt_1()
                    .child(h1.to_string())
                    .into_any_element(),
            );
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            elements.push(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_primary)
                    .pt_1()
                    .child(h2.to_string())
                    .into_any_element(),
            );
        } else if let Some(h3) = trimmed.strip_prefix("### ") {
            elements.push(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.accent)
                    .child(h3.to_string())
                    .into_any_element(),
            );
        } else if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            elements.push(
                div()
                    .flex()
                    .gap_2()
                    .pl_2()
                    .text_xs()
                    .text_color(theme.text_secondary)
                    .child(div().text_color(theme.accent).child("•"))
                    .child(div().flex_1().child(bullet.to_string()))
                    .into_any_element(),
            );
        } else {
            elements.push(
                div()
                    .text_xs()
                    .text_color(theme.text_secondary)
                    .child(raw_line.to_string())
                    .into_any_element(),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .rounded_lg()
        .bg(theme.bg_surface)
        .border_1()
        .border_color(theme.border)
        .children(elements)
        .when(truncated, |this| {
            this.child(
                div()
                    .pt_2()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .child("Documento largo resumido en vista previa."),
            )
        })
        .into_any_element()
}

fn render_history_body(
    rel_path: &str,
    versions: &[FileVersion],
    loading: bool,
    theme: Theme,
    cx: &mut Context<GitDriveApp>,
) -> AnyElement {
    if loading {
        return div()
            .py_8()
            .flex()
            .justify_center()
            .text_xs()
            .text_color(theme.text_muted)
            .child("Cargando historial de versiones...")
            .into_any_element();
    }

    if versions.is_empty() {
        return div()
            .py_8()
            .px_3()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .child(icon("history", 28.0, theme.text_muted))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.text_muted)
                    .text_center()
                    .child("Aún no hay versiones anteriores guardadas para este archivo."),
            )
            .into_any_element();
    }

    div()
        .flex()
        .flex_col()
        .gap_2()
        .children(versions.iter().enumerate().map(|(idx, version)| {
            let is_current = idx == 0;
            let date_label = format_local_datetime(version.timestamp);
            let rel = rel_path.to_string();
            let snapshot_id = version.snapshot_id.clone();

            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .bg(theme.bg_surface)
                .border_1()
                .border_color(if is_current {
                    theme.accent
                } else {
                    theme.border
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child(date_label),
                        )
                        .when(is_current, |this| {
                            this.child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(theme.accent_soft)
                                    .text_xs()
                                    .text_color(theme.accent)
                                    .child("Actual"),
                            )
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.text_secondary)
                        .child(version.summary.clone()),
                )
                .when(!is_current, |this| {
                    this.child(
                        div()
                            .id(("restore-ver", idx))
                            .mt_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme.bg_surface_hover)
                            .border_1()
                            .border_color(theme.border_strong)
                            .text_xs()
                            .text_color(theme.text_primary)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.accent).text_color(theme.accent_text))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.restore_file_version(rel.clone(), snapshot_id.clone(), cx);
                            }))
                            .child(icon("rotate-ccw", 12.0, theme.text_secondary))
                            .child("Restaurar esta versión"),
                    )
                })
        }))
        .into_any_element()
}

fn tab_button(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    active: bool,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .text_xs()
        .font_weight(if active {
            gpui::FontWeight::SEMIBOLD
        } else {
            gpui::FontWeight::NORMAL
        })
        .bg(if active {
            theme.accent_soft
        } else {
            gpui::transparent_black()
        })
        .text_color(if active {
            theme.accent
        } else {
            theme.text_secondary
        })
        .hover(move |s| s.bg(theme.bg_surface_hover))
        .on_click(on_click)
        .child(icon(
            icon_name,
            13.0,
            if active {
                theme.accent
            } else {
                theme.text_secondary
            },
        ))
        .child(label)
}

fn action_chip(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    theme: Theme,
    danger: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let fg = if danger {
        theme.danger
    } else {
        theme.text_primary
    };
    let hover_bg = if danger {
        theme.danger_soft
    } else {
        theme.bg_surface_hover
    };

    div()
        .id(id)
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .px_2()
        .py(px(6.0))
        .rounded_md()
        .bg(theme.bg_app)
        .border_1()
        .border_color(theme.border)
        .text_xs()
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .child(icon(icon_name, 13.0, fg))
        .child(label)
}

fn meta_row(label: &str, value: &str, theme: Theme) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .text_xs()
        .child(div().text_color(theme.text_muted).child(label.to_string()))
        .child(
            div()
                .text_color(theme.text_primary)
                .truncate()
                .child(value.to_string()),
        )
}

pub fn format_local_datetime(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Local).format("%d/%m/%Y · %H:%M").to_string()
}
