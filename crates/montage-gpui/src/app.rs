//! Root desktop view for Montage, built on Atelier's Glass design language.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use atelier::terminal::{PtySession, TerminalPalette, TerminalView};
use atelier::timeline::{TimeAxis, Timecode, TimelineRuler, TrackHeader};
use atelier::{
    ActiveTheme, Appearance, Banner, Button, ButtonVariant, Card, ContextMenu, ControlSize,
    Direction, EmptyState, Icon, IconName, IconSource, Label, ListItem, LiveIndicator, MenuItem,
    ProgressBar, Readout, SectionHeader, Segment, SegmentedControl, Slider, StatusBar, TextColor,
    TextInput, TextInputEvent, TextSize, Theme, TitleBar, Tone, WindowFrame, custom_frame,
    set_window_background,
};
use atelier_bridge::{
    BridgeErrorCode, ExternalAgentApp, LaunchPlan, LaunchRequest, LoopbackServer,
    LoopbackServerConfig, PresenceTracker, find_mcp_binary, open_url, prepare_interactive_launch,
    spawn_t3_code_thread,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Bounds, Context, DragMoveEvent, Entity, ExternalPaths, ImageSource,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, ParentElement, Pixels, Point, Render, RenderImage, ScrollDelta, ScrollWheelEvent,
    SharedString, Size, StatefulInteractiveElement, Styled, StyledImage, Window, WindowBounds,
    WindowHandle, WindowOptions, canvas, div, img, px,
};
use image::{Frame, RgbaImage};
use montage_core::{
    AudioParams, Clip, ClipId, ClipSource, ColorGrade, FadeEnvelope, PortraitRigKind, TextAlign,
    TextOverlay, TrackId, TrackKind, Transform2D, format_timecode, secs_to_frames,
};
use montage_i18n::{Key, Language, messages, t};
use montage_media::{ExportFormat, ExportQuality, VideoCodec, install_command, probe_media};
use montage_session::{
    AppSettings, AudioPlayback, DialogueLineRequest, EditCommand, ExportReport, RenderEngine,
    Session, ThemeAppearance, VOICEVOX_START_TIMEOUT, VoicevoxSupervisor, list_voicevox_speakers,
    synthesize_and_place_dialogue,
};
use montage_toolbox::{
    LiveRequest, LiveResponse, default_bridge_endpoint_path, dispatch_tool, montage_mcp_spec,
    tool_safety_catalog,
};
use smallvec::smallvec;

use crate::app_menu::{
    AppMenuAction, AppMenuState, MenuRow, MenuSection, MenuTitleBounds, OpenAppMenu,
    build_sections, render_app_menu, render_titlebar_menus, stepped_row, stepped_section,
};
use crate::drop_import::{
    DropTarget, collect_droppable_paths, dedup_key, has_any_droppable_candidate,
};
use crate::export_dialog::{
    ExportDialogState, ExportFpsChoice, ExportResolution, render_export_dialog,
};
use crate::keymap::{CommandId, Keymap};
use crate::palette::{self, CommandAction, PaletteCommand, PaletteEntry, VISIBLE_ROWS};
use crate::settings_window::{SettingsTab, SettingsWindow};

