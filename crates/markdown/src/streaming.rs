use super::{Markdown, MarkdownElement, PendingLine, RenderedLine};
use gpui::{App, Entity, EntityId, Hsla, Instant, TextAlign, Window, point, px};
use std::{collections::VecDeque, rc::Rc, time::Duration};
use unicode_segmentation::UnicodeSegmentation as _;
use util::ResultExt as _;

const RISE: Duration = Duration::from_millis(120);
const STAGGER: Duration = Duration::from_millis(60);
const MAX_GRAPHEMES: usize = 128;

#[derive(Default)]
pub struct StreamingText {
    target: Option<EntityId>,
    source_len: usize,
    arrivals: VecDeque<(usize, Instant)>,
}

impl StreamingText {
    pub fn update(&mut self, target: Option<&Entity<Markdown>>, animate: bool, cx: &App) -> bool {
        let id = target.map(Entity::entity_id);
        if id != self.target {
            self.arrivals.clear();
            self.target = id;
            self.source_len = 0;
        }
        if let Some(markdown) = target {
            let markdown = markdown.read(cx);
            self.observe(
                &markdown.parsed_markdown.source,
                animate && !markdown.has_selection() && !cx.reduce_motion(),
                cx.background_executor().now(),
            );
        }
        !self.arrivals.is_empty()
    }

    fn observe(&mut self, source: &str, animate: bool, now: Instant) {
        let previous = std::mem::replace(&mut self.source_len, source.len());
        let Some(appended) = source.get(previous..).filter(|_| animate) else {
            self.arrivals.clear();
            return;
        };
        while self
            .arrivals
            .front()
            .is_some_and(|(_, start)| now >= *start + RISE)
        {
            self.arrivals.pop_front();
        }
        if appended.is_empty() {
            return;
        }
        // Cap both the number of animated glyphs and the delay of the last one.
        // Large pastes and fast models should never leave a backlog in the view.
        // A new chunk can complete the previous grapheme, even across network reads.
        let offsets = source
            .grapheme_indices(true)
            .rev()
            .take(MAX_GRAPHEMES)
            .take_while(|(index, _)| *index >= previous)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let start = self.arrivals.back().map_or(now, |(_, last)| now.max(*last));
        let interval =
            ((now + STAGGER - start) / offsets.len().max(1) as u32).min(Duration::from_millis(14));
        for (index, offset) in offsets.into_iter().rev().enumerate() {
            if self.arrivals.len() == MAX_GRAPHEMES {
                self.arrivals.pop_front();
            }
            self.arrivals
                .push_back((offset, start + interval * index as u32));
        }
    }
}

impl MarkdownElement {
    pub fn with_streaming_text(mut self, stream: &StreamingText, cx: &App) -> Self {
        if stream.target == Some(self.markdown.entity_id()) && !stream.arrivals.is_empty() {
            let now = cx.background_executor().now();
            self.streaming_frame = Some(Frame(
                stream
                    .arrivals
                    .iter()
                    .map(|&(offset, start)| {
                        let elapsed = (now.max(start) - start).as_secs_f32();
                        (offset, (1. - elapsed / RISE.as_secs_f32()).max(0.).powi(2))
                    })
                    .collect(),
            ));
        }
        self
    }
}

#[derive(Clone)]
pub(super) struct Frame(Rc<[(usize, f32)]>);

pub(super) struct AnimatedLine {
    frame: Frame,
    colors: Vec<(std::ops::Range<usize>, Hsla)>,
}

impl Frame {
    pub(super) fn prepare(
        &self,
        line: &mut PendingLine,
        source_end: usize,
    ) -> Option<AnimatedLine> {
        let &(first, _) = self.0.first()?;
        if first >= source_end || line.source_mappings.is_empty() {
            return None;
        }
        let mut start = 0;
        for mapping in &line.source_mappings {
            if mapping.source_index > first {
                start = start.min(mapping.rendered_index);
                break;
            }
            start = mapping.rendered_index + (first - mapping.source_index);
        }
        let start = line.text.ceil_char_boundary(start);
        if start >= line.text.len() {
            return None;
        }

        // Leave the entire paragraph in GPUI's shaper. Only hide the moving
        // glyphs, so kerning, wrapping, selection and hit testing stay fixed.
        let mut colors = Vec::new();
        let mut offset = 0;
        let mut split = None;
        for (index, run) in line.runs.iter_mut().enumerate() {
            let end = offset + run.len;
            if end > start
                && run.len > 0
                && run.underline.is_none()
                && run.strikethrough.is_none()
                && !line
                    .code_chips
                    .iter()
                    .any(|(range, _)| range.start < end && range.end > offset)
            {
                if offset < start {
                    let mut prefix = run.clone();
                    prefix.len = start - offset;
                    run.len -= prefix.len;
                    split = Some((index, prefix));
                }
                colors.push((offset.max(start)..end, run.color));
                run.color = Hsla::transparent_black();
            }
            offset = end;
        }
        if let Some((index, prefix)) = split {
            line.runs.insert(index, prefix);
        }
        (!colors.is_empty()).then(|| AnimatedLine {
            frame: self.clone(),
            colors,
        })
    }
}

