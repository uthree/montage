//! Auris Studio-style application menu and pinned title-bar menu shortcuts.
//!
//! Frequently used categories (`File`, `Edit`, `View`) are pinned directly in the title bar
//! alongside the hamburger button when the window is wide enough, while the hamburger button
//! opens the full two-pane application menu containing every category.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use atelier::{ActiveTheme, Button, ControlSize};
use gpui::{
    AnyElement, Bounds, Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    SharedString, Window, anchored, canvas, deferred, div, point, prelude::*, px,
};
use montage_i18n::{Key, Language, t};

use crate::app::{MontageApp, RightTab};
use crate::keymap::{CommandId, Keymap};

/// Last painted bounds of pinned title-bar menu buttons, used to anchor their dropdowns.
pub(crate) type MenuTitleBounds = Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>;

/// Height of one command row in the open menu.
const ROW_HEIGHT: Pixels = px(24.0);

/// Narrowest width of the command column.
const COMMAND_MIN_WIDTH: Pixels = px(260.0);

/// Widest width of the command column before labels truncate.
const COMMAND_MAX_WIDTH: Pixels = px(420.0);

/// Fixed width reserved for the checkmark column so labels stay aligned.
const CHECK_WIDTH: Pixels = px(14.0);

/// Checkmark glyph for toggled rows.
const CHECK: &str = "✓";

/// Categories pinned directly in the title bar, matching Auris Studio's defaults.
pub(crate) const PINNED_CATEGORIES: &[MenuCategory] =
    &[MenuCategory::File, MenuCategory::Edit, MenuCategory::View];

/// Top-level menu categories in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCategory {
    File,
    Edit,
    Timeline,
    Transport,
    View,
}

/// Every action reachable from the application menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppMenuAction {
    NewProject,
    OpenProject,
    SaveProject,
    ImportMedia,
    ImportSrt,
    ExportVideo,
    OpenSettings,
    Undo,
    Redo,
    CopyClip,
    PasteClip,
    DeleteClip,
    SplitClip,
    AddMarker,
    ZoomIn,
    ZoomOut,
    PlayPause,
    StepBack,
    StepForward,
    JumpStart,
    JumpEnd,
    ToggleTheme,
    ShowInspector,
    ShowDialogue,
    ShowAgent,
}

/// Snapshot of workspace state needed to build the application menu model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AppMenuState {
    pub can_undo: bool,
    pub can_redo: bool,
    pub has_selection: bool,
    pub has_clipboard: bool,
    pub is_exporting: bool,
    pub right_tab: RightTab,
}

/// One row inside an application menu category.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuRow {
    Separator,
    Command {
        label: SharedString,
        action: AppMenuAction,
        shortcut: SharedString,
        enabled: bool,
        checked: bool,
    },
}

/// One category in the application menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuSection {
    pub category: MenuCategory,
    pub name: SharedString,
    pub rows: Vec<MenuRow>,
}

/// Open state of the application menu or a pinned title-bar dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OpenAppMenu {
    /// Opened from a pinned title-bar category button rather than the hamburger button.
    pub from_titlebar: bool,
    /// Active category index into [`build_sections`].
    pub section: usize,
    /// Highlighted row index within the active category, if any.
    pub highlighted: Option<usize>,
}

impl OpenAppMenu {
    /// Opens the full two-pane menu at the first category with no row pre-highlighted.
    pub(crate) fn hamburger() -> Self {
        Self {
            from_titlebar: false,
            section: 0,
            highlighted: None,
        }
    }

    /// Opens a single-category dropdown anchored beneath a pinned title-bar button.
    pub(crate) fn titlebar(section: usize) -> Self {
        Self {
            from_titlebar: true,
            section,
            highlighted: None,
        }
    }
}

fn command(
    label: impl Into<SharedString>,
    action: AppMenuAction,
    shortcut: impl Into<SharedString>,
    enabled: bool,
    checked: bool,
) -> MenuRow {
    MenuRow::Command {
        label: label.into(),
        action,
        shortcut: shortcut.into(),
        enabled,
        checked,
    }
}

