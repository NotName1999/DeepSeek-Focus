mod intro;
mod media;

use anyhow::Result;
use db::kvp::GlobalKeyValueStore;
use gpui::{
    Bounds, Entity, EventEmitter, Global, Hsla, KeystrokeEvent, MouseButton, ObjectFit,
    PathPromptOptions, Render, RenderImage, StyledImage, Task, actions, canvas, img, rgb, rgba,
};
use media::{Playback, Slot, Sound};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use theme::{Appearance, GlobalTheme, Theme};
use ui::prelude::*;
use util::ResultExt;

const SETTINGS_KEY: &str = "video_skin.v1";
const PRESETS: [(&str, u8, u8); 3] = [("Focus", 85, 50), ("Balanced", 20, 14), ("Clear", 0, 0)];

actions!(video_skin, [ToggleControls]);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    background: bool,
    motion: bool,
    intro: bool,
    sound: bool,
    tail_fade: bool,
    intro_file: Option<PathBuf>,
    background_file: Option<PathBuf>,
    speed: f64,
    surface: u8,
    veil: u8,
    panel: u8,
    agent: Option<u8>,
    editor: Option<u8>,
    sidebar: Option<u8>,
    terminal: Option<u8>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            background: true,
            motion: false,
            intro: true,
            sound: true,
            tail_fade: false,
            intro_file: None,
            background_file: None,
            speed: 1.,
            surface: 85,
            veil: 50,
            panel: 100,
            agent: Some(20),
            editor: None,
            sidebar: None,
            terminal: None,
        }
    }
}

impl Global for Preferences {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Region {
    Agent,
    Editor,
    Sidebar,
    Terminal,
}

impl Region {
    fn value(self, settings: &Preferences) -> Option<u8> {
        match self {
            Self::Agent => settings.agent,
            Self::Editor => settings.editor,
            Self::Sidebar => settings.sidebar,
            Self::Terminal => settings.terminal,
        }
    }

    fn set(self, settings: &mut Preferences, value: Option<u8>) {
        match self {
            Self::Agent => settings.agent = value,
            Self::Editor => settings.editor = value,
            Self::Sidebar => settings.sidebar = value,
            Self::Terminal => settings.terminal = value,
        }
    }
}

impl Preferences {
    fn load() -> Result<Self> {
        let saved = GlobalKeyValueStore::global().read_kvp(SETTINGS_KEY)?;
        Ok(saved
            .map(|json| serde_json::from_str(&json))
            .transpose()?
            .unwrap_or_default())
    }

    fn opacity(&self, region: Region, light: bool) -> f32 {
        region
            .value(self)
            .unwrap_or(self.surface.saturating_add(if light { 40 } else { 0 }))
            .min(100) as f32
            / 100.
    }

    fn mask(&self, light: bool) -> f32 {
        self.veil.min(92) as f32 / 100. * if light { 0.7 } else { 1. }
    }

    fn tint(&self, region: Region, light: bool) -> Hsla {
        let color = if light {
            0xffffff
        } else if region == Region::Sidebar {
            0x1b1b1c
        } else {
            0x151517
        };
        Hsla::from(rgb(color)).opacity(self.opacity(region, light))
    }

    fn themed(&self, source: &Arc<Theme>) -> Arc<Theme> {
        if !self.background {
            return source.clone();
        }
        let mut theme = source.as_ref().clone();
        let light = theme.appearance == Appearance::Light;
        let colors = &mut theme.styles.colors;
        let panel = self.panel.min(100) as f32 / 100.;
        let chrome = Hsla::from(rgb(if light { 0xf6f8fc } else { 0x0b1220 }))
            .opacity(0.32 + self.opacity(Region::Sidebar, light) * 0.68);
        colors.background = self.tint(Region::Sidebar, light);
        colors.panel_background = gpui::transparent_black();
        colors.editor_background = self.tint(Region::Editor, light);
        colors.editor_gutter_background = colors.editor_background;
        colors.terminal_background = self.tint(Region::Terminal, light);
        colors.title_bar_background = chrome;
        colors.title_bar_inactive_background = chrome;
        colors.status_bar_background = chrome;
        colors.toolbar_background = chrome.opacity(0.62);
        colors.tab_bar_background = chrome.opacity(0.62);
        colors.tab_active_background = chrome;
        colors.tab_inactive_background = gpui::transparent_black();
        colors.elevated_surface_background.a = panel;
        colors.surface_background.a = panel;
        colors.border = Hsla::from(rgb(if light { 0x425477 } else { 0xb4d6ff })).opacity(0.18);
        colors.border_variant = colors.border.opacity(0.65);
        if !light {
            let accent = Hsla::from(rgb(0x88c9ff));
            colors.surface_background = Hsla::from(rgb(0x111d2d)).opacity(panel);
            colors.elevated_surface_background = Hsla::from(rgb(0x162336)).opacity(panel);
            colors.element_background = Hsla::from(rgb(0x243348)).opacity(0.78);
            colors.element_hover = accent.opacity(0.12);
            colors.element_active = accent.opacity(0.22);
            colors.element_selected = accent.opacity(0.17);
            colors.ghost_element_hover = colors.element_hover;
            colors.ghost_element_active = colors.element_active;
            colors.ghost_element_selected = colors.element_selected;
            colors.drop_target_background = accent.opacity(0.13);
            colors.drop_target_border = accent.opacity(0.5);
            colors.border_selected = accent.opacity(0.5);
            colors.text_placeholder = rgb(0x95abc2).into();
            colors.icon_placeholder = colors.text_placeholder;
            colors.text = rgb(0xe6eef8).into();
            colors.text_muted = rgb(0xb8cade).into();
            colors.text_accent = rgb(0x9fdcff).into();
            colors.icon = colors.text;
            colors.icon_muted = colors.text_muted;
            colors.icon_accent = colors.text_accent;
            colors.border_focused = rgb(0x7fc0ff).into();
        }
        Arc::new(theme)
    }
}

struct SkinState {
    original: Arc<Theme>,
    applied: Arc<Theme>,
    first_window: bool,
    error: Option<String>,
    save: Option<Task<()>>,
}

impl Global for SkinState {}

pub fn init(cx: &mut App) {
    ui::wheel::enable(cx);
    let (preferences, error) = match Preferences::load() {
        Ok(settings) => (settings, None),
        Err(error) => (
            Preferences::default(),
            Some(format!("Could not read appearance: {error}")),
        ),
    };
    let original = cx.theme().clone();
    let applied = preferences.themed(&original);
    cx.set_global(preferences);
    cx.set_global(SkinState {
        original,
        applied: applied.clone(),
        first_window: true,
        error,
        save: None,
    });
    GlobalTheme::update_theme(cx, applied);
    cx.observe_global::<GlobalTheme>(|cx| {
        let theme = cx.theme().clone();
        if !Arc::ptr_eq(&theme, &cx.global::<SkinState>().applied) {
            cx.global_mut::<SkinState>().original = theme;
            apply_palette(cx);
        }
    })
    .detach();
}

fn apply_palette(cx: &mut App) {
    let applied = cx
        .global::<Preferences>()
        .themed(&cx.global::<SkinState>().original);
    cx.global_mut::<SkinState>().applied = applied.clone();
    GlobalTheme::update_theme(cx, applied);
    cx.refresh_windows();
}

fn change(cx: &mut App, edit: impl FnOnce(&mut Preferences)) {
    let mut settings = cx.global::<Preferences>().clone();
    edit(&mut settings);
    if &settings == cx.global::<Preferences>() {
        return;
    }
    cx.set_global(settings.clone());
    apply_palette(cx);
    let save = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(200))
            .await;
        let result: Result<()> = async {
            let json = serde_json::to_string(&settings)?;
            GlobalKeyValueStore::global()
                .write_kvp(SETTINGS_KEY.into(), json)
                .await?;
            Ok(())
        }
        .await;
        cx.update(|cx| {
            cx.global_mut::<SkinState>().error = result
                .err()
                .map(|error| format!("Could not save appearance: {error}"));
            cx.refresh_windows();
        });
    });
    cx.global_mut::<SkinState>().save = Some(save);
}

