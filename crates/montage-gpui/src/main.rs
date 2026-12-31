//! GPUI + Atelier desktop frontend for Montage.

mod app;
mod export_dialog;

use atelier::{Appearance, Assets, Direction, Theme, custom_frame, set_window_background};
use gpui::{AppContext, Application, Bounds, Size, WindowBounds, WindowOptions, px};

use crate::app::MontageApp;

fn main() {
    env_logger::init();

    Application::new()
        .with_assets(Assets::default())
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