/// Builds the localized application menu categories and rows for the current state.
pub(crate) fn build_sections(
    language: Language,
    keymap: &Keymap,
    state: AppMenuState,
) -> Vec<MenuSection> {
    let tr = |key: Key| -> SharedString { t(key, language).into() };
    let key = |cmd: CommandId| -> SharedString { keymap.primary_display(cmd).into() };

    let file = MenuSection {
        category: MenuCategory::File,
        name: tr(Key::MenuFile),
        rows: vec![
            command(
                tr(Key::MenuNewProject),
                AppMenuAction::NewProject,
                key(CommandId::NewProject),
                true,
                false,
            ),
            command(
                tr(Key::MenuOpenProject),
                AppMenuAction::OpenProject,
                key(CommandId::OpenProject),
                true,
                false,
            ),
            command(
                tr(Key::MenuSave),
                AppMenuAction::SaveProject,
                key(CommandId::SaveProject),
                true,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::MenuImportMedia),
                AppMenuAction::ImportMedia,
                "",
                true,
                false,
            ),
            command(
                tr(Key::MenuImportSrt),
                AppMenuAction::ImportSrt,
                "",
                true,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::MenuExportVideo),
                AppMenuAction::ExportVideo,
                key(CommandId::ExportVideo),
                !state.is_exporting,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::MenuSettings),
                AppMenuAction::OpenSettings,
                key(CommandId::OpenSettings),
                true,
                false,
            ),
        ],
    };

    let edit = MenuSection {
        category: MenuCategory::Edit,
        name: tr(Key::MenuEdit),
        rows: vec![
            command(
                tr(Key::MenuUndo),
                AppMenuAction::Undo,
                key(CommandId::Undo),
                state.can_undo,
                false,
            ),
            command(
                tr(Key::MenuRedo),
                AppMenuAction::Redo,
                key(CommandId::Redo),
                state.can_redo,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::TimelineCopy),
                AppMenuAction::CopyClip,
                key(CommandId::CopyClip),
                state.has_selection,
                false,
            ),
            command(
                tr(Key::TimelinePasteAtPlayhead),
                AppMenuAction::PasteClip,
                key(CommandId::PasteClip),
                state.has_clipboard,
                false,
            ),
            command(
                tr(Key::TimelineDelete),
                AppMenuAction::DeleteClip,
                key(CommandId::DeleteClip),
                state.has_selection,
                false,
            ),
        ],
    };

    let timeline = MenuSection {
        category: MenuCategory::Timeline,
        name: tr(Key::PanelsTimeline),
        rows: vec![
            command(
                tr(Key::TimelineSplitAtPlayhead),
                AppMenuAction::SplitClip,
                key(CommandId::SplitClip),
                state.has_selection,
                false,
            ),
            command(
                tr(Key::SettingsCmdAddMarker),
                AppMenuAction::AddMarker,
                key(CommandId::AddMarker),
                true,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::SettingsCmdZoomIn),
                AppMenuAction::ZoomIn,
                key(CommandId::ZoomIn),
                true,
                false,
            ),
            command(
                tr(Key::SettingsCmdZoomOut),
                AppMenuAction::ZoomOut,
                key(CommandId::ZoomOut),
                true,
                false,
            ),
        ],
    };

    let transport = MenuSection {
        category: MenuCategory::Transport,
        name: tr(Key::SettingsKeysGroupTransport),
        rows: vec![
            command(
                tr(Key::SettingsCmdPlayPause),
                AppMenuAction::PlayPause,
                key(CommandId::PlayPause),
                true,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::SettingsCmdStepBack),
                AppMenuAction::StepBack,
                key(CommandId::StepBack),
                true,
                false,
            ),
            command(
                tr(Key::SettingsCmdStepForward),
                AppMenuAction::StepForward,
                key(CommandId::StepForward),
                true,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::SettingsCmdJumpStart),
                AppMenuAction::JumpStart,
                key(CommandId::JumpStart),
                true,
                false,
            ),
            command(
                tr(Key::SettingsCmdJumpEnd),
                AppMenuAction::JumpEnd,
                key(CommandId::JumpEnd),
                true,
                false,
            ),
        ],
    };

    let view = MenuSection {
        category: MenuCategory::View,
        name: tr(Key::MenuView),
        rows: vec![
            command(
                tr(Key::MenuToggleTheme),
                AppMenuAction::ToggleTheme,
                key(CommandId::ToggleTheme),
                true,
                false,
            ),
            MenuRow::Separator,
            command(
                tr(Key::PanelsInspector),
                AppMenuAction::ShowInspector,
                "",
                true,
                state.right_tab == RightTab::Inspector,
            ),
            command(
                tr(Key::PanelsDialogue),
                AppMenuAction::ShowDialogue,
                "",
                true,
                state.right_tab == RightTab::Dialogue,
            ),
            command(
                tr(Key::PanelsAgent),
                AppMenuAction::ShowAgent,
                "",
                true,
                state.right_tab == RightTab::Agent,
            ),
        ],
    };

    vec![file, edit, timeline, transport, view]
}

