//! Auris Studio-style modal video export dialog for Montage.

use std::path::PathBuf;

use atelier::{
    ActiveTheme, Banner, Button, ButtonVariant, ControlSize, Dialog, Label, TextColor, TextSize,
    Tone,
};
use gpui::{
    AnyElement, ClipboardItem, Context, IntoElement, ParentElement, SharedString, Styled, Window,
    div, prelude::FluentBuilder, px,
};
use montage_core::FrameRate;
use montage_i18n::{Key, Language, messages, t};
use montage_media::{ExportFormat, ExportQuality, VideoCodec, VideoEncoder, install_command};
use montage_session::ExportOptions;

use crate::app::MontageApp;

/// Resolution choices offered in the export dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportResolution {
    /// Use the project canvas dimensions.
    #[default]
    Project,
    /// 3840 × 2160 (4K UHD).
    Uhd4k,
    /// 1920 × 1080 (Full HD).
    Fhd1080,
    /// 1280 × 720 (HD).
    Hd720,
    /// 854 × 480 (SD).
    Sd480,
}

impl ExportResolution {
    /// All resolution choices in display order.
    pub const ALL: [Self; 5] = [
        Self::Project,
        Self::Uhd4k,
        Self::Fhd1080,
        Self::Hd720,
        Self::Sd480,
    ];

    /// Explicit `(width, height)` override, or `None` for the project canvas size.
    pub fn dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Project => None,
            Self::Uhd4k => Some((3840, 2160)),
            Self::Fhd1080 => Some((1920, 1080)),
            Self::Hd720 => Some((1280, 720)),
            Self::Sd480 => Some((854, 480)),
        }
    }

    /// Resolved pixel dimensions given the project canvas size.
    pub fn resolved_dimensions(self, project_w: u32, project_h: u32) -> (u32, u32) {
        self.dimensions().unwrap_or((project_w, project_h))
    }

    /// Button label for this choice.
    pub fn label(self, language: Language, project_w: u32, project_h: u32) -> String {
        match self {
            Self::Project => format!(
                "{} · {}×{}",
                t(Key::ExportProjectDefault, language),
                project_w,
                project_h
            ),
            Self::Uhd4k => "4K (3840×2160)".into(),
            Self::Fhd1080 => "1080p (1920×1080)".into(),
            Self::Hd720 => "720p (1280×720)".into(),
            Self::Sd480 => "480p (854×480)".into(),
        }
    }

    fn id_suffix(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Uhd4k => "4k",
            Self::Fhd1080 => "1080p",
            Self::Hd720 => "720p",
            Self::Sd480 => "480p",
        }
    }
}

/// Frame-rate choices offered in the export dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFpsChoice {
    /// Use the project timeline frame rate.
    #[default]
    Project,
    /// 15 fps (especially useful for animated GIFs).
    Fps15,
    /// 24 fps cinema.
    Fps24,
    /// 30 fps standard.
    Fps30,
    /// 60 fps high frame rate.
    Fps60,
}

impl ExportFpsChoice {
    /// All FPS choices in display order.
    pub const ALL: [Self; 5] = [
        Self::Project,
        Self::Fps15,
        Self::Fps24,
        Self::Fps30,
        Self::Fps60,
    ];

    /// Explicit [`FrameRate`] override, or `None` for the project frame rate.
    pub fn frame_rate(self) -> Option<FrameRate> {
        match self {
            Self::Project => None,
            Self::Fps15 => Some(FrameRate::FPS_15),
            Self::Fps24 => Some(FrameRate::FPS_24),
            Self::Fps30 => Some(FrameRate::FPS_30),
            Self::Fps60 => Some(FrameRate::FPS_60),
        }
    }

    /// Resolved frame rate given the project canvas frame rate.
    pub fn resolved_fps(self, project_fps: FrameRate) -> FrameRate {
        self.frame_rate().unwrap_or(project_fps)
    }

