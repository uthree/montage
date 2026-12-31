//! GPUI + Atelier desktop frontend for Montage.

mod app;
mod export_dialog;

use std::borrow::Cow;

use atelier::{Appearance, Assets, Direction, Theme, custom_frame, set_window_background};
use gpui::{
    AppContext, Application, AssetSource, Bounds, SharedString, Size, WindowBounds, WindowOptions,
    px,
};

use crate::app::MontageApp;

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

    Application::new()
        .with_assets(Assets::with_fallback(MontageAssets))
        .run(|cx| {
            let theme = Theme::new(Direction::Glass, Appearance::Dark);
            let background = theme.window_background();
            atelier::init(cx, theme);

            let bounds = Bounds::centered(None, Size::new(px(1400.), px(900.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: background,
                ..Default::default()
            };

            let options = custom_frame(options, atelier::ActiveTheme::theme(cx));
            let _ = cx.open_window(options, |window, cx| {
                set_window_background(window, atelier::ActiveTheme::theme(cx));
                cx.new(|cx| MontageApp::new(window, cx))
            });
        });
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
            MontageAssets.list("app/").expect("asset list should succeed"),
            vec![SharedString::from(APP_ICON)]
        );
    }
}