/// Steps the active category index by `delta`, wrapping around the ends.
pub(crate) fn stepped_section(count: usize, index: usize, delta: isize) -> usize {
    if count == 0 {
        return 0;
    }
    (index as isize + delta).rem_euclid(count as isize) as usize
}

/// Steps the highlighted command row by `delta`, skipping separators and disabled rows.
pub(crate) fn stepped_row(rows: &[MenuRow], from: Option<usize>, delta: isize) -> Option<usize> {
    let choosable: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| matches!(row, MenuRow::Command { enabled: true, .. }))
        .map(|(idx, _)| idx)
        .collect();
    let first = *choosable.first()?;
    let last = *choosable.last()?;
    let Some(current) = from else {
        return Some(if delta >= 0 { first } else { last });
    };
    let pos = choosable
        .iter()
        .position(|idx| *idx == current)
        .map_or(-1, |idx| idx as isize);
    let count = choosable.len() as isize;
    Some(choosable[(pos + delta).rem_euclid(count) as usize])
}

/// Returns the pinned title-bar menu items that fit alongside the title and window controls.
pub(crate) fn visible_titlebar_menus(
    sections: &[MenuSection],
    viewport_width: Pixels,
) -> Vec<(usize, SharedString)> {
    // Keep pinned menus from colliding with the centered project title on narrow windows.
    let available = f32::from(viewport_width) - 520.0;
    if available <= 0.0 {
        return Vec::new();
    }
    let mut remaining = available;
    let mut visible = Vec::new();
    for (idx, section) in sections.iter().enumerate() {
        if !PINNED_CATEGORIES.contains(&section.category) {
            continue;
        }
        // Conservative estimate per button (label chars + padding) so buttons drop gracefully.
        let est_width = (section.name.chars().count() as f32 * 12.0 + 24.0).max(52.0);
        if est_width > remaining {
            break;
        }
        remaining -= est_width + 4.0;
        visible.push((idx, section.name.clone()));
    }
    visible
}

/// Renders the pinned category buttons (`File`, `Edit`, `View`) in the title bar.
pub(crate) fn render_titlebar_menus(
    app: &MontageApp,
    window: &Window,
    cx: &mut Context<MontageApp>,
) -> Vec<AnyElement> {
    let sections = app.app_menu_sections();
    let layout = visible_titlebar_menus(&sections, window.viewport_size().width);
    let bounds_map = app.menu_title_bounds();
    bounds_map
        .borrow_mut()
        .retain(|idx, _| layout.iter().any(|(shown, _)| idx == shown));
    let open = app.app_menu_state();

    layout
        .into_iter()
        .map(|(idx, label)| {
            let bounds = bounds_map.clone();
            let is_open = open.is_some_and(|menu| menu.from_titlebar && menu.section == idx);
            div()
                .relative()
                .flex_shrink_0()
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.hover_titlebar_menu(idx, cx);
                }))
                .child(
                    Button::new(("titlebar-menu", idx), label)
                        .ghost()
                        .size(ControlSize::Small)
                        .selected(is_open)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_titlebar_menu(idx, cx);
                        })),
                )
                .child(
                    canvas(
                        move |painted, _, _| {
                            bounds.borrow_mut().insert(idx, painted);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element()
        })
        .collect()
}