pub fn installed(cx: &App) -> bool {
    cx.has_global::<Preferences>()
}

#[cfg(any(test, feature = "test-support"))]
pub fn use_test_preferences(cx: &mut App) {
    ui::wheel::enable(cx);
    cx.set_global(Preferences::default());
}

pub fn active(cx: &App) -> bool {
    cx.try_global::<Preferences>()
        .is_some_and(|settings| settings.background)
}

pub(crate) fn surface(region: Region, cx: &App) -> Hsla {
    if active(cx) {
        cx.global::<Preferences>()
            .tint(region, cx.theme().appearance == Appearance::Light)
    } else {
        cx.theme().colors().panel_background
    }
}

pub(crate) const PROJECT_PANEL_NAME: &str = "Project Panel";
const RAIL_ICON: Pixels = px(32.);
const BACKGROUND_ICON: Pixels = px(26.);
pub(crate) const STATUS_BAR_REM: Pixels = px(22.);

pub fn control_size(viewport: gpui::Size<Pixels>, base: Pixels) -> Pixels {
    let scale = (viewport.width / px(1320.) + viewport.height / px(800.)) / 2.;
    (base * scale.clamp(0.875, 1.25)).round()
}

pub(crate) fn use_status_bar_button(window: &Window, cx: &App) -> bool {
    use settings::Settings as _;

    installed(cx)
        && window.viewport_size().width < px(1000.)
        && crate::StatusBarSettings::get_global(cx).show
}

pub(crate) fn rail(workspace: &crate::Workspace, window: &Window, cx: &App) -> impl IntoElement {
    use settings::Settings as _;

    let icon_size = control_size(window.viewport_size(), RAIL_ICON);
    let button_size = icon_size + px(14.);
    let button = |name: &'static str, label: &'static str, icon, panel_name: Option<&str>| {
        // Search and terminal depend on workspace, so resolve their registered actions here.
        let action = cx.build_action(name, None).log_err()?;
        let shortcut = action.boxed_clone();
        let dock = panel_name.and_then(|panel_name| {
            workspace.all_docks().into_iter().find_map(|dock| {
                let dock = dock.read(cx);
                let index = dock.panel_index_for_persistent_name(panel_name, cx)?;
                Some((dock, index))
            })
        });
        let selected = dock.is_some_and(|(dock, index)| {
            dock.is_open() && dock.active_panel_index() == Some(index)
        });
        let target = dock.map(|(dock, _)| dock.panel_button_focus_handle(window, cx));
        Some(
            h_flex()
                .id(name)
                .debug_selector(|| name.into())
                .aria_label(label)
                .size(button_size)
                .flex_shrink_0()
                .justify_center()
                .rounded(px(11.))
                .cursor_pointer()
                .when(selected, |this| {
                    this.bg(cx.theme().colors().element_selected.opacity(0.68))
                })
                .hover(|this| this.bg(cx.theme().colors().element_hover))
                .child(
                    Icon::new(icon)
                        .size(IconSize::Custom(rems(icon_size / window.rem_size())))
                        .color(if selected {
                            Color::Accent
                        } else {
                            Color::Default
                        }),
                )
                .tooltip(move |_, cx| ui::Tooltip::for_action(label, shortcut.as_ref(), cx))
                .on_click(move |_, window, cx| {
                    // Between clicks the focused panel may have left the frame. Its dock stays mounted.
                    if let Some(target) = &target {
                        target.dispatch_action(action.as_ref(), window, cx);
                    } else {
                        window.dispatch_action(action.boxed_clone(), cx);
                    }
                }),
        )
    };
    v_flex()
        .w(button_size + px(14.))
        .flex_shrink_0()
        .py_2()
        .gap_1p5()
        .items_center()
        .border_r_1()
        .border_color(cx.theme().colors().border)
        .bg(surface(Region::Sidebar, cx))
        .when(
            agent_settings::AgentSettings::get_global(cx).enabled(cx),
            |this| {
                this.children(button(
                    "agent::ToggleFocus",
                    "DeepSeek Agent",
                    IconName::AiDeepSeek,
                    Some("AgentPanel"),
                ))
            },
        )
        .children(button(
            "project_panel::ToggleFocus",
            "Explorer",
            IconName::Folder,
            Some(PROJECT_PANEL_NAME),
        ))
        .children(button(
            "project_search::ToggleFocus",
            "Search project",
            IconName::MagnifyingGlass,
            None,
        ))
        .children(button(
            "terminal_panel::Toggle",
            "Terminal",
            IconName::Terminal,
            Some("TerminalPanel"),
        ))
        .child(div().flex_1())
        .children(button(
            "zed::OpenSettings",
            "Settings",
            IconName::Settings,
            None,
        ))
}

