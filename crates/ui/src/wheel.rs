use std::{any::TypeId, cell::Cell, rc::Rc, time::Duration};

use gpui::{
    App, Div, ElementId, Global, Instant, InteractiveElement, ListState, ParentElement,
    ScrollDelta, ScrollEvent, ScrollHandle, Stateful, Styled, UniformListScrollHandle, Window,
    canvas, px,
};

use crate::ScrollableHandle;

struct SmoothWheel;
impl Global for SmoothWheel {}

pub fn enable(cx: &mut App) {
    cx.set_global(SmoothWheel);
}

pub fn enabled(cx: &App) -> bool {
    cx.has_global::<SmoothWheel>() && !cx.reduce_motion()
}

pub fn vertical_lines(event: &ScrollEvent) -> Option<f32> {
    match event.delta {
        ScrollDelta::Lines(lines) if lines.x == 0. && lines.y != 0. && !event.modifiers.shift => {
            Some(lines.y)
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Pace {
    Conversation,
    #[default]
    Panel,
    Editor,
}

impl Pace {
    fn duration(self) -> Duration {
        Duration::from_millis(match self {
            Self::Conversation => 120,
            Self::Panel => 100,
            Self::Editor => 80,
        })
    }
}

#[derive(Debug)]
struct Impulse {
    distance: f64,
    start: Instant,
    duration: Duration,
}

#[derive(Debug, Default)]
pub struct WheelMotion {
    impulses: Vec<Impulse>,
    target: f64,
    shown: f64,
}

impl WheelMotion {
    pub fn cancel(&mut self) {
        self.impulses.clear();
    }

    pub fn active(&self) -> bool {
        !self.impulses.is_empty()
    }

    pub fn push(&mut self, current: f64, delta: f64, limit: f64, pace: Pace, now: Instant) {
        if delta == 0. {
            return;
        }
        if !self.active()
            || (self.shown - current).abs() >= 0.01
            || (self.target - current) * delta <= 0.
        {
            self.cancel();
            self.target = current;
            self.shown = current;
        }
        let target = (self.target + delta).clamp(0., limit.max(0.));
        if target != self.target {
            // A new notch must not restart the easing of earlier notches.
            self.impulses.push(Impulse {
                distance: target - self.target,
                start: now,
                duration: pace.duration(),
            });
            self.target = target;
        }
    }

    fn first_pixels(&mut self) -> f64 {
        // Only the first notch needs to leave ListState's one-pixel snap zone.
        // Moving a fraction of the accumulated distance here causes visible jumps.
        if let [impulse] = self.impulses.as_mut_slice() {
            let step = impulse.distance.clamp(-2., 2.);
            impulse.distance -= step;
            self.shown += step;
            if impulse.distance == 0. {
                self.cancel();
            }
        }
        self.shown
    }

    pub fn advance_lines(&mut self, current: usize, now: Instant, reduced: bool) -> Option<usize> {
        let next = self.advance(current as f64, now, reduced)?.round();
        self.shown = next;
        Some(next as usize)
    }

    pub fn advance(&mut self, current: f64, now: Instant, reduced: bool) -> Option<f64> {
        if !self.active() || (self.shown - current).abs() >= 0.01 {
            self.cancel();
            return None;
        }
        let mut remaining = 0.;
        self.impulses.retain(|impulse| {
            let progress = (now - impulse.start).as_secs_f64() / impulse.duration.as_secs_f64();
            if reduced || progress >= 1. {
                return false;
            }
            remaining += impulse.distance * (1. - progress).powi(2);
            true
        });
        self.shown = self.target - remaining;
        Some(self.shown)
    }
}

pub fn track<T: ScrollableHandle>(
    container: Stateful<Div>,
    key: impl Into<ElementId>,
    handle: &T,
    pace: Pace,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    if !cx.has_global::<SmoothWheel>()
        || ![
            TypeId::of::<ScrollHandle>(),
            TypeId::of::<UniformListScrollHandle>(),
            TypeId::of::<ListState>(),
        ]
        .contains(&TypeId::of::<T>())
    {
        return container;
    }
    let motion = window.use_keyed_state(key, cx, |_, _| WheelMotion::default());
    if motion.read(cx).active() {
        let offset = handle.offset();
        motion.update(cx, |motion, cx| {
            if let Some(next) = motion.advance(
                -f32::from(offset.y) as f64,
                cx.background_executor().now(),
                cx.reduce_motion(),
            ) {
                let next_y = -px(next as f32).max(px(0.)).min(handle.max_offset().y);
                if next_y != offset.y {
                    handle.set_offset(gpui::point(offset.x, next_y));
                }
                if motion.active() {
                    window.request_animation_frame();
                }
            }
        });
    }

    if cx.reduce_motion() {
        return container;
    }

    // GPUI applies the native scroll before the parent's bubble listener. Observe the
    // offset it actually consumed so nested editors, popovers and horizontal scrolling win.
    let before = Rc::new(Cell::new(None));
    let handle = handle.clone();
    container
        .child({
            let before = before.clone();
            let handle = handle.clone();
            let motion = motion.clone();
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                        if phase.capture() {
                            let inside = handle.viewport().contains(&event.position);
                            if !inside && motion.read(cx).active() {
                                motion.update(cx, |motion, _| motion.cancel());
                            }
                            before.set(inside.then(|| handle.offset()));
                        }
                    });
                },
            )
            .absolute()
        })
        .capture_any_mouse_down({
            let motion = motion.clone();
            move |_, _, cx| {
                if motion.read(cx).active() {
                    motion.update(cx, |motion, _| motion.cancel());
                }
            }
        })
        .on_scroll(move |event, _, cx| {
            let Some(origin) = before.take() else { return };
            let offset = handle.offset();
            if !enabled(cx) || vertical_lines(event).is_none() || offset.x != origin.x {
                if motion.read(cx).active() {
                    motion.update(cx, |motion, _| motion.cancel());
                }
                return;
            }
            if origin.y == offset.y {
                return;
            }
            let delta = if TypeId::of::<T>() == TypeId::of::<ListState>() {
                // List coalesces events against the last painted origin until the next frame.
                -event.delta.pixel_delta(px(20.)).y
            } else {
                origin.y - offset.y
            };
            motion.update(cx, |motion, cx| {
                motion.push(
                    -f32::from(origin.y) as f64,
                    f32::from(delta) as f64,
                    f32::from(handle.max_offset().y) as f64,
                    pace,
                    cx.background_executor().now(),
                );
                let mut point = offset;
                point.y = -px(motion.first_pixels() as f32);
                handle.set_offset(point);
                cx.notify();
            });
            cx.stop_propagation();
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, IntoElement, Render, StatefulInteractiveElement, TestAppContext,
        VisualTestContext, div, list, point,
    };

    struct Conversation(ListState);

    impl Render for Conversation {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            track(
                div().id("viewport").size(px(100.)).child(
                    list(self.0.clone(), |_, _, _| {
                        div().h(px(20.)).w_full().into_any_element()
                    })
                    .size_full(),
                ),
                "wheel",
                &self.0,
                Pace::Conversation,
                window,
                cx,
            )
        }
    }

    fn scroll(cx: &mut VisualTestContext, delta: ScrollDelta) {
        cx.simulate_event(ScrollEvent {
            position: point(px(15.), px(15.)),
            delta,
            ..Default::default()
        });
    }

    fn frame(cx: &mut VisualTestContext, millis: u64) {
        cx.executor().advance_clock(Duration::from_millis(millis));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn wheel_escapes_live_tail_and_returns_to_bottom(cx: &mut TestAppContext) {
        cx.update(enable);
        let state = ListState::new(40, gpui::ListAlignment::Top, px(2048.));
        state.set_follow_mode(gpui::FollowMode::Tail);
        let (_, cx) = cx.add_window_view(|_, _| Conversation(state.clone()));
        assert_eq!(state.offset().y, px(-700.));
        scroll(cx, ScrollDelta::Lines(point(0., 3.)));
        assert!(!state.is_following_tail());
        frame(cx, 60);
        assert!(state.offset().y > px(-700.) && state.offset().y < px(-640.));
        frame(cx, 60);
        assert_eq!(state.offset().y, px(-640.));
        scroll(cx, ScrollDelta::Lines(point(0., -3.)));
        frame(cx, 120);
        assert!(state.is_following_tail());
        assert_eq!(state.offset().y, px(-700.));
    }

    #[gpui::test]
    fn wheel_reverses_during_streaming_and_respects_precise_input(cx: &mut TestAppContext) {
        cx.update(enable);
        let state = ListState::new(40, gpui::ListAlignment::Top, px(2048.));
        state.set_follow_mode(gpui::FollowMode::Tail);
        let (_, cx) = cx.add_window_view(|_, _| Conversation(state.clone()));
        scroll(cx, ScrollDelta::Lines(point(0., 6.)));
        frame(cx, 60);
        let reading = state.offset().y;
        state.splice(40..40, 1);
        scroll(cx, ScrollDelta::Lines(point(0., -2.)));
        frame(cx, 120);
        assert_eq!(state.offset().y, reading - px(40.));
        assert!(!state.is_following_tail());
        scroll(cx, ScrollDelta::Pixels(point(px(0.), px(13.))));
        assert_eq!(state.offset().y, reading - px(27.));
        cx.update(|_, cx| cx.set_reduce_motion(true));
        scroll(cx, ScrollDelta::Lines(point(0., 2.)));
        assert_eq!(state.offset().y, reading + px(13.));
    }

    #[gpui::test]
    fn wheel_glides_in_a_panel_and_yields_to_dragging(cx: &mut TestAppContext) {
        struct Panel(ScrollHandle);
        impl Render for Panel {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                track(
                    div()
                        .id("panel")
                        .size(px(100.))
                        .overflow_y_scroll()
                        .track_scroll(&self.0)
                        .child(div().h(px(600.)).w_full()),
                    "wheel",
                    &self.0,
                    Pace::Panel,
                    window,
                    cx,
                )
            }
        }
        cx.update(enable);
        let handle = ScrollHandle::new();
        let (_, cx) = cx.add_window_view(|_, _| Panel(handle.clone()));
        scroll(cx, ScrollDelta::Lines(point(0., -3.)));
        let first = handle.offset().y;
        assert!(first < px(0.));
        frame(cx, 50);
        assert!(handle.offset().y < first);
        handle.set_offset(point(px(0.), px(-300.)));
        frame(cx, 50);
        assert_eq!(handle.offset().y, px(-300.));
    }

    #[gpui::test]
    fn wheel_moves_only_the_innermost_uniform_list(cx: &mut TestAppContext) {
        struct Tree(ScrollHandle, UniformListScrollHandle);
        impl Render for Tree {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let list = gpui::uniform_list("files", 50, |range, _, _| {
                    range.map(|_| div().w_full().h(px(20.))).collect()
                })
                .size_full()
                .track_scroll(&self.1);
                let tree = track(
                    div().id("tree").size(px(100.)).child(list),
                    "tree-wheel",
                    &self.1,
                    Pace::Panel,
                    window,
                    cx,
                );
                track(
                    div()
                        .id("outer")
                        .size(px(150.))
                        .overflow_y_scroll()
                        .track_scroll(&self.0)
                        .child(tree)
                        .child(div().h(px(600.))),
                    "outer-wheel",
                    &self.0,
                    Pace::Panel,
                    window,
                    cx,
                )
            }
        }
        cx.update(enable);
        let outer = ScrollHandle::new();
        let tree = UniformListScrollHandle::new();
        let (_, cx) = cx.add_window_view(|_, _| Tree(outer.clone(), tree.clone()));
        scroll(cx, ScrollDelta::Lines(point(0., -3.)));
        let first = tree.offset().y;
        assert!(first < px(0.));
        frame(cx, 50);
        assert!(tree.offset().y < first);
        frame(cx, 50);
        assert_eq!(outer.offset().y, px(0.));
        scroll(cx, ScrollDelta::Lines(point(0., 3.)));
        frame(cx, 100);
        assert_eq!(tree.offset().y, px(0.));
    }

    #[gpui::test]
    fn wheel_preserves_distance_and_reverses_from_the_visible_row(cx: &mut gpui::TestAppContext) {
        let mut motion = WheelMotion::default();
        let now = cx.background_executor.now();
        motion.push(10., 3., 100., Pace::Conversation, now);
        motion.push(10., 3., 100., Pace::Conversation, now);
        let halfway = now + Duration::from_millis(60);
        assert_eq!(motion.advance(10., halfway, false), Some(14.5));
        motion.push(14.5, -3., 100., Pace::Conversation, halfway);
        assert_eq!(motion.advance(14.5, halfway, true), Some(11.5));
        assert!(!motion.active());
    }

    #[gpui::test]
    fn wheel_bursts_do_not_jump_or_restart_the_previous_notch(cx: &mut TestAppContext) {
        let start = cx.background_executor.now();
        let mut motion = WheelMotion::default();
        motion.push(0., 60., 600., Pace::Conversation, start);
        assert_eq!(motion.first_pixels(), 2.);
        let halfway = start + Duration::from_millis(60);
        let reading = motion.advance(2., halfway, false).expect("first notch");
        motion.push(reading, 60., 600., Pace::Conversation, halfway);
        assert_eq!(motion.first_pixels(), reading);
        let next = start + Duration::from_millis(120);
        assert_eq!(motion.advance(reading, next, false), Some(105.));
        assert_eq!(
            motion.advance(105., next + Duration::from_millis(60), false),
            Some(120.)
        );
        assert!(!motion.active());
    }

    #[gpui::test]
    fn wheel_stops_at_bounds_and_yields_to_navigation(cx: &mut gpui::TestAppContext) {
        let now = cx.background_executor.now();
        let mut motion = WheelMotion::default();
        for (pace, millis) in [
            (Pace::Editor, 80),
            (Pace::Panel, 100),
            (Pace::Conversation, 120),
        ] {
            motion.push(1., -3., 100., pace, now);
            assert_eq!(
                motion.advance(1., now + Duration::from_millis(millis), false),
                Some(0.)
            );
            assert!(!motion.active());
            motion.push(90., 25., 100., pace, now);
            assert_eq!(motion.advance(90., now, true), Some(100.));
            motion.push(10., 3., 100., pace, now);
            assert_eq!(motion.advance(35., now, false), None);
            assert!(!motion.active());
        }
    }
}