    /// Button label for this choice.
    pub fn label(self, language: Language, project_fps: FrameRate) -> String {
        match self {
            Self::Project => format!(
                "{} · {} fps",
                t(Key::ExportProjectDefault, language),
                format_fps(project_fps)
            ),
            Self::Fps15 => "15 fps".into(),
            Self::Fps24 => "24 fps".into(),
            Self::Fps30 => "30 fps".into(),
            Self::Fps60 => "60 fps".into(),
        }
    }

    fn id_suffix(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Fps15 => "15",
            Self::Fps24 => "24",
            Self::Fps30 => "30",
            Self::Fps60 => "60",
        }
    }
}

/// Persistent state for the video export dialog, kept on [`MontageApp`] so the user's
/// last-chosen export settings are remembered across openings.
#[derive(Debug, Clone)]
pub struct ExportDialogState {
    /// Whether the modal dialog is currently visible.
    pub open: bool,
    /// Selected container format.
    pub format: ExportFormat,
    /// Selected video codec within `format`.
    pub codec: VideoCodec,
    /// Selected output resolution.
    pub resolution: ExportResolution,
    /// Selected output frame rate.
    pub fps: ExportFpsChoice,
    /// Selected visual quality preset.
    pub quality: ExportQuality,
    /// Whether a working `ffmpeg` binary was detected.
    pub ffmpeg_available: bool,
    /// All supported encoders reported by the detected `ffmpeg`.
    pub available_encoders: Vec<VideoEncoder>,
}

impl Default for ExportDialogState {
    fn default() -> Self {
        Self {
            open: false,
            format: ExportFormat::Mp4,
            codec: VideoCodec::H264,
            resolution: ExportResolution::Project,
            fps: ExportFpsChoice::Project,
            quality: ExportQuality::High,
            ffmpeg_available: false,
            available_encoders: Vec::new(),
        }
    }
}

impl ExportDialogState {
    /// Updates the container format and keeps `codec` valid for it.
    pub fn set_format(&mut self, format: ExportFormat) {
        self.format = format;
        if !format.supported_codecs().contains(&self.codec) {
            self.codec = format.default_codec();
        }
    }

    /// Returns the preferred available concrete `ffmpeg` encoder for `codec`, if any.
    pub fn encoder_for_codec(&self, codec: VideoCodec) -> Option<VideoEncoder> {
        codec
            .encoder_preference()
            .iter()
            .copied()
            .find(|enc| self.available_encoders.contains(enc))
    }

    /// Returns the concrete `ffmpeg` encoder that will be used for the current selection.
    pub fn resolved_encoder(&self) -> Option<VideoEncoder> {
        self.encoder_for_codec(self.codec)
    }

    /// Builds a suggested default file name for the native save dialog.
    pub fn suggested_file_name(&self, project_name: &str) -> String {
        let stem: String = project_name
            .trim()
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                other => other,
            })
            .collect();
        let stem = if stem.is_empty() {
            "export".to_string()
        } else {
            stem
        };
        format!("{stem}.{}", self.format.extension())
    }

    /// Converts the dialog choices into backend [`ExportOptions`] for `output_path`.
    pub fn to_export_options(&self, output_path: PathBuf) -> ExportOptions {
        let (width, height) = match self.resolution.dimensions() {
            Some((w, h)) => (Some(w), Some(h)),
            None => (None, None),
        };
        ExportOptions {
            output_path,
            format: Some(self.format),
            codec: Some(self.codec),
            quality: self.quality,
            width,
            height,
            fps: self.fps.frame_rate(),
            encoder: None,
        }
    }

    /// Concise one-line summary of the effective export parameters.
    pub fn summary_line(
        &self,
        project_w: u32,
        project_h: u32,
        project_fps: FrameRate,
    ) -> String {
        let (w, h) = self.resolution.resolved_dimensions(project_w, project_h);
        let fps = self.fps.resolved_fps(project_fps);
        let encoder_part = match self.resolved_encoder() {
            Some(enc) => format!("{} ({})", self.codec.display_name(), enc.ffmpeg_name()),
            None => self.codec.display_name().to_string(),
        };
        let audio_part = match (self.format, self.codec) {
            (ExportFormat::Gif, _) => None,
            (ExportFormat::Mov, VideoCodec::ProRes) => Some("PCM 16-bit"),
            (ExportFormat::WebM, _) => Some("Opus"),
            _ => Some("AAC"),
        };
        match audio_part {
            Some(audio) => format!(
                "{} · {} · {}×{} · {} fps · {}",
                self.format.display_name(),
                encoder_part,
                w,
                h,
                format_fps(fps),
                audio
            ),
            None => format!(
                "{} · {}×{} · {} fps",
                self.format.display_name(),
                w,
                h,
                format_fps(fps)
            ),
        }
    }
}