struct PlaybackError(String);

pub(crate) struct Layer {
    slot: Slot,
    image: Option<Arc<RenderImage>>,
    outgoing: Option<Arc<RenderImage>>,
    splash: Option<intro::Splash>,
    started: Option<Instant>,
    duration: Option<Duration>,
    revealing: bool,
    sound: Option<Sound>,
    fade: Option<(Instant, Duration)>,
    transition: Option<Task<()>>,
    finished: bool,
    task: Option<Task<()>>,
}

impl EventEmitter<PlaybackError> for Layer {}

impl Layer {
    fn new(slot: Slot, show_intro: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release_in(window, |this, window, _| this.release_images(window))
            .detach();
        let mut layer = Self {
            slot,
            image: None,
            outgoing: None,
            splash: None,
            started: None,
            duration: None,
            revealing: false,
            sound: None,
            fade: None,
            transition: None,
            finished: slot == Slot::Boot && !show_intro,
            task: None,
        };
        if !layer.finished {
            layer.play(window, cx);
        }
        layer
    }

    fn release_images(&mut self, window: &mut Window) {
        for image in [self.image.take(), self.outgoing.take()]
            .into_iter()
            .flatten()
        {
            window.drop_image(image).log_err();
        }
    }

    fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task.take();
        self.transition.take();
        self.fade = None;
        self.duration = None;
        self.revealing = false;
        self.finished = false;
        self.started = None;
        self.sound = None;
        let settings = cx.global::<Preferences>().clone();
        let slot = self.slot;
        let (splash, first_frame) = (slot == Slot::Boot && !cx.reduce_motion())
            .then(intro::Splash::new)
            .unzip();
        self.splash = splash;
        if slot == Slot::Boot {
            self.release_images(window);
        }
        if slot == Slot::Background && !settings.background {
            self.release_images(window);
            cx.notify();
            return;
        }
        let playback = if slot == Slot::Boot {
            Playback::Intro
        } else if settings.motion && !cx.reduce_motion() {
            Playback::Loop(settings.speed)
        } else {
            Playback::Still
        };
        let executor = cx.background_executor().clone();
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let clips = if slot == Slot::Boot {
                vec![(Slot::Boot, settings.intro_file), (Slot::Reveal, None)]
            } else {
                vec![(Slot::Background, settings.background_file)]
            };
            // Each decoder holds at most two queued frames. The second clip is ready
            // before the first finishes, even when opening ffmpeg takes a while.
            let streams = clips
                .into_iter()
                .map(|(clip, file)| {
                    let (sender, receiver) = async_channel::bounded(2);
                    let decoder = cx.background_spawn(media::decode(clip, file, playback, sender));
                    (clip, receiver, decoder)
                })
                .collect::<Vec<_>>();
            // Prebuffer both clips during the splash. The first frame starts the audio clock.
            if let Some(first_frame) = first_frame {
                let start = futures_lite::future::race(async { first_frame.await.ok() }, async {
                    executor.timer(Duration::from_secs(12)).await;
                    None
                })
                .await;
                let Some(start) = start else {
                    this.update_in(cx, |this, window, cx| this.leave(true, window, cx))
                        .log_err();
                    return;
                };
                log::info!("Focus intro: Splash");
                executor
                    .timer(intro::SPLASH.saturating_sub(executor.now() - start))
                    .await;
            }
            for (clip, receiver, decoder) in streams {
                let result: Result<()> = async {
                    let mut next = None;
                    let mut stop_at = None;
                    loop {
                        if let Some(deadline) = next {
                            let now = Instant::now();
                            if deadline > now {
                                executor.timer(deadline - now).await;
                            }
                        }
                        if stop_at.is_some_and(|deadline| Instant::now() >= deadline) {
                            anyhow::bail!("Intro exceeded its playback time");
                        }
                        if slot == Slot::Background && next.is_some() {
                            while !cx.update(|window, _| {
                                window.is_visible() && window.is_window_active()
                            })? {
                                executor.timer(Duration::from_millis(250)).await;
                                next = None;
                            }
                        }
                        let frame = futures_lite::future::race(
                            async { Ok(receiver.recv().await.ok()) },
                            async {
                                executor
                                    .timer(Duration::from_secs(if next.is_none() { 12 } else { 4 }))
                                    .await;
                                Err(anyhow::anyhow!("Timed out waiting for a video frame"))
                            },
                        )
                        .await?;
                        let Some(frame) = frame else {
                            decoder.await?;
                            break;
                        };
                        let now = Instant::now();
                        if slot == Slot::Boot && stop_at.is_none() {
                            let length = frame.duration.unwrap_or(Duration::from_secs(20));
                            stop_at = Some(now + length + Duration::from_secs(4));
                        }
                        let first = next.is_none();
                        next = Some(next.unwrap_or(now).max(now - frame.interval) + frame.interval);
                        this.update_in(cx, |this, window, cx| {
                            if first && clip == Slot::Reveal {
                                this.revealing = true;
                                this.started = None;
                                if !cx.reduce_motion() {
                                    this.outgoing = this.image.take();
                                }
                            }
                            this.present(frame, window, cx);
                            if first && slot == Slot::Boot {
                                log::info!(
                                    "Focus intro: {}",
                                    if clip == Slot::Boot { "Boot" } else { "Reveal" }
                                );
                            }
                        })?;
                    }
                    Ok(())
                }
                .await;
                if this
                    .update(cx, |this, cx| {
                        this.sound = None;
                        if let Err(error) = result {
                            log::warn!("Video skin: {error:#}");
                            cx.emit(PlaybackError(format!("{error:#}")));
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            if slot == Slot::Boot {
                this.update_in(cx, |this, window, cx| {
                    this.leave(false, window, cx);
                })
                .log_err();
            }
        }));
    }

