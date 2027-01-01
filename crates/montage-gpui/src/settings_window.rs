//! Dedicated Settings window for Montage, modeled after Auris Studio's preferences architecture.
//!
//! Runs in its own GPUI window with an Atelier `Sidebar` + searchable preference pages
//! (`General`, `Voice Synthesis`, `Agent`, `Key Bindings`) and holds a `WeakEntity<MontageApp>`
//! so every change applies immediately to the main workspace and persists to `settings.json`.

use std::path::PathBuf;
use std::time::Duration;

use atelier::{
    ActiveTheme, Button, ButtonVariant, Card, ControlSize, Edge, FormField, FormGroup, Icon,
    IconName, Label, ListItem, SectionHeader, Segment, SegmentedControl, Sidebar, StatusBar,
    Switch, TextColor, TextInput, TextInputEvent, TextSize, TitleBar, Tone, WindowFrame,
};
use atelier_bridge::{
    CLI_PATH_SPECS, CliPathSpec, McpSetupOutcome, McpSetupStatus, McpSetupTarget, ReasoningEffort,
    find_mcp_binary, setup_external_mcp,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, px,
};
use montage_i18n::{Key, Language, t};
use montage_media::{detect_encoders, discover_ffmpeg};
use montage_session::{
    AppSettings, ThemeAppearance, TtsSpeaker, VOICEVOX_START_TIMEOUT, VoiceBackendKind,
    VoicevoxEngineError, VoicevoxEngineState, VoicevoxEngineStatus, VoicevoxSupervisor,
    list_voicevox_speakers,
};
use montage_toolbox::montage_mcp_spec;

use crate::app::MontageApp;
use crate::keymap::{
    BINDABLE_COMMANDS, BindableCommand, Keymap, format_keystroke_display, keystroke_to_portable,
};