const PREVIEW_MAX_DIM: u32 = 640;
const PREVIEW_PADDING: f32 = 16.0;
const MIN_CLIP_SCALE: f32 = 0.05;
const MAX_CLIP_SCALE: f32 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeCorner {
    fn sign(self) -> (f32, f32) {
        match self {
            Self::TopLeft => (-1.0, -1.0),
            Self::TopRight => (1.0, -1.0),
            Self::BottomLeft => (-1.0, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PreviewDisplayRect {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    display_scale: f32,
}

fn preview_render_dimensions(canvas_w: u32, canvas_h: u32) -> (u32, u32) {
    let cw = canvas_w.max(2) as f32;
    let ch = canvas_h.max(2) as f32;
    let scale = (PREVIEW_MAX_DIM as f32 / cw.max(ch)).min(1.0);
    let w = (((cw * scale).round() as u32) & !1).max(2);
    let h = (((ch * scale).round() as u32) & !1).max(2);
    (w, h)
}

fn preview_display_rect(
    bounds: Bounds<Pixels>,
    canvas_w: u32,
    canvas_h: u32,
) -> PreviewDisplayRect {
    let cw = canvas_w.max(1) as f32;
    let ch = canvas_h.max(1) as f32;
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let inner_w = (bw - PREVIEW_PADDING * 2.0).max(1.0);
    let inner_h = (bh - PREVIEW_PADDING * 2.0).max(1.0);
    let display_scale = (inner_w / cw).min(inner_h / ch).max(0.001);
    let width = cw * display_scale;
    let height = ch * display_scale;
    let left = PREVIEW_PADDING + (inner_w - width) * 0.5;
    let top = PREVIEW_PADDING + (inner_h - height) * 0.5;
    PreviewDisplayRect {
        left,
        top,
        width,
        height,
        display_scale,
    }
}

fn compute_corner_resize(
    original: Transform2D,
    base_size: [f32; 2],
    corner: ResizeCorner,
    dx_canvas: f32,
    dy_canvas: f32,
    keep_aspect: bool,
    from_center: bool,
) -> Transform2D {
    let sx0 = original.scale_x.clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
    let sy0 = original.scale_y.clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
    let bw = base_size[0].max(1.0);
    let bh = base_size[1].max(1.0);
    let (cx_sign, cy_sign) = corner.sign();

    let theta = original.rotation_deg.to_radians();
    let cos_t = theta.cos();
    let sin_t = theta.sin();
    let dx_local = dx_canvas * cos_t + dy_canvas * sin_t;
    let dy_local = -dx_canvas * sin_t + dy_canvas * cos_t;

    let mut next = original;
    if from_center {
        let vx0 = cx_sign * bw * sx0 * 0.5;
        let vy0 = cy_sign * bh * sy0 * 0.5;
        let vx1 = vx0 + dx_local;
        let vy1 = vy0 + dy_local;
        if keep_aspect {
            let denom = (vx0 * vx0 + vy0 * vy0).max(1.0);
            let raw_factor = (vx1 * vx0 + vy1 * vy0) / denom;
            let min_factor = (MIN_CLIP_SCALE / sx0).max(MIN_CLIP_SCALE / sy0);
            let max_factor = (MAX_CLIP_SCALE / sx0).min(MAX_CLIP_SCALE / sy0);
            let factor = raw_factor.clamp(min_factor, max_factor);
            next.scale_x = (sx0 * factor).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
            next.scale_y = (sy0 * factor).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
        } else {
            let new_hx = cx_sign * vx1;
            let new_hy = cy_sign * vy1;
            next.scale_x = ((new_hx * 2.0) / bw).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
            next.scale_y = ((new_hy * 2.0) / bh).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
        }
        return next;
    }

    let vx0 = cx_sign * bw * sx0;
    let vy0 = cy_sign * bh * sy0;
    let vx1 = vx0 + dx_local;
    let vy1 = vy0 + dy_local;

    if keep_aspect {
        let denom = (vx0 * vx0 + vy0 * vy0).max(1.0);
        let raw_factor = (vx1 * vx0 + vy1 * vy0) / denom;
        let min_factor = (MIN_CLIP_SCALE / sx0).max(MIN_CLIP_SCALE / sy0);
        let max_factor = (MAX_CLIP_SCALE / sx0).min(MAX_CLIP_SCALE / sy0);
        let factor = raw_factor.clamp(min_factor, max_factor);
        next.scale_x = (sx0 * factor).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
        next.scale_y = (sy0 * factor).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
    } else {
        let new_w = cx_sign * vx1;
        let new_h = cy_sign * vy1;
        next.scale_x = (new_w / bw).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
        next.scale_y = (new_h / bh).clamp(MIN_CLIP_SCALE, MAX_CLIP_SCALE);
    }

    let dc_local_x = cx_sign * bw * (next.scale_x - sx0) * 0.5;
    let dc_local_y = cy_sign * bh * (next.scale_y - sy0) * 0.5;
    let dcx = dc_local_x * cos_t - dc_local_y * sin_t;
    let dcy = dc_local_x * sin_t + dc_local_y * cos_t;
    next.x = (original.x + dcx).round();
    next.y = (original.y + dcy).round();
    next
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RightTab {
    Inspector,
    Dialogue,
    Agent,
}

#[derive(Debug, Clone)]
enum TimelineDrag {
    ScrubRuler,
    MoveClip {
        clip_id: ClipId,
        original_start: u64,
        original_track_id: TrackId,
        target_track_id: TrackId,
        anchor_x: Pixels,
        current_start: u64,
    },
    TrimLeft {
        clip_id: ClipId,
        original_start: u64,
        original_duration: u64,
        original_source_in: Option<u64>,
        anchor_x: Pixels,
        current_start: u64,
        current_duration: u64,
    },
    TrimRight {
        clip_id: ClipId,
        original_start: u64,
        original_duration: u64,
        anchor_x: Pixels,
        current_duration: u64,
    },
    MoveCanvasClip {
        clip_id: ClipId,
        original_transform: Transform2D,
        anchor_x: Pixels,
        anchor_y: Pixels,
        current_transform: Transform2D,
    },
    ScaleCanvasClip {
        clip_id: ClipId,
        corner: ResizeCorner,
        original_transform: Transform2D,
        base_size: [f32; 2],
        anchor_x: Pixels,
        anchor_y: Pixels,
        current_transform: Transform2D,
    },
}

struct ExportJob {
    current: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<ExportReport, String>>>>,
}

#[derive(Debug, Clone)]
struct ClipContextMenuState {
    nonce: u64,
    clip_id: ClipId,
    anchor: Point<Pixels>,
    click_frame: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExternalDragState {
    target: DropTarget,
    has_supported: bool,
}

/// Main Montage desktop workspace view.
pub struct MontageApp {
    session: Session,
    renderer: RenderEngine,
    audio_playback: Option<AudioPlayback>,
    export_dialog: ExportDialogState,
    export_job: Option<ExportJob>,
    settings: AppSettings,
    keymap: Keymap,
    settings_window: Option<WindowHandle<SettingsWindow>>,
    language: Language,
    appearance: Appearance,
    playing: bool,
    preview_image: Option<Arc<RenderImage>>,
    stale_preview_images: Vec<Arc<RenderImage>>,
    preview_frame_cached: Option<u64>,
    timeline_axis: TimeAxis,
    ruler_origin_x: Rc<Cell<Pixels>>,
    preview_bounds: Rc<Cell<gpui::Bounds<Pixels>>>,
    drag: Option<TimelineDrag>,
    external_drag: Option<ExternalDragState>,
    app_menu: Option<OpenAppMenu>,
    menu_title_bounds: MenuTitleBounds,
    clip_context_menu: Option<ClipContextMenuState>,
    context_menu_nonce: u64,
    clipboard_clip: Option<(TrackId, Clip)>,
    root_focus: gpui::FocusHandle,
    right_tab: RightTab,
    text_input: Entity<TextInput>,
    text_input_clip_id: Option<ClipId>,
    _text_sub: gpui::Subscription,
    dialogue_input: Entity<TextInput>,
    _dialogue_sub: gpui::Subscription,
    selected_character_idx: usize,
    voicevox_status: String,
    terminal_view: Option<Entity<TerminalView>>,
    terminal_error: Option<String>,
    bridge: Option<LoopbackServer<LiveRequest, LiveResponse>>,
    presence: PresenceTracker,
    file_dialog_open: bool,
    status_message: String,
    palette_open: bool,
    palette_selected: usize,
    palette_input: Entity<TextInput>,
    _palette_sub: gpui::Subscription,
}

impl MontageApp {
    /// Initializes the Montage workspace, starts the loopback MCP live bridge, and schedules background polling.
    pub fn new(settings: AppSettings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let language = settings.language.unwrap_or_else(Language::from_system);
        let appearance = match settings.appearance {
            ThemeAppearance::Dark => Appearance::Dark,
            ThemeAppearance::Light => Appearance::Light,
        };
        let keymap = Keymap::from_overrides(&settings.keymap);
        let mut session = Session::new("Untitled");
        let voice_url = settings.voice.effective_url();
        if session.project().voicevox_url != voice_url {
            let _ = session.apply(EditCommand::SetVoicevoxUrl {
                url: voice_url.clone(),
            });
        }
        let mut renderer = RenderEngine::new(settings.ffmpeg_path.as_deref());

        let endpoint_path = default_bridge_endpoint_path();
        let bridge = LoopbackServer::start(
            endpoint_path,
            LoopbackServerConfig {
                app_version: env!("CARGO_PKG_VERSION").to_string(),
                thread_name: "montage-live-bridge".to_string(),
                ..Default::default()
            },
            LiveResponse::error,
        )
        .ok();

        let initial_frame = session.playhead_frame();
        let preview_image =
            render_preview_image(&mut renderer, session.project(), initial_frame, None);
        let status_message = if renderer.ffmpeg_paths().is_some() {
            "Ready (ffmpeg detected)".to_string()
        } else {
            format!(
                "Ready (ffmpeg not found — install via `{}`)",
                install_command()
            )
        };

        let text_input = cx.new(TextInput::new);
        if let Some(cid) = session.selected_clip_id().cloned()
            && let Some((_, clip)) = session.project().find_clip(&cid)
            && let ClipSource::Text(ref overlay) = clip.source
        {
            let initial_text = overlay.text.clone();
            text_input.update(cx, |input, cx| input.set_text(initial_text, cx));
        }
        let text_input_clip_id = session.selected_clip_id().cloned();
        let _text_sub =
            cx.subscribe(
                &text_input,
                |this, input, event: &TextInputEvent, cx| match event {
                    TextInputEvent::Changed | TextInputEvent::Submit => {
                        let new_text = input.read(cx).text().to_string();
                        this.adjust_selected_clip(
                            |c| {
                                if let ClipSource::Text(mut t) = c.source.clone() {
                                    t.text = new_text;
                                    EditCommand::UpdateClipText {
                                        clip_id: c.id.clone(),
                                        text: t,
                                    }
                                } else {
                                    EditCommand::UpdateClipTransform {
                                        clip_id: c.id.clone(),
                                        transform: c.transform,
                                    }
                                }
                            },
                            cx,
                        );
                    }
                    _ => {}
                },
            );

        let dialogue_input = cx.new(TextInput::new);
        let _dialogue_sub = cx.subscribe(
            &dialogue_input,
            |this, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit) {
                    this.action_add_dialogue_line(cx);
                }
            },
        );

        let palette_input = cx.new(|cx| TextInput::new(cx).completing(true));
        let _palette_sub = cx.subscribe_in(
            &palette_input,
            window,
            |this, _input, event: &TextInputEvent, window, cx| match event {
                TextInputEvent::Changed => {
                    this.palette_selected = 0;
                    cx.notify();
                }
                TextInputEvent::PreviousCompletion => {
                    this.step_palette_selection(-1, cx);
                }
                TextInputEvent::NextCompletion | TextInputEvent::AcceptCompletion => {
                    this.step_palette_selection(1, cx);
                }
                TextInputEvent::Submit => {
                    this.run_selected_palette_command(window, cx);
                }
                TextInputEvent::DismissCompletions | TextInputEvent::Cancel => {
                    this.close_palette(window, cx);
                }
            },
        );

        let export_dialog = ExportDialogState {
            ffmpeg_available: renderer.ffmpeg_paths().is_some(),
            available_encoders: renderer.available_all_encoders(),
            ..ExportDialogState::default()
        };

        let app = Self {
            session,
            renderer,
            audio_playback: AudioPlayback::new().ok(),
            export_dialog,
            export_job: None,
            settings,
            keymap,
            settings_window: None,
            language,
            appearance,
            playing: false,
            preview_image,
            stale_preview_images: Vec::new(),
            preview_frame_cached: Some(initial_frame),
            timeline_axis: TimeAxis::new(80.0),
            ruler_origin_x: Rc::new(Cell::new(px(0.))),
            preview_bounds: Rc::new(Cell::new(gpui::Bounds::default())),
            drag: None,
            external_drag: None,
            app_menu: None,
            menu_title_bounds: MenuTitleBounds::default(),
            clip_context_menu: None,
            context_menu_nonce: 0,
            clipboard_clip: None,
            root_focus: cx.focus_handle(),
            right_tab: RightTab::Inspector,
            text_input,
            text_input_clip_id,
            _text_sub,
            dialogue_input,
            _dialogue_sub,
            selected_character_idx: 0,
            voicevox_status: format!("VOICEVOX: {voice_url}"),
            terminal_view: None,
            terminal_error: None,
            bridge,
            presence: PresenceTracker::new(),
            file_dialog_open: false,
            status_message,
            palette_open: false,
            palette_selected: 0,
            palette_input,
            _palette_sub,
        };

        // Periodic tick: drains incoming MCP live-bridge calls and advances playback when playing.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let keep_going = this.update(cx, |view, cx| {
                    let mut changed = view.poll_bridge();
                    if view.poll_export_job() {
                        changed = true;
                    }
                    if view.playing {
                        let max_frame = view.session.project().duration_frames().max(1);
                        let next = (view.session.playhead_frame() + 1) % max_frame;
                        if next == 0
                            && let Some(audio) = view.audio_playback.as_mut()
                        {
                            audio.play_from_frame(view.session.project(), &mut view.renderer, 0);
                        }
                        view.session.seek(next);
                        view.refresh_preview(false);
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();

        app
    }

    fn poll_bridge(&mut self) -> bool {
        let mut handled = false;
        while let Some(call) = self.bridge.as_ref().and_then(|b| b.try_recv().ok()) {
            handled = true;
            let resp = match call.request {
                LiveRequest::Heartbeat {
                    client_id,
                    client_name,
                } => {
                    self.presence.heartbeat(
                        client_id,
                        Some(client_name),
                        None,
                        None,
                        Instant::now(),
                    );
                    LiveResponse::Ack
                }
                LiveRequest::Disconnect { client_id } => {
                    self.presence.disconnect(&client_id);
                    LiveResponse::Ack
                }
                LiveRequest::CallTool {
                    tool,
                    arguments,
                    client_id,
                    client_name,
                } => {
                    let now = Instant::now();
                    if let Some(cid) = client_id {
                        self.presence.heartbeat(cid, client_name, None, None, now);
                    }
                    self.presence.record_tool_activity(None, now);
                    match dispatch_tool(&mut self.session, &mut self.renderer, &tool, arguments) {
                        Ok(output) => {
                            self.status_message = format!("Agent ran `{tool}`");
                            self.refresh_preview(true);
                            LiveResponse::ToolOk {
                                text: output.text,
                                image_png_base64: output.image_png_base64,
                            }
                        }
                        Err(err) => LiveResponse::Error {
                            code: BridgeErrorCode::Failed,
                            message: err.to_string(),
                        },
                    }
                }
            };
            let _ = call.reply.send(resp);
        }
        handled
    }

    fn active_canvas_transform_override(&self) -> Option<(&ClipId, Transform2D)> {
        match &self.drag {
            Some(TimelineDrag::MoveCanvasClip {
                clip_id,
                current_transform,
                ..
            })
            | Some(TimelineDrag::ScaleCanvasClip {
                clip_id,
                current_transform,
                ..
            }) => Some((clip_id, *current_transform)),
            _ => None,
        }
    }

    fn set_preview_image(&mut self, next: Option<Arc<RenderImage>>) {
        if let Some(prev) = std::mem::replace(&mut self.preview_image, next) {
            self.stale_preview_images.push(prev);
        }
    }

    fn refresh_preview_live(&mut self) {
        let frame = self.session.playhead_frame();
        let transform_override = self
            .active_canvas_transform_override()
            .map(|(id, t)| (id.clone(), t));
        let next = render_preview_image(
            &mut self.renderer,
            self.session.project(),
            frame,
            transform_override.as_ref().map(|(id, t)| (id, *t)),
        );
        self.set_preview_image(next);
        self.preview_frame_cached = Some(frame);
    }

    fn refresh_preview(&mut self, force: bool) {
        if force {
            self.renderer.ensure_waveforms(self.session.project());
            if let Some(audio) = self.audio_playback.as_mut() {
                audio.invalidate();
            }
        }
        let frame = self.session.playhead_frame();
        if !force && self.preview_frame_cached == Some(frame) {
            return;
        }
        self.refresh_preview_live();
    }

    fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        if let Some(audio) = self.audio_playback.as_mut() {
            if playing {
                let frame = self.session.playhead_frame();
                audio.play_from_frame(self.session.project(), &mut self.renderer, frame);
            } else {
                audio.pause();
            }
        }
    }

    fn tr(&self, key: Key) -> SharedString {
        SharedString::from(t(key, self.language))
    }

    fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        self.appearance = appearance;
        self.settings.appearance = match self.appearance {
            Appearance::Dark => ThemeAppearance::Dark,
            Appearance::Light => ThemeAppearance::Light,
        };
        Theme::new(Direction::Glass, self.appearance).install(cx);
        let _ = self.settings.save();
        if let Some(handle) = self.settings_window {
            let snapshot = self.settings.clone();
            let _ = handle.update(cx, |win, _window, cx| {
                win.sync_from_app(snapshot, cx);
            });
        }
        cx.notify();
    }

    fn toggle_appearance(&mut self, cx: &mut Context<Self>) {
        let next = match self.appearance {
            Appearance::Dark => Appearance::Light,
            Appearance::Light => Appearance::Dark,
        };
        self.set_appearance(next, cx);
    }

    fn set_language(&mut self, language: Language, cx: &mut Context<Self>) {
        self.language = language;
        self.settings.language = Some(language);
        let _ = self.settings.save();
        if let Some(handle) = self.settings_window {
            let snapshot = self.settings.clone();
            let _ = handle.update(cx, |win, _window, cx| {
                win.sync_from_app(snapshot, cx);
            });
        }
        self.status_message = format!("Language: {}", language.endonym());
        cx.notify();
    }

    /// Opens (or activates) the dedicated Settings window on `tab`.
    pub fn open_settings(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if let Some(handle) = self.settings_window {
            let res = handle.update(cx, |win, window, cx| {
                win.show_tab(tab, window, cx);
            });
            if res.is_ok() {
                return;
            }
            self.settings_window = None;
        }

        let app_weak = cx.entity().downgrade();
        let settings = self.settings.clone();
        let bounds = Bounds::centered(None, Size::new(px(880.), px(640.)), cx);
        let theme = cx.theme().clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_background: theme.window_background(),
            ..Default::default()
        };
        let options = custom_frame(options, &theme);

        if let Ok(handle) = cx.open_window(options, |window, cx| {
            set_window_background(window, cx.theme());
            cx.new(|cx| SettingsWindow::new(app_weak, settings, tab, cx))
        }) {
            self.settings_window = Some(handle);
        }
    }

    /// Applies updated preferences from the Settings window and persists them to disk.
    pub fn apply_settings(&mut self, settings: AppSettings, cx: &mut Context<Self>) {
        let ffmpeg_changed = self.settings.ffmpeg_path != settings.ffmpeg_path;
        let voice_url = settings.voice.effective_url();

        self.settings = settings.clone();
        self.keymap = Keymap::from_overrides(&settings.keymap);
        self.language = settings.language.unwrap_or_else(Language::from_system);

        let next_appearance = match settings.appearance {
            ThemeAppearance::Dark => Appearance::Dark,
            ThemeAppearance::Light => Appearance::Light,
        };
        if self.appearance != next_appearance {
            self.appearance = next_appearance;
            Theme::new(Direction::Glass, self.appearance).install(cx);
        }

        if ffmpeg_changed {
            self.renderer
                .set_ffmpeg_override(settings.ffmpeg_path.as_deref());
        }

        if self.session.project().voicevox_url != voice_url {
            let _ = self.session.apply(EditCommand::SetVoicevoxUrl {
                url: voice_url.clone(),
            });
            self.voicevox_status = format!("VOICEVOX: {voice_url}");
        }

        if let Err(err) = self.settings.save() {
            self.status_message = format!("Failed to save settings: {err}");
        }
        cx.notify();
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clip_context_menu = None;
        self.palette_open = true;
        self.palette_selected = 0;
        self.palette_input.update(cx, |input, cx| {
            input.set_text("", cx);
            input.focus(window);
        });
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        self.palette_open = false;
        self.root_focus.focus(window);
        cx.notify();
    }

    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.close_palette(window, cx);
        } else {
            self.open_palette(window, cx);
        }
    }

    fn palette_entries(&self) -> Vec<PaletteEntry> {
        palette::entries(self.language)
    }

    fn step_palette_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let entries = self.palette_entries();
        let query = self.palette_input.read(cx).text().to_string();
        let count = palette::matches(&entries, &query).len();
        self.palette_selected = palette::next_row(self.palette_selected, delta, count);
        cx.notify();
    }

    fn run_selected_palette_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let entries = self.palette_entries();
        let query = self.palette_input.read(cx).text().to_string();
        let found = palette::matches(&entries, &query);
        // Leave the palette open when nothing matches so the user can edit the query.
        if let Some(&idx) = found.get(self.palette_selected) {
            let command = entries[idx].command;
            self.run_palette_command(command, window, cx);
        }
    }

    fn run_palette_command(
        &mut self,
        command: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_palette(window, cx);
        match command {
            PaletteCommand::Appearance(appearance) => self.set_appearance(appearance, cx),
            PaletteCommand::Language(language) => self.set_language(language, cx),
            PaletteCommand::Action(action) => self.run_command_action(action, cx),
        }
    }

    fn run_command_action(&mut self, action: CommandAction, cx: &mut Context<Self>) {
        match action {
            CommandAction::NewProject => self.action_new_project(cx),
            CommandAction::OpenProject => self.action_open_project(cx),
            CommandAction::SaveProject => self.action_save_project(cx),
            CommandAction::ImportMedia => self.action_import_media(cx),
            CommandAction::ImportSrt => self.action_import_srt(cx),
            CommandAction::ExportVideo => self.action_export_video(cx),
            CommandAction::Undo => {
                if let Some(lbl) = self.session.undo() {
                    self.refresh_preview(true);
                    self.status_message = format!("Undid: {lbl}");
                    cx.notify();
                }
            }
            CommandAction::Redo => {
                if let Some(lbl) = self.session.redo() {
                    self.refresh_preview(true);
                    self.status_message = format!("Redid: {lbl}");
                    cx.notify();
                }
            }
            CommandAction::CopyClip => {
                if let Some(cid) = self.session.selected_clip_id().cloned()
                    && let Some((track, clip)) = self.session.project().find_clip(&cid)
                {
                    self.clipboard_clip = Some((track.id.clone(), clip.clone()));
                    self.status_message = format!("Copied clip: {}", clip.name);
                    cx.notify();
                }
            }
            CommandAction::PasteClip => {
                if let Some((track_id, mut clip)) = self.clipboard_clip.clone() {
                    let new_id = ClipId::new();
                    clip.id = new_id.clone();
                    clip.group_id = None;
                    clip.start_frame = self.session.playhead_frame();
                    if self
                        .session
                        .apply(EditCommand::AddClip { track_id, clip })
                        .is_ok()
                    {
                        self.session.select_clip(Some(new_id));
                        self.refresh_preview(true);
                        self.status_message = "Pasted clip at playhead".into();
                        cx.notify();
                    }
                }
            }
            CommandAction::SplitClip => self.action_split_selected(cx),
            CommandAction::DeleteClip => self.action_delete_selected(cx),
            CommandAction::TogglePlay => {
                let next = !self.playing;
                self.set_playing(next);
                cx.notify();
            }
            CommandAction::ReturnToStart => {
                self.set_playing(false);
                self.session.seek(0);
                self.refresh_preview(false);
                cx.notify();
            }
            CommandAction::StepBack => {
                self.set_playing(false);
                let f = self.session.playhead_frame().saturating_sub(1);
                self.session.seek(f);
                self.refresh_preview(false);
                cx.notify();
            }
            CommandAction::StepForward => {
                self.set_playing(false);
                let f = self.session.playhead_frame().saturating_add(1);
                self.session.seek(f);
                self.refresh_preview(false);
                cx.notify();
            }
            CommandAction::AddVideoTrack => {
                let n = self
                    .session
                    .project()
                    .tracks
                    .iter()
                    .filter(|t| t.kind == TrackKind::Video)
                    .count()
                    + 1;
                let _ = self.session.apply(EditCommand::AddTrack {
                    kind: TrackKind::Video,
                    name: format!("V{n}"),
                });
                cx.notify();
            }
            CommandAction::AddAudioTrack => {
                let n = self
                    .session
                    .project()
                    .tracks
                    .iter()
                    .filter(|t| t.kind == TrackKind::Audio)
                    .count()
                    + 1;
                let _ = self.session.apply(EditCommand::AddTrack {
                    kind: TrackKind::Audio,
                    name: format!("A{n}"),
                });
                cx.notify();
            }
            CommandAction::AddTextClip => self.action_add_text_clip(cx),
            CommandAction::AddColorClip => self.action_add_color_clip(cx),
            CommandAction::AddMarker => {
                let frame = self.session.playhead_frame();
                let count = self.session.project().markers.len() + 1;
                if self
                    .session
                    .apply(EditCommand::AddMarker {
                        frame,
                        label: format!("M{count}"),
                        color: [1.0, 0.78, 0.2, 1.0],
                    })
                    .is_ok()
                {
                    self.status_message = format!("Added marker M{count} at frame {frame}");
                    cx.notify();
                }
            }
            CommandAction::ZoomIn => {
                let ppu = (self.timeline_axis.pixels_per_unit * 1.33).min(400.0);
                self.timeline_axis = TimeAxis::new(ppu);
                cx.notify();
            }
            CommandAction::ZoomOut => {
                let ppu = (self.timeline_axis.pixels_per_unit * 0.75).max(16.0);
                self.timeline_axis = TimeAxis::new(ppu);
                cx.notify();
            }
            CommandAction::ZoomReset => {
                self.timeline_axis = TimeAxis::new(80.0);
                cx.notify();
            }
            CommandAction::ShowInspector => {
                self.right_tab = RightTab::Inspector;
                cx.notify();
            }
            CommandAction::ShowDialogue => {
                self.right_tab = RightTab::Dialogue;
                cx.notify();
            }
            CommandAction::ShowAgent => {
                self.right_tab = RightTab::Agent;
                cx.notify();
            }
            CommandAction::OpenEmbeddedShell => self.spawn_default_shell(cx),
            CommandAction::CheckVoicevox => self.action_check_voicevox(cx),
        }
    }

    fn action_new_project(&mut self, cx: &mut Context<Self>) {
        self.set_playing(false);
        self.app_menu = None;
        self.clip_context_menu = None;
        self.renderer.clear_caches();
        self.session = Session::new("Untitled");
        self.refresh_preview(true);
        self.status_message = "Created new project".into();
        cx.notify();
    }

    fn action_undo(&mut self, cx: &mut Context<Self>) {
        if let Some(lbl) = self.session.undo() {
            self.refresh_preview(true);
            self.status_message = format!("Undid: {lbl}");
            cx.notify();
        }
    }

    fn action_redo(&mut self, cx: &mut Context<Self>) {
        if let Some(lbl) = self.session.redo() {
            self.refresh_preview(true);
            self.status_message = format!("Redid: {lbl}");
            cx.notify();
        }
    }

    fn action_add_marker(&mut self, cx: &mut Context<Self>) {
        let frame = self.session.playhead_frame();
        let count = self.session.project().markers.len() + 1;
        if self
            .session
            .apply(EditCommand::AddMarker {
                frame,
                label: format!("M{count}"),
                color: [1.0, 0.78, 0.2, 1.0],
            })
            .is_ok()
        {
            self.status_message = format!("Added marker M{count} at frame {frame}");
            cx.notify();
        }
    }

    pub(crate) fn app_menu_state(&self) -> Option<OpenAppMenu> {
        self.app_menu
    }

    pub(crate) fn menu_title_bounds(&self) -> MenuTitleBounds {
        self.menu_title_bounds.clone()
    }

    pub(crate) fn app_menu_sections(&self) -> Vec<MenuSection> {
        build_sections(
            self.language,
            &self.keymap,
            AppMenuState {
                can_undo: self.session.can_undo(),
                can_redo: self.session.can_redo(),
                has_selection: self.session.selected_clip_id().is_some(),
                has_clipboard: self.clipboard_clip.is_some(),
                is_exporting: self.is_exporting(),
                right_tab: self.right_tab,
            },
        )
    }

    fn toggle_app_menu(&mut self, cx: &mut Context<Self>) {
        if self.app_menu.is_some_and(|open| !open.from_titlebar) {
            self.app_menu = None;
        } else {
            self.clip_context_menu = None;
            self.app_menu = Some(OpenAppMenu::hamburger());
        }
        cx.notify();
    }

    pub(crate) fn toggle_titlebar_menu(&mut self, section: usize, cx: &mut Context<Self>) {
        if self
            .app_menu
            .is_some_and(|open| open.from_titlebar && open.section == section)
        {
            self.app_menu = None;
        } else {
            self.clip_context_menu = None;
            self.app_menu = Some(OpenAppMenu::titlebar(section));
        }
        cx.notify();
    }

    pub(crate) fn hover_titlebar_menu(&mut self, section: usize, cx: &mut Context<Self>) {
        if let Some(open) = self.app_menu
            && (!open.from_titlebar || open.section != section)
        {
            self.app_menu = Some(OpenAppMenu::titlebar(section));
            cx.notify();
        }
    }

    pub(crate) fn close_app_menu(&mut self, cx: &mut Context<Self>) {
        if self.app_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn select_app_menu_section(&mut self, section: usize, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.app_menu
            && open.section != section
        {
            open.section = section;
            open.highlighted = None;
            cx.notify();
        }
    }

    pub(crate) fn set_app_menu_highlight(
        &mut self,
        section: usize,
        highlighted: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = &mut self.app_menu
            && open.section == section
            && open.highlighted != highlighted
        {
            open.highlighted = highlighted;
            cx.notify();
        }
    }

    pub(crate) fn execute_app_menu_action(
        &mut self,
        action: AppMenuAction,
        cx: &mut Context<Self>,
    ) {
        self.app_menu = None;
        match action {
            AppMenuAction::NewProject => self.action_new_project(cx),
            AppMenuAction::OpenProject => self.action_open_project(cx),
            AppMenuAction::SaveProject => self.action_save_project(cx),
            AppMenuAction::ImportMedia => self.action_import_media(cx),
            AppMenuAction::ImportSrt => self.action_import_srt(cx),
            AppMenuAction::ExportVideo => self.action_export_video(cx),
            AppMenuAction::OpenSettings => self.open_settings(SettingsTab::General, cx),
            AppMenuAction::Undo => self.action_undo(cx),
            AppMenuAction::Redo => self.action_redo(cx),
            AppMenuAction::CopyClip => {
                if let Some(cid) = self.session.selected_clip_id().cloned() {
                    self.action_copy_clip(&cid, cx);
                }
            }
            AppMenuAction::PasteClip => self.action_paste_at_playhead(cx),
            AppMenuAction::DeleteClip => self.action_delete_selected(cx),
            AppMenuAction::SplitClip => self.action_split_selected(cx),
            AppMenuAction::AddMarker => self.action_add_marker(cx),
            AppMenuAction::ZoomIn => {
                self.timeline_axis.zoom_by(1.25, px(0.));
                cx.notify();
            }
            AppMenuAction::ZoomOut => {
                self.timeline_axis.zoom_by(0.8, px(0.));
                cx.notify();
            }
            AppMenuAction::PlayPause => {
                let next = !self.playing;
                self.set_playing(next);
                cx.notify();
            }
            AppMenuAction::StepBack => {
                self.set_playing(false);
                let f = self.session.playhead_frame().saturating_sub(1);
                self.session.seek(f);
                self.refresh_preview(false);
                cx.notify();
            }
            AppMenuAction::StepForward => {
                self.set_playing(false);
                let f = self.session.playhead_frame().saturating_add(1);
                self.session.seek(f);
                self.refresh_preview(false);
                cx.notify();
            }
            AppMenuAction::JumpStart => {
                self.set_playing(false);
                self.session.seek(0);
                self.refresh_preview(false);
                cx.notify();
            }
            AppMenuAction::JumpEnd => {
                self.set_playing(false);
                let end = self.session.project().duration_frames().saturating_sub(1);
                self.session.seek(end);
                self.refresh_preview(false);
                cx.notify();
            }
            AppMenuAction::ToggleTheme => self.toggle_appearance(cx),
            AppMenuAction::ShowInspector => {
                self.right_tab = RightTab::Inspector;
                cx.notify();
            }
            AppMenuAction::ShowDialogue => {
                self.right_tab = RightTab::Dialogue;
                cx.notify();
            }
            AppMenuAction::ShowAgent => {
                self.right_tab = RightTab::Agent;
                cx.notify();
            }
        }
    }

    /// Opens a native file dialog asynchronously outside GPUI's event-handler borrow.
    ///
    /// Running a blocking `rfd::FileDialog` synchronously inside a GPUI listener pumps a nested
    /// modal message loop while GPUI's `AppCell` (`RefCell<App>`) is still mutably borrowed,
    /// causing a `BorrowMutError` panic as soon as a window message or timer wakeup re-enters GPUI.
    fn spawn_file_dialog<Fut, F>(&mut self, cx: &mut Context<Self>, dialog: Fut, on_pick: F)
    where
        Fut: std::future::Future<Output = Option<rfd::FileHandle>> + 'static,
        F: FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    {
        if self.file_dialog_open {
            return;
        }
        self.file_dialog_open = true;
        cx.spawn(async move |this, cx| {
            let picked = dialog.await.map(|handle| handle.path().to_path_buf());
            let _ = this.update(cx, |this, cx| {
                this.file_dialog_open = false;
                if let Some(path) = picked {
                    on_pick(this, path, cx);
                }
            });
        })
        .detach();
    }

    fn action_open_project(&mut self, cx: &mut Context<Self>) {
        self.spawn_file_dialog(
            cx,
            async move {
                rfd::AsyncFileDialog::new()
                    .add_filter("Montage Project", &["montage"])
                    .pick_file()
                    .await
            },
            |this, path, cx| {
                match Session::open(&path) {
                    Ok(sess) => {
                        this.set_playing(false);
                        this.clip_context_menu = None;
                        this.renderer.clear_caches();
                        this.session = sess;
                        this.refresh_preview(true);
                        this.status_message = format!("Opened {}", path.display());
                    }
                    Err(e) => {
                        this.status_message = format!("Open failed: {e}");
                    }
                }
                cx.notify();
            },
        );
    }

    fn action_save_project(&mut self, cx: &mut Context<Self>) {
        if self.session.project_path().is_some() {
            match self.session.save() {
                Ok(p) => self.status_message = format!("Saved {}", p.display()),
                Err(e) => self.status_message = format!("Save failed: {e}"),
            }
            cx.notify();
            return;
        }

        self.spawn_file_dialog(
            cx,
            async move {
                rfd::AsyncFileDialog::new()
                    .add_filter("Montage Project", &["montage"])
                    .set_file_name("project.montage")
                    .save_file()
                    .await
            },
            |this, path, cx| {
                match this.session.save_as(path) {
                    Ok(p) => this.status_message = format!("Saved {}", p.display()),
                    Err(e) => this.status_message = format!("Save failed: {e}"),
                }
                cx.notify();
            },
        );
    }

    fn action_import_srt(&mut self, cx: &mut Context<Self>) {
        self.spawn_file_dialog(
            cx,
            async move {
                rfd::AsyncFileDialog::new()
                    .add_filter("Subtitles", &["srt", "vtt"])
                    .pick_file()
                    .await
            },
            |this, path, cx| {
                match montage_session::load_subtitle_file(&path) {
                    Ok(cues) => {
                        match montage_session::place_subtitle_cues(
                            &mut this.session,
                            &cues,
                            None,
                            52.0,
                            None,
                            0.0,
                        ) {
                            Ok((_tid, ids)) => {
                                this.refresh_preview(true);
                                this.status_message = format!(
                                    "Imported {} subtitles from {}",
                                    ids.len(),
                                    path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
                                );
                            }
                            Err(e) => {
                                this.status_message = format!("Subtitle placement failed: {e}");
                            }
                        }
                    }
                    Err(e) => this.status_message = format!("Subtitle import failed: {e}"),
                }
                cx.notify();
            },
        );
    }

    fn action_import_media(&mut self, cx: &mut Context<Self>) {
        self.spawn_file_dialog(
            cx,
            async move {
                rfd::AsyncFileDialog::new()
                    .add_filter(
                        "Media Files",
                        &[
                            "mp4", "mov", "mkv", "webm", "png", "jpg", "jpeg", "webp", "wav",
                            "mp3", "aac",
                        ],
                    )
                    .pick_file()
                    .await
            },
            |this, path, cx| {
                match this.renderer.probe_asset(&path) {
                    Ok(asset) => {
                        let name = asset.name.clone();
                        if let Err(e) = this.session.apply(EditCommand::ImportAsset { asset }) {
                            this.status_message = format!("Import failed: {e}");
                        } else {
                            this.status_message = format!("Imported {name}");
                        }
                    }
                    Err(e) => {
                        this.status_message = format!("Probe failed: {e}");
                    }
                }
                cx.notify();
            },
        );
    }

    fn update_external_drag_hover(
        &mut self,
        has_supported: bool,
        target: DropTarget,
        cx: &mut Context<Self>,
    ) {
        let next = ExternalDragState {
            target,
            has_supported,
        };
        if self.external_drag != Some(next) {
            self.external_drag = Some(next);
            cx.notify();
        }
    }

    fn handle_external_drop(
        &mut self,
        paths: &ExternalPaths,
        target: DropTarget,
        cx: &mut Context<Self>,
    ) {
        self.external_drag = None;
        let collected = collect_droppable_paths(paths.paths());
        if !collected.has_supported() {
            self.status_message = self.tr(Key::MediaDropNoSupported).to_string();
            cx.notify();
            return;
        }

        // Map already-imported asset paths so we avoid creating duplicate library entries.
        let existing_by_path: HashMap<PathBuf, montage_core::AssetId> = self
            .session
            .project()
            .assets
            .iter()
            .map(|a| (dedup_key(&a.path), a.id.clone()))
            .collect();

        enum PlannedMedia {
            Existing(montage_core::AssetId),
            Probe(PathBuf),
        }

        let mut planned = Vec::with_capacity(collected.media_paths.len());
        let mut to_probe = Vec::new();
        for path in collected.media_paths {
            let key = dedup_key(&path);
            if let Some(asset_id) = existing_by_path.get(&key) {
                planned.push(PlannedMedia::Existing(asset_id.clone()));
            } else {
                to_probe.push(path.clone());
                planned.push(PlannedMedia::Probe(path));
            }
        }

        let subtitle_paths = collected.subtitle_paths;
        let unsupported_count = collected.unsupported_count;
        let ffmpeg_paths = self.renderer.ffmpeg_paths().cloned();

        let total_work = to_probe.len() + subtitle_paths.len();
        if total_work > 0 {
            self.status_message = messages::media_drop_importing(self.language, total_work);
            cx.notify();
        }

        cx.spawn(async move |this, cx| {
            let probed_results = cx
                .background_executor()
                .spawn(async move {
                    to_probe
                        .into_iter()
                        .map(|path| {
                            let res = probe_media(ffmpeg_paths.as_ref(), &path)
                                .map_err(|e| e.to_string());
                            (path, res)
                        })
                        .collect::<Vec<_>>()
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                let mut probed_map: HashMap<PathBuf, Result<montage_core::MediaAsset, String>> =
                    probed_results.into_iter().collect();

                let mut imported_count = 0usize;
                let mut placed_count = 0usize;
                let mut duplicate_count = 0usize;
                let mut subtitle_cues_count = 0usize;
                let mut failed_count = 0usize;
                let mut last_error: Option<String> = None;
                let mut last_imported_name: Option<String> = None;

                let mut next_video_frame = this.session.playhead_frame();
                let mut next_audio_frame = this.session.playhead_frame();

                for item in planned {
                    let asset_id = match item {
                        PlannedMedia::Existing(id) => {
                            duplicate_count += 1;
                            Some(id)
                        }
                        PlannedMedia::Probe(path) => match probed_map.remove(&path) {
                            Some(Ok(asset)) => {
                                let key = dedup_key(&asset.path);
                                if let Some(existing_id) = this
                                    .session
                                    .project()
                                    .assets
                                    .iter()
                                    .find(|a| dedup_key(&a.path) == key)
                                    .map(|a| a.id.clone())
                                {
                                    duplicate_count += 1;
                                    Some(existing_id)
                                } else {
                                    let id = asset.id.clone();
                                    let name = asset.name.clone();
                                    match this.session.apply(EditCommand::ImportAsset { asset }) {
                                        Ok(_) => {
                                            imported_count += 1;
                                            last_imported_name = Some(name);
                                            Some(id)
                                        }
                                        Err(e) => {
                                            failed_count += 1;
                                            last_error = Some(e.to_string());
                                            None
                                        }
                                    }
                                }
                            }
                            Some(Err(err)) => {
                                failed_count += 1;
                                last_error = Some(err);
                                None
                            }
                            None => None,
                        },
                    };

                    if target == DropTarget::Timeline
                        && let Some(asset_id) = asset_id
                        && let Some(asset) = this.session.project().asset(&asset_id).cloned()
                    {
                        let start_frame = if asset.kind == montage_core::MediaKind::Audio {
                            next_audio_frame
                        } else {
                            next_video_frame
                        };
                        if let Some(duration_frames) =
                            this.place_asset_on_timeline_at(asset_id, start_frame)
                        {
                            placed_count += 1;
                            if asset.kind == montage_core::MediaKind::Audio {
                                next_audio_frame = start_frame.saturating_add(duration_frames);
                            } else {
                                next_video_frame = start_frame.saturating_add(duration_frames);
                            }
                        }
                    }
                }

                for sub_path in subtitle_paths {
                    match montage_session::load_subtitle_file(&sub_path) {
                        Ok(cues) => match montage_session::place_subtitle_cues(
                            &mut this.session,
                            &cues,
                            None,
                            52.0,
                            None,
                            0.0,
                        ) {
                            Ok((_tid, ids)) => {
                                subtitle_cues_count += ids.len();
                            }
                            Err(e) => {
                                failed_count += 1;
                                last_error = Some(e.to_string());
                            }
                        },
                        Err(e) => {
                            failed_count += 1;
                            last_error = Some(e.to_string());
                        }
                    }
                }

                if placed_count > 0 || subtitle_cues_count > 0 {
                    this.refresh_preview(true);
                }

                let mut parts: Vec<String> = Vec::new();
                if imported_count == 1
                    && placed_count == 0
                    && subtitle_cues_count == 0
                    && let Some(name) = last_imported_name
                {
                    parts.push(format!("Imported {name}"));
                } else {
                    if imported_count > 0 {
                        parts.push(format!("Imported {imported_count} media file(s)"));
                    }
                    if placed_count > 0 {
                        parts.push(format!("placed {placed_count} clip(s) on timeline"));
                    }
                    if subtitle_cues_count > 0 {
                        parts.push(format!("imported {subtitle_cues_count} subtitle(s)"));
                    }
                }
                if duplicate_count > 0 && imported_count == 0 && placed_count == 0 {
                    parts.push(format!("{duplicate_count} already in library"));
                }
                if unsupported_count > 0 {
                    parts.push(format!("{unsupported_count} unsupported skipped"));
                }
                if failed_count > 0 {
                    if let Some(err) = last_error {
                        parts.push(format!("{failed_count} failed ({err})"));
                    } else {
                        parts.push(format!("{failed_count} failed"));
                    }
                }

                if !parts.is_empty() {
                    this.status_message = parts.join(" · ");
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn poll_export_job(&mut self) -> bool {
        let Some(job) = self.export_job.as_ref() else {
            return false;
        };
        let done = job.result.lock().ok().and_then(|mut g| g.take());
        if let Some(res) = done {
            self.export_job = None;
            match res {
                Ok(report) => {
                    self.status_message = messages::export_complete(
                        self.language,
                        report.output_path.display().to_string(),
                    );
                }
                Err(e) => {
                    self.status_message = format!("Export failed: {e}");
                }
            }
            return true;
        }
        true
    }

    pub(crate) fn language(&self) -> Language {
        self.language
    }

    pub(crate) fn project(&self) -> &montage_core::Project {
        self.session.project()
    }

    pub(crate) fn is_exporting(&self) -> bool {
        self.export_job.is_some()
    }

    pub(crate) fn export_dialog_open(&self) -> bool {
        self.export_dialog.open
    }

    pub(crate) fn export_dialog_state(&self) -> &ExportDialogState {
        &self.export_dialog
    }

    pub(crate) fn open_export_dialog(&mut self, cx: &mut Context<Self>) {
        if self.export_job.is_some() {
            return;
        }
        self.app_menu = None;
        self.export_dialog.ffmpeg_available = self.renderer.ffmpeg_paths().is_some();
        self.export_dialog.available_encoders = self.renderer.available_all_encoders();
        self.export_dialog.open = true;
        cx.notify();
    }

    pub(crate) fn close_export_dialog(&mut self, cx: &mut Context<Self>) {
        self.export_dialog.open = false;
        cx.notify();
    }

    pub(crate) fn recheck_export_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let found = self.renderer.set_ffmpeg_override(None).is_some();
        self.export_dialog.ffmpeg_available = found;
        self.export_dialog.available_encoders = self.renderer.available_all_encoders();
        if found {
            self.status_message = "Ready (ffmpeg detected)".to_string();
        }
        cx.notify();
    }

    pub(crate) fn set_export_format(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        self.export_dialog.set_format(format);
        cx.notify();
    }

    pub(crate) fn set_export_codec(&mut self, codec: VideoCodec, cx: &mut Context<Self>) {
        self.export_dialog.codec = codec;
        cx.notify();
    }

    pub(crate) fn set_export_resolution(
        &mut self,
        resolution: ExportResolution,
        cx: &mut Context<Self>,
    ) {
        self.export_dialog.resolution = resolution;
        cx.notify();
    }

    pub(crate) fn set_export_fps(&mut self, fps: ExportFpsChoice, cx: &mut Context<Self>) {
        self.export_dialog.fps = fps;
        cx.notify();
    }

    pub(crate) fn set_export_quality(&mut self, quality: ExportQuality, cx: &mut Context<Self>) {
        self.export_dialog.quality = quality;
        cx.notify();
    }

    pub(crate) fn confirm_export_dialog(&mut self, cx: &mut Context<Self>) {
        if self.export_job.is_some() {
            return;
        }
        self.export_dialog.open = false;
        cx.notify();
        self.start_export_file_picker(cx);
    }

    fn action_export_video(&mut self, cx: &mut Context<Self>) {
        self.open_export_dialog(cx);
    }

    fn start_export_file_picker(&mut self, cx: &mut Context<Self>) {
        if self.export_job.is_some() {
            return;
        }
        let dialog_state = self.export_dialog.clone();
        let format = dialog_state.format;
        let filter_name = format.filter_name();
        let ext = format.extension();
        let suggested = dialog_state.suggested_file_name(&self.session.project().name);
        self.spawn_file_dialog(
            cx,
            async move {
                rfd::AsyncFileDialog::new()
                    .add_filter(filter_name, &[ext])
                    .set_file_name(suggested)
                    .save_file()
                    .await
            },
            move |this, path, cx| {
                if this.export_job.is_some() {
                    return;
                }
                let project = this.session.project().clone();
                let total_frames = project.duration_frames().max(1);
                let current = Arc::new(AtomicU64::new(0));
                let total = Arc::new(AtomicU64::new(total_frames));
                let cancelled = Arc::new(AtomicBool::new(false));
                let result: Arc<Mutex<Option<Result<ExportReport, String>>>> =
                    Arc::new(Mutex::new(None));

                let current_w = Arc::clone(&current);
                let total_w = Arc::clone(&total);
                let cancelled_w = Arc::clone(&cancelled);
                let result_w = Arc::clone(&result);
                let opts = dialog_state.to_export_options(path);

                std::thread::Builder::new()
                    .name("montage-export".into())
                    .spawn(move || {
                        let mut engine = RenderEngine::new(None);
                        let res = engine
                            .export_video(&project, &opts, |cur, tot| {
                                current_w.store(cur, Ordering::Relaxed);
                                total_w.store(tot, Ordering::Relaxed);
                                !cancelled_w.load(Ordering::Relaxed)
                            })
                            .map_err(|e| e.to_string());
                        if let Ok(mut guard) = result_w.lock() {
                            *guard = Some(res);
                        }
                    })
                    .ok();

                this.export_job = Some(ExportJob {
                    current,
                    total,
                    cancelled,
                    result,
                });
                this.status_message = format!("Exporting {}...", format.display_name());
                cx.notify();
            },
        );
    }

    fn action_add_text_clip(&mut self, cx: &mut Context<Self>) {
        let Some(track_id) = self
            .session
            .project()
            .tracks
            .iter()
            .rev()
            .find(|t| t.kind == TrackKind::Video)
            .map(|t| t.id.clone())
        else {
            return;
        };

        let start = self.session.playhead_frame();
        let clip = Clip {
            id: ClipId::new(),
            name: "Text Overlay".into(),
            source: ClipSource::Text(TextOverlay {
                text: "Subtitle / Title".into(),
                ..TextOverlay::default()
            }),
            start_frame: start,
            duration_frames: 90,
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        };
        let cid = clip.id.clone();
        if self
            .session
            .apply(EditCommand::AddClip { track_id, clip })
            .is_ok()
        {
            self.session.select_clip(Some(cid));
            self.refresh_preview(true);
            self.status_message = "Added text overlay clip".into();
        }
        cx.notify();
    }

    fn action_add_color_clip(&mut self, cx: &mut Context<Self>) {
        let Some(track_id) = self
            .session
            .project()
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Video)
            .map(|t| t.id.clone())
        else {
            return;
        };

        let start = self.session.playhead_frame();
        let clip = Clip {
            id: ClipId::new(),
            name: "Slate Backdrop".into(),
            source: ClipSource::Color {
                rgba: [0.12, 0.18, 0.30, 1.0],
            },
            start_frame: start,
            duration_frames: 90,
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        };
        let cid = clip.id.clone();
        if self
            .session
            .apply(EditCommand::AddClip { track_id, clip })
            .is_ok()
        {
            self.session.select_clip(Some(cid));
            self.refresh_preview(true);
            self.status_message = "Added color matte clip".into();
        }
        cx.notify();
    }

    fn place_asset_on_timeline_at(
        &mut self,
        asset_id: montage_core::AssetId,
        start_frame: u64,
    ) -> Option<u64> {
        let asset = self.session.project().asset(&asset_id)?.clone();
        let target_kind = if asset.kind == montage_core::MediaKind::Audio {
            TrackKind::Audio
        } else {
            TrackKind::Video
        };
        let track_id = self
            .session
            .project()
            .tracks
            .iter()
            .find(|t| t.kind == target_kind)
            .map(|t| t.id.clone())?;

        let fps = self.session.project().canvas.fps;
        let duration_frames = secs_to_frames(asset.duration_secs, fps).max(1);
        let clip = Clip {
            id: ClipId::new(),
            name: asset.name.clone(),
            source: ClipSource::Media {
                asset_id,
                source_in_frame: 0,
            },
            start_frame,
            duration_frames,
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        };
        let cid = clip.id.clone();
        if self
            .session
            .apply(EditCommand::AddClip { track_id, clip })
            .is_ok()
        {
            self.session.select_clip(Some(cid));
            Some(duration_frames)
        } else {
            None
        }
    }

    fn action_add_asset_to_timeline(
        &mut self,
        asset_id: montage_core::AssetId,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .session
            .project()
            .asset(&asset_id)
            .map(|a| a.name.clone());
        let start_frame = self.session.playhead_frame();
        if self
            .place_asset_on_timeline_at(asset_id, start_frame)
            .is_some()
        {
            self.refresh_preview(true);
            if let Some(name) = name {
                self.status_message = format!("Placed {name}");
            }
        }
        cx.notify();
    }

    fn action_split_clip_at(&mut self, clip_id: ClipId, at_frame: u64, cx: &mut Context<Self>) {
        match self
            .session
            .apply(EditCommand::SplitClip { clip_id, at_frame })
        {
            Ok(_) => {
                self.refresh_preview(true);
                self.status_message = format!("Split clip at frame {at_frame}");
            }
            Err(e) => self.status_message = format!("Split failed: {e}"),
        }
        cx.notify();
    }

    fn action_split_selected(&mut self, cx: &mut Context<Self>) {
        let Some(clip_id) = self.session.selected_clip_id().cloned() else {
            return;
        };
        let at_frame = self.session.playhead_frame();
        self.action_split_clip_at(clip_id, at_frame, cx);
    }

    fn action_freeze_frame_at(&mut self, clip_id: ClipId, at_frame: u64, cx: &mut Context<Self>) {
        let hold_frames = (self.session.project().canvas.fps.to_f64() * 2.0)
            .round()
            .max(1.0) as u64;
        match self.session.apply(EditCommand::FreezeFrame {
            clip_id,
            at_frame,
            hold_frames,
        }) {
            Ok(_) => {
                self.refresh_preview(true);
                self.status_message = format!("Inserted freeze frame at frame {at_frame}");
            }
            Err(e) => self.status_message = format!("Freeze frame failed: {e}"),
        }
        cx.notify();
    }

    fn action_copy_clip(&mut self, clip_id: &ClipId, cx: &mut Context<Self>) {
        if let Some((track, clip)) = self.session.project().find_clip(clip_id) {
            let name = clip.name.clone();
            self.clipboard_clip = Some((track.id.clone(), clip.clone()));
            self.status_message = format!("Copied clip: {name}");
            cx.notify();
        }
    }

    fn action_duplicate_clip(&mut self, clip_id: &ClipId, cx: &mut Context<Self>) {
        let Some((track, clip)) = self.session.project().find_clip(clip_id) else {
            return;
        };
        let track_id = track.id.clone();
        let mut copy = clip.clone();
        let new_id = ClipId::new();
        copy.id = new_id.clone();
        copy.group_id = None;
        copy.start_frame = clip.end_frame();
        let name = copy.name.clone();
        match self.session.apply(EditCommand::AddClip {
            track_id,
            clip: copy,
        }) {
            Ok(_) => {
                self.session.select_clip(Some(new_id));
                self.refresh_preview(true);
                self.status_message = format!("Duplicated clip: {name}");
            }
            Err(e) => self.status_message = format!("Duplicate failed: {e}"),
        }
        cx.notify();
    }

    fn action_paste_at_playhead(&mut self, cx: &mut Context<Self>) {
        let Some((track_id, mut clip)) = self.clipboard_clip.clone() else {
            return;
        };
        let new_id = ClipId::new();
        clip.id = new_id.clone();
        clip.group_id = None;
        clip.start_frame = self.session.playhead_frame();
        match self.session.apply(EditCommand::AddClip { track_id, clip }) {
            Ok(_) => {
                self.session.select_clip(Some(new_id));
                self.refresh_preview(true);
                self.status_message = "Pasted clip at playhead".into();
            }
            Err(e) => self.status_message = format!("Paste failed: {e}"),
        }
        cx.notify();
    }

    fn action_ungroup_clip(&mut self, clip_id: ClipId, cx: &mut Context<Self>) {
        match self.session.apply(EditCommand::UngroupClips {
            clip_ids: vec![clip_id],
        }) {
            Ok(_) => {
                self.status_message = "Ungrouped clip".into();
            }
            Err(e) => self.status_message = format!("Ungroup failed: {e}"),
        }
        cx.notify();
    }

    fn open_clip_context_menu(
        &mut self,
        clip_id: ClipId,
        anchor: Point<Pixels>,
        click_frame: u64,
        cx: &mut Context<Self>,
    ) {
        self.session.select_clip(Some(clip_id.clone()));
        self.drag = None;
        self.app_menu = None;
        self.context_menu_nonce = self.context_menu_nonce.wrapping_add(1);
        self.clip_context_menu = Some(ClipContextMenuState {
            nonce: self.context_menu_nonce,
            clip_id,
            anchor,
            click_frame,
        });
        cx.notify();
    }

    fn dismiss_clip_context_menu(
        &mut self,
        expected_nonce: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .clip_context_menu
            .as_ref()
            .is_some_and(|menu| menu.nonce == expected_nonce)
        {
            self.clip_context_menu = None;
            window.focus(&self.root_focus);
            cx.notify();
        }
    }

    fn action_check_voicevox(&mut self, cx: &mut Context<Self>) {
        let url = self.session.project().voicevox_url.clone();
        match list_voicevox_speakers(&url) {
            Ok((ver, speakers)) => {
                self.voicevox_status =
                    format!("VOICEVOX {ver} connected ({} speakers)", speakers.len());
                self.status_message = self.voicevox_status.clone();
            }
            Err(e) => {
                self.voicevox_status = format!("VOICEVOX offline: {e}");
                self.status_message = self.voicevox_status.clone();
            }
        }
        cx.notify();
    }

    fn action_set_character_portrait(&mut self, cx: &mut Context<Self>) {
        let Some(char_id) = self
            .session
            .project()
            .characters
            .get(self.selected_character_idx)
            .map(|c| c.id.clone())
        else {
            return;
        };
        self.spawn_file_dialog(
            cx,
            async move {
                rfd::AsyncFileDialog::new()
                    .add_filter(
                        "Portrait (PSD / Image)",
                        &["psd", "png", "webp", "jpg", "jpeg"],
                    )
                    .pick_file()
                    .await
            },
            move |this, path, cx| {
                let Some(mut ch) = this
                    .session
                    .project()
                    .characters
                    .iter()
                    .find(|c| c.id == char_id)
                    .cloned()
                else {
                    return;
                };
                let is_psd = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.eq_ignore_ascii_case("psd"))
                    .unwrap_or(false);
                ch.portrait_path = Some(path.clone());
                ch.portrait_rig = Some(if is_psd {
                    PortraitRigKind::PsdFile { path: path.clone() }
                } else {
                    PortraitRigKind::StaticImage { path: path.clone() }
                });
                let name = ch.name.clone();
                if this
                    .session
                    .apply(EditCommand::UpsertCharacter { character: ch })
                    .is_ok()
                {
                    this.status_message = format!("Set portrait for {name}: {}", path.display());
                }
                cx.notify();
            },
        );
    }

    fn action_set_character_ymm_folder(&mut self, cx: &mut Context<Self>) {
        let Some(char_id) = self
            .session
            .project()
            .characters
            .get(self.selected_character_idx)
            .map(|c| c.id.clone())
        else {
            return;
        };
        self.spawn_file_dialog(
            cx,
            async move { rfd::AsyncFileDialog::new().pick_folder().await },
            move |this, dir, cx| {
                let Some(mut ch) = this
                    .session
                    .project()
                    .characters
                    .iter()
                    .find(|c| c.id == char_id)
                    .cloned()
                else {
                    return;
                };
                ch.portrait_path = Some(dir.clone());
                ch.portrait_rig = Some(PortraitRigKind::YmmFolder {
                    root_dir: dir.clone(),
                });
                let name = ch.name.clone();
                if this
                    .session
                    .apply(EditCommand::UpsertCharacter { character: ch })
                    .is_ok()
                {
                    this.status_message =
                        format!("Set YMM4 portrait folder for {name}: {}", dir.display());
                }
                cx.notify();
            },
        );
    }

    fn action_add_dialogue_line(&mut self, cx: &mut Context<Self>) {
        let text = self.dialogue_input.read(cx).text().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(ch) = self
            .session
            .project()
            .characters
            .get(self.selected_character_idx)
            .cloned()
        else {
            return;
        };
        if self.settings.voice.start_when_needed {
            let url = self.settings.voice.effective_url();
            let exec = self.settings.voice.engine_executable.as_deref();
            let sup = VoicevoxSupervisor::global();
            if let Ok(Some(_)) = sup.start(&url, exec) {
                let _ = sup.wait_until_ready(&url, VOICEVOX_START_TIMEOUT);
            }
        }
        match synthesize_and_place_dialogue(
            &mut self.session,
            &mut self.renderer,
            &DialogueLineRequest {
                character: ch.name.clone(),
                text,
                start_frame: None,
                gap_secs: 0.25,
                expression: None,
                parts: None,
                enable_layers: Vec::new(),
            },
        ) {
            Ok(placed) => {
                self.dialogue_input
                    .update(cx, |input, cx| input.set_text("", cx));
                self.session.seek(placed.start_frame);
                self.session.select_clip(Some(placed.subtitle_clip_id));
                self.refresh_preview(true);
                self.status_message = format!(
                    "Added {} dialogue ({:.2}s)",
                    placed.character_name, placed.duration_secs
                );
            }
            Err(e) => {
                self.status_message = format!("VOICEVOX synthesis failed: {e}");
            }
        }
        cx.notify();
    }

    fn action_delete_clip(&mut self, clip_id: ClipId, cx: &mut Context<Self>) {
        if self
            .session
            .apply(EditCommand::DeleteClip { clip_id })
            .is_ok()
        {
            self.refresh_preview(true);
            self.status_message = "Deleted clip".into();
        }
        cx.notify();
    }

    fn action_delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(clip_id) = self.session.selected_clip_id().cloned() else {
            return;
        };
        self.action_delete_clip(clip_id, cx);
    }

    fn launch_external_agent(&mut self, app: ExternalAgentApp, cx: &mut Context<Self>) {
        let binary = find_mcp_binary("montage-mcp");
        let spec = montage_mcp_spec(binary);
        let catalog = tool_safety_catalog();
        let cwd = self
            .session
            .project_path()
            .and_then(|p| p.parent())
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let prompt = if self.settings.agent.custom_prompt.trim().is_empty() {
            format!(
                "Connect to the live Montage video editor via the `montage-live` MCP server and inspect the active project \"{}\".",
                self.session.project().name
            )
        } else {
            self.settings.agent.custom_prompt.trim().to_string()
        };

        let launch_dir = std::env::temp_dir().join("montage-agent-launch");
        let _ = std::fs::create_dir_all(&launch_dir);
        let cli_paths = self.settings.agent.cli_paths.clone();
        let window_title = self.session.project().name.clone();

        let prepared = prepare_interactive_launch(
            app,
            &LaunchRequest {
                workspace_dir: &cwd,
                launch_dir: &launch_dir,
                has_saved_project: self.session.project_path().is_some(),
                window_title: &window_title,
                window_title_suffix: Some(" — Montage"),
                prompt,
                server_spec: &spec,
                safety_catalog: catalog,
                cli_paths: &cli_paths,
                effort: self.settings.agent.reasoning_effort,
            },
        );

        match prepared {
            Ok(launch) => match launch.plan {
                LaunchPlan::OpenUrl { url, .. } => match open_url(&url) {
                    Ok(()) => {
                        self.status_message = format!("Opened {}", app.display_name());
                    }
                    Err(e) => {
                        self.status_message = format!("Failed to open {}: {e}", app.display_name())
                    }
                },
                LaunchPlan::LaunchT3Code {
                    program,
                    workspace_dir,
                    project_title,
                    clipboard_prompt,
                } => match spawn_t3_code_thread(
                    program,
                    workspace_dir,
                    project_title,
                    clipboard_prompt,
                ) {
                    Ok(()) => self.status_message = "Opened T3 Code thread".into(),
                    Err(e) => self.status_message = format!("T3 Code launch failed: {e}"),
                },
                LaunchPlan::SpawnTerminal {
                    program,
                    mut args_before_prompt,
                    workspace_dir,
                    clipboard_prompt,
                    ..
                } => {
                    args_before_prompt.push(clipboard_prompt);
                    self.spawn_embedded_terminal(&program, &args_before_prompt, &workspace_dir, cx);
                }
            },
            Err(e) => {
                self.status_message = format!("Agent launch failed: {e}");
            }
        }
        cx.notify();
    }

    fn spawn_embedded_terminal(
        &mut self,
        program: &std::path::Path,
        args: &[String],
        cwd: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        let palette = TerminalPalette::from(&cx.theme().colors.terminal);
        match PtySession::spawn(program, args, cwd, 80, 24, palette) {
            Ok(pty) => {
                let view = cx.new(|cx| TerminalView::new(Arc::new(pty), cx));
                self.terminal_view = Some(view);
                self.terminal_error = None;
                self.right_tab = RightTab::Agent;
                self.status_message = format!("Started terminal: {}", program.display());
            }
            Err(e) => {
                self.terminal_error = Some(e.clone());
                self.status_message = format!("Terminal spawn failed: {e}");
            }
        }
    }

    fn spawn_default_shell(&mut self, cx: &mut Context<Self>) {
        let cwd = self
            .session
            .project_path()
            .and_then(|p| p.parent())
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let shell = if cfg!(windows) {
            PathBuf::from("powershell.exe")
        } else {
            PathBuf::from(std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into()))
        };
        self.spawn_embedded_terminal(&shell, &[], &cwd, cx);
        cx.notify();
    }

    fn adjust_selected_clip<F>(&mut self, f: F, cx: &mut Context<Self>)
    where
        F: FnOnce(&Clip) -> EditCommand,
    {
        let Some(clip_id) = self.session.selected_clip_id().cloned() else {
            return;
        };
        let Some((_, clip)) = self.session.project().find_clip(&clip_id) else {
            return;
        };
        let cmd = f(clip);
        if self.session.apply(cmd).is_ok() {
            self.refresh_preview(true);
        }
        cx.notify();
    }

    fn snap_frame(&self, raw_frame: u64, ignore_clip: &ClipId) -> u64 {
        let fps = self.session.project().canvas.fps.to_f64().max(1.0);
        let threshold_secs = 8.0 / f64::from(self.timeline_axis.pixels_per_unit.max(1.0));
        let threshold_frames = (threshold_secs * fps).round().max(1.0) as u64;

        let mut best = raw_frame;
        let mut best_dist = threshold_frames + 1;

        let mut consider = |candidate: u64| {
            let d = raw_frame.abs_diff(candidate);
            if d < best_dist {
                best_dist = d;
                best = candidate;
            }
        };

        consider(0);
        consider(self.session.playhead_frame());
        for track in &self.session.project().tracks {
            for clip in &track.clips {
                if &clip.id == ignore_clip {
                    continue;
                }
                consider(clip.start_frame);
                consider(clip.end_frame());
            }
        }
        best
    }

    fn handle_timeline_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.clone() else {
            return;
        };
        let fps = self.session.project().canvas.fps.to_f64().max(1.0);
        let ppu = f64::from(self.timeline_axis.pixels_per_unit.max(1.0));

        match drag {
            TimelineDrag::ScrubRuler => {
                let local_x = (event.position.x - self.ruler_origin_x.get()).max(px(0.));
                let unit = self.timeline_axis.x_to_unit(local_x).max(0.0);
                let frame = (unit * fps).round() as u64;
                self.set_playing(false);
                self.session.seek(frame);
                self.refresh_preview(false);
            }
            TimelineDrag::MoveClip {
                clip_id,
                original_start,
                original_track_id,
                target_track_id,
                anchor_x,
                ..
            } => {
                let delta_px = f32::from(event.position.x - anchor_x) as f64;
                let delta_frames = ((delta_px / ppu) * fps).round() as i64;
                let raw = (original_start as i64 + delta_frames).max(0) as u64;
                let snapped = self.snap_frame(raw, &clip_id);
                self.drag = Some(TimelineDrag::MoveClip {
                    clip_id,
                    original_start,
                    original_track_id,
                    target_track_id,
                    anchor_x,
                    current_start: snapped,
                });
            }
            TimelineDrag::TrimLeft {
                clip_id,
                original_start,
                original_duration,
                original_source_in,
                anchor_x,
                ..
            } => {
                let orig_end = original_start + original_duration;
                let delta_px = f32::from(event.position.x - anchor_x) as f64;
                let delta_frames = ((delta_px / ppu) * fps).round() as i64;
                let raw_start = (original_start as i64 + delta_frames)
                    .clamp(0, (orig_end.saturating_sub(1)) as i64)
                    as u64;
                let snapped_start = self
                    .snap_frame(raw_start, &clip_id)
                    .min(orig_end.saturating_sub(1));
                let new_dur = orig_end.saturating_sub(snapped_start).max(1);
                self.drag = Some(TimelineDrag::TrimLeft {
                    clip_id,
                    original_start,
                    original_duration,
                    original_source_in,
                    anchor_x,
                    current_start: snapped_start,
                    current_duration: new_dur,
                });
            }
            TimelineDrag::TrimRight {
                clip_id,
                original_start,
                original_duration,
                anchor_x,
                ..
            } => {
                let delta_px = f32::from(event.position.x - anchor_x) as f64;
                let delta_frames = ((delta_px / ppu) * fps).round() as i64;
                let raw_end = (original_start as i64 + original_duration as i64 + delta_frames)
                    .max(original_start as i64 + 1) as u64;
                let snapped_end = self.snap_frame(raw_end, &clip_id).max(original_start + 1);
                let new_dur = snapped_end.saturating_sub(original_start).max(1);
                self.drag = Some(TimelineDrag::TrimRight {
                    clip_id,
                    original_start,
                    original_duration,
                    anchor_x,
                    current_duration: new_dur,
                });
            }
            TimelineDrag::MoveCanvasClip {
                clip_id,
                original_transform,
                anchor_x,
                anchor_y,
                current_transform: prev_transform,
            } => {
                let bounds = self.preview_bounds.get();
                let canvas = &self.session.project().canvas;
                let disp = preview_display_rect(bounds, canvas.width, canvas.height);

                let dx_canvas = f32::from(event.position.x - anchor_x) / disp.display_scale;
                let dy_canvas = f32::from(event.position.y - anchor_y) / disp.display_scale;
                let mut next = original_transform;
                next.x = (original_transform.x + dx_canvas).round();
                next.y = (original_transform.y + dy_canvas).round();
                self.drag = Some(TimelineDrag::MoveCanvasClip {
                    clip_id,
                    original_transform,
                    anchor_x,
                    anchor_y,
                    current_transform: next,
                });
                if next != prev_transform {
                    self.refresh_preview_live();
                }
            }
            TimelineDrag::ScaleCanvasClip {
                clip_id,
                corner,
                original_transform,
                base_size,
                anchor_x,
                anchor_y,
                current_transform: prev_transform,
            } => {
                let bounds = self.preview_bounds.get();
                let canvas = &self.session.project().canvas;
                let disp = preview_display_rect(bounds, canvas.width, canvas.height);

                let dx_canvas = f32::from(event.position.x - anchor_x) / disp.display_scale;
                let dy_canvas = f32::from(event.position.y - anchor_y) / disp.display_scale;
                let keep_aspect = !event.modifiers.shift;
                let from_center = event.modifiers.alt;
                let next = compute_corner_resize(
                    original_transform,
                    base_size,
                    corner,
                    dx_canvas,
                    dy_canvas,
                    keep_aspect,
                    from_center,
                );
                self.drag = Some(TimelineDrag::ScaleCanvasClip {
                    clip_id,
                    corner,
                    original_transform,
                    base_size,
                    anchor_x,
                    anchor_y,
                    current_transform: next,
                });
                if next != prev_transform {
                    self.refresh_preview_live();
                }
            }
        }
        cx.notify();
    }

    fn handle_timeline_mouse_up(&mut self, _event: &MouseUpEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };

        match drag {
            TimelineDrag::ScrubRuler => {}
            TimelineDrag::MoveClip {
                clip_id,
                original_start,
                original_track_id,
                target_track_id,
                current_start,
                ..
            } => {
                if current_start != original_start || target_track_id != original_track_id {
                    let target = if target_track_id != original_track_id {
                        Some(target_track_id)
                    } else {
                        None
                    };
                    if self
                        .session
                        .apply(EditCommand::MoveClip {
                            clip_id,
                            target_track_id: target,
                            start_frame: current_start,
                        })
                        .is_ok()
                    {
                        self.refresh_preview(true);
                        self.status_message = format!("Moved clip to frame {current_start}");
                    }
                }
            }
            TimelineDrag::TrimLeft {
                clip_id,
                original_start,
                original_duration,
                original_source_in,
                current_start,
                current_duration,
                ..
            } => {
                if current_start != original_start || current_duration != original_duration {
                    let delta = current_start as i64 - original_start as i64;
                    let new_source_in =
                        original_source_in.map(|s| (s as i64 + delta).max(0) as u64);
                    if self
                        .session
                        .apply(EditCommand::TrimClip {
                            clip_id,
                            start_frame: current_start,
                            duration_frames: current_duration,
                            source_in_frame: new_source_in,
                        })
                        .is_ok()
                    {
                        self.refresh_preview(true);
                        self.status_message = format!("Trimmed clip ({current_duration} f)");
                    }
                }
            }
            TimelineDrag::TrimRight {
                clip_id,
                original_start,
                original_duration,
                current_duration,
                ..
            } => {
                if current_duration != original_duration
                    && self
                        .session
                        .apply(EditCommand::TrimClip {
                            clip_id,
                            start_frame: original_start,
                            duration_frames: current_duration,
                            source_in_frame: None,
                        })
                        .is_ok()
                {
                    self.refresh_preview(true);
                    self.status_message = format!("Trimmed clip ({current_duration} f)");
                }
            }
            TimelineDrag::MoveCanvasClip {
                clip_id,
                original_transform,
                current_transform,
                ..
            }
            | TimelineDrag::ScaleCanvasClip {
                clip_id,
                original_transform,
                current_transform,
                ..
            } => {
                if current_transform != original_transform {
                    if self
                        .session
                        .apply(EditCommand::UpdateClipTransform {
                            clip_id,
                            transform: current_transform,
                        })
                        .is_ok()
                    {
                        self.status_message = format!(
                            "Transform: X={:.0}, Y={:.0}, Scale={:.0}%",
                            current_transform.x,
                            current_transform.y,
                            current_transform.scale_x * 100.0
                        );
                    }
                    self.refresh_preview(true);
                }
            }
        }
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.export_dialog.open {
            if event.keystroke.key.as_str() == "escape" {
                self.close_export_dialog(cx);
            }
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        let shift = event.keystroke.modifiers.shift;

        // Command palette toggle shortcuts work regardless of whether the palette is open.
        if ctrl && ((shift && key == "p") || (!shift && key == "k")) {
            self.app_menu = None;
            self.toggle_palette(window, cx);
            return;
        }

        // While the palette is open, let its TextInput handle typing, IME, arrows, Enter, and Esc.
        if self.palette_open {
            if key == "escape" {
                self.close_palette(window, cx);
            }
            return;
        }

        if let Some(open) = self.app_menu {
            let sections = self.app_menu_sections();
            match key {
                "escape" => self.close_app_menu(cx),
                "left" => {
                    let next = stepped_section(sections.len(), open.section, -1);
                    self.select_app_menu_section(next, cx);
                }
                "right" => {
                    let next = stepped_section(sections.len(), open.section, 1);
                    self.select_app_menu_section(next, cx);
                }
                "up" => {
                    if let Some(section) = sections.get(open.section) {
                        let next = stepped_row(&section.rows, open.highlighted, -1);
                        self.set_app_menu_highlight(open.section, next, cx);
                    }
                }
                "down" => {
                    if let Some(section) = sections.get(open.section) {
                        let next = stepped_row(&section.rows, open.highlighted, 1);
                        self.set_app_menu_highlight(open.section, next, cx);
                    }
                }
                "enter" | "space" => {
                    if let Some(section) = sections.get(open.section) {
                        let target = open
                            .highlighted
                            .or_else(|| stepped_row(&section.rows, None, 1));
                        if let Some(MenuRow::Command {
                            action,
                            enabled: true,
                            ..
                        }) = target.and_then(|idx| section.rows.get(idx))
                        {
                            self.execute_app_menu_action(*action, cx);
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        let Some(command) = self.keymap.match_command(&event.keystroke) else {
            return;
        };

        match command {
            CommandId::NewProject => self.action_new_project(cx),
            CommandId::OpenProject => self.action_open_project(cx),
            CommandId::SaveProject => self.action_save_project(cx),
            CommandId::ExportVideo => self.action_export_video(cx),
            CommandId::OpenSettings => self.open_settings(SettingsTab::General, cx),
            CommandId::Undo => self.action_undo(cx),
            CommandId::Redo => self.action_redo(cx),
            CommandId::CopyClip => {
                if let Some(cid) = self.session.selected_clip_id().cloned() {
                    self.action_copy_clip(&cid, cx);
                }
            }
            CommandId::PasteClip => {
                self.action_paste_at_playhead(cx);
            }
            CommandId::DeleteClip => {
                self.action_delete_selected(cx);
            }
            CommandId::PlayPause => {
                let next = !self.playing;
                self.set_playing(next);
                cx.notify();
            }
            CommandId::StepBack => {
                self.set_playing(false);
                let f = self.session.playhead_frame().saturating_sub(1);
                self.session.seek(f);
                self.refresh_preview(false);
                cx.notify();
            }
            CommandId::StepForward => {
                self.set_playing(false);
                let f = self.session.playhead_frame().saturating_add(1);
                self.session.seek(f);
                self.refresh_preview(false);
                cx.notify();
            }
            CommandId::JumpStart => {
                self.set_playing(false);
                self.session.seek(0);
                self.refresh_preview(false);
                cx.notify();
            }
            CommandId::JumpEnd => {
                self.set_playing(false);
                let end = self.session.project().duration_frames().saturating_sub(1);
                self.session.seek(end);
                self.refresh_preview(false);
                cx.notify();
            }
            CommandId::SplitClip => {
                if let Some(cid) = self.session.selected_clip_id().cloned() {
                    let at = self.session.playhead_frame();
                    if self
                        .session
                        .apply(EditCommand::SplitClip {
                            clip_id: cid,
                            at_frame: at,
                        })
                        .is_ok()
                    {
                        self.refresh_preview(true);
                        self.status_message = format!("Split clip at frame {at}");
                        cx.notify();
                    }
                }
            }
            CommandId::AddMarker => self.action_add_marker(cx),
            CommandId::ZoomIn => {
                self.timeline_axis.zoom_by(1.25, px(0.));
                cx.notify();
            }
            CommandId::ZoomOut => {
                self.timeline_axis.zoom_by(0.8, px(0.));
                cx.notify();
            }
            CommandId::ToggleTheme => {
                self.toggle_appearance(cx);
            }
        }
    }

    fn handle_timeline_wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let delta = match event.delta {
            ScrollDelta::Lines(p) => (p.x * 24.0, p.y * 24.0),
            ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
        };

        if event.modifiers.control || event.modifiers.platform {
            let factor = if delta.1 > 0.0 { 1.15 } else { 1.0 / 1.15 };
            let anchor_x = (event.position.x - self.ruler_origin_x.get()).max(px(0.));
            self.timeline_axis.zoom_by(factor, anchor_x);
        } else {
            let dx = if delta.0.abs() > 0.1 {
                -delta.0
            } else {
                -delta.1
            };
            let delta_units =
                f64::from(dx) / f64::from(self.timeline_axis.pixels_per_unit.max(1.0));
            self.timeline_axis.scroll_units =
                (self.timeline_axis.scroll_units + delta_units).max(0.0);
        }
        cx.notify();
    }
}

impl Render for MontageApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for stale in self.stale_preview_images.drain(..) {
            let _ = window.drop_image(stale);
        }
        self.sync_text_input(cx);
        let theme = cx.theme().clone();
        let project = self.session.project();
        let fps = project.canvas.fps;
        let playhead = self.session.playhead_frame();
        let tc = format_timecode(playhead, fps);
        let dirty_mark = if self.session.is_dirty() { " •" } else { "" };
        let title_text = format!("{} — {}{}", self.tr(Key::AppName), project.name, dirty_mark);

        let snap = self.presence.snapshot(Instant::now(), false);
        let (live_label, live_active, live_connected): (SharedString, bool, bool) = match snap {
            Some(s) => (
                format!("MCP ({})", s.client_count).into(),
                s.active,
                s.client_count > 0,
            ),
            None => (self.tr(Key::AgentLiveIdle), false, false),
        };

        let undo_shortcut = self.keymap.primary_display(CommandId::Undo);
        let redo_shortcut = self.keymap.primary_display(CommandId::Redo);
        let titlebar_menus = render_titlebar_menus(self, window, cx);
        let title_bar = TitleBar::new()
            .app_icon(IconSource::image(crate::APP_ICON))
            .leading(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        Button::icon_only("application-menu", IconName::Menu)
                            .ghost()
                            .size(ControlSize::Small)
                            .selected(self.app_menu.is_some_and(|open| !open.from_titlebar))
                            .tooltip(self.tr(Key::MenuApplicationMenu))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_app_menu(cx))),
                    )
                    .child(
                        Button::icon_only("btn-undo", IconName::Undo)
                            .ghost()
                            .size(ControlSize::Small)
                            .disabled(!self.session.can_undo())
                            .tooltip(self.tr(Key::MenuUndo))
                            .shortcut(undo_shortcut)
                            .on_click(cx.listener(|this, _, _, cx| this.action_undo(cx))),
                    )
                    .child(
                        Button::icon_only("btn-redo", IconName::Redo)
                            .ghost()
                            .size(ControlSize::Small)
                            .disabled(!self.session.can_redo())
                            .tooltip(self.tr(Key::MenuRedo))
                            .shortcut(redo_shortcut)
                            .on_click(cx.listener(|this, _, _, cx| this.action_redo(cx))),
                    )
                    .children(titlebar_menus),
            )
            .title(title_text);

        // Left pane: Media Library
        let media_panel = self.render_media_panel(cx);
        // Center pane: Video Preview + Transport
        let preview_panel = self.render_preview_panel(&tc, cx);
        // Right pane: Inspector / Agent
        let right_panel = self.render_right_panel(cx);
        // Bottom pane: Multi-track Timeline
        let timeline_panel = self.render_timeline_panel(cx);

        let export_bar = self.export_job.as_ref().map(|job| {
            let cur = job.current.load(Ordering::Relaxed);
            let tot = job.total.load(Ordering::Relaxed).max(1);
            let frac = (cur as f32 / tot as f32).clamp(0.0, 1.0);
            let cancel_flag = Arc::clone(&job.cancelled);
            div()
                .w_full()
                .px(px(12.))
                .py(px(6.))
                .bg(theme.colors.surface)
                .border_b_1()
                .border_color(theme.colors.border)
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    Label::new(messages::export_progress(self.language, cur, tot))
                        .size(TextSize::XSmall)
                        .color(TextColor::Muted),
                )
                .child(div().flex_1().child(ProgressBar::new(frac)))
                .child(
                    Button::new("btn-cancel-export", self.tr(Key::ExportCancel))
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Small)
                        .on_click(move |_, _, _| {
                            cancel_flag.store(true, Ordering::Relaxed);
                        }),
                )
        });

        let status_bar = StatusBar::new()
            .message(self.status_message.clone())
            .trailing(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        LiveIndicator::new("mcp-live-indicator", live_label)
                            .active(live_active)
                            .tone(if live_connected {
                                Tone::Success
                            } else {
                                Tone::Neutral
                            }),
                    )
                    .child(
                        Label::new(format!(
                            "{}×{} · {:.2} fps · {}",
                            project.canvas.width,
                            project.canvas.height,
                            fps.to_f64(),
                            tc
                        ))
                        .size(TextSize::XSmall)
                        .color(TextColor::Muted),
                    ),
            );

        let export_dialog = render_export_dialog(self, window, cx);

        div()
            .id("montage-workspace-key-scope")
            .size_full()
            .on_key_down(cx.listener(|this, event, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            .child(
                WindowFrame::new()
                    .size_full()
                    .flex()
                    .flex_col()
                    .font(theme.typography.ui.clone())
                    .text_color(theme.colors.text)
                    .child(
                        div()
                            .id("montage-workspace-root")
                            .relative()
                            .size_full()
                            .flex()
                            .flex_col()
                            .on_drag_move::<ExternalPaths>(cx.listener(
                                |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                                    let has_supported =
                                        has_any_droppable_candidate(event.drag(cx).paths());
                                    this.update_external_drag_hover(
                                        has_supported,
                                        DropTarget::Library,
                                        cx,
                                    );
                                },
                            ))
                            .on_drop::<ExternalPaths>(cx.listener(
                                |this, paths: &ExternalPaths, _, cx| {
                                    this.handle_external_drop(paths, DropTarget::Library, cx);
                                },
                            ))
                            .on_mouse_move(cx.listener(|this, event, _, cx| {
                                this.handle_timeline_mouse_move(event, cx);
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, event, _, cx| {
                                    this.handle_timeline_mouse_up(event, cx);
                                }),
                            )
                            .child(title_bar)
                            // Track root focus on the workspace body rather than an ancestor of
                            // `TitleBar`: `track_focus` calls `window.prevent_default()` on
                            // mouse-down, which suppresses Windows' `WM_NCLBUTTONDOWN` /
                            // `WM_NCLBUTTONDBLCLK` drag and maximize handling.
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.))
                                    .flex()
                                    .flex_col()
                                    .track_focus(&self.root_focus)
                                    .when_some(export_bar, |el, bar| el.child(bar))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h(px(0.))
                                            .flex()
                                            .flex_col()
                                            .gap(px(8.))
                                            .p(px(8.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_h(px(280.))
                                                    .flex()
                                                    .flex_row()
                                                    .gap(px(8.))
                                                    .child(media_panel)
                                                    .child(preview_panel)
                                                    .child(right_panel),
                                            )
                                            .child(timeline_panel),
                                    )
                                    .child(status_bar),
                            )
                            .when_some(render_app_menu(self, window, cx), |el, menu| el.child(menu))
                            .when_some(self.render_clip_context_menu(cx), |el, menu| el.child(menu))
                            .when_some(export_dialog, |el, dialog| el.child(dialog))
                            .when_some(self.render_palette(cx), |el, palette| el.child(palette))
                            .when_some(self.render_drop_overlay(cx), |el, overlay| {
                                el.child(overlay)
                            }),
                    ),
            )
    }
}

