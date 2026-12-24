use super::*;
use futures::channel::oneshot;
use gpui::{PathBuilder, linear_color_stop, linear_gradient, point};

pub(super) const SPLASH: Duration = Duration::from_millis(1500);
pub(super) const DISSOLVE: Duration = Duration::from_millis(340);
pub(super) const SWEEP: Duration = Duration::from_millis(560);

pub(super) struct Splash {
    first_frame: Option<oneshot::Sender<gpui::Instant>>,
    started: Rc<Cell<Option<gpui::Instant>>>,
}

impl Splash {
    pub fn new() -> (Self, oneshot::Receiver<gpui::Instant>) {
        let (sender, receiver) = oneshot::channel();
        (
            Self {
                first_frame: Some(sender),
                started: Rc::default(),
            },
            receiver,
        )
    }

    pub fn elapsed(&mut self, window: &Window, cx: &App) -> Duration {
        // Initial layout and shader compilation can take longer than the entire splash.
        if window.is_visible()
            && let Some(sender) = self.first_frame.take()
        {
            let started = self.started.clone();
            window.on_next_frame(move |_, cx| {
                let now = cx.background_executor().now();
                if sender.send(now).is_ok() {
                    started.set(Some(now));
                }
            });
        }
        self.started
            .get()
            .map(|start| cx.background_executor().now() - start)
            .unwrap_or_default()
    }
}

pub(super) fn ease(fraction: f32) -> f32 {
    let t = fraction.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

pub(super) fn splash(elapsed: Duration, window: &Window) -> Div {
    let time = elapsed.as_secs_f32();
    let rise = ease(time / 0.54);
    let name = ease((time - 0.13) / 0.52);
    let size = window.viewport_size();
    let scale = (size.width / px(1160.))
        .min(size.height / px(700.))
        .clamp(0.48, 1.3);
    let logo_size = (px(108.) * scale).round();
    let text_size = (px(58.) * scale).round();
    let progress = ease(time / SPLASH.as_secs_f32());
    v_flex()
        .absolute()
        .inset_0()
        .size_full()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .bg(linear_gradient(
            165.,
            linear_color_stop(rgb(0xf0f8ff), 0.),
            linear_color_stop(rgb(0xffffff), 0.56),
        ))
        .child(div().absolute().inset_0().bg(linear_gradient(
            180.,
            linear_color_stop(rgba(0xdcecff00), 0.5),
            linear_color_stop(rgb(0xdcecff), 1.),
        )))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| paint_tide(bounds, time, window),
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .child(
            h_flex()
                .relative()
                .bottom(px(18.) * scale)
                .gap(px(13.) * scale)
                .child(
                    div()
                        .relative()
                        .top(px((1. - rise) * 34. - 3.))
                        .opacity(0.2 + rise * 0.8)
                        .child(
                            Icon::new(IconName::AiDeepSeek)
                                .color(Color::Custom(gpui::black()))
                                .size(IconSize::Custom(rems(logo_size / window.rem_size()))),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .top(px((1. - name) * 20.).round())
                        .opacity(name)
                        .font_family("Inter")
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_size(text_size)
                        .line_height(text_size * 1.28)
                        .text_color(gpui::black())
                        .child("DeepSeek"),
                ),
        )
        .child(
            div()
                .absolute()
                .bottom(relative(0.09))
                .rounded_full()
                .w(px(126.) * scale)
                .h(px(2.))
                .bg(rgba(0x15387620))
                .child(
                    div()
                        .rounded_full()
                        .h_full()
                        .w(relative(progress))
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(rgb(0x163879), 0.),
                            linear_color_stop(rgb(0x41b9fb), 1.),
                        )),
                ),
        )
}

fn paint_tide(bounds: Bounds<Pixels>, time: f32, window: &mut Window) {
    let position =
        |x: f32, y: f32| bounds.origin + point(bounds.size.width * x, bounds.size.height * y);
    let drift = time * 1.8;
    for ribbon in 0..2 {
        let mut path = PathBuilder::stroke(px(0.9));
        let offset = ribbon as f32;
        for index in 0..19 {
            let phase = index as f32 / 18.;
            let angle = drift + phase * 2.6 + offset * 2.4;
            let crest = 0.76 + (phase - 0.5) * 0.18;
            path.move_to(position(-0.02, crest - 0.16 * angle.sin()));
            path.cubic_bezier_to(
                position(1.02, crest + 0.14 * angle.cos()),
                position(0.33, 0.98 - 0.2 * phase + 0.08 * angle.cos()),
                position(0.63, 0.56 + 0.24 * phase + 0.1 * angle.sin()),
            );
        }
        if let Some(path) = path.build().log_err() {
            window.paint_path(
                path,
                linear_gradient(
                    110. + 180. * offset,
                    linear_color_stop(rgba(0x326bdf42), 0.),
                    linear_color_stop(rgba(0x15b7ee14), 1.),
                ),
            );
        }
    }
}

pub(super) fn sweep(progress: f32) -> Div {
    let opacity = 4. * progress * (1. - progress);
    let mut sweep = div()
        .absolute()
        .inset_0()
        .opacity(opacity)
        .bg(rgba(0x589aff20));
    for (spread, color) in [(0.16, 0x65cbff48), (0.024, 0x99eaff90)] {
        for (offset, angle) in [(-spread, 90.), (0., 270.)] {
            sweep = sweep.child(
                div()
                    .absolute()
                    .left(relative(progress + offset))
                    .w(relative(spread))
                    .h_full()
                    .bg(linear_gradient(
                        angle,
                        linear_color_stop(rgba(color & 0xffffff00), 0.),
                        linear_color_stop(rgba(color), 1.),
                    )),
            );
        }
    }
    sweep.child(
        div()
            .absolute()
            .left(relative(progress))
            .h_full()
            .w(px(1.5))
            .bg(rgb(0xe9fbff)),
    )
}