/// Poll interval for local VOICEVOX Engine status while the settings window is open.
const ENGINE_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Settings category tabs in the left sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Voice,
    Agent,
    Keys,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CaptureTarget {
    command: &'static BindableCommand,
    slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineAction {
    Start,
    Stop,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EngineControls {
    start: bool,
    stop: bool,
    restart: bool,
}

fn engine_controls(state: Option<&VoicevoxEngineState>, busy: bool) -> EngineControls {
    let (start, managed) = match state {
        _ if busy => (false, false),
        None => (false, false),
        Some(VoicevoxEngineState::Stopped) => (true, false),
        Some(VoicevoxEngineState::Starting { .. }) => (false, true),
        Some(VoicevoxEngineState::Running { pid, .. }) => (false, pid.is_some()),
    };
    EngineControls {
        start,
        stop: managed,
        restart: managed,
    }
}

/// Separate preferences window view.
pub struct SettingsWindow {
    app: WeakEntity<MontageApp>,
    tab: SettingsTab,
    settings: AppSettings,
    keymap: Keymap,
    language: Language,

    search_input: Entity<TextInput>,
    search_query: String,
    _search_sub: gpui::Subscription,

    voice_url_input: Entity<TextInput>,
    _voice_url_sub: gpui::Subscription,
    voice_engine_status: Option<VoicevoxEngineStatus>,
    voice_engine_busy: bool,
    voice_engine_error: Option<String>,
    voice_check_message: Option<(String, bool)>,
    voice_speakers: Vec<TtsSpeaker>,

    agent_cli_inputs: Vec<(&'static CliPathSpec, Entity<TextInput>)>,
    agent_prompt_input: Entity<TextInput>,
    _agent_subs: Vec<gpui::Subscription>,
    mcp_outcomes: Vec<McpSetupOutcome>,

    capturing: Option<CaptureTarget>,
    body_scroll: ScrollHandle,
    focus: FocusHandle,
    status: String,
    file_dialog_open: bool,
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsWindow {
    /// Creates the settings window initialized from the current application settings snapshot.
    pub fn new(
        app: WeakEntity<MontageApp>,
        settings: AppSettings,
        initial_tab: SettingsTab,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = resolve_language(settings.language);
        let keymap = Keymap::from_overrides(&settings.keymap);

        let search_input = cx.new(TextInput::new);
        let _search_sub =
            cx.subscribe(
                &search_input,
                |this, input, event: &TextInputEvent, cx| match event {
                    TextInputEvent::Changed => {
                        this.search_query = input.read(cx).text().to_string();
                        this.capturing = None;
                        cx.notify();
                    }
                    TextInputEvent::Cancel => {
                        this.search_query.clear();
                        input.update(cx, |inp, cx| inp.set_text("", cx));
                        cx.notify();
                    }
                    _ => {}
                },
            );

        let voice_url_input = cx.new(TextInput::new);
        let initial_url = settings.voice.endpoint_url.clone();
        voice_url_input.update(cx, |inp, cx| inp.set_text(initial_url, cx));
        let _voice_url_sub = cx.subscribe(
            &voice_url_input,
            |this, _input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit) {
                    this.apply_voice_url_from_input(cx);
                }
            },
        );

        let mut agent_cli_inputs = Vec::with_capacity(CLI_PATH_SPECS.len());
        let mut _agent_subs = Vec::with_capacity(CLI_PATH_SPECS.len() + 1);
        for spec in CLI_PATH_SPECS {
            let input = cx.new(TextInput::new);
            let existing = settings.agent.cli_paths.get(spec.key).to_string();
            input.update(cx, |inp, cx| inp.set_text(existing, cx));
            let key = spec.key;
            let sub = cx.subscribe(&input, move |this, inp, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit) {
                    let val = inp.read(cx).text().trim().to_string();
                    this.settings.agent.cli_paths.set(key, val);
                    this.commit_settings(cx);
                }
            });
            agent_cli_inputs.push((spec, input));
            _agent_subs.push(sub);
        }

        let agent_prompt_input = cx.new(TextInput::new);
        let initial_prompt = settings.agent.custom_prompt.clone();
        agent_prompt_input.update(cx, |inp, cx| inp.set_text(initial_prompt, cx));
        let prompt_sub = cx.subscribe(
            &agent_prompt_input,
            |this, _inp, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit) {
                    this.apply_agent_inputs(cx);
                }
            },
        );
        _agent_subs.push(prompt_sub);

        let mcp_outcomes = if cfg!(test) {
            Vec::new()
        } else {
            inspect_mcp_status()
        };

        let window_view = Self {
            app,
            tab: initial_tab,
            settings,
            keymap,
            language,
            search_input,
            search_query: String::new(),
            _search_sub,
            voice_url_input,
            _voice_url_sub,
            voice_engine_status: None,
            voice_engine_busy: false,
            voice_engine_error: None,
            voice_check_message: None,
            voice_speakers: Vec::new(),
            agent_cli_inputs,
            agent_prompt_input,
            _agent_subs,
            mcp_outcomes,
            capturing: None,
            body_scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            status: String::new(),
            file_dialog_open: false,
        };

        Self::start_engine_poll(cx);
        window_view
    }

    /// Switches to a specific tab (used when re-opening Settings from another surface).
    pub fn show_tab(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.capturing = None;
        self.search_query.clear();
        self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        window.activate_window();
        cx.notify();
    }

    /// Synchronizes theme/language if changed from the main window.
    pub fn sync_from_app(&mut self, settings: AppSettings, cx: &mut Context<Self>) {
        self.settings = settings;
        self.language = resolve_language(self.settings.language);
        self.keymap = Keymap::from_overrides(&self.settings.keymap);
        cx.notify();
    }

    fn tr(&self, key: Key) -> SharedString {
        SharedString::from(t(key, self.language))
    }

    fn searching(&self) -> bool {
        !self.search_query.trim().is_empty()
    }

    fn commit_settings(&mut self, cx: &mut Context<Self>) {
        self.settings.keymap = self.keymap.to_overrides();
        self.language = resolve_language(self.settings.language);
        let updated = self.settings.clone();
        let _ = self.app.update(cx, |app, cx| {
            app.apply_settings(updated, cx);
        });
        self.status = t(Key::SettingsSaved, self.language).to_string();
        cx.notify();
    }

    fn start_engine_poll(cx: &mut Context<Self>) {
        if cfg!(test) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let snapshot = this.read_with(cx, |view, _| {
                    (
                        view.settings.voice.effective_url(),
                        view.settings.voice.engine_executable.clone(),
                    )
                });
                let Ok((url, exec)) = snapshot else {
                    break;
                };
                let status = cx
                    .background_executor()
                    .spawn(
                        async move { VoicevoxSupervisor::global().status(&url, exec.as_deref()) },
                    )
                    .await;
                let updated = this.update(cx, |view, cx| {
                    if view.voice_engine_status.as_ref() != Some(&status) {
                        view.voice_engine_status = Some(status);
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor().timer(ENGINE_POLL_INTERVAL).await;
            }
        })
        .detach();
    }

    fn run_engine_action(&mut self, action: EngineAction, cx: &mut Context<Self>) {
        if self.voice_engine_busy {
            return;
        }
        self.voice_engine_busy = true;
        self.voice_engine_error = None;
        let url = self.settings.voice.effective_url();
        let exec = self.settings.voice.engine_executable.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let sup = VoicevoxSupervisor::global();
                    match action {
                        EngineAction::Start => sup.start(&url, exec.as_deref()).map(drop),
                        EngineAction::Restart => sup.restart(&url, exec.as_deref()).map(drop),
                        EngineAction::Stop => sup.stop(&url),
                    }?;
                    if action != EngineAction::Stop {
                        sup.wait_until_ready(&url, VOICEVOX_START_TIMEOUT)?;
                    }
                    Ok::<_, VoicevoxEngineError>(sup.status(&url, exec.as_deref()))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.voice_engine_busy = false;
                match result {
                    Ok(status) => {
                        view.voice_engine_status = Some(status);
                        view.voice_engine_error = None;
                    }
                    Err(err) => {
                        view.voice_engine_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn check_voice_connection(&mut self, cx: &mut Context<Self>) {
        self.apply_voice_url_from_input(cx);
        let url = self.settings.voice.effective_url();
        self.voice_check_message = Some((
            t(Key::SettingsVoiceEngineChecking, self.language).into(),
            false,
        ));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { list_voicevox_speakers(&url) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok((version, speakers)) => {
                        let count = speakers.len();
                        view.voice_speakers = speakers;
                        view.voice_check_message =
                            Some((format!("Connected: v{version} ({count} speakers)"), false));
                    }
                    Err(err) => {
                        view.voice_speakers.clear();
                        view.voice_check_message = Some((err.to_string(), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_voice_url_from_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.voice_url_input.read(cx).text().trim().to_string();
        let next_url = if raw.is_empty() {
            self.settings.voice.backend.default_url().to_string()
        } else {
            raw
        };
        if self.settings.voice.endpoint_url != next_url {
            self.settings.voice.endpoint_url = next_url.clone();
            self.voice_url_input
                .update(cx, |inp, cx| inp.set_text(next_url, cx));
            self.commit_settings(cx);
        }
    }

    fn apply_agent_inputs(&mut self, cx: &mut Context<Self>) {
        for (spec, input) in &self.agent_cli_inputs {
            let val = input.read(cx).text().trim().to_string();
            self.settings.agent.cli_paths.set(spec.key, val);
        }
        self.settings.agent.custom_prompt =
            self.agent_prompt_input.read(cx).text().trim().to_string();
        self.commit_settings(cx);
    }

    fn refresh_mcp_status(&mut self, cx: &mut Context<Self>) {
        self.mcp_outcomes = inspect_mcp_status();
        self.status = t(Key::SettingsAgentMcpRefreshed, self.language).to_string();
        cx.notify();
    }

    fn register_installed_mcp(&mut self, cx: &mut Context<Self>) {
        let binary = find_mcp_binary("montage-mcp");
        let spec = montage_mcp_spec(binary);
        self.mcp_outcomes = setup_external_mcp(McpSetupTarget::ALL, &spec, false, false);
        let registered = self
            .mcp_outcomes
            .iter()
            .filter(|o| {
                matches!(
                    o.outcome,
                    McpSetupStatus::Registered
                        | McpSetupStatus::Updated
                        | McpSetupStatus::AlreadyConfigured
                )
            })
            .count();
        self.status = format!("MCP configured for {registered} agent(s)");
        cx.notify();
    }

    fn pick_file<F>(&mut self, title: &'static str, cx: &mut Context<Self>, on_pick: F)
    where
        F: FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    {
        if self.file_dialog_open {
            return;
        }
        self.file_dialog_open = true;
        cx.spawn(async move |this, cx| {
            let picked = rfd::AsyncFileDialog::new()
                .set_title(title)
                .pick_file()
                .await;
            let _ = this.update(cx, |view, cx| {
                view.file_dialog_open = false;
                if let Some(file) = picked {
                    on_pick(view, file.path().to_path_buf(), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn arm_capture(
        &mut self,
        command: &'static BindableCommand,
        slot: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capturing = Some(CaptureTarget { command, slot });
        window.focus(&self.focus);
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.capturing else {
            return;
        };
        cx.stop_propagation();

        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            self.capturing = None;
            self.status = t(Key::SettingsKeysCaptureCancelled, self.language).to_string();
            cx.notify();
            return;
        }

        let Some(portable) = keystroke_to_portable(&event.keystroke) else {
            return;
        };

        self.capturing = None;
        let ok = if target.slot >= self.keymap.keystrokes(target.command).len() {
            self.keymap.add(target.command, &portable)
        } else {
            self.keymap.set_at(target.command, target.slot, &portable)
        };

        if ok {
            let label = t(target.command.label, self.language);
            let display = format_keystroke_display(&portable);
            let clashes = self.keymap.conflicts(&portable, target.command);
            self.commit_settings(cx);
            self.status = if let Some(other) = clashes.first() {
                format!(
                    "{label}: {display} ({} {})",
                    t(Key::SettingsKeysAlsoBound, self.language),
                    t(other.label, self.language)
                )
            } else {
                format!("{label}: {display}")
            };
        }
        cx.notify();
    }

    fn matches_query(&self, keys: &[Key]) -> bool {
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        keys.iter().any(|&key| {
            t(key, Language::English).to_lowercase().contains(&q)
                || t(key, Language::Japanese).to_lowercase().contains(&q)
        })
    }

    fn render_nav(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let current = (!self.searching()).then_some(self.tab);
        let nav_width = if window.viewport_size().width < px(640.) {
            px(176.)
        } else {
            px(216.)
        };

        let item = |id: &'static str, key: Key, icon: IconName, tab: SettingsTab| {
            ListItem::new(id, self.tr(key))
                .icon(icon)
                .selected(current == Some(tab))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_tab(tab, window, cx);
                }))
        };

        Sidebar::new(Edge::Left)
            .w(nav_width)
            .h_full()
            .p(theme.spacing.sm)
            .gap(theme.spacing.xxs)
            .child(
                div().pb(theme.spacing.sm).child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(theme.shape.radius_sm)
                        .bg(theme.colors.background)
                        .border_1()
                        .border_color(theme.colors.border)
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            Icon::new(IconName::Search)
                                .size(px(14.))
                                .color(theme.colors.text_muted),
                        )
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .child(self.search_input.clone())
                                .when(self.search_query.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .text_color(theme.colors.text_muted)
                                            .child(self.tr(Key::SettingsSearchPlaceholder)),
                                    )
                                }),
                        )
                        .when(!self.search_query.is_empty(), |row| {
                            row.child(
                                Button::icon_only("clear-settings-search", IconName::Close)
                                    .variant(ButtonVariant::Ghost)
                                    .size(ControlSize::Small)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_query.clear();
                                        this.search_input
                                            .update(cx, |inp, cx| inp.set_text("", cx));
                                        cx.notify();
                                    })),
                            )
                        }),
                ),
            )
            .child(item(
                "tab-general",
                Key::SettingsTabGeneral,
                IconName::Settings,
                SettingsTab::General,
            ))
            .child(item(
                "tab-voice",
                Key::SettingsTabVoice,
                IconName::Mic,
                SettingsTab::Voice,
            ))
            .child(item(
                "tab-agent",
                Key::SettingsTabAgent,
                IconName::Sparkles,
                SettingsTab::Agent,
            ))
            .child(item(
                "tab-keys",
                Key::SettingsTabKeys,
                IconName::Keyboard,
                SettingsTab::Keys,
            ))
    }

    fn render_page_header(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.searching() {
            return None;
        }
        let (title, help) = match self.tab {
            SettingsTab::General => (Key::SettingsTabGeneral, Key::SettingsTabGeneralHelp),
            SettingsTab::Voice => (Key::SettingsTabVoice, Key::SettingsTabVoiceHelp),
            SettingsTab::Agent => (Key::SettingsTabAgent, Key::SettingsTabAgentHelp),
            SettingsTab::Keys => (Key::SettingsTabKeys, Key::SettingsTabKeysHelp),
        };
        Some(
            div()
                .pb(cx.theme().spacing.lg)
                .child(SectionHeader::new(self.tr(title)).description(self.tr(help)))
                .into_any_element(),
        )
    }

    fn render_general(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let lang_selected = match self.settings.language {
            None => 0,
            Some(Language::English) => 1,
            Some(Language::Japanese) => 2,
        };
        let theme_selected = match self.settings.appearance {
            ThemeAppearance::Dark => 0,
            ThemeAppearance::Light => 1,
        };

        let ffmpeg_probe = discover_ffmpeg(self.settings.ffmpeg_path.as_deref()).ok();
        let ffmpeg_display = match (&self.settings.ffmpeg_path, &ffmpeg_probe) {
            (Some(custom), _) => custom.display().to_string(),
            (None, Some(found)) => format!(
                "{} ({})",
                found.ffmpeg.display(),
                t(Key::SettingsFfmpegDetected, self.language)
            ),
            (None, None) => t(Key::SettingsFfmpegNotFound, self.language).to_string(),
        };
        let encoder_list = ffmpeg_probe
            .as_ref()
            .map(|paths| {
                let names: Vec<&str> = detect_encoders(paths)
                    .into_iter()
                    .map(|enc| enc.ffmpeg_name())
                    .collect();
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            })
            .unwrap_or_else(|| "—".to_string());

        let interface_group = FormGroup::new(self.tr(Key::SettingsGeneralInterfaceGroup))
            .child(
                FormField::new(self.tr(Key::SettingsLanguage))
                    .description(self.tr(Key::SettingsLanguageHelp))
                    .child(
                        SegmentedControl::new(
                            "settings-lang",
                            [
                                Segment::label(self.tr(Key::SettingsLanguageSystem)),
                                Segment::label("English"),
                                Segment::label("日本語"),
                            ],
                            lang_selected,
                        )
                        .on_select(cx.listener(
                            |this, idx: &usize, _, cx| {
                                this.settings.language = match *idx {
                                    1 => Some(Language::English),
                                    2 => Some(Language::Japanese),
                                    _ => None,
                                };
                                this.commit_settings(cx);
                            },
                        )),
                    ),
            )
            .child(
                FormField::new(self.tr(Key::SettingsAppearance))
                    .description(self.tr(Key::SettingsAppearanceHelp))
                    .child(
                        SegmentedControl::new(
                            "settings-appearance",
                            [
                                Segment::label(self.tr(Key::SettingsThemeDark)),
                                Segment::label(self.tr(Key::SettingsThemeLight)),
                            ],
                            theme_selected,
                        )
                        .on_select(cx.listener(
                            |this, idx: &usize, _, cx| {
                                this.settings.appearance = if *idx == 1 {
                                    ThemeAppearance::Light
                                } else {
                                    ThemeAppearance::Dark
                                };
                                this.commit_settings(cx);
                            },
                        )),
                    ),
            );

        let media_group = FormGroup::new(self.tr(Key::SettingsGeneralMediaGroup)).child(
            FormField::new(self.tr(Key::SettingsFfmpegPath))
                .description(self.tr(Key::SettingsFfmpegHelp))
                .note(format!(
                    "{}: {encoder_list}",
                    t(Key::SettingsFfmpegEncoders, self.language)
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(if ffmpeg_probe.is_some() {
                                    theme.colors.text
                                } else {
                                    theme.colors.text_muted
                                })
                                .child(ffmpeg_display),
                        )
                        .child(
                            Button::new("ffmpeg-choose", self.tr(Key::SettingsChoose))
                                .variant(ButtonVariant::Secondary)
                                .size(ControlSize::Small)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pick_file(
                                        "Select ffmpeg executable",
                                        cx,
                                        |this, path, cx| {
                                            this.settings.ffmpeg_path = Some(path);
                                            this.commit_settings(cx);
                                        },
                                    );
                                })),
                        )
                        .when(self.settings.ffmpeg_path.is_some(), |row| {
                            row.child(
                                Button::new("ffmpeg-clear", self.tr(Key::SettingsClear))
                                    .variant(ButtonVariant::Ghost)
                                    .size(ControlSize::Small)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings.ffmpeg_path = None;
                                        this.commit_settings(cx);
                                    })),
                            )
                        }),
                ),
        );

        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.xl)
            .child(interface_group)
            .child(media_group)
            .into_any_element()
    }

    fn render_voice(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let preset_idx = VoiceBackendKind::ALL
            .iter()
            .position(|k| *k == self.settings.voice.backend)
            .unwrap_or(0);

        let preset_segments: Vec<Segment> = VoiceBackendKind::ALL
            .into_iter()
            .map(|kind| Segment::label(kind.display_name()))
            .collect();
        let preset_control =
            SegmentedControl::new("voice-backend-preset", preset_segments, preset_idx).on_select(
                cx.listener(|this, idx: &usize, _, cx| {
                    if let Some(&kind) = VoiceBackendKind::ALL.get(*idx) {
                        this.settings.voice.backend = kind;
                        if kind != VoiceBackendKind::Custom {
                            let url = kind.default_url().to_string();
                            this.settings.voice.endpoint_url = url.clone();
                            this.voice_url_input
                                .update(cx, |inp, cx| inp.set_text(url, cx));
                        }
                        this.commit_settings(cx);
                    }
                }),
            );

        let url_row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(theme.shape.radius_sm)
                    .bg(theme.colors.background)
                    .border_1()
                    .border_color(theme.colors.border)
                    .child(self.voice_url_input.clone()),
            )
            .child(
                Button::new("voice-url-apply", self.tr(Key::SettingsApply))
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.apply_voice_url_from_input(cx))),
            )
            .child(
                Button::new("voice-check", self.tr(Key::SettingsVoiceCheck))
                    .variant(ButtonVariant::Primary)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.check_voice_connection(cx))),
            );

        let mut backend_group = FormGroup::new(self.tr(Key::SettingsVoiceBackendGroup))
            .child(
                FormField::new(self.tr(Key::SettingsVoicePreset))
                    .description(self.tr(Key::SettingsVoicePresetHelp))
                    .child(preset_control),
            )
            .child(
                FormField::new(self.tr(Key::SettingsVoiceUrl))
                    .description(self.tr(Key::SettingsVoiceUrlHelp))
                    .child(url_row),
            );

        if let Some((msg, is_err)) = &self.voice_check_message {
            backend_group = backend_group.child(
                div()
                    .text_xs()
                    .text_color(if *is_err {
                        theme.colors.danger
                    } else {
                        theme.colors.success
                    })
                    .child(msg.clone()),
            );
        }

        if !self.voice_speakers.is_empty() {
            let mut chips = div().flex().flex_wrap().gap(px(6.));
            for sp in self.voice_speakers.iter().take(16) {
                let first_id = sp.styles.first().map(|s| s.id).unwrap_or(0);
                chips = chips.child(
                    div()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(theme.shape.radius_sm)
                        .bg(theme.colors.background)
                        .border_1()
                        .border_color(theme.colors.border)
                        .text_xs()
                        .text_color(theme.colors.text)
                        .child(format!("{} (#{})", sp.name, first_id)),
                );
            }
            backend_group = backend_group
                .child(FormField::new(self.tr(Key::SettingsVoiceSpeakers)).child(chips));
        }

        // Local Engine Supervisor section
        let status = self.voice_engine_status.as_ref();
        let controls = engine_controls(status.map(|s| &s.state), self.voice_engine_busy);
        let state_text = match status.map(|s| &s.state) {
            Some(VoicevoxEngineState::Starting { pid }) => format!("Starting (PID {pid})..."),
            _ if self.voice_engine_busy => {
                t(Key::SettingsVoiceEngineChecking, self.language).to_string()
            }
            None => t(Key::SettingsVoiceEngineChecking, self.language).to_string(),
            Some(VoicevoxEngineState::Stopped) => {
                t(Key::SettingsVoiceEngineStopped, self.language).to_string()
            }
            Some(VoicevoxEngineState::Running {
                version,
                pid: Some(pid),
            }) => format!("Running v{version} (PID {pid})"),
            Some(VoicevoxEngineState::Running { version, pid: None }) => {
                format!("Running v{version} (external process)")
            }
        };

        let resolved_exec = status.and_then(|s| s.executable.as_deref()).or(self
            .settings
            .voice
            .engine_executable
            .as_deref());
        let exec_text = match resolved_exec {
            Some(p) if self.settings.voice.engine_executable.is_some() => p.display().to_string(),
            Some(p) => format!(
                "{} ({})",
                p.display(),
                t(Key::SettingsVoiceEngineDetected, self.language)
            ),
            None => t(Key::SettingsVoiceEngineNotFound, self.language).to_string(),
        };

        let engine_path_row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(if resolved_exec.is_some() {
                        theme.colors.text
                    } else {
                        theme.colors.text_muted
                    })
                    .child(exec_text),
            )
            .child(
                Button::new("vv-exec-choose", self.tr(Key::SettingsChoose))
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pick_file(
                            "Select VOICEVOX Engine executable",
                            cx,
                            |this, path, cx| {
                                this.settings.voice.engine_executable = Some(path);
                                this.commit_settings(cx);
                            },
                        );
                    })),
            )
            .when(self.settings.voice.engine_executable.is_some(), |row| {
                row.child(
                    Button::new("vv-exec-clear", self.tr(Key::SettingsClear))
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.settings.voice.engine_executable = None;
                            this.commit_settings(cx);
                        })),
                )
            });

        let engine_btns = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .child(
                Button::new("vv-start", self.tr(Key::SettingsVoiceEngineStart))
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Small)
                    .disabled(!controls.start)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_engine_action(EngineAction::Start, cx);
                    })),
            )
            .child(
                Button::new("vv-stop", self.tr(Key::SettingsVoiceEngineStop))
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Small)
                    .disabled(!controls.stop)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_engine_action(EngineAction::Stop, cx);
                    })),
            )
            .child(
                Button::new("vv-restart", self.tr(Key::SettingsVoiceEngineRestart))
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Small)
                    .disabled(!controls.restart)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_engine_action(EngineAction::Restart, cx);
                    })),
            );

        let mut engine_field = FormField::new(self.tr(Key::SettingsVoiceEnginePath))
            .description(self.tr(Key::SettingsVoiceEngineHelp))
            .note(state_text)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .min_w_0()
                    .child(engine_path_row)
                    .child(engine_btns),
            );
        if let Some(err) = &self.voice_engine_error {
            engine_field = engine_field.error(err.clone());
        }

        let auto_start_field = FormField::new(self.tr(Key::SettingsVoiceStartWhenNeeded))
            .description(self.tr(Key::SettingsVoiceStartWhenNeededHelp))
            .beside()
            .child(
                Switch::new("vv-auto-start", self.settings.voice.start_when_needed).on_change(
                    cx.listener(|this, on: &bool, _, cx| {
                        this.settings.voice.start_when_needed = *on;
                        this.commit_settings(cx);
                    }),
                ),
            );

        let engine_group = FormGroup::new(self.tr(Key::SettingsVoiceEngineGroup))
            .child(engine_field)
            .child(auto_start_field);

        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.xl)
            .child(backend_group)
            .child(engine_group)
            .into_any_element()
    }

    fn render_agent(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();

        // 1. Live MCP Integration status + one-click setup
        let mut mcp_rows = div().w_full().min_w_0().flex().flex_col().gap(px(8.));
        for outcome in &self.mcp_outcomes {
            let (badge_key, tone) = match &outcome.outcome {
                McpSetupStatus::Registered => {
                    (Key::SettingsAgentMcpStatusRegistered, Tone::Success)
                }
                McpSetupStatus::Updated => (Key::SettingsAgentMcpStatusUpdated, Tone::Success),
                McpSetupStatus::AlreadyConfigured => {
                    (Key::SettingsAgentMcpStatusConfigured, Tone::Success)
                }
                McpSetupStatus::Missing => (Key::SettingsAgentMcpStatusMissing, Tone::Warning),
                McpSetupStatus::NeedsUpdate { .. } => {
                    (Key::SettingsAgentMcpStatusNeedsUpdate, Tone::Warning)
                }
                McpSetupStatus::SkippedNotInstalled => {
                    (Key::SettingsAgentMcpStatusNotInstalled, Tone::Neutral)
                }
                McpSetupStatus::Failed { .. } => (Key::SettingsAgentMcpStatusFailed, Tone::Danger),
            };
            let (badge_color, badge_bg) = match tone {
                Tone::Success => (theme.colors.success, theme.colors.success_wash),
                Tone::Warning => (theme.colors.warning, theme.colors.warning_wash),
                Tone::Danger => (theme.colors.danger, theme.colors.danger_wash),
                _ => (theme.colors.text_muted, theme.colors.background),
            };
            let path_hint = outcome
                .config_path
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();

            mcp_rows = mcp_rows.child(
                Card::new().child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(px(12.))
                        .py(px(8.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .font_weight(theme.typography.label_weight)
                                        .text_color(theme.colors.text)
                                        .child(outcome.target.display_name()),
                                )
                                .when(!path_hint.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_xs()
                                            .text_color(theme.colors.text_muted)
                                            .child(path_hint),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(theme.shape.radius_sm)
                                .bg(badge_bg)
                                .text_xs()
                                .font_weight(theme.typography.label_weight)
                                .text_color(badge_color)
                                .child(self.tr(badge_key)),
                        ),
                ),
            );
        }

        let mcp_actions = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .child(
                Button::new("mcp-setup-all", self.tr(Key::SettingsAgentMcpSetupAll))
                    .variant(ButtonVariant::Primary)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.register_installed_mcp(cx))),
            )
            .child(
                Button::new("mcp-refresh", self.tr(Key::SettingsAgentMcpRefresh))
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_mcp_status(cx))),
            );

        let mcp_group = FormGroup::new(self.tr(Key::SettingsAgentMcpGroup))
            .description(self.tr(Key::SettingsAgentMcpHelp))
            .child(mcp_actions)
            .child(mcp_rows);

        // 2. External CLI Path overrides (data-driven from CLI_PATH_SPECS)
        let mut cli_group = FormGroup::new(self.tr(Key::SettingsAgentCliGroup))
            .description(self.tr(Key::SettingsAgentCliHelp));
        for (idx, (spec, input)) in self.agent_cli_inputs.iter().enumerate() {
            let key = spec.key;
            let label = spec.label;
            let has_value = !self.settings.agent.cli_paths.get(key).is_empty();
            cli_group = cli_group.child(
                FormField::new(label)
                    .description(format!(
                        "{}: {}",
                        t(Key::SettingsAgentCliDefaultBinary, self.language),
                        spec.executable_hint
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(8.))
                                    .py(px(5.))
                                    .rounded(theme.shape.radius_sm)
                                    .bg(theme.colors.background)
                                    .border_1()
                                    .border_color(theme.colors.border)
                                    .child(input.clone()),
                            )
                            .child(
                                Button::new(("cli-pick", idx), self.tr(Key::SettingsChoose))
                                    .variant(ButtonVariant::Secondary)
                                    .size(ControlSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_file(label, cx, move |this, path, cx| {
                                            let s = path.display().to_string();
                                            this.settings.agent.cli_paths.set(key, s.clone());
                                            if let Some((_, inp)) = this.agent_cli_inputs.get(idx) {
                                                inp.update(cx, |i, cx| i.set_text(s, cx));
                                            }
                                            this.commit_settings(cx);
                                        });
                                    })),
                            )
                            .when(has_value, |row| {
                                row.child(
                                    Button::new(("cli-clear", idx), self.tr(Key::SettingsClear))
                                        .variant(ButtonVariant::Ghost)
                                        .size(ControlSize::Small)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.settings.agent.cli_paths.clear(key);
                                            if let Some((_, inp)) = this.agent_cli_inputs.get(idx) {
                                                inp.update(cx, |i, cx| i.set_text("", cx));
                                            }
                                            this.commit_settings(cx);
                                        })),
                                )
                            }),
                    ),
            );
        }

        // 3. Launch behavior (reasoning effort + custom prompt)
        let effort_selected = match self.settings.agent.reasoning_effort {
            ReasoningEffort::Default => 0,
            ReasoningEffort::Low | ReasoningEffort::None | ReasoningEffort::Minimal => 1,
            ReasoningEffort::Medium => 2,
            ReasoningEffort::High | ReasoningEffort::Xhigh | ReasoningEffort::Max => 3,
        };

        let behavior_group = FormGroup::new(self.tr(Key::SettingsAgentBehaviorGroup))
            .child(
                FormField::new(self.tr(Key::SettingsAgentEffort))
                    .description(self.tr(Key::SettingsAgentEffortHelp))
                    .child(
                        SegmentedControl::new(
                            "agent-effort",
                            [
                                Segment::label(self.tr(Key::SettingsAgentEffortDefault)),
                                Segment::label(self.tr(Key::SettingsAgentEffortLow)),
                                Segment::label(self.tr(Key::SettingsAgentEffortMedium)),
                                Segment::label(self.tr(Key::SettingsAgentEffortHigh)),
                            ],
                            effort_selected,
                        )
                        .on_select(cx.listener(
                            |this, idx: &usize, _, cx| {
                                this.settings.agent.reasoning_effort = match *idx {
                                    0 => ReasoningEffort::Default,
                                    1 => ReasoningEffort::Low,
                                    3 => ReasoningEffort::High,
                                    _ => ReasoningEffort::Medium,
                                };
                                this.commit_settings(cx);
                            },
                        )),
                    ),
            )
            .child(
                FormField::new(self.tr(Key::SettingsAgentPrompt))
                    .description(self.tr(Key::SettingsAgentPromptHelp))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(8.))
                                    .py(px(6.))
                                    .rounded(theme.shape.radius_sm)
                                    .bg(theme.colors.background)
                                    .border_1()
                                    .border_color(theme.colors.border)
                                    .child(self.agent_prompt_input.clone()),
                            )
                            .child(
                                Button::new("agent-apply", self.tr(Key::SettingsApply))
                                    .variant(ButtonVariant::Secondary)
                                    .size(ControlSize::Small)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apply_agent_inputs(cx);
                                    })),
                            ),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.xl)
            .child(mcp_group)
            .child(cli_group)
            .child(behavior_group)
            .into_any_element()
    }

    fn filtered_commands(&self) -> Vec<&'static BindableCommand> {
        BINDABLE_COMMANDS
            .iter()
            .filter(|cmd| self.matches_query(&[cmd.group, cmd.label]))
            .collect()
    }

    fn render_keys(&self, cx: &mut Context<Self>) -> AnyElement {
        let commands = self.filtered_commands();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut current_group: Option<Key> = None;

        for cmd in commands {
            if current_group != Some(cmd.group) {
                current_group = Some(cmd.group);
                rows.push(self.render_key_group_header(cmd.group, cx));
            }
            rows.push(self.render_key_row(cmd, cx));
        }

        if rows.is_empty() {
            rows.push(
                Label::new(self.tr(Key::SettingsNothingMatches))
                    .size(TextSize::Small)
                    .color(TextColor::Muted)
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(rows)
            .child(
                div().flex().justify_end().pt(px(16.)).child(
                    Button::new("keys-reset-all", self.tr(Key::SettingsRestoreDefaults))
                        .variant(ButtonVariant::Secondary)
                        .size(ControlSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.keymap.reset();
                            this.capturing = None;
                            this.commit_settings(cx);
                            this.status =
                                t(Key::SettingsKeysBindingsRestored, this.language).to_string();
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_key_group_header(&self, group: Key, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let changed = BINDABLE_COMMANDS
            .iter()
            .any(|cmd| cmd.group == group && self.keymap.is_overridden(cmd));

        div()
            .pt(px(12.))
            .pb(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .text_size(theme.typography.size_md)
                    .font_weight(theme.typography.heading_weight)
                    .text_color(theme.colors.text)
                    .child(self.tr(group)),
            )
            .when(changed, |row| {
                row.child(
                    Button::new(("reset-group", group as usize), self.tr(Key::SettingsReset))
                        .variant(ButtonVariant::Ghost)
                        .size(ControlSize::Small)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.keymap.reset_group(group);
                            this.capturing = None;
                            this.commit_settings(cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn render_key_row(
        &self,
        command: &'static BindableCommand,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let id = command.id;
        let raw_keys = self.keymap.keystrokes(command);
        let displays = self.keymap.displays(command);
        let overridden = self.keymap.is_overridden(command);
        let unbound = self.keymap.is_unbound(command);

        let clashes: Vec<&'static str> = raw_keys
            .iter()
            .flat_map(|k| self.keymap.conflicts(k, command))
            .map(|other| t(other.label, self.language))
            .collect();

        let mut chips = div().flex().items_center().gap(px(4.));
        for (slot, display) in displays.iter().enumerate() {
            let armed = self.capturing == Some(CaptureTarget { command, slot });
            chips = chips.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        Button::new(
                            SharedString::from(format!("bind:{id}:{slot}")),
                            if armed {
                                self.tr(Key::SettingsKeysPressKey)
                            } else {
                                SharedString::from(display.clone())
                            },
                        )
                        .variant(if armed {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Secondary
                        })
                        .size(ControlSize::Small)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.arm_capture(command, slot, window, cx);
                            },
                        )),
                    )
                    .when(displays.len() > 1, |el| {
                        el.child(
                            Button::icon_only(
                                SharedString::from(format!("drop:{id}:{slot}")),
                                IconName::Close,
                            )
                            .variant(ButtonVariant::Ghost)
                            .size(ControlSize::Small)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.keymap.remove_at(command, slot);
                                    this.capturing = None;
                                    this.commit_settings(cx);
                                },
                            )),
                        )
                    }),
            );
        }

        let adding = self.capturing
            == Some(CaptureTarget {
                command,
                slot: raw_keys.len(),
            });

        if raw_keys.is_empty() && !adding {
            chips = chips.child(
                Button::new(
                    SharedString::from(format!("bind:{id}:0")),
                    self.tr(Key::SettingsKeysUnbound),
                )
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Small)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.arm_capture(command, 0, window, cx);
                })),
            );
        }

        if adding {
            chips = chips.child(
                Button::new(
                    SharedString::from(format!("bind-new:{id}")),
                    self.tr(Key::SettingsKeysPressKey),
                )
                .variant(ButtonVariant::Primary)
                .size(ControlSize::Small),
            );
        }

        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(30.))
            .py(px(2.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.colors.text)
                    .child(self.tr(command.label)),
            )
            .when(!clashes.is_empty(), |row| {
                row.child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.warning)
                        .child(format!(
                            "{}: {}",
                            t(Key::SettingsKeysAlsoBound, self.language),
                            clashes.join(", ")
                        )),
                )
            })
            .child(chips)
            .child(
                Button::icon_only(SharedString::from(format!("add:{id}")), IconName::Plus)
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let slot = this.keymap.keystrokes(command).len();
                        this.arm_capture(command, slot, window, cx);
                    })),
            )
            .when(!unbound, |row| {
                row.child(
                    Button::new(
                        SharedString::from(format!("unbind:{id}")),
                        self.tr(Key::SettingsClear),
                    )
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.keymap.unbind(command);
                        this.capturing = None;
                        this.commit_settings(cx);
                    })),
                )
            })
            .when(overridden, |row| {
                row.child(
                    Button::new(
                        SharedString::from(format!("reset:{id}")),
                        self.tr(Key::SettingsReset),
                    )
                    .variant(ButtonVariant::Ghost)
                    .size(ControlSize::Small)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.keymap.clear(command);
                        this.capturing = None;
                        this.commit_settings(cx);
                    })),
                )
            })
            .into_any_element()
    }

    fn render_search_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut sections: Vec<AnyElement> = Vec::new();

        if self.matches_query(&[
            Key::SettingsTabGeneral,
            Key::SettingsLanguage,
            Key::SettingsAppearance,
            Key::SettingsFfmpegPath,
        ]) {
            sections.push(self.render_general(cx));
        }

        if self.matches_query(&[
            Key::SettingsTabVoice,
            Key::SettingsVoicePreset,
            Key::SettingsVoiceUrl,
            Key::SettingsVoiceEnginePath,
            Key::SettingsVoiceStartWhenNeeded,
        ]) {
            sections.push(self.render_voice(cx));
        }

        if self.matches_query(&[
            Key::SettingsTabAgent,
            Key::SettingsAgentMcpGroup,
            Key::SettingsAgentCliGroup,
            Key::SettingsAgentEffort,
            Key::SettingsAgentPrompt,
        ]) {
            sections.push(self.render_agent(cx));
        }

        if !self.filtered_commands().is_empty() {
            sections.push(self.render_keys(cx));
        }

        if sections.is_empty() {
            return Label::new(self.tr(Key::SettingsNothingMatches))
                .size(TextSize::Small)
                .color(TextColor::Muted)
                .into_any_element();
        }

        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.xl)
            .children(sections)
            .into_any_element()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let title_str = self.tr(Key::SettingsTitle);
        if window.window_title() != title_str.as_ref() {
            window.set_window_title(title_str.as_ref());
        }

        let title_bar = TitleBar::new().title(title_str);
        let page_header = self.render_page_header(cx);
        let body = if self.searching() {
            self.render_search_results(cx)
        } else {
            match self.tab {
                SettingsTab::General => self.render_general(cx),
                SettingsTab::Voice => self.render_voice(cx),
                SettingsTab::Agent => self.render_agent(cx),
                SettingsTab::Keys => self.render_keys(cx),
            }
        };

        let status_bar = StatusBar::new().message(self.status.clone());

        div()
            .id("settings-key-scope")
            .size_full()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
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
                            .id("settings-root")
                            .size_full()
                            .flex()
                            .flex_col()
                            .child(title_bar)
                            // Keep `track_focus` off `TitleBar`'s ancestors so native window
                            // dragging and double-click maximize are not prevented on Windows.
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .flex_row()
                                    .track_focus(&self.focus)
                                    .child(self.render_nav(window, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .bg(theme.colors.surface)
                                            .child(
                                                div()
                                                    .id("settings-body")
                                                    .flex_1()
                                                    .min_h_0()
                                                    .overflow_y_scroll()
                                                    .track_scroll(&self.body_scroll)
                                                    .px(theme.spacing.xl)
                                                    .py(theme.spacing.lg)
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .max_w(theme.density.form_width)
                                                            .flex()
                                                            .flex_col()
                                                            .children(page_header)
                                                            .child(body),
                                                    ),
                                            )
                                            .child(status_bar),
                                    ),
                            ),
                    ),
            )
    }
}