    fn present(&mut self, frame: media::Frame, window: &mut Window, cx: &mut Context<Self>) {
        self.started.get_or_insert_with(Instant::now);
        self.duration = frame.duration;
        if let Some(sound) = frame.sound {
            match sound {
                Ok(sound) => {
                    sound
                        .player
                        .set_volume(if cx.global::<Preferences>().sound {
                            1.
                        } else {
                            0.
                        });
                    sound.player.play();
                    self.sound = Some(sound);
                }
                Err(error) => cx.emit(PlaybackError(format!("Intro audio: {error}"))),
            }
        }
        if let Some(previous) = self.image.replace(frame.image) {
            window.drop_image(previous).log_err();
        }
        cx.notify();
    }

    fn leave(&mut self, skip: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.finished || self.fade.is_some() {
            return;
        }
        if skip {
            self.task.take();
            self.sound = None;
        }
        let duration = Duration::from_millis(if skip || cx.reduce_motion() {
            1
        } else if cx.global::<Preferences>().tail_fade {
            1400
        } else {
            850
        });
        self.fade = Some((Instant::now(), duration));
        let executor = cx.background_executor().clone();
        self.transition = Some(cx.spawn_in(window, async move |this, cx| {
            executor.timer(duration).await;
            this.update_in(cx, |this, window, cx| {
                this.finished = true;
                log::info!(
                    "Focus intro: {}",
                    if skip { "Skipped" } else { "Workspace" }
                );
                this.splash = None;
                this.task.take();
                this.sound = None;
                this.release_images(window);
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    fn picture(&self, animate: bool) -> impl IntoElement {
        div()
            .absolute()
            .inset_0()
            .size_full()
            .overflow_hidden()
            .when_some(self.image.clone(), |this, image| {
                this.child(
                    img(image)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .map(|image| {
                            if animate {
                                image.id("skin-image").into_any_element()
                            } else {
                                image.into_any_element()
                            }
                        }),
                )
            })
    }
}

impl Render for Layer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = cx.global::<Preferences>();
        if self.finished || (self.slot == Slot::Background && !settings.background) {
            return div().absolute().into_any_element();
        }
        let elapsed = self
            .started
            .map(|start| start.elapsed())
            .unwrap_or_default();
        let light = cx.theme().appearance == Appearance::Light;
        let layer = div().absolute().inset_0().size_full().overflow_hidden();
        if self.slot == Slot::Background {
            let base = if light { 0xeef1f5 } else { 0x0e1116 };
            return layer
                .bg(rgb(base))
                .child(self.picture(settings.motion && !cx.reduce_motion()))
                .child(
                    div().absolute().inset_0().bg(Hsla::from(rgb(if light {
                        0xffffff
                    } else {
                        0x000000
                    }))
                    .opacity(settings.mask(light))),
                )
                .into_any_element();
        }
        let progress = (elapsed.as_secs_f32()
            / self
                .duration
                .unwrap_or(Duration::from_secs(20))
                .as_secs_f32()
                .max(0.1))
        .min(1.)
            * 0.5
            + if self.revealing { 0.5 } else { 0. };
        let sweep = intro::ease(elapsed.as_secs_f32() / intro::SWEEP.as_secs_f32());
        if (sweep >= 1. || cx.reduce_motion())
            && let Some(outgoing) = self.outgoing.take()
        {
            window.drop_image(outgoing).log_err();
        }
        let dissolve = intro::ease(elapsed.as_secs_f32() / intro::DISSOLVE.as_secs_f32());
        if dissolve >= 1. || cx.reduce_motion() {
            self.splash = None;
        }
        if self.outgoing.is_some() || self.splash.is_some() {
            window.request_animation_frame();
        }
        let opacity = if let Some((start, duration)) = self.fade {
            window.request_animation_frame();
            let fraction = (start.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.);
            1. - intro::ease(fraction)
        } else {
            1.
        };
        if let Some(sound) = &self.sound {
            sound
                .player
                .set_volume(if settings.sound { opacity } else { 0. });
        }
        layer
            .id("video-intro")
            .occlude()
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(rgb(0xe8eef6))
            .on_click(cx.listener(|this, _, window, cx| this.leave(true, window, cx)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .when(self.fade.is_none(), |this| this.bg(rgb(0x070b12))),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(opacity)
                    .child(self.picture(false))
                    .when_some(self.outgoing.clone(), |this, image| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .opacity(1. - sweep)
                                .child(img(image).size_full().object_fit(ObjectFit::Cover)),
                        )
                        .child(intro::sweep(sweep))
                    }),
            )
            .when(self.fade.is_none() && self.started.is_some(), |this| {
                this.child(
                    h_flex()
                        .absolute()
                        .bottom(px(26.))
                        .left(px(26.))
                        .right(px(26.))
                        .justify_center()
                        .when(window.viewport_size().width >= px(400.), |this| {
                            this.child(
                                v_flex()
                                    .gap_2()
                                    .items_center()
                                    .w(px(320.))
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(2.))
                                            .rounded_full()
                                            .bg(rgba(0xe8eef633))
                                            .child(
                                                div()
                                                    .h_full()
                                                    .rounded_full()
                                                    .w(relative(progress))
                                                    .bg(rgb(0x9fdcff)),
                                            ),
                                    )
                                    .child(if self.revealing {
                                        "Focus  ·  2 / 2"
                                    } else {
                                        "DeepSeek  ·  1 / 2"
                                    }),
                            )
                        }),
                )
            })
            .when_some(self.splash.as_mut(), |this, splash| {
                this.child(
                    intro::splash(splash.elapsed(window, cx), window)
                        .opacity(opacity * (1. - dissolve)),
                )
            })
            .into_any_element()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Surface,
    Veil,
    Panel,
    Region(Region),
}

impl Slider {
    fn value(self, settings: &Preferences) -> u8 {
        match self {
            Self::Surface => settings.surface,
            Self::Veil => settings.veil,
            Self::Panel => settings.panel,
            Self::Region(region) => region.value(settings).unwrap_or(settings.surface),
        }
    }

    fn set(self, bounds: Bounds<Pixels>, position: Pixels, cx: &mut App) {
        let fraction = ((position - bounds.left()) / bounds.size.width.max(px(1.))).clamp(0., 1.);
        let value = (fraction * self.maximum()).round() as u8;
        change(cx, |settings| match self {
            Self::Surface => settings.surface = value,
            Self::Veil => settings.veil = value,
            Self::Panel => settings.panel = value,
            Self::Region(region) => region.set(settings, Some(value)),
        });
    }

    fn maximum(self) -> f32 {
        if self == Self::Veil { 92. } else { 100. }
    }
}

fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> gpui::Stateful<Div> {
    h_flex()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .justify_center()
        .rounded(px(8.))
        .h(px(26.))
        .px_2()
        .gap_1()
        .text_size(px(11.5))
        .border_1()
        .border_color(rgba(if selected { 0x7fc0ff80 } else { 0xb4d6ff22 }))
        .bg(rgba(if selected { 0x529be044 } else { 0x92c6ff12 }))
        .hover(|style| style.bg(rgba(0x7fc0ff38)))
        .child(label.into())
}

fn slider(label: &'static str, slider: Slider, settings: &Preferences) -> impl IntoElement {
    let bounds = Rc::new(Cell::new(Bounds::default()));
    let value = slider.value(settings);
    let progress = (value as f32 / slider.maximum()).clamp(0., 1.);
    h_flex()
        .w_full()
        .gap_2()
        .h(px(28.))
        .flex_shrink_0()
        .child(div().w(px(72.)).child(label))
        .child(
            h_flex()
                .id(label)
                .flex_1()
                .h(px(22.))
                .relative()
                .cursor_pointer()
                .child(
                    canvas(
                        {
                            let bounds = bounds.clone();
                            move |area, _, _| bounds.set(area)
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                    slider.set(bounds.get(), event.position.x, cx);
                })
                .on_drag(slider, |_, _, _, cx| cx.new(|_| gpui::Empty))
                .on_drag_move::<Slider>(move |event, _, cx| {
                    if *event.drag(cx) == slider {
                        slider.set(event.bounds, event.event.position.x, cx);
                    }
                })
                .child(
                    div()
                        .w_full()
                        .relative()
                        .h(px(4.))
                        .rounded_full()
                        .bg(rgba(0x859dbc55))
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .w(relative(progress))
                                .bg(rgb(0x68abed)),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(-4.))
                                .left(relative(progress))
                                .ml(px(-6.))
                                .size(px(12.))
                                .rounded_full()
                                .bg(rgb(0x9fdcff))
                                .border_1()
                                .border_color(rgb(0x548abe)),
                        ),
                ),
        )
        .child(div().w(px(36.)).text_right().child(format!("{value}%")))
        .when_some(
            match slider {
                Slider::Region(region) => Some(region),
                _ => None,
            },
            |this, region| {
                let linked = region.value(settings).is_none();
                this.child(
                    chip(("follow", region as usize), "Follow", linked).on_click(
                        move |_, _, cx| {
                            change(cx, |settings| {
                                region.set(settings, (!linked).then_some(settings.surface));
                            })
                        },
                    ),
                )
            },
        )
}

fn contrast(image: &RenderImage, settings: &Preferences, theme: &Theme) -> Option<f32> {
    fn luma(channels: [f32; 3]) -> f32 {
        let [red, green, blue] = channels.map(|value| {
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * red + 0.7152 * green + 0.0722 * blue
    }
    let light = theme.appearance == Appearance::Light;
    let mask = settings.mask(light);
    let tint = settings.tint(Region::Agent, light).to_rgb();
    let text = theme.colors().text.to_rgb();
    let foreground = luma([text.r, text.g, text.b]);
    let pixels = image.as_bytes(0)?;
    let mut samples = Vec::with_capacity(257);
    for pixel in pixels.chunks_exact(4).step_by((pixels.len() / 1024).max(1)) {
        let &[blue, green, red, _] = pixel else {
            continue;
        };
        let blend = |value: u8, color: f32| {
            let shaded = value as f32 / 255. * (1. - mask) + if light { mask } else { 0. };
            shaded * (1. - tint.a) + color * tint.a
        };
        let background = luma([
            blend(red, tint.r),
            blend(green, tint.g),
            blend(blue, tint.b),
        ]);
        samples.push((foreground.max(background) + 0.05) / (foreground.min(background) + 0.05));
    }
    samples.sort_unstable_by(f32::total_cmp);
    samples.get(samples.len() / 20).copied()
}

pub(crate) struct VideoSkin {
    pub backdrop: Entity<Layer>,
    boot: Entity<Layer>,
    settings: Preferences,
    open: bool,
    error: Option<String>,
    sampling: Option<Task<()>>,
}

impl VideoSkin {
    pub fn attach(window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        if !cx.has_global::<SkinState>() {
            return None;
        }
        let first = std::mem::take(&mut cx.global_mut::<SkinState>().first_window);
        let settings = cx.global::<Preferences>().clone();
        let show_intro = first && settings.intro && !cx.reduce_motion();
        let backdrop = cx.new(|cx| Layer::new(Slot::Background, show_intro, window, cx));
        let boot = cx.new(|cx| Layer::new(Slot::Boot, show_intro, window, cx));
        Some(cx.new(|cx: &mut Context<Self>| {
            for layer in [&backdrop, &boot] {
                cx.subscribe(layer, |this, _, error: &PlaybackError, cx| {
                    this.error = Some(error.0.clone());
                    this.set_open(true, cx);
                })
                .detach();
            }
            cx.observe(&boot, |_, boot, cx| {
                if boot.read(cx).finished {
                    cx.notify();
                }
            })
            .detach();
            cx.observe_global_in::<Preferences>(window, |this, window, cx| {
                let next = cx.global::<Preferences>().clone();
                if next.background != this.settings.background
                    || next.motion != this.settings.motion
                    || next.background_file != this.settings.background_file
                    || next.speed != this.settings.speed
                {
                    this.error = None;
                    this.backdrop.update(cx, |layer, cx| layer.play(window, cx));
                }
                this.settings = next;
                cx.notify();
            })
            .detach();
            Self {
                backdrop,
                boot,
                settings,
                open: false,
                error: None,
                sampling: None,
            }
        }))
    }

    fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open = open;
        self.sampling = open.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(700))
                        .await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
        });
        cx.notify();
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.set_open(!self.open, cx);
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.boot.read(cx).finished {
            self.boot
                .update(cx, |layer, cx| layer.leave(true, window, cx));
        } else if self.open {
            self.set_open(false, cx);
        } else {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn choose(&mut self, slot: Slot, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                if slot == Slot::Boot {
                    "Choose a startup video"
                } else {
                    "Choose a background image or video"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result: Result<_> = async {
                let Some(path) = paths.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                anyhow::ensure!(
                    slot.accepts(&path),
                    "Choose an MP4, WebM, OGV, MOV or MKV video. Backgrounds also support PNG, JPEG, WebP and GIF images."
                );
                Ok(Some(path))
            }
            .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(Some(path)) => {
                        this.error = None;
                        change(cx, |settings| match slot {
                            Slot::Boot | Slot::Reveal => {
                                settings.intro_file = Some(path);
                                settings.intro = true;
                            }
                            Slot::Background => {
                                settings.background_file = Some(path);
                                settings.background = true;
                            }
                        });
                    }
                    Ok(None) => {}
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn media_row(&self, slot: Slot, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, default_file, path, enabled) = match slot {
            Slot::Background => (
                "Background",
                if self.settings.motion {
                    "DeepSeek.mp4"
                } else {
                    "DeepSeek.jpg"
                },
                &self.settings.background_file,
                self.settings.background,
            ),
            Slot::Boot | Slot::Reveal => (
                "First intro",
                "boot.mp4",
                &self.settings.intro_file,
                self.settings.intro,
            ),
        };
        let filename = path
            .as_ref()
            .and_then(|path| path.file_name())
            .and_then(|value| value.to_str())
            .unwrap_or(default_file);
        h_flex()
            .w_full()
            .gap_1p5()
            .flex_shrink_0()
            .child(
                v_flex().flex_1().min_w_0().child(title).child(
                    div()
                        .text_size(px(11.))
                        .text_color(cx.theme().colors().text_muted)
                        .truncate()
                        .child(filename.to_string()),
                ),
            )
            .child(
                chip(
                    ("enabled", slot as usize),
                    if enabled { "On" } else { "Off" },
                    enabled,
                )
                .on_click(move |_, _, cx| {
                    change(cx, |settings| match slot {
                        Slot::Boot | Slot::Reveal => settings.intro = !enabled,
                        Slot::Background => settings.background = !enabled,
                    })
                }),
            )
            .child(
                chip(("choose", slot as usize), "Choose File", false)
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(slot, cx))),
            )
            .when(path.is_some(), |this| {
                this.child(chip(("restore", slot as usize), "Default", false).on_click(
                    move |_, _, cx| {
                        change(cx, |settings| match slot {
                            Slot::Boot | Slot::Reveal => settings.intro_file = None,
                            Slot::Background => settings.background_file = None,
                        })
                    },
                ))
            })
    }