fn render_command_rows(
    section_index: usize,
    section: &MenuSection,
    highlighted: Option<usize>,
    cx: &mut Context<MontageApp>,
) -> Vec<AnyElement> {
    let theme = cx.theme().clone();
    section
        .rows
        .iter()
        .enumerate()
        .map(|(row_idx, row)| match row {
            MenuRow::Separator => div()
                .my(px(4.0))
                .h(px(1.0))
                .w_full()
                .flex_shrink_0()
                .bg(theme.colors.border)
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.set_app_menu_highlight(section_index, None, cx);
                }))
                .into_any_element(),
            MenuRow::Command {
                label,
                action,
                shortcut,
                enabled,
                checked,
            } => {
                let enabled = *enabled;
                let checked = *checked;
                let action = *action;
                let is_highlighted = enabled && highlighted == Some(row_idx);
                let text_color = if !enabled {
                    theme.colors.text_muted.opacity(0.55)
                } else if is_highlighted {
                    theme.colors.on_accent
                } else {
                    theme.colors.text
                };
                let shortcut_color = if !enabled {
                    theme.colors.text_muted.opacity(0.45)
                } else if is_highlighted {
                    theme.colors.on_accent.opacity(0.85)
                } else {
                    theme.colors.text_muted
                };

                div()
                    .id(("app-menu-item", section_index * 100 + row_idx))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .h(ROW_HEIGHT)
                    .px(px(8.0))
                    .rounded(theme.shape.radius_sm)
                    .text_size(theme.typography.size_sm)
                    .text_color(text_color)
                    .when(is_highlighted, |el| el.bg(theme.colors.accent))
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                        this.set_app_menu_highlight(section_index, enabled.then_some(row_idx), cx);
                    }))
                    .when(enabled, |el| {
                        el.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                this.execute_app_menu_action(action, cx);
                                cx.stop_propagation();
                            }),
                        )
                    })
                    .child(div().w(CHECK_WIDTH).flex_shrink_0().child(if checked {
                        CHECK
                    } else {
                        ""
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    .when(!shortcut.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_size(theme.typography.size_xs)
                                .text_color(shortcut_color)
                                .child(shortcut.clone()),
                        )
                    })
                    .into_any_element()
            }
        })
        .collect()
}