fn resolve_language(pref: Option<Language>) -> Language {
    pref.unwrap_or_else(Language::from_system)
}

fn inspect_mcp_status() -> Vec<McpSetupOutcome> {
    let binary = find_mcp_binary("montage-mcp");
    let spec = montage_mcp_spec(binary);
    setup_external_mcp(McpSetupTarget::ALL, &spec, true, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_controls_only_allow_stop_and_restart_for_managed_process() {
        assert_eq!(
            engine_controls(Some(&VoicevoxEngineState::Stopped), false),
            EngineControls {
                start: true,
                stop: false,
                restart: false,
            }
        );
        assert_eq!(
            engine_controls(
                Some(&VoicevoxEngineState::Running {
                    version: "0.27.0".into(),
                    pid: None,
                }),
                false,
            ),
            EngineControls {
                start: false,
                stop: false,
                restart: false,
            }
        );
        assert_eq!(
            engine_controls(
                Some(&VoicevoxEngineState::Running {
                    version: "0.27.0".into(),
                    pid: Some(4321),
                }),
                false,
            ),
            EngineControls {
                start: false,
                stop: true,
                restart: true,
            }
        );
        assert_eq!(
            engine_controls(Some(&VoicevoxEngineState::Stopped), true),
            EngineControls {
                start: false,
                stop: false,
                restart: false,
            }
        );
    }
}