    fn controls(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &self.settings;
        let light = cx.theme().appearance == Appearance::Light;
        let muted = cx.theme().colors().text_muted;
        let video = settings
            .background_file
            .as_deref()
            .is_none_or(media::is_video);
        let motion = settings.motion && !cx.reduce_motion();
        let animated = video
            || self
                .backdrop
                .read(cx)
                .image
                .as_ref()
                .is_some_and(|image| image.frame_count() > 1);
        let ratio = self
            .backdrop
            .read(cx)
            .image
            .as_ref()
            .and_then(|image| contrast(image, settings, cx.theme()));
        let notice = self
            .error
            .as_ref()
            .or(cx.global::<SkinState>().error.as_ref())
            .cloned();
        let section = |title: &'static str| div().text_size(px(11.)).text_color(muted).child(title);
        v_flex()
            .id("video-skin-controls")
            .absolute()
            .right(px(16.))
            .bottom(px(38.))
            .w(px(368.))
            .max_w((window.viewport_size().width - px(32.)).max(px(200.)))
            .max_h((window.viewport_size().height - px(60.)).max(px(100.)))
            .overflow_y_scroll()
            .occlude()
            .p(px(16.))
            .gap(px(10.))
            .bg(rgba(if light { 0xf6fafff8 } else { 0x101b2afa }))
            .text_color(cx.theme().colors().text)
            .border_1()
            .border_color(rgba(0x9fcfff44))
            .rounded(px(16.))
            .shadow_xl()
            .text_size(px(12.5))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.set_open(false, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .flex_shrink_0()
                    .child(Icon::new(IconName::Image).color(Color::Accent))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(15.))
                            .child("Background & Appearance"),
                    )
                    .child(section("Alt + B"))
                    .child(
                        IconButton::new("close-skin", IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| this.set_open(false, cx))),
                    ),
            )
            .when_some(notice, |this, message| {
                this.child(div().text_color(rgb(0xffbd88)).child(message))
            })
            .when(light, |this| {
                this.child(
                    chip(
                        "switch-dark",
                        "Choose a dark theme for a clearer background",
                        false,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_open(false, cx);
                        window.dispatch_action(
                            Box::new(zed_actions::theme_selector::Toggle::default()),
                            cx,
                        );
                    })),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .flex_shrink_0()
                    .children(PRESETS.into_iter().map(|(name, surface, veil)| {
                        chip(
                            name,
                            name,
                            settings.surface == surface && settings.veil == veil,
                        )
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            change(cx, |settings| {
                                settings.surface = surface;
                                settings.veil = veil;
                            })
                        })
                    })),
            )
            .child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .child(slider("Darkness", Slider::Surface, settings))
                    .child(slider("Overlay", Slider::Veil, settings))
                    .child(slider("Popovers", Slider::Panel, settings)),
            )
            .child(section("DARKNESS BY AREA"))
            .child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .child(slider("Agent", Slider::Region(Region::Agent), settings))
                    .child(slider("Editor", Slider::Region(Region::Editor), settings))
                    .child(slider("Sidebar", Slider::Region(Region::Sidebar), settings))
                    .child(slider(
                        "Terminal",
                        Slider::Region(Region::Terminal),
                        settings,
                    )),
            )
            .when_some(ratio, |this, value| {
                let color = if value < 4.5 {
                    0xffc983
                } else if value < 7. {
                    0x9ecbff
                } else {
                    0x8ce0a8
                };
                this.child(
                    div()
                        .text_size(px(11.))
                        .text_color(if light { muted } else { rgb(color).into() })
                        .child(format!(
                            "Agent contrast  {value:.1} ∶ 1  ·  {}",
                            if value < 4.5 {
                                "Increase darkness"
                            } else {
                                "Readable"
                            }
                        )),
                )
            })
            .child(
                div()
                    .h(px(1.))
                    .flex_shrink_0()
                    .w_full()
                    .bg(rgba(0x9fcfff33)),
            )
            .child(self.media_row(Slot::Background, cx))
            .when(settings.background && animated, |this| {
                this.child(
                    h_flex()
                        .gap_1()
                        .w_full()
                        .flex_shrink_0()
                        .child(
                            chip("motion", if motion { "Animated" } else { "Static" }, motion)
                                .on_click(|_, _, cx| {
                                    if !cx.reduce_motion() {
                                        change(cx, |settings| settings.motion = !settings.motion);
                                    }
                                }),
                        )
                        .child(div().flex_1())
                        .when(cx.reduce_motion(), |this| {
                            this.child(section("Reduced motion is on"))
                        })
                        .when(video && motion, |this| {
                            this.children([0.25, 0.5, 1., 2., 4.].into_iter().enumerate().map(
                                |(index, speed)| {
                                    chip(
                                        ("speed", index),
                                        format!("{speed}×"),
                                        settings.speed == speed,
                                    )
                                    .on_click(
                                        move |_, _, cx| {
                                            change(cx, |settings| settings.speed = speed)
                                        },
                                    )
                                },
                            ))
                        }),
                )
            })
            .child(self.media_row(Slot::Boot, cx))
            .child(
                h_flex()
                    .gap_2()
                    .flex_shrink_0()
                    .child(chip("sound", "Sound", settings.sound).on_click(|_, _, cx| {
                        change(cx, |settings| settings.sound = !settings.sound)
                    }))
                    .child(
                        chip("tail-fade", "Fade in", settings.tail_fade).on_click(|_, _, cx| {
                            change(cx, |settings| settings.tail_fade = !settings.tail_fade)
                        }),
                    )
                    .child(
                        chip("preview-intro", "Preview", false).on_click(cx.listener(
                            |this, _, window, cx| {
                                this.error = None;
                                this.set_open(false, cx);
                                this.boot.update(cx, |layer, cx| {
                                    layer.play(window, cx);
                                    cx.notify();
                                });
                            },
                        )),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .flex_shrink_0()
                    .child(section("Saved on this device"))
                    .child(chip("reset-skin", "Reset", false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.error = None;
                            change(cx, |settings| *settings = Preferences::default());
                            cx.notify();
                        },
                    ))),
            )
    }
}