impl MontageApp {
    /// Renders a non-blocking Glass overlay while external files are dragged over the window.
    fn render_drop_overlay(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !cx.has_active_drag() {
            return None;
        }
        let drag = self.external_drag?;
        let theme = cx.theme().clone();
        let (title, subtitle, border_color, icon_color) = if !drag.has_supported {
            (
                self.tr(Key::MediaDropUnsupportedTitle),
                self.tr(Key::MediaDropUnsupportedHint),
                theme.colors.warning,
                theme.colors.warning,
            )
        } else {
            let title = match drag.target {
                DropTarget::Library => self.tr(Key::MediaDropLibraryTitle),
                DropTarget::Timeline => self.tr(Key::MediaDropTimelineTitle),
            };
            (
                title,
                self.tr(Key::MediaDropSupportedHint),
                theme.colors.accent,
                theme.colors.accent,
            )
        };

        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.colors.background.opacity(0.55))
                .p(px(24.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .px(px(32.))
                        .py(px(24.))
                        .rounded(theme.shape.radius_lg)
                        .bg(theme.colors.overlay)
                        .border_2()
                        .border_color(border_color)
                        .shadow(theme.elevation.high.clone())
                        .child(Icon::new(IconName::Folder).size(px(32.)).color(icon_color))
                        .child(Label::new(title).size(TextSize::Large))
                        .child(
                            Label::new(subtitle)
                                .size(TextSize::Small)
                                .color(TextColor::Muted),
                        ),
                ),
        )
    }
    /// Renders the modal command palette overlay above the workspace.
    fn render_palette(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.palette_open {
            return None;
        }
        let theme = cx.theme().clone();
        let entries = self.palette_entries();
        let query = self.palette_input.read(cx).text().to_string();
        let query_empty = query.is_empty();
        let found = palette::matches(&entries, &query);
        let selected = self.palette_selected.min(found.len().saturating_sub(1));
        let window = palette::visible_window(found.len(), selected, VISIBLE_ROWS);

        let rows: Vec<gpui::AnyElement> = found[window.clone()]
            .iter()
            .enumerate()
            .map(|(offset, &index)| {
                let entry = &entries[index];
                let command = entry.command;
                let lit = window.start + offset == selected;
                div()
                    .id(("palette-row", index))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(theme.shape.radius_sm)
                    .when(lit, |this| this.bg(theme.colors.accent_wash))
                    .hover(|this| this.bg(theme.colors.hover))
                    .child(
                        div()
                            .w(px(96.))
                            .flex_shrink_0()
                            .text_size(theme.typography.size_xs)
                            .text_color(theme.colors.text_faint)
                            .truncate()
                            .child(entry.group),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(theme.typography.size_sm)
                            .text_color(theme.colors.text)
                            .truncate()
                            .child(entry.label.clone()),
                    )
                    .children(entry.keystroke.clone().map(|keystroke| {
                        div()
                            .flex_shrink_0()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(theme.shape.radius_sm)
                            .bg(theme.colors.sunken)
                            .border_1()
                            .border_color(theme.colors.border)
                            .text_size(theme.typography.size_xs)
                            .text_color(theme.colors.text_muted)
                            .child(keystroke)
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.run_palette_command(command, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        let match_count = format!("{} / {}", found.len(), entries.len());

        Some(
            div()
                .id("command-palette-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_start()
                .justify_center()
                .pt(px(88.))
                .px(px(16.))
                .bg(theme.colors.scrim)
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.close_palette(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .id("command-palette-sheet")
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .w(px(540.))
                        .max_w_full()
                        .p(px(8.))
                        .rounded(theme.shape.radius_lg)
                        .bg(theme.colors.overlay)
                        .border_1()
                        .border_color(theme.colors.border)
                        .shadow(theme.elevation.high.clone())
                        .on_mouse_down(
                            MouseButton::Left,
                            |_: &MouseDownEvent, _, cx: &mut gpui::App| cx.stop_propagation(),
                        )
                        .child(
                            div()
                                .relative()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .h(px(34.))
                                .w_full()
                                .px(px(10.))
                                .rounded(theme.shape.radius_sm)
                                .bg(theme.colors.sunken)
                                .border_1()
                                .border_color(theme.colors.accent)
                                .child(
                                    Icon::new(IconName::Search)
                                        .size(px(14.))
                                        .color(theme.colors.text_muted),
                                )
                                .child(
                                    div()
                                        .relative()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .items_center()
                                        .child(self.palette_input.clone())
                                        .when(query_empty, |el| {
                                            el.child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .flex()
                                                    .items_center()
                                                    .text_size(theme.typography.size_sm)
                                                    .text_color(theme.colors.text_faint)
                                                    .child(self.tr(Key::PalettePlaceholder)),
                                            )
                                        }),
                                ),
                        )
                        .children(if rows.is_empty() {
                            Some(
                                div()
                                    .flex()
                                    .items_center()
                                    .h(px(28.))
                                    .px(px(8.))
                                    .text_size(theme.typography.size_xs)
                                    .text_color(theme.colors.text_muted)
                                    .child(self.tr(Key::PaletteNothingMatches))
                                    .into_any_element(),
                            )
                        } else {
                            None
                        })
                        .children(rows)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .pt(px(4.))
                                .px(px(8.))
                                .border_t_1()
                                .border_color(theme.colors.separator)
                                .text_size(theme.typography.size_xs)
                                .text_color(theme.colors.text_faint)
                                .child(self.tr(Key::PaletteHint))
                                .child(match_count),
                        ),
                ),
        )
    }
}

impl MontageApp {
    fn render_media_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let mut list = div().flex().flex_col().gap(px(4.));
        if self.session.project().assets.is_empty() {
            list = list.child(
                EmptyState::new(IconName::Folder, self.tr(Key::MediaEmptyTitle))
                    .description(self.tr(Key::MediaEmptyDescription)),
            );
        } else {
            for (idx, asset) in self.session.project().assets.iter().enumerate() {
                let asset_id = asset.id.clone();
                let meta = format!("{:?} · {:.1}s", asset.kind, asset.duration_secs);
                list = list.child(
                    ListItem::new(("asset-row", idx), asset.name.clone())
                        .description(meta)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.action_add_asset_to_timeline(asset_id.clone(), cx);
                        })),
                );
            }
        }

        let mut card = Card::new()
            .w_full()
            .h_full()
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(SectionHeader::new(self.tr(Key::PanelsMedia)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(
                        Button::new("btn-import", self.tr(Key::MenuImportMedia))
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| this.action_import_media(cx))),
                    )
                    .child(
                        Button::new("btn-add-text", self.tr(Key::TimelineAddTextClip))
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| this.action_add_text_clip(cx))),
                    )
                    .child(
                        Button::new("btn-add-color", "+ Color")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| this.action_add_color_clip(cx))),
                    )
                    .child(
                        Button::new("btn-import-srt", "Import SRT")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| this.action_import_srt(cx))),
                    ),
            );

        if self.renderer.ffmpeg_paths().is_none() {
            card = card.child(
                Banner::new(
                    "ffmpeg-missing-banner",
                    messages::ffmpeg_missing_hint(self.language, install_command()),
                )
                .tone(Tone::Warning),
            );
        }

        let accent = theme.colors.accent;
        let accent_wash = theme.colors.accent_wash;
        div()
            .id("media-drop-zone")
            .w(px(260.))
            .flex_shrink_0()
            .h_full()
            .rounded(theme.shape.radius_md)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_1().border_color(accent).bg(accent_wash)
            })
            .child(card.child(div().flex_1().overflow_hidden().child(list)))
    }

    fn render_preview_panel(&self, tc: &str, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let bounds_tracker = Rc::clone(&self.preview_bounds);
        let bounds = self.preview_bounds.get();
        let canvas_cfg = &self.session.project().canvas;
        let disp = preview_display_rect(bounds, canvas_cfg.width, canvas_cfg.height);

        // Build on-canvas drag & resize gizmo for the currently selected visual clip.
        let playhead = self.session.playhead_frame();
        let gizmo =
            self.session
                .selected_clip_id()
                .and_then(|cid| self.session.project().find_clip(cid))
                .filter(|(track, clip)| {
                    track.kind == TrackKind::Video && clip.contains_frame(playhead)
                })
                .map(|(_, clip)| {
                    let cid_move = clip.id.clone();
                    let cid_scale = clip.id.clone();
                    let active_t = match &self.drag {
                        Some(TimelineDrag::MoveCanvasClip {
                            clip_id,
                            current_transform,
                            ..
                        })
                        | Some(TimelineDrag::ScaleCanvasClip {
                            clip_id,
                            current_transform,
                            ..
                        }) if clip_id == &clip.id => *current_transform,
                        _ => clip.transform,
                    };
                    let orig_t = clip.transform;
                    let base_size = self
                        .renderer
                        .clip_canvas_base_size(self.session.project(), clip);
                    let cx_px = disp.left + disp.width * 0.5 + active_t.x * disp.display_scale;
                    let cy_px = disp.top + disp.height * 0.5 + active_t.y * disp.display_scale;
                    let box_w =
                        (base_size[0] * active_t.scale_x.abs() * disp.display_scale).max(8.0);
                    let box_h =
                        (base_size[1] * active_t.scale_y.abs() * disp.display_scale).max(8.0);
                    let left_px = cx_px - box_w * 0.5;
                    let top_px = cy_px - box_h * 0.5;

                    let scale_label = if (active_t.scale_x - active_t.scale_y).abs() < 0.005 {
                        format!("{:.0}%", active_t.scale_x * 100.0)
                    } else {
                        format!(
                            "{:.0}%×{:.0}%",
                            active_t.scale_x * 100.0,
                            active_t.scale_y * 100.0
                        )
                    };
                    let badge_inside = top_px < 22.0;

                    let corner_handle =
                        |id: &'static str, corner: ResizeCorner, cid: ClipId, orig: Transform2D| {
                            let handle = div()
                                .id(id)
                                .w(px(12.))
                                .h(px(12.))
                                .rounded(px(2.))
                                .bg(theme.colors.accent)
                                .border_1()
                                .border_color(theme.colors.on_accent);
                            let handle = match corner {
                                ResizeCorner::TopLeft | ResizeCorner::BottomRight => {
                                    handle.cursor_nwse_resize()
                                }
                                ResizeCorner::TopRight | ResizeCorner::BottomLeft => {
                                    handle.cursor_nesw_resize()
                                }
                            };
                            handle.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.drag = Some(TimelineDrag::ScaleCanvasClip {
                                        clip_id: cid.clone(),
                                        corner,
                                        original_transform: orig,
                                        base_size,
                                        anchor_x: event.position.x,
                                        anchor_y: event.position.y,
                                        current_transform: orig,
                                    });
                                    cx.notify();
                                }),
                            )
                        };

                    div()
                        .id("preview-gizmo-box")
                        .absolute()
                        .left(px(left_px))
                        .top(px(top_px))
                        .w(px(box_w))
                        .h(px(box_h))
                        .border_1()
                        .border_color(theme.colors.accent)
                        .bg(theme.colors.accent.opacity(0.08))
                        .cursor_grab()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.drag = Some(TimelineDrag::MoveCanvasClip {
                                    clip_id: cid_move.clone(),
                                    original_transform: orig_t,
                                    anchor_x: event.position.x,
                                    anchor_y: event.position.y,
                                    current_transform: orig_t,
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(if badge_inside { 4. } else { -20. }))
                                .left(px(if badge_inside { 4. } else { 0. }))
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(3.))
                                .bg(theme.colors.accent)
                                .text_xs()
                                .text_color(theme.colors.on_accent)
                                .child(format!(
                                    "X:{:.0} Y:{:.0} {}",
                                    active_t.x, active_t.y, scale_label
                                )),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(-6.))
                                .left(px(-6.))
                                .child(corner_handle(
                                    "gizmo-tl",
                                    ResizeCorner::TopLeft,
                                    cid_scale.clone(),
                                    orig_t,
                                )),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(-6.))
                                .right(px(-6.))
                                .child(corner_handle(
                                    "gizmo-tr",
                                    ResizeCorner::TopRight,
                                    cid_scale.clone(),
                                    orig_t,
                                )),
                        )
                        .child(
                            div()
                                .absolute()
                                .bottom(px(-6.))
                                .left(px(-6.))
                                .child(corner_handle(
                                    "gizmo-bl",
                                    ResizeCorner::BottomLeft,
                                    cid_scale.clone(),
                                    orig_t,
                                )),
                        )
                        .child(div().absolute().bottom(px(-6.)).right(px(-6.)).child(
                            corner_handle("gizmo-br", ResizeCorner::BottomRight, cid_scale, orig_t),
                        ))
                });

        let viewport = div()
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.))
            .p(px(PREVIEW_PADDING))
            .rounded(theme.shape.radius_md)
            .bg(theme.colors.background)
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .when_some(self.preview_image.clone(), |el, render_img| {
                el.child(
                    img(ImageSource::Render(render_img))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            })
            .child(
                canvas(
                    move |b, _, _| {
                        bounds_tracker.set(b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .when_some(gizmo, |el, g| el.child(g));

        let transport = div()
            .flex_shrink_0()
            .w_full()
            .pt(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        Button::new("btn-start", "|<")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.playing = false;
                                this.session.seek(0);
                                this.refresh_preview(false);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-prev-frame", "<")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.playing = false;
                                let f = this.session.playhead_frame().saturating_sub(1);
                                this.session.seek(f);
                                this.refresh_preview(false);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-play", if self.playing { "Pause" } else { "Play" })
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Small)
                            .icon(if self.playing {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = !this.playing;
                                this.set_playing(next);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-next-frame", ">")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.playing = false;
                                let f = this.session.playhead_frame() + 1;
                                this.session.seek(f);
                                this.refresh_preview(false);
                                cx.notify();
                            })),
                    ),
            )
            .child(Readout::new("readout-tc", "TIMECODE", tc.to_string()));

        Card::new()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(SectionHeader::new(self.tr(Key::PanelsPreview)))
            .child(viewport)
            .child(transport)
    }

    fn render_right_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let selected_idx = match self.right_tab {
            RightTab::Inspector => 0,
            RightTab::Dialogue => 1,
            RightTab::Agent => 2,
        };
        let tab_entity = cx.entity().clone();
        let tabs = SegmentedControl::new(
            "right-panel-tabs",
            [
                Segment::label(self.tr(Key::PanelsInspector)),
                Segment::label(self.tr(Key::PanelsDialogue)),
                Segment::label(self.tr(Key::PanelsAgent)),
            ],
            selected_idx,
        )
        .size(ControlSize::Small)
        .on_select(move |&idx, _, cx| {
            tab_entity.update(cx, |this, cx| {
                this.right_tab = match idx {
                    0 => RightTab::Inspector,
                    1 => RightTab::Dialogue,
                    _ => RightTab::Agent,
                };
                cx.notify();
            });
        });

        let body = match self.right_tab {
            RightTab::Inspector => div()
                .id("inspector-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(self.render_inspector_body(cx))
                .into_any_element(),
            RightTab::Dialogue => div()
                .id("dialogue-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(self.render_dialogue_body(cx))
                .into_any_element(),
            RightTab::Agent => self.render_agent_body(cx).into_any_element(),
        };

        Card::new()
            .w(px(360.))
            .flex_shrink_0()
            .h_full()
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .overflow_hidden()
                    .child(body),
            )
    }

    fn sync_text_input(&mut self, cx: &mut Context<Self>) {
        let current = self.session.selected_clip_id().cloned();
        if current == self.text_input_clip_id {
            return;
        }
        self.text_input_clip_id = current.clone();
        if let Some(cid) = current
            && let Some((_, clip)) = self.session.project().find_clip(&cid)
            && let ClipSource::Text(ref overlay) = clip.source
        {
            let text = overlay.text.clone();
            self.text_input
                .update(cx, |input, cx| input.set_text(text, cx));
        }
    }

    fn render_inspector_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(clip_id) = self.session.selected_clip_id() else {
            return div().child(
                Label::new(self.tr(Key::InspectorNoSelection))
                    .size(TextSize::Small)
                    .color(TextColor::Muted),
            );
        };
        let Some((_, clip)) = self.session.project().find_clip(clip_id) else {
            return div().child(
                Label::new(self.tr(Key::InspectorNoSelection))
                    .size(TextSize::Small)
                    .color(TextColor::Muted),
            );
        };

        let theme = cx.theme();
        let t_val = clip.transform;
        let c_val = clip.color;
        let fx_val = clip.effects;
        let a_val = clip.audio;
        let f_val = clip.video_fade;

        let mut col = div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(Label::new(clip.name.clone()).size(TextSize::Medium))
            .child(
                Label::new(format!(
                    "Frames {}..{} ({} f)",
                    clip.start_frame,
                    clip.end_frame(),
                    clip.duration_frames
                ))
                .size(TextSize::XSmall)
                .color(TextColor::Muted),
            )
            .child(SectionHeader::new(self.tr(Key::InspectorTransform)))
            .child(
                Slider::new(t_val.opacity.clamp(0.0, 1.0))
                    .id("sl-opacity")
                    .label(self.tr(Key::InspectorOpacity))
                    .readout_with(|v| format!("{:.0}%", v * 100.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        this.adjust_selected_clip(
                            |c| {
                                let mut t = c.transform;
                                t.opacity = v.clamp(0.0, 1.0);
                                EditCommand::UpdateClipTransform {
                                    clip_id: c.id.clone(),
                                    transform: t,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                Slider::new(
                    ((t_val.scale_x - MIN_CLIP_SCALE) / (MAX_CLIP_SCALE - MIN_CLIP_SCALE))
                        .clamp(0.0, 1.0),
                )
                .id("sl-scale")
                .label(self.tr(Key::InspectorScale))
                .readout_with(|v| {
                    format!(
                        "{:.2}x",
                        MIN_CLIP_SCALE + v * (MAX_CLIP_SCALE - MIN_CLIP_SCALE)
                    )
                    .into()
                })
                .on_change(cx.listener(|this, &v: &f32, _, cx| {
                    let s = MIN_CLIP_SCALE + v * (MAX_CLIP_SCALE - MIN_CLIP_SCALE);
                    this.adjust_selected_clip(
                        |c| {
                            let mut t = c.transform;
                            t.scale_x = s;
                            t.scale_y = s;
                            EditCommand::UpdateClipTransform {
                                clip_id: c.id.clone(),
                                transform: t,
                            }
                        },
                        cx,
                    );
                })),
            )
            .child(
                Slider::new(((t_val.rotation_deg + 180.0) / 360.0).clamp(0.0, 1.0))
                    .id("sl-rotation")
                    .label(self.tr(Key::InspectorRotation))
                    .bipolar()
                    .readout_with(|v| format!("{:+.0}°", v * 360.0 - 180.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let deg = v * 360.0 - 180.0;
                        this.adjust_selected_clip(
                            |c| {
                                let mut t = c.transform;
                                t.rotation_deg = deg;
                                EditCommand::UpdateClipTransform {
                                    clip_id: c.id.clone(),
                                    transform: t,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(SectionHeader::new(self.tr(Key::InspectorColor)))
            .child(
                Slider::new(((c_val.brightness + 1.0) * 0.5).clamp(0.0, 1.0))
                    .id("sl-brightness")
                    .label(self.tr(Key::InspectorBrightness))
                    .bipolar()
                    .readout_with(|v| format!("{:+.2}", v * 2.0 - 1.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let b = (v * 2.0 - 1.0).clamp(-1.0, 1.0);
                        this.adjust_selected_clip(
                            |c| {
                                let mut g = c.color;
                                g.brightness = b;
                                EditCommand::UpdateClipColor {
                                    clip_id: c.id.clone(),
                                    color: g,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                Slider::new((c_val.contrast / 3.0).clamp(0.0, 1.0))
                    .id("sl-contrast")
                    .label(self.tr(Key::InspectorContrast))
                    .readout_with(|v| format!("{:.2}", v * 3.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let ct = (v * 3.0).clamp(0.0, 3.0);
                        this.adjust_selected_clip(
                            |c| {
                                let mut g = c.color;
                                g.contrast = ct;
                                EditCommand::UpdateClipColor {
                                    clip_id: c.id.clone(),
                                    color: g,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                Slider::new((c_val.saturation / 3.0).clamp(0.0, 1.0))
                    .id("sl-saturation")
                    .label(self.tr(Key::InspectorSaturation))
                    .readout_with(|v| format!("{:.2}", v * 3.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let sat = (v * 3.0).clamp(0.0, 3.0);
                        this.adjust_selected_clip(
                            |c| {
                                let mut g = c.color;
                                g.saturation = sat;
                                EditCommand::UpdateClipColor {
                                    clip_id: c.id.clone(),
                                    color: g,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                Slider::new((f_val.fade_in_frames as f32 / 60.0).clamp(0.0, 1.0))
                    .id("sl-fade-in")
                    .label(self.tr(Key::InspectorFadeIn))
                    .readout_with(|v| format!("{} f", (v * 60.0).round() as u64).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let frames = (v * 60.0).round() as u64;
                        this.adjust_selected_clip(
                            |c| {
                                let mut f = c.video_fade;
                                f.fade_in_frames = frames;
                                EditCommand::UpdateClipVideoFade {
                                    clip_id: c.id.clone(),
                                    fade: f,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                Slider::new((f_val.fade_out_frames as f32 / 60.0).clamp(0.0, 1.0))
                    .id("sl-fade-out")
                    .label(self.tr(Key::InspectorFadeOut))
                    .readout_with(|v| format!("{} f", (v * 60.0).round() as u64).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let frames = (v * 60.0).round() as u64;
                        this.adjust_selected_clip(
                            |c| {
                                let mut f = c.video_fade;
                                f.fade_out_frames = frames;
                                EditCommand::UpdateClipVideoFade {
                                    clip_id: c.id.clone(),
                                    fade: f,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(SectionHeader::new("Effects (Crop / Blur / Chroma Key)"))
            .child(
                Slider::new((fx_val.corner_radius / 0.5).clamp(0.0, 1.0))
                    .id("sl-fx-corner")
                    .label("Corner Radius")
                    .readout_with(|v| format!("{:.0}%", v * 50.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let r = (v * 0.5).clamp(0.0, 0.5);
                        this.adjust_selected_clip(
                            |c| {
                                let mut fx = c.effects;
                                fx.corner_radius = r;
                                EditCommand::UpdateClipEffects {
                                    clip_id: c.id.clone(),
                                    effects: fx,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                Slider::new((fx_val.blur_radius / 24.0).clamp(0.0, 1.0))
                    .id("sl-fx-blur")
                    .label("Blur")
                    .readout_with(|v| format!("{:.1}px", v * 24.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let r = (v * 24.0).clamp(0.0, 24.0);
                        this.adjust_selected_clip(
                            |c| {
                                let mut fx = c.effects;
                                fx.blur_radius = r;
                                EditCommand::UpdateClipEffects {
                                    clip_id: c.id.clone(),
                                    effects: fx,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                Slider::new((fx_val.mosaic_size / 64.0).clamp(0.0, 1.0))
                    .id("sl-fx-mosaic")
                    .label("Mosaic")
                    .readout_with(|v| format!("{:.0}px", v * 64.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let m = (v * 64.0).clamp(0.0, 64.0);
                        this.adjust_selected_clip(
                            |c| {
                                let mut fx = c.effects;
                                fx.mosaic_size = m;
                                EditCommand::UpdateClipEffects {
                                    clip_id: c.id.clone(),
                                    effects: fx,
                                }
                            },
                            cx,
                        );
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(
                        Button::new("ck-off", "Key: Off")
                            .size(ControlSize::Small)
                            .variant(if fx_val.chroma_key.is_none() {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| {
                                        let mut fx = c.effects;
                                        fx.chroma_key = None;
                                        EditCommand::UpdateClipEffects {
                                            clip_id: c.id.clone(),
                                            effects: fx,
                                        }
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("ck-green", "Green (GB)")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| {
                                        let mut fx = c.effects;
                                        fx.chroma_key =
                                            Some(montage_core::ChromaKey::green_screen());
                                        EditCommand::UpdateClipEffects {
                                            clip_id: c.id.clone(),
                                            effects: fx,
                                        }
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("ck-blue", "Blue (BB)")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| {
                                        let mut fx = c.effects;
                                        fx.chroma_key =
                                            Some(montage_core::ChromaKey::blue_screen());
                                        EditCommand::UpdateClipEffects {
                                            clip_id: c.id.clone(),
                                            effects: fx,
                                        }
                                    },
                                    cx,
                                );
                            })),
                    ),
            )
            .child(SectionHeader::new("Speed & Freeze Frame"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .children(
                        [
                            ("spd-05", "0.5x", 0.5_f32),
                            ("spd-10", "1x", 1.0_f32),
                            ("spd-15", "1.5x", 1.5_f32),
                            ("spd-20", "2x", 2.0_f32),
                            ("spd-40", "4x", 4.0_f32),
                        ]
                        .into_iter()
                        .map(|(id, label, spd)| {
                            let active = (clip.speed - spd).abs() < 0.05;
                            Button::new(id, label)
                                .size(ControlSize::Small)
                                .variant(if active {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.adjust_selected_clip(
                                        |c| EditCommand::UpdateClipSpeed {
                                            clip_id: c.id.clone(),
                                            speed: spd,
                                            adjust_duration: true,
                                        },
                                        cx,
                                    );
                                }))
                        }),
                    )
                    .child(
                        Button::new("btn-freeze-frame", "Freeze 2s")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Secondary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let at = this.session.playhead_frame();
                                let hold = (this.session.project().canvas.fps.to_f64() * 2.0)
                                    .round()
                                    .max(1.0) as u64;
                                this.adjust_selected_clip(
                                    |c| EditCommand::FreezeFrame {
                                        clip_id: c.id.clone(),
                                        at_frame: at,
                                        hold_frames: hold,
                                    },
                                    cx,
                                );
                            })),
                    ),
            )
            .child(SectionHeader::new("Animation & Transition"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(
                        Button::new("anim-none", "None")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| EditCommand::UpdateClipAnimation {
                                        clip_id: c.id.clone(),
                                        animation: montage_core::ClipAnimation::default(),
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("anim-bounce", "Bounce")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| EditCommand::UpdateClipAnimation {
                                        clip_id: c.id.clone(),
                                        animation: montage_core::ClipAnimation::bounce_in(15),
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("anim-slide", "Slide Up")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| EditCommand::UpdateClipAnimation {
                                        clip_id: c.id.clone(),
                                        animation: montage_core::ClipAnimation::slide_up_in(
                                            15, 48.0,
                                        ),
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("anim-zoom", "Ken Burns")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| EditCommand::UpdateClipAnimation {
                                        clip_id: c.id.clone(),
                                        animation: montage_core::ClipAnimation::zoom_in(
                                            c.duration_frames.max(2),
                                            1.0,
                                            1.15,
                                        ),
                                    },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("tr-dissolve", "Dissolve In")
                            .size(ControlSize::Small)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.adjust_selected_clip(
                                    |c| EditCommand::UpdateClipTransition {
                                        clip_id: c.id.clone(),
                                        transition_in: Some(montage_core::Transition {
                                            kind: montage_core::TransitionKind::CrossDissolve,
                                            duration_frames: 15,
                                            easing: montage_core::Easing::EaseOut,
                                        }),
                                    },
                                    cx,
                                );
                            })),
                    ),
            )
            .child(SectionHeader::new(self.tr(Key::InspectorAudio)))
            .child(
                Slider::new((a_val.volume / 2.0).clamp(0.0, 1.0))
                    .id("sl-volume")
                    .label(self.tr(Key::InspectorVolume))
                    .readout_with(|v| format!("{:.0}%", v * 200.0).into())
                    .on_change(cx.listener(|this, &v: &f32, _, cx| {
                        let vol = (v * 2.0).clamp(0.0, 2.0);
                        this.adjust_selected_clip(
                            |c| {
                                let mut a = c.audio;
                                a.volume = vol;
                                EditCommand::UpdateClipAudio {
                                    clip_id: c.id.clone(),
                                    audio: a,
                                }
                            },
                            cx,
                        );
                    })),
            );

        if let ClipSource::Text(ref text_overlay) = clip.source {
            let align_idx = match text_overlay.align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            };
            let align_entity = cx.entity().clone();
            col = col
                .child(SectionHeader::new(self.tr(Key::InspectorText)))
                .child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(theme.shape.radius_sm)
                        .bg(theme.colors.background)
                        .border_1()
                        .border_color(theme.colors.border)
                        .child(self.text_input.clone()),
                )
                .child(
                    Slider::new(((text_overlay.font_size - 16.0) / 184.0).clamp(0.0, 1.0))
                        .id("sl-font-size")
                        .label(self.tr(Key::InspectorFontSize))
                        .readout_with(|v| format!("{:.0}px", 16.0 + v * 184.0).into())
                        .on_change(cx.listener(|this, &v: &f32, _, cx| {
                            let sz = 16.0 + v * 184.0;
                            this.adjust_selected_clip(
                                |c| {
                                    let ClipSource::Text(mut t) = c.source.clone() else {
                                        unreachable!()
                                    };
                                    t.font_size = sz;
                                    EditCommand::UpdateClipText {
                                        clip_id: c.id.clone(),
                                        text: t,
                                    }
                                },
                                cx,
                            );
                        })),
                )
                .child(
                    Slider::new((text_overlay.outline_width / 16.0).clamp(0.0, 1.0))
                        .id("sl-outline-width")
                        .label("Outline")
                        .readout_with(|v| format!("{:.1}px", v * 16.0).into())
                        .on_change(cx.listener(|this, &v: &f32, _, cx| {
                            let w = (v * 16.0).clamp(0.0, 16.0);
                            this.adjust_selected_clip(
                                |c| {
                                    let ClipSource::Text(mut t) = c.source.clone() else {
                                        unreachable!()
                                    };
                                    t.outline_width = w;
                                    if w > 0.1 && t.outline_color.is_none() {
                                        t.outline_color = Some([0.0, 0.0, 0.0, 0.92]);
                                    }
                                    EditCommand::UpdateClipText {
                                        clip_id: c.id.clone(),
                                        text: t,
                                    }
                                },
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new(
                        "btn-toggle-shadow",
                        if text_overlay.shadow_color.is_some() {
                            "Shadow: On"
                        } else {
                            "Shadow: Off"
                        },
                    )
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::Ghost)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.adjust_selected_clip(
                            |c| {
                                let ClipSource::Text(mut t) = c.source.clone() else {
                                    unreachable!()
                                };
                                t.shadow_color = if t.shadow_color.is_some() {
                                    None
                                } else {
                                    Some([0.0, 0.0, 0.0, 0.6])
                                };
                                EditCommand::UpdateClipText {
                                    clip_id: c.id.clone(),
                                    text: t,
                                }
                            },
                            cx,
                        );
                    })),
                )
                .child(
                    SegmentedControl::new(
                        "text-align-seg",
                        [
                            Segment::label("Left"),
                            Segment::label("Center"),
                            Segment::label("Right"),
                        ],
                        align_idx,
                    )
                    .size(ControlSize::Small)
                    .on_select(move |&idx, _, cx| {
                        let align = match idx {
                            0 => TextAlign::Left,
                            2 => TextAlign::Right,
                            _ => TextAlign::Center,
                        };
                        align_entity.update(cx, |this, cx| {
                            this.adjust_selected_clip(
                                |c| {
                                    let ClipSource::Text(mut t) = c.source.clone() else {
                                        unreachable!()
                                    };
                                    t.align = align;
                                    EditCommand::UpdateClipText {
                                        clip_id: c.id.clone(),
                                        text: t,
                                    }
                                },
                                cx,
                            );
                        });
                    }),
                );
        }

        if let ClipSource::Portrait(ref portrait) = clip.source {
            let blink_on = portrait.blink_enabled;
            let blink_iv = portrait.blink_interval_secs;
            let expr_label = if portrait.expression.name.is_empty() {
                "normal".to_string()
            } else {
                portrait.expression.name.clone()
            };
            col = col
                .child(SectionHeader::new("Portrait Expression"))
                .child(
                    Label::new(format!(
                        "Preset: {} | Lip-sync spans: {}",
                        expr_label,
                        portrait.lip_sync.len()
                    ))
                    .size(TextSize::XSmall)
                    .color(TextColor::Muted),
                )
                .child(
                    Button::new(
                        "btn-toggle-blink",
                        if blink_on {
                            "Auto Blink: On"
                        } else {
                            "Auto Blink: Off"
                        },
                    )
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::Ghost)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.adjust_selected_clip(
                            |c| {
                                let ClipSource::Portrait(ref p) = c.source else {
                                    unreachable!()
                                };
                                EditCommand::UpdatePortraitExpression {
                                    clip_id: c.id.clone(),
                                    expression: None,
                                    blink_enabled: Some(!p.blink_enabled),
                                    blink_interval_secs: None,
                                }
                            },
                            cx,
                        );
                    })),
                )
                .child(
                    Slider::new(((blink_iv - 1.0) / 7.0).clamp(0.0, 1.0))
                        .id("sl-blink-interval")
                        .label("Blink Interval")
                        .readout_with(|v| format!("{:.1}s", 1.0 + v * 7.0).into())
                        .on_change(cx.listener(|this, &v: &f32, _, cx| {
                            let iv = 1.0 + v * 7.0;
                            this.adjust_selected_clip(
                                |c| EditCommand::UpdatePortraitExpression {
                                    clip_id: c.id.clone(),
                                    expression: None,
                                    blink_enabled: None,
                                    blink_interval_secs: Some(iv),
                                },
                                cx,
                            );
                        })),
                );
        }

        col
    }

    fn render_dialogue_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let characters = &self.session.project().characters;
        let selected_idx = self
            .selected_character_idx
            .min(characters.len().saturating_sub(1));

        let mut char_btns = div().w_full().min_w(px(0.)).flex().flex_wrap().gap(px(6.));
        for (i, ch) in characters.iter().enumerate() {
            char_btns = char_btns.child(
                Button::new(("char-sel", i), format!("{} (#{})", ch.name, ch.speaker_id))
                    .variant(if i == selected_idx {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    })
                    .size(ControlSize::Small)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_character_idx = i;
                        cx.notify();
                    })),
            );
        }

        let portrait_info = characters
            .get(selected_idx)
            .and_then(|c| c.portrait_path.as_ref())
            .map(|p| {
                format!(
                    "Portrait: {}",
                    p.file_name().unwrap_or_default().to_string_lossy()
                )
            })
            .unwrap_or_else(|| "Portrait: None".into());

        div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(SectionHeader::new("VOICEVOX Engine"))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_xs()
                            .text_color(theme.colors.text_muted)
                            .child(self.voicevox_status.clone()),
                    )
                    .child(
                        Button::new("btn-vv-check", "Check")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| this.action_check_voicevox(cx))),
                    )
                    .child(
                        Button::icon_only("btn-vv-settings", IconName::Settings)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_settings(SettingsTab::Voice, cx);
                            })),
                    ),
            )
            .child(SectionHeader::new("Character"))
            .child(char_btns)
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        Label::new(portrait_info)
                            .size(TextSize::XSmall)
                            .color(TextColor::Muted),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                Button::new("btn-portrait", "PSD / PNG")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ControlSize::Small)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.action_set_character_portrait(cx)
                                    })),
                            )
                            .child(
                                Button::new("btn-ymm-dir", "YMM4 Folder")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ControlSize::Small)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.action_set_character_ymm_folder(cx)
                                    })),
                            ),
                    ),
            )
            .child(SectionHeader::new("Dialogue Line (Enter to synthesize)"))
            .child(
                div()
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(theme.shape.radius_sm)
                    .bg(theme.colors.background)
                    .border_1()
                    .border_color(theme.colors.border)
                    .child(self.dialogue_input.clone()),
            )
            .child(
                Button::new("btn-add-dialogue", "Synthesize & Add Line")
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.action_add_dialogue_line(cx))),
            )
    }

    fn render_agent_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mut desktop_btns = div().w_full().min_w(px(0.)).flex().flex_wrap().gap(px(6.));
        for (i, app) in ExternalAgentApp::desktop_apps().enumerate() {
            desktop_btns = desktop_btns.child(
                Button::new(("ext-gui", i), app.display_name())
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.launch_external_agent(app, cx);
                    })),
            );
        }

        let mut cli_btns = div().w_full().min_w(px(0.)).flex().flex_wrap().gap(px(6.));
        for (i, app) in ExternalAgentApp::cli_apps().enumerate() {
            cli_btns = cli_btns.child(
                Button::new(("ext-cli", i), app.display_name())
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.launch_external_agent(app, cx);
                    })),
            );
        }
        cli_btns = cli_btns.child(
            Button::new("btn-shell", "Shell")
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .on_click(cx.listener(|this, _, _, cx| this.spawn_default_shell(cx))),
        );

        let term_area = if let Some(ref view) = self.terminal_view {
            div()
                .flex_1()
                .w_full()
                .min_w(px(0.))
                .min_h(px(140.))
                .rounded(theme.shape.radius_sm)
                .overflow_hidden()
                .child(view.clone())
        } else {
            let msg = self.terminal_error.clone().unwrap_or_else(|| {
                "Launch a CLI agent or shell to edit live via `montage-live` MCP.".into()
            });
            div()
                .flex_1()
                .w_full()
                .min_w(px(0.))
                .min_h(px(100.))
                .p(px(12.))
                .rounded(theme.shape.radius_sm)
                .bg(theme.colors.background)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(theme.colors.text_muted)
                        .child(msg),
                )
        };

        div()
            .size_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(SectionHeader::new(self.tr(Key::AgentOpenExternal)))
                    .child(
                        Button::icon_only("btn-agent-settings", IconName::Settings)
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_settings(SettingsTab::Agent, cx);
                            })),
                    ),
            )
            .child(desktop_btns)
            .child(SectionHeader::new(self.tr(Key::AgentEmbeddedTerminal)))
            .child(cli_btns)
            .child(term_area)
    }

    fn render_timeline_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let project = self.session.project();
        let fps = project.canvas.fps.to_f64();
        let axis = self.timeline_axis;
        let playhead_secs = self.session.playhead_frame() as f64 / fps.max(1.0);
        let duration_secs = (project.duration_frames() as f64 / fps.max(1.0)).max(15.0);

        let toolbar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        Button::new("tl-add-v", self.tr(Key::TimelineAddVideoTrack))
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let n = this
                                    .session
                                    .project()
                                    .tracks
                                    .iter()
                                    .filter(|t| t.kind == TrackKind::Video)
                                    .count()
                                    + 1;
                                let _ = this.session.apply(EditCommand::AddTrack {
                                    kind: TrackKind::Video,
                                    name: format!("V{n}"),
                                });
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("tl-add-a", self.tr(Key::TimelineAddAudioTrack))
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let n = this
                                    .session
                                    .project()
                                    .tracks
                                    .iter()
                                    .filter(|t| t.kind == TrackKind::Audio)
                                    .count()
                                    + 1;
                                let _ = this.session.apply(EditCommand::AddTrack {
                                    kind: TrackKind::Audio,
                                    name: format!("A{n}"),
                                });
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("tl-split", self.tr(Key::TimelineSplit))
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Small)
                            .disabled(self.session.selected_clip_id().is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.action_split_selected(cx))),
                    )
                    .child(
                        Button::new("tl-delete", self.tr(Key::TimelineDelete))
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .disabled(self.session.selected_clip_id().is_none())
                            .on_click(
                                cx.listener(|this, _, _, cx| this.action_delete_selected(cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        Button::new("tl-zoom-out", "Zoom -")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let ppu = (this.timeline_axis.pixels_per_unit * 0.75).max(16.0);
                                this.timeline_axis = TimeAxis::new(ppu);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("tl-zoom-in", "Zoom +")
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let ppu = (this.timeline_axis.pixels_per_unit * 1.33).min(400.0);
                                this.timeline_axis = TimeAxis::new(ppu);
                                cx.notify();
                            })),
                    ),
            );

        // Measure the ruler container's screen origin so mouse clicks convert cleanly to local X.
        let origin_tracker = Rc::clone(&self.ruler_origin_x);
        let origin_for_seek = Rc::clone(&self.ruler_origin_x);
        let ruler_width = px((duration_secs as f32 * axis.pixels_per_unit).max(2000.0));
        let ruler = div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let local_x = (event.position.x - origin_for_seek.get()).max(px(0.));
                    let unit = this.timeline_axis.x_to_unit(local_x).max(0.0);
                    let frame = (unit * fps).round() as u64;
                    this.playing = false;
                    this.session.seek(frame);
                    this.refresh_preview(false);
                    this.drag = Some(TimelineDrag::ScrubRuler);
                    cx.notify();
                }),
            )
            .child(
                TimelineRuler::new("timeline-ruler", axis, &Timecode::new(fps), ruler_width)
                    .playhead(playhead_secs),
            )
            .children(project.markers.iter().enumerate().map(|(mi, m)| {
                let mx = axis.unit_to_x(m.frame as f64 / fps.max(1.0));
                div()
                    .id(("marker", mi))
                    .absolute()
                    .top(px(2.))
                    .left(mx)
                    .px(px(4.))
                    .rounded(px(3.))
                    .bg(theme.colors.accent)
                    .text_xs()
                    .text_color(theme.colors.on_accent)
                    .child(m.label.clone())
            }))
            .child(
                canvas(
                    move |bounds, _, _| {
                        origin_tracker.set(bounds.origin.x);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );

        let mut tracks_col = div().flex().flex_col().gap(px(4.));
        let playhead_x = axis.unit_to_x(playhead_secs);

        for (t_idx, track) in project.tracks.iter().enumerate() {
            let track_id: TrackId = track.id.clone();
            let stripe = theme.categorical(t_idx);
            let is_muted = track.muted;
            let is_hidden = track.hidden;
            let is_ducking = track.ducking.as_ref().is_some_and(|d| d.enabled);
            let is_audio_track = track.kind == TrackKind::Audio;
            let track_id_mute = track_id.clone();
            let track_id_hide = track_id.clone();
            let track_id_duck = track_id.clone();

            let mut header = TrackHeader::new(("track-hdr", t_idx), track.name.clone())
                .stripe(stripe)
                .control(
                    Button::new(("trk-m", t_idx), "M")
                        .variant(if is_muted {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Ghost
                        })
                        .size(ControlSize::Small)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = this.session.apply(EditCommand::SetTrackFlags {
                                track_id: track_id_mute.clone(),
                                muted: Some(!is_muted),
                                hidden: None,
                                locked: None,
                            });
                            if let Some(audio) = &mut this.audio_playback {
                                audio.invalidate();
                            }
                            cx.notify();
                        })),
                );
            if is_audio_track {
                header = header.control(
                    Button::new(("trk-d", t_idx), "D")
                        .variant(if is_ducking {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Ghost
                        })
                        .size(ControlSize::Small)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let next = if is_ducking {
                                None
                            } else {
                                Some(montage_core::DuckingConfig::default())
                            };
                            let _ = this.session.apply(EditCommand::SetTrackDucking {
                                track_id: track_id_duck.clone(),
                                ducking: next,
                            });
                            if let Some(audio) = &mut this.audio_playback {
                                audio.invalidate();
                            }
                            cx.notify();
                        })),
                );
            } else {
                header = header.control(
                    Button::new(("trk-h", t_idx), "H")
                        .variant(if is_hidden {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Ghost
                        })
                        .size(ControlSize::Small)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = this.session.apply(EditCommand::SetTrackFlags {
                                track_id: track_id_hide.clone(),
                                muted: None,
                                hidden: Some(!is_hidden),
                                locked: None,
                            });
                            this.refresh_preview(true);
                            cx.notify();
                        })),
                );
            }

            let lane_track_id = track_id.clone();
            let mut lane = div()
                .relative()
                .flex_1()
                .h(px(44.))
                .rounded(theme.shape.radius_sm)
                .bg(theme.colors.background)
                .overflow_hidden()
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if let Some(TimelineDrag::MoveClip {
                        target_track_id, ..
                    }) = &mut this.drag
                        && *target_track_id != lane_track_id
                    {
                        *target_track_id = lane_track_id.clone();
                        cx.notify();
                    }
                }));

            for (c_idx, clip) in track.clips.iter().enumerate() {
                let (disp_start, disp_dur) = match &self.drag {
                    Some(TimelineDrag::MoveClip {
                        clip_id,
                        current_start,
                        ..
                    }) if clip_id == &clip.id => (*current_start, clip.duration_frames),
                    Some(TimelineDrag::TrimLeft {
                        clip_id,
                        current_start,
                        current_duration,
                        ..
                    }) if clip_id == &clip.id => (*current_start, *current_duration),
                    Some(TimelineDrag::TrimRight {
                        clip_id,
                        current_duration,
                        ..
                    }) if clip_id == &clip.id => (clip.start_frame, *current_duration),
                    _ => (clip.start_frame, clip.duration_frames),
                };

                let start_s = disp_start as f64 / fps.max(1.0);
                let dur_s = disp_dur as f64 / fps.max(1.0);
                let left = axis.unit_to_x(start_s);
                let width = (axis.unit_to_x(start_s + dur_s) - left).max(px(16.));
                let selected = self.session.selected_clip_id() == Some(&clip.id);

                let cid_move = clip.id.clone();
                let cid_ctx = clip.id.clone();
                let tid_move = track_id.clone();
                let origin_for_ctx = Rc::clone(&self.ruler_origin_x);
                let orig_start = clip.start_frame;
                let orig_dur = clip.duration_frames;
                let orig_src_in = match &clip.source {
                    ClipSource::Media {
                        source_in_frame, ..
                    } => Some(*source_in_frame),
                    _ => None,
                };
                let cid_left = clip.id.clone();
                let cid_right = clip.id.clone();

                // Build optional audio waveform overlay bars when this clip references an audio asset.
                let waveform_overlay = if let ClipSource::Media { asset_id, .. } = &clip.source {
                    let bins = ((f32::from(width) / 4.0).round() as usize).clamp(8, 96);
                    self.renderer
                        .cached_waveform_peaks(asset_id, bins)
                        .filter(|p| !p.is_empty())
                        .map(|peaks| {
                            let bar_color = theme.colors.on_accent.opacity(0.32);
                            let mut row = div()
                                .absolute()
                                .inset_0()
                                .px(px(6.))
                                .py(px(3.))
                                .flex()
                                .items_center()
                                .gap(px(1.));
                            for peak in peaks {
                                let bar_h = (peak * 28.0).clamp(2.0, 28.0);
                                row = row.child(
                                    div().flex_1().h(px(bar_h)).rounded(px(1.)).bg(bar_color),
                                );
                            }
                            row
                        })
                } else {
                    None
                };

                let mut clip_box = div()
                    .id(("clip", t_idx * 10_000 + c_idx))
                    .absolute()
                    .top(px(4.))
                    .bottom(px(4.))
                    .left(left)
                    .w(width)
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .rounded(theme.shape.radius_sm)
                    .bg(if selected {
                        theme.colors.accent
                    } else {
                        stripe.opacity(0.75)
                    })
                    .border_1()
                    .border_color(if selected {
                        theme.colors.text
                    } else {
                        theme.colors.border
                    })
                    .cursor_grab()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.session.select_clip(Some(cid_move.clone()));
                            this.drag = Some(TimelineDrag::MoveClip {
                                clip_id: cid_move.clone(),
                                original_start: orig_start,
                                original_track_id: tid_move.clone(),
                                target_track_id: tid_move.clone(),
                                anchor_x: event.position.x,
                                current_start: orig_start,
                            });
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let local_x = (event.position.x - origin_for_ctx.get()).max(px(0.));
                            let unit = this.timeline_axis.x_to_unit(local_x).max(0.0);
                            let click_frame = (unit * fps).round() as u64;
                            this.open_clip_context_menu(
                                cid_ctx.clone(),
                                event.position,
                                click_frame,
                                cx,
                            );
                        }),
                    );
                if let Some(wf) = waveform_overlay {
                    clip_box = clip_box.child(wf);
                }

                lane = lane.child(
                    clip_box
                        .child(
                            div()
                                .id(("trim-l", t_idx * 10_000 + c_idx))
                                .w(px(6.))
                                .h_full()
                                .flex_shrink_0()
                                .cursor_col_resize()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.session.select_clip(Some(cid_left.clone()));
                                        this.drag = Some(TimelineDrag::TrimLeft {
                                            clip_id: cid_left.clone(),
                                            original_start: orig_start,
                                            original_duration: orig_dur,
                                            original_source_in: orig_src_in,
                                            anchor_x: event.position.x,
                                            current_start: orig_start,
                                            current_duration: orig_dur,
                                        });
                                        cx.notify();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .px(px(2.))
                                .text_xs()
                                .text_color(theme.colors.on_accent)
                                .overflow_hidden()
                                .child(clip.name.clone()),
                        )
                        .child(
                            div()
                                .id(("trim-r", t_idx * 10_000 + c_idx))
                                .w(px(6.))
                                .h_full()
                                .flex_shrink_0()
                                .cursor_col_resize()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.session.select_clip(Some(cid_right.clone()));
                                        this.drag = Some(TimelineDrag::TrimRight {
                                            clip_id: cid_right.clone(),
                                            original_start: orig_start,
                                            original_duration: orig_dur,
                                            anchor_x: event.position.x,
                                            current_duration: orig_dur,
                                        });
                                        cx.notify();
                                    }),
                                ),
                        ),
                );
            }

            // Playhead vertical indicator.
            lane = lane.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(playhead_x)
                    .w(px(2.))
                    .bg(theme.colors.accent),
            );

            tracks_col = tracks_col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(div().w(px(200.)).flex_shrink_0().child(header))
                    .child(lane),
            );
        }

        let accent = theme.colors.accent;
        let accent_wash = theme.colors.accent_wash;
        div()
            .id("timeline-drop-zone")
            .h(px(260.))
            .flex_shrink_0()
            .rounded(theme.shape.radius_md)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_1().border_color(accent).bg(accent_wash)
            })
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    if event.bounds.contains(&event.event.position) {
                        let has_supported = has_any_droppable_candidate(event.drag(cx).paths());
                        this.update_external_drag_hover(has_supported, DropTarget::Timeline, cx);
                    }
                },
            ))
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.handle_external_drop(paths, DropTarget::Timeline, cx);
            }))
            .child(
                Card::new()
                    .size_full()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .on_scroll_wheel(cx.listener(|this, event, _, cx| {
                        this.handle_timeline_wheel(event, cx);
                    }))
                    .child(toolbar)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .child(div().w(px(200.)).flex_shrink_0())
                            .child(ruler),
                    )
                    .child(
                        div()
                            .id("tracks-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(tracks_col),
                    ),
            )
    }

    fn render_clip_context_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let state = self.clip_context_menu.as_ref()?;
        let (track, clip) = self.session.project().find_clip(&state.clip_id)?;

        let locked = track.locked;
        let is_video = track.kind == TrackKind::Video;
        let playhead = self.session.playhead_frame();
        let click_frame = state.click_frame;
        let can_split_here =
            !locked && click_frame > clip.start_frame && click_frame < clip.end_frame();
        let can_split_playhead =
            !locked && playhead > clip.start_frame && playhead < clip.end_frame();
        let freeze_at = if clip.contains_frame(click_frame) {
            click_frame
        } else {
            playhead
        };
        let can_freeze = !locked && is_video && clip.contains_frame(freeze_at);
        let can_paste = self.clipboard_clip.is_some();
        let is_grouped = clip.group_id.is_some();
        let clip_start = clip.start_frame;

        let copy_shortcut = if cfg!(target_os = "macos") {
            "⌘C"
        } else {
            "Ctrl+C"
        };
        let paste_shortcut = if cfg!(target_os = "macos") {
            "⌘V"
        } else {
            "Ctrl+V"
        };

        let cid_split_here = clip.id.clone();
        let cid_split_playhead = clip.id.clone();
        let cid_freeze = clip.id.clone();
        let cid_copy = clip.id.clone();
        let cid_dup = clip.id.clone();
        let cid_inspect = clip.id.clone();
        let cid_ungroup = clip.id.clone();
        let cid_delete = clip.id.clone();

        let menu_nonce = state.nonce;
        let mut menu = ContextMenu::new(("clip-context-menu", menu_nonce), state.anchor)
            .title(clip.name.clone())
            .item(
                MenuItem::new("ctx-split-here", self.tr(Key::TimelineSplitHere))
                    .disabled(!can_split_here)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action_split_clip_at(cid_split_here.clone(), click_frame, cx);
                    })),
            )
            .item(
                MenuItem::new("ctx-split-playhead", self.tr(Key::TimelineSplitAtPlayhead))
                    .shortcut("S")
                    .disabled(!can_split_playhead)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let at = this.session.playhead_frame();
                        this.action_split_clip_at(cid_split_playhead.clone(), at, cx);
                    })),
            );

        if is_video {
            menu = menu.item(
                MenuItem::new("ctx-freeze-frame", self.tr(Key::TimelineFreezeFrame))
                    .disabled(!can_freeze)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action_freeze_frame_at(cid_freeze.clone(), freeze_at, cx);
                    })),
            );
        }

        menu = menu
            .separator()
            .item(
                MenuItem::new("ctx-copy", self.tr(Key::TimelineCopy))
                    .shortcut(copy_shortcut)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action_copy_clip(&cid_copy, cx);
                    })),
            )
            .item(
                MenuItem::new("ctx-duplicate", self.tr(Key::TimelineDuplicate))
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action_duplicate_clip(&cid_dup, cx);
                    })),
            )
            .item(
                MenuItem::new("ctx-paste", self.tr(Key::TimelinePasteAtPlayhead))
                    .shortcut(paste_shortcut)
                    .disabled(!can_paste)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.action_paste_at_playhead(cx);
                    })),
            )
            .separator()
            .item(
                MenuItem::new("ctx-jump-start", self.tr(Key::TimelineJumpToStart)).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.set_playing(false);
                        this.session.seek(clip_start);
                        this.refresh_preview(false);
                        cx.notify();
                    }),
                ),
            )
            .item(
                MenuItem::new("ctx-show-inspector", self.tr(Key::TimelineShowInInspector))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.session.select_clip(Some(cid_inspect.clone()));
                        this.right_tab = RightTab::Inspector;
                        cx.notify();
                    })),
            );

        if is_grouped {
            menu = menu.item(
                MenuItem::new("ctx-ungroup", self.tr(Key::TimelineUngroup))
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action_ungroup_clip(cid_ungroup.clone(), cx);
                    })),
            );
        }

        menu = menu
            .separator()
            .item(
                MenuItem::new("ctx-delete", self.tr(Key::TimelineDelete))
                    .shortcut("Del")
                    .danger()
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action_delete_clip(cid_delete.clone(), cx);
                    })),
            )
            .on_dismiss(cx.listener(move |this, _: &(), window, cx| {
                this.dismiss_clip_context_menu(menu_nonce, window, cx);
            }));

        Some(menu)
    }
}