/// Renders either a pinned title-bar dropdown or the full two-pane hamburger menu.
pub(crate) fn render_app_menu(
    app: &MontageApp,
    _window: &Window,
    cx: &mut Context<MontageApp>,
) -> Option<impl IntoElement + use<>> {
    let open = app.app_menu_state()?;
    let theme = cx.theme().clone();
    let sections = app.app_menu_sections();
    let section_index = open.section.min(sections.len().saturating_sub(1));
    let active_section = sections.get(section_index)?;
    let rows = render_command_rows(section_index, active_section, open.highlighted, cx);

    let backdrop = div()
        .id("app-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.close_app_menu(cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.close_app_menu(cx);
            }),
        );

    if open.from_titlebar
        && let Some(bounds) = app
            .menu_title_bounds()
            .borrow()
            .get(&section_index)
            .copied()
    {
        return Some(
            deferred(
                backdrop.child(
                    anchored()
                        .anchor(gpui::Corner::TopLeft)
                        .position(point(bounds.left(), theme.density.title_bar))
                        .snap_to_window_with_margin(theme.spacing.sm)
                        .child(
                            div()
                                .id("titlebar-menu-panel")
                                .min_w(COMMAND_MIN_WIDTH)
                                .max_w(COMMAND_MAX_WIDTH)
                                .flex()
                                .flex_col()
                                .p(px(4.0))
                                .bg(theme.colors.overlay)
                                .border_1()
                                .border_color(theme.colors.border)
                                .rounded(theme.shape.radius_md)
                                .shadow(theme.elevation.medium.clone())
                                .occlude()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                                .children(rows),
                        ),
                ),
            )
            .into_any_element(),
        );
    }

    let category_buttons: Vec<AnyElement> = sections
        .iter()
        .enumerate()
        .map(|(idx, section)| {
            let is_open = idx == section_index;
            div()
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.select_app_menu_section(idx, cx);
                }))
                .child(
                    Button::new(("app-menu-category", idx), section.name.clone())
                        .ghost()
                        .size(ControlSize::Small)
                        .full_width()
                        .selected(is_open)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_app_menu_section(idx, cx);
                        })),
                )
                .into_any_element()
        })
        .collect();

    Some(
        deferred(
            backdrop.child(
                div()
                    .id("application-menu-panel")
                    .absolute()
                    .top(theme.density.title_bar)
                    .left(theme.spacing.md)
                    .flex()
                    .bg(theme.colors.overlay)
                    .border_1()
                    .border_color(theme.colors.border)
                    .rounded(theme.shape.radius_md)
                    .shadow(theme.elevation.medium.clone())
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(132.0))
                            .p(px(4.0))
                            .gap(px(2.0))
                            .children(category_buttons),
                    )
                    .child(
                        div()
                            .min_w(COMMAND_MIN_WIDTH)
                            .max_w(COMMAND_MAX_WIDTH)
                            .flex()
                            .flex_col()
                            .p(px(4.0))
                            .border_l_1()
                            .border_color(theme.colors.border)
                            .children(rows),
                    ),
            ),
        )
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use montage_session::KeymapOverrides;

    fn sample_state() -> AppMenuState {
        AppMenuState {
            can_undo: true,
            can_redo: false,
            has_selection: false,
            has_clipboard: true,
            is_exporting: false,
            right_tab: RightTab::Inspector,
        }
    }

    #[test]
    fn menu_contains_all_five_categories_and_pins_three_in_titlebar() {
        let keymap = Keymap::from_overrides(&KeymapOverrides::default());
        let sections = build_sections(Language::English, &keymap, sample_state());
        let names: Vec<&str> = sections.iter().map(|s| s.name.as_ref()).collect();
        assert_eq!(names, ["File", "Edit", "Timeline", "Transport", "View"]);

        let pinned = visible_titlebar_menus(&sections, px(1400.0));
        let pinned_names: Vec<&str> = pinned.iter().map(|(_, name)| name.as_ref()).collect();
        assert_eq!(pinned_names, ["File", "Edit", "View"]);
    }

    #[test]
    fn narrow_window_hides_pinned_titlebar_menus() {
        let keymap = Keymap::from_overrides(&KeymapOverrides::default());
        let sections = build_sections(Language::English, &keymap, sample_state());
        assert!(visible_titlebar_menus(&sections, px(480.0)).is_empty());
    }

    #[test]
    fn file_menu_includes_project_and_export_commands() {
        let keymap = Keymap::from_overrides(&KeymapOverrides::default());
        let sections = build_sections(Language::Japanese, &keymap, sample_state());
        let actions: Vec<AppMenuAction> = sections[0]
            .rows
            .iter()
            .filter_map(|row| match row {
                MenuRow::Command { action, .. } => Some(*action),
                MenuRow::Separator => None,
            })
            .collect();
        assert!(actions.contains(&AppMenuAction::NewProject));
        assert!(actions.contains(&AppMenuAction::OpenProject));
        assert!(actions.contains(&AppMenuAction::SaveProject));
        assert!(actions.contains(&AppMenuAction::ExportVideo));
        assert!(actions.contains(&AppMenuAction::OpenSettings));
    }

    #[test]
    fn export_command_disables_while_exporting() {
        let keymap = Keymap::from_overrides(&KeymapOverrides::default());
        let mut state = sample_state();
        state.is_exporting = true;
        let sections = build_sections(Language::English, &keymap, state);
        let export_enabled = sections[0].rows.iter().find_map(|row| match row {
            MenuRow::Command {
                action: AppMenuAction::ExportVideo,
                enabled,
                ..
            } => Some(*enabled),
            _ => None,
        });
        assert_eq!(export_enabled, Some(false));
    }

    #[test]
    fn stepped_row_skips_separators_and_disabled_rows() {
        let keymap = Keymap::from_overrides(&KeymapOverrides::default());
        let sections = build_sections(Language::English, &keymap, sample_state());
        let edit_rows = &sections[1].rows;
        // Row 0 is Undo (enabled), row 1 is Redo (disabled), row 2 is Separator,
        // row 3 is Copy (disabled), row 4 is Paste (enabled).
        assert_eq!(stepped_row(edit_rows, None, 1), Some(0));
        assert_eq!(stepped_row(edit_rows, Some(0), 1), Some(4));
        assert_eq!(stepped_row(edit_rows, Some(4), -1), Some(0));
    }

    #[test]
    fn stepped_section_wraps_in_both_directions() {
        assert_eq!(stepped_section(5, 0, -1), 4);
        assert_eq!(stepped_section(5, 4, 1), 0);
        assert_eq!(stepped_section(5, 1, 1), 2);
    }
}
