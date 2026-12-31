//! GPUI + Atelier desktop frontend for Montage.

mod app;
mod keymap;
mod settings_window;

use atelier::{Appearance, Assets, Direction, Theme, custom_frame, set_window_background};
use gpui::{AppContext, Application, Bounds, Size, WindowBounds, WindowOptions, px};
use montage_session::{AppSettings, ThemeAppearance, VoicevoxSupervisor};

use crate::app::MontageApp;
use crate::settings_window::SettingsTab;

fn main() {
    env_logger::init();

    let open_settings_tab = parse_initial_settings_tab();

    Application::new()
        .with_assets(Assets::default())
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