impl AnimatedLine {
    pub(super) fn paint(&self, line: &RenderedLine, window: &mut Window) {
        let bounds = line.layout.bounds();
        let height = line.layout.line_height();
        let mut top = bounds.top();
        let mut offset = 0;
        let arrivals = &self.frame.0;
        window.paint_layer(|window| {
            for layout in line.layout.line_layouts() {
                let baseline = (height - layout.ascent() - layout.descent()) / 2. + layout.ascent();
                for row in layout.rows() {
                    let left = bounds.left() - row.start_x()
                        + match line.text_align {
                            TextAlign::Left => px(0.),
                            TextAlign::Center => (bounds.size.width - row.width()) / 2.,
                            TextAlign::Right => bounds.size.width - row.width(),
                        };
                    for (font, glyphs) in row.runs() {
                        for glyph in glyphs {
                            let index = offset + glyph.index;
                            // Color emoji are already painted by GPUI independently of text color.
                            if glyph.is_emoji {
                                continue;
                            }
                            let Some((_, color)) =
                                self.colors.iter().find(|(range, _)| range.contains(&index))
                            else {
                                continue;
                            };
                            let source_index = line.source_index_for_rendered_index(index);
                            let position =
                                arrivals.partition_point(|(offset, _)| *offset <= source_index);
                            let remaining = position
                                .checked_sub(1)
                                .and_then(|index| arrivals.get(index))
                                .map_or(0., |(_, remaining)| *remaining);
                            let origin = point(
                                left + glyph.position.x,
                                top + baseline + glyph.position.y + px(4. * remaining),
                            );
                            window
                                .paint_glyph(
                                    origin,
                                    font,
                                    glyph.id,
                                    layout.font_size(),
                                    color.opacity(1. - 0.92 * remaining),
                                )
                                .log_err();
                        }
                    }
                    top += height;
                }
                offset += layout.len() + 1;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn focus_stream_caps_bursts_and_keeps_graphemes_together(cx: &mut gpui::TestAppContext) {
        let mut stream = StreamingText::default();
        let now = cx.background_executor.now();
        let first = "a\u{306}\u{301}👩‍💻";
        stream.observe(first, true, now);
        assert_eq!(stream.arrivals.len(), 2);
        assert_eq!(
            stream.arrivals.back().map(|(offset, _)| *offset),
            Some("a\u{306}\u{301}".len())
        );
        let burst = format!("{first}{}", "λ".repeat(2048));
        stream.observe(&burst, true, now);
        assert_eq!(stream.arrivals.len(), MAX_GRAPHEMES);
        assert!(
            stream
                .arrivals
                .iter()
                .all(|(_, start)| *start <= now + STAGGER)
        );
        cx.executor().advance_clock(RISE + STAGGER);
        stream.observe(&burst, true, cx.background_executor.now());
        assert!(stream.arrivals.is_empty());
    }

    #[gpui::test]
    fn focus_stream_keeps_one_start_time_for_split_accents_and_emoji(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut stream = StreamingText::default();
        let start = cx.background_executor.now();
        stream.observe("a", true, start);
        cx.executor().advance_clock(Duration::from_millis(16));
        let next = cx.background_executor.now();
        stream.observe("a\u{306}\u{301}👩", true, next);
        stream.observe("a\u{306}\u{301}👩\u{200d}💻", true, next);
        assert_eq!(stream.arrivals.len(), 2);
        assert_eq!(stream.arrivals.front(), Some(&(0, start)));
        assert_eq!(
            stream.arrivals.back(),
            Some(&("a\u{306}\u{301}".len(), next))
        );
    }

    #[gpui::test]
    fn focus_stream_skips_history_and_never_replays_skipped_text(cx: &mut gpui::TestAppContext) {
        let now = cx.background_executor.now();
        let mut stream = StreamingText::default();
        stream.observe("old", false, now);
        stream.observe("old text", true, now);
        assert_eq!(stream.arrivals.front(), Some(&(3, now)));
        stream.observe("old text", false, now);
        stream.observe("old text", true, now);
        assert!(stream.arrivals.is_empty());
        stream.observe("old text!", true, now);
        assert_eq!(stream.arrivals.front(), Some(&(8, now)));
        stream.observe("", true, now);
        assert!(stream.arrivals.is_empty());
    }
}
