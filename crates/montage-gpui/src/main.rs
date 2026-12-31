//! GPUI + Atelier desktop frontend for Montage.

mod app;
mod app_menu;
mod drop_import;
mod export_dialog;
mod keymap;
mod palette;
mod settings_window;

use std::borrow::Cow;

use atelier::{Appearance, Assets, Direction, Theme, custom_frame, set_window_background};
use gpui::{
    AppContext, Application, AssetSource, Bounds, SharedString, Size, TitlebarOptions,
    WindowBounds, WindowOptions, px,
};
use montage_session::{AppSettings, ThemeAppearance, VoicevoxSupervisor};

use crate::app::MontageApp;
use crate::settings_window::SettingsTab;

/// Asset path for Montage's title-bar mark (Atelier Crystal Halo Orbit, `Mo` / `blue`).
pub(crate) const APP_ICON: &str = "app/title-bar.png";

/// Small-size 64 px PNG mark served at [`APP_ICON`].
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app-icon/title-bar.png");

struct MontageAssets;

impl AssetSource for MontageAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(APP_ICON_PNG)));
        }
        Ok(None)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        if APP_ICON.starts_with(path) {
            Ok(vec![SharedString::from(APP_ICON)])
        } else {
            Ok(Vec::new())
        }
    }
}

fn main() {
    env_logger::init();

    let open_settings_tab = parse_initial_settings_tab();

    Application::new()
        .with_assets(Assets::with_fallback(MontageAssets))
        .run(move |cx| {
            let settings = AppSettings::load();
            let appearance = match settings.appearance {
                ThemeAppearance::Dark => Appearance::Dark,
                ThemeAppearance::Light => Appearance::Light,
            };
            let theme = Theme::new(Direction::Glass, appearance);
            let background = theme.window_background();
            atelier::init(cx, theme);

            let bounds = Bounds::centered(None, Size::new(px(1400.), px(900.)), cx);
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Montage".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: background,
                ..Default::default()
            };

            let options = custom_frame(options, atelier::ActiveTheme::theme(cx));
            let main_handle = cx.open_window(options, |window, cx| {
                set_window_background(window, atelier::ActiveTheme::theme(cx));
                cx.new(|cx| MontageApp::new(settings, window, cx))
            });

            if let (Some(tab), Ok(handle)) = (open_settings_tab, main_handle) {
                let _ = handle.update(cx, |app, _window, cx| {
                    app.open_settings(tab, cx);
                });
            }
        });

    VoicevoxSupervisor::global().shutdown();
}

fn parse_initial_settings_tab() -> Option<SettingsTab> {
    let val = std::env::var("MONTAGE_OPEN_SETTINGS").ok()?;
    match val.trim().to_lowercase().as_str() {
        "1" | "true" | "general" => Some(SettingsTab::General),
        "voice" | "tts" | "voicevox" => Some(SettingsTab::Voice),
        "agent" | "mcp" => Some(SettingsTab::Agent),
        "keys" | "keymap" | "shortcuts" => Some(SettingsTab::Keys),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_asset_is_valid_png() {
        let bytes = MontageAssets
            .load(APP_ICON)
            .expect("asset load should succeed")
            .expect("app icon should exist");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(
            MontageAssets
                .list("app/")
                .expect("asset list should succeed"),
            vec![SharedString::from(APP_ICON)]
        );
    }
}