fn format_fps(fps: FrameRate) -> String {
    let val = fps.to_f64();
    if (val - val.round()).abs() < 0.01 {
        format!("{:.0}", val.round())
    } else {
        format!("{val:.2}")
    }
}

fn format_note_key(format: ExportFormat) -> Key {
    match format {
        ExportFormat::Mp4 => Key::ExportFormatMp4Note,
        ExportFormat::Mov => Key::ExportFormatMovNote,
        ExportFormat::WebM => Key::ExportFormatWebmNote,
        ExportFormat::Mkv => Key::ExportFormatMkvNote,
        ExportFormat::Gif => Key::ExportFormatGifNote,
    }
}

fn quality_label(quality: ExportQuality, codec: VideoCodec, language: Language) -> String {
    if codec == VideoCodec::ProRes {
        let (_, profile_name) = quality.prores_profile();
        return format!("{} ({profile_name})", quality_base_label(quality, language));
    }
    quality_base_label(quality, language).to_string()
}

fn quality_base_label(quality: ExportQuality, language: Language) -> &'static str {
    match quality {
        ExportQuality::Low => t(Key::ExportQualityLow, language),
        ExportQuality::Medium => t(Key::ExportQualityMedium, language),
        ExportQuality::High => t(Key::ExportQualityHigh, language),
        ExportQuality::Maximum => t(Key::ExportQualityMaximum, language),
    }
}