impl Render for VideoSkin {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.open || !self.boot.read(cx).finished {
            let handle = window.window_handle();
            // Escape can already be bound to an editor action before key-down reaches the overlay.
            let listener = cx.listener(move |this, event: &KeystrokeEvent, window, cx| {
                if window.window_handle() == handle && event.keystroke.key == "escape" {
                    this.escape(window, cx);
                }
            });
            window.use_keyed_state("video-skin-escape", cx, |_, cx| {
                cx.intercept_keystrokes(listener)
            });
        }
        div()
            .absolute()
            .inset_0()
            .size_full()
            .map(|this| {
                if self.open {
                    this.child(self.controls(window, cx))
                } else if use_status_bar_button(window, cx) {
                    this
                } else {
                    let icon_size = control_size(window.viewport_size(), BACKGROUND_ICON);
                    this.child(
                        h_flex()
                            .id("video-skin")
                            .absolute()
                            .bottom(control_size(window.viewport_size(), px(36.)) + px(10.))
                            .right(px(16.))
                            .size(icon_size + px(16.))
                            .rounded_full()
                            .justify_center()
                            .cursor_pointer()
                            .occlude()
                            .border_1()
                            .border_color(rgba(0x9fcfff44))
                            .bg(rgba(0x132237cc))
                            .hover(|style| {
                                style.bg(rgba(0x264369f0)).border_color(rgba(0x9fcfffa0))
                            })
                            .child(
                                Icon::new(IconName::Image)
                                    .color(Color::Custom(rgb(0xdfeaf7).into()))
                                    .size(IconSize::Custom(rems(icon_size / window.rem_size()))),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
                    )
                }
            })
            .child(self.boot.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_are_absolute_and_resettable() -> Result<()> {
        let mut settings = Preferences::default();
        Region::Editor.set(&mut settings, Some(70));
        settings.surface = 55;
        let mut saved: Preferences = serde_json::from_str(&serde_json::to_string(&settings)?)?;
        assert_eq!(saved.opacity(Region::Agent, false), 0.20);
        Region::Agent.set(&mut saved, None);
        assert_eq!(saved.opacity(Region::Agent, false), 0.55);
        assert_eq!(saved.opacity(Region::Editor, false), 0.7);
        Region::Editor.set(&mut saved, None);
        assert_eq!(saved.opacity(Region::Editor, false), 0.55);
        Ok(())
    }

    #[test]
    fn test_focus_controls_follow_window_size_with_limits() {
        let viewport = |width, height| gpui::size(px(width), px(height));
        assert_eq!(control_size(viewport(960., 640.), RAIL_ICON), px(28.));
        assert_eq!(control_size(viewport(1320., 800.), RAIL_ICON), px(32.));
        assert_eq!(control_size(viewport(1920., 1080.), RAIL_ICON), px(40.));
        for base in [STATUS_BAR_REM, BACKGROUND_ICON, RAIL_ICON] {
            let at = |width, height| control_size(viewport(width, height), base);
            assert_eq!(at(1320., 800.), base);
            assert!(at(960., 640.) < base);
            assert!(at(1500., 800.) > base);
            assert!(at(1320., 1024.) > base);
            assert_eq!(at(1920., 1080.), at(3840., 2160.));
            assert_eq!(at(700., 360.), at(360., 220.));
        }
    }

    #[test]
    fn test_focus_default_preset_and_light_limits() {
        let settings = Preferences::default();
        assert!(!settings.motion);
        assert_eq!(settings.mask(false), 0.50);
        assert_eq!(settings.opacity(Region::Agent, false), 0.20);
        for region in [Region::Editor, Region::Sidebar, Region::Terminal] {
            assert_eq!(settings.opacity(region, false), 0.85);
            assert_eq!(settings.opacity(region, true), 1.);
        }
        assert!((settings.mask(true) - 0.35).abs() < 0.001);
    }

    #[gpui::test]
    fn test_focus_click_skips_splash(cx: &mut gpui::TestAppContext) {
        crate::tests::init_test(cx);
        cx.update(use_test_preferences);
        let (splash, _first_frame) = intro::Splash::new();
        let (layer, cx) = cx.add_window_view(|window, cx| {
            let mut layer = Layer::new(Slot::Boot, false, window, cx);
            layer.finished = false;
            layer.splash = Some(splash);
            layer
        });
        cx.run_until_parked();
        let center = cx.update(|window, _| {
            let size = window.viewport_size();
            gpui::point(size.width / 2., size.height / 2.)
        });
        cx.simulate_click(center, gpui::Modifiers::none());
        cx.executor().advance_clock(Duration::from_millis(5));
        cx.run_until_parked();
        layer.read_with(cx, |layer, _| {
            assert!(layer.finished);
            assert!(layer.splash.is_none());
        });
    }

    #[gpui::test]
    fn test_focus_splash_waits_for_first_frame(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let (mut splash, mut first_frame) = intro::Splash::new();
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.update(|window, cx| {
            assert_eq!(splash.elapsed(window, cx), Duration::ZERO);
            assert!(matches!(first_frame.try_recv(), Ok(None)));
            window.simulate_next_frame(cx);
            assert!(matches!(first_frame.try_recv(), Ok(Some(_))));
        });
        let halfway = intro::SPLASH / 2;
        cx.executor().advance_clock(halfway);
        cx.update(|window, cx| {
            assert_eq!(splash.elapsed(window, cx), halfway);
            window.simulate_next_frame(cx);
            assert_eq!(splash.elapsed(window, cx), halfway);
        });
    }

    #[test]
    fn test_focus_intro_effects_fit_inside_the_two_clips() {
        let clip = Duration::from_secs(3);
        assert!(intro::DISSOLVE < clip);
        assert!(intro::SWEEP < clip);
        assert_eq!(intro::SPLASH + clip * 2, Duration::from_millis(7500));
        assert_eq!(intro::ease(-0.1), 0.);
        assert_eq!(intro::ease(0.5), 0.5);
        assert_eq!(intro::ease(1.1), 1.);
    }

    #[test]
    fn test_focus_intro_ignores_legacy_history() -> Result<()> {
        for watched in [true, false] {
            let saved: Preferences = serde_json::from_value(serde_json::json!({
                "watched_intro": watched,
                "sound": false,
            }))?;
            assert!(saved.intro);
            assert!(!saved.sound);
        }
        Ok(())
    }
}