fn render_preview_image(
    renderer: &mut RenderEngine,
    project: &montage_core::Project,
    frame: u64,
    transform_override: Option<(&ClipId, Transform2D)>,
) -> Option<Arc<RenderImage>> {
    let (pw, ph) = preview_render_dimensions(project.canvas.width, project.canvas.height);
    let rgba = renderer
        .render_frame_with_transform_override(project, frame, pw, ph, transform_override)
        .ok()?;
    let img = RgbaImage::from_raw(pw, ph, rgba)?;
    let frame = Frame::new(img);
    Some(Arc::new(RenderImage::new(smallvec![frame])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corner_resize_anchors_opposite_corner_for_all_four_corners() {
        let base = [1000.0, 1000.0];
        let orig = Transform2D::default();

        // Dragging BottomRight inward by (-200, -200) shrinks to 800x800 keeping TopLeft at (-500, -500).
        let br = compute_corner_resize(
            orig,
            base,
            ResizeCorner::BottomRight,
            -200.0,
            -200.0,
            true,
            false,
        );
        assert!((br.scale_x - 0.8).abs() < 1e-4, "br scale_x={}", br.scale_x);
        assert!((br.scale_y - 0.8).abs() < 1e-4, "br scale_y={}", br.scale_y);
        assert!((br.x - (-100.0)).abs() < 1e-3, "br x={}", br.x);
        assert!((br.y - (-100.0)).abs() < 1e-3, "br y={}", br.y);

        // Dragging TopLeft outward by (-200, -200) grows to 1200x1200 keeping BottomRight at (+500, +500).
        let tl = compute_corner_resize(
            orig,
            base,
            ResizeCorner::TopLeft,
            -200.0,
            -200.0,
            true,
            false,
        );
        assert!((tl.scale_x - 1.2).abs() < 1e-4, "tl scale_x={}", tl.scale_x);
        assert!((tl.scale_y - 1.2).abs() < 1e-4, "tl scale_y={}", tl.scale_y);
        assert!((tl.x - (-100.0)).abs() < 1e-3, "tl x={}", tl.x);
        assert!((tl.y - (-100.0)).abs() < 1e-3, "tl y={}", tl.y);

        // Dragging TopRight outward by (+200, -200) grows to 1200x1200 keeping BottomLeft at (-500, +500).
        let tr = compute_corner_resize(
            orig,
            base,
            ResizeCorner::TopRight,
            200.0,
            -200.0,
            true,
            false,
        );
        assert!((tr.scale_x - 1.2).abs() < 1e-4, "tr scale_x={}", tr.scale_x);
        assert!((tr.scale_y - 1.2).abs() < 1e-4, "tr scale_y={}", tr.scale_y);
        assert!((tr.x - 100.0).abs() < 1e-3, "tr x={}", tr.x);
        assert!((tr.y - (-100.0)).abs() < 1e-3, "tr y={}", tr.y);

        // Dragging BottomLeft outward by (-200, +200) grows to 1200x1200 keeping TopRight at (+500, -500).
        let bl = compute_corner_resize(
            orig,
            base,
            ResizeCorner::BottomLeft,
            -200.0,
            200.0,
            true,
            false,
        );
        assert!((bl.scale_x - 1.2).abs() < 1e-4, "bl scale_x={}", bl.scale_x);
        assert!((bl.scale_y - 1.2).abs() < 1e-4, "bl scale_y={}", bl.scale_y);
        assert!((bl.x - (-100.0)).abs() < 1e-3, "bl x={}", bl.x);
        assert!((bl.y - 100.0).abs() < 1e-3, "bl y={}", bl.y);
    }

    #[test]
    fn corner_resize_supports_center_anchor_and_non_uniform_scale() {
        let base = [1000.0, 500.0];
        let orig = Transform2D::default();

        // Alt-drag from center: moving BottomRight by (+100, +50) grows by 1.2x without moving center.
        let centered = compute_corner_resize(
            orig,
            base,
            ResizeCorner::BottomRight,
            100.0,
            50.0,
            true,
            true,
        );
        assert!((centered.scale_x - 1.2).abs() < 1e-4);
        assert!((centered.scale_y - 1.2).abs() < 1e-4);
        assert_eq!(centered.x, 0.0);
        assert_eq!(centered.y, 0.0);

        // Shift-drag (free aspect): moving BottomRight by (+200, -100) stretches X to 1.2 and shrinks Y to 0.8.
        let free = compute_corner_resize(
            orig,
            base,
            ResizeCorner::BottomRight,
            200.0,
            -100.0,
            false,
            false,
        );
        assert!((free.scale_x - 1.2).abs() < 1e-4);
        assert!((free.scale_y - 0.8).abs() < 1e-4);
        assert!((free.x - 100.0).abs() < 1e-3);
        assert!((free.y - (-50.0)).abs() < 1e-3);
    }

    #[test]
    fn preview_render_dimensions_preserves_canvas_aspect() {
        assert_eq!(preview_render_dimensions(1920, 1080), (640, 360));
        assert_eq!(preview_render_dimensions(1080, 1920), (360, 640));
        assert_eq!(preview_render_dimensions(1080, 1080), (640, 640));
    }
}