/// Renders the Auris Studio-style modal video export dialog when open.
pub fn render_export_dialog(
    app: &MontageApp,
    _window: &mut Window,
    cx: &mut Context<MontageApp>,
) -> Option<AnyElement> {
    if !app.export_dialog_open() {
        return None;
    }

    let state = app.export_dialog_state();
    let lang = app.language();
    let project = app.project();
    let project_w = project.canvas.width;
    let project_h = project.canvas.height;
    let project_fps = project.canvas.fps;
    let timeline_empty = project.duration_frames() == 0;
    let exporting = app.is_exporting();
    let theme = cx.theme().clone();

    let section = |label: SharedString| {
        div().flex().flex_col().flex_shrink_0().gap(px(6.)).child(
            Label::new(label)
                .size(TextSize::XSmall)
                .color(TextColor::Muted),
        )
    };
    let choices_row =
        |buttons: Vec<AnyElement>| div().flex().flex_wrap().gap(px(6.)).children(buttons);

    // 1. Format
    let format_buttons: Vec<AnyElement> = ExportFormat::ALL
        .into_iter()
        .map(|format| {
            let id = format!("export-format-{}", format.extension());
            Button::new(SharedString::from(id), format.display_name())
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Small)
                .selected(state.format == format)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_export_format(format, cx);
                }))
                .into_any_element()
        })
        .collect();

    // 2. Codec (shown when the container supports more than one codec)
    let supported_codecs = state.format.supported_codecs();
    let codec_section = (supported_codecs.len() > 1).then(|| {
        let codec_buttons: Vec<AnyElement> = supported_codecs
            .iter()
            .copied()
            .map(|codec| {
                let id = format!("export-codec-{}", codec.display_name());
                let available = !state.ffmpeg_available || state.encoder_for_codec(codec).is_some();
                Button::new(SharedString::from(id), codec.display_name())
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Small)
                    .selected(state.codec == codec)
                    .disabled(!available)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_export_codec(codec, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        section(SharedString::from(t(Key::ExportCodec, lang))).child(choices_row(codec_buttons))
    });

    // 3. Resolution
    let resolution_buttons: Vec<AnyElement> = ExportResolution::ALL
        .into_iter()
        .map(|res| {
            let id = format!("export-res-{}", res.id_suffix());
            Button::new(
                SharedString::from(id),
                res.label(lang, project_w, project_h),
            )
            .variant(ButtonVariant::Secondary)
            .size(ControlSize::Small)
            .selected(state.resolution == res)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_export_resolution(res, cx);
            }))
            .into_any_element()
        })
        .collect();

    // 4. Frame Rate (FPS)
    let fps_buttons: Vec<AnyElement> = ExportFpsChoice::ALL
        .into_iter()
        .map(|fps| {
            let id = format!("export-fps-{}", fps.id_suffix());
            Button::new(SharedString::from(id), fps.label(lang, project_fps))
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Small)
                .selected(state.fps == fps)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_export_fps(fps, cx);
                }))
                .into_any_element()
        })
        .collect();

    // 5. Quality
    let quality_buttons: Vec<AnyElement> = ExportQuality::ALL
        .into_iter()
        .map(|q| {
            let id = format!("export-quality-{}", q.as_str());
            Button::new(SharedString::from(id), quality_label(q, state.codec, lang))
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Small)
                .selected(state.quality == q)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_export_quality(q, cx);
                }))
                .into_any_element()
        })
        .collect();

    let resolved_encoder = state.resolved_encoder();
    let can_export =
        state.ffmpeg_available && resolved_encoder.is_some() && !timeline_empty && !exporting;

    let summary_strip = div()
        .w_full()
        .px(px(10.))
        .py(px(8.))
        .rounded(theme.shape.radius_md)
        .bg(theme.colors.sunken)
        .border_1()
        .border_color(theme.colors.border)
        .child(
            Label::new(state.summary_line(project_w, project_h, project_fps))
                .size(TextSize::XSmall)
                .color(TextColor::Muted),
        );

    let ffmpeg_warning = (!state.ffmpeg_available).then(|| {
        let cmd = install_command();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                Banner::new(
                    "export-ffmpeg-missing-banner",
                    messages::ffmpeg_missing_hint(lang, cmd),
                )
                .tone(Tone::Warning),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        Button::new(
                            "export-ffmpeg-copy",
                            t(Key::ExportFfmpegCopyCmd, lang),
                        )
                        .variant(ButtonVariant::Secondary)
                        .size(ControlSize::Small)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(cmd.to_string()));
                        }),
                    )
                    .child(
                        Button::new(
                            "export-ffmpeg-recheck",
                            t(Key::ExportFfmpegRecheck, lang),
                        )
                        .variant(ButtonVariant::Secondary)
                        .size(ControlSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.recheck_export_ffmpeg(cx);
                        })),
                    ),
            )
    });

    let encoder_warning = (state.ffmpeg_available && resolved_encoder.is_none()).then(|| {
        Banner::new(
            "export-encoder-unavailable-banner",
            messages::export_encoder_unavailable(lang, state.codec.display_name()),
        )
        .tone(Tone::Warning)
    });

    let empty_warning = timeline_empty.then(|| {
        Banner::new("export-empty-timeline-banner", t(Key::ExportEmptyTimeline, lang))
            .tone(Tone::Warning)
    });

    let form = div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            section(SharedString::from(t(Key::ExportFormat, lang)))
                .child(choices_row(format_buttons))
                .child(
                    Label::new(t(format_note_key(state.format), lang))
                        .size(TextSize::XSmall)
                        .color(TextColor::Faint),
                ),
        )
        .when_some(codec_section, |el, section| el.child(section))
        .child(
            section(SharedString::from(t(Key::ExportResolution, lang)))
                .child(choices_row(resolution_buttons)),
        )
        .child(
            section(SharedString::from(t(Key::ExportFps, lang)))
                .child(choices_row(fps_buttons)),
        )
        .child(
            section(SharedString::from(t(Key::ExportQuality, lang)))
                .child(choices_row(quality_buttons))
                .when(state.codec == VideoCodec::ProRes, |el| {
                    el.child(
                        Label::new(t(Key::ExportProresQualityNote, lang))
                            .size(TextSize::XSmall)
                            .color(TextColor::Faint),
                    )
                }),
        )
        .child(summary_strip)
        .when_some(ffmpeg_warning, |el, banner| el.child(banner))
        .when_some(encoder_warning, |el, banner| el.child(banner))
        .when_some(empty_warning, |el, banner| el.child(banner));

    Some(
        Dialog::new("export-video-dialog", t(Key::ExportTitle, lang))
            .width(px(540.))
            .child(form)
            .on_dismiss(cx.listener(|this, _: &(), _, cx| {
                this.close_export_dialog(cx);
            }))
            .action(
                Button::new("export-dialog-cancel", t(Key::ExportCancel, lang))
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Medium)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_export_dialog(cx);
                    })),
            )
            .action(
                Button::new("export-dialog-confirm", t(Key::ExportStart, lang))
                    .variant(ButtonVariant::Primary)
                    .size(ControlSize::Medium)
                    .disabled(!can_export)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_export_dialog(cx);
                    })),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_format_resets_incompatible_codec() {
        let mut state = ExportDialogState::default();
        assert_eq!(state.format, ExportFormat::Mp4);
        assert_eq!(state.codec, VideoCodec::H264);

        state.set_format(ExportFormat::Mov);
        assert_eq!(state.codec, VideoCodec::H264);

        state.codec = VideoCodec::ProRes;
        state.set_format(ExportFormat::Mp4);
        assert_eq!(state.codec, VideoCodec::H264);

        state.set_format(ExportFormat::WebM);
        assert_eq!(state.codec, VideoCodec::Vp9);

        state.set_format(ExportFormat::Gif);
        assert_eq!(state.codec, VideoCodec::Gif);
    }

    #[test]
    fn suggested_file_name_sanitizes_and_applies_extension() {
        let mut state = ExportDialogState::default();
        assert_eq!(state.suggested_file_name("My Clip: 1"), "My Clip_ 1.mp4");
        state.set_format(ExportFormat::Mov);
        assert_eq!(state.suggested_file_name("Demo"), "Demo.mov");
        state.set_format(ExportFormat::WebM);
        assert_eq!(state.suggested_file_name("   "), "export.webm");
    }

    #[test]
    fn export_options_carry_selected_settings() {
        let mut state = ExportDialogState::default();
        state.set_format(ExportFormat::Mov);
        state.codec = VideoCodec::ProRes;
        state.resolution = ExportResolution::Hd720;
        state.fps = ExportFpsChoice::Fps60;
        state.quality = ExportQuality::Maximum;

        let opts = state.to_export_options(PathBuf::from("out.mov"));
        assert_eq!(opts.format, Some(ExportFormat::Mov));
        assert_eq!(opts.codec, Some(VideoCodec::ProRes));
        assert_eq!(opts.width, Some(1280));
        assert_eq!(opts.height, Some(720));
        assert_eq!(opts.fps, Some(FrameRate::FPS_60));
        assert_eq!(opts.quality, ExportQuality::Maximum);
    }
}
