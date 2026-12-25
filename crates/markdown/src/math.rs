use std::{
    borrow::Cow,
    ops::Range,
    sync::{Arc, LazyLock},
};

use collections::HashMap;
use gpui::{App, ClipboardItem, Hsla, Image, ImageFormat, ObjectFit, StyledImage, Window, img};
use latex_rust::{Color as MathColor, Dim, MathFont, MathStyle, ParseOptions, SvgOptions};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use ui::{Tooltip, prelude::*};

use crate::{
    MarkdownElementBuilder,
    parser::{MarkdownEvent, PARSE_OPTIONS},
};

// Only translate delimiters in prose. Equal byte lengths keep selection, search and
// code block offsets in the original source even when the formula spans lines.
pub(super) fn normalize_delimiters(source: &str) -> Cow<'_, str> {
    if !(source.contains(r"\(") && source.contains(r"\)")
        || source.contains(r"\[") && source.contains(r"\]"))
    {
        return Cow::Borrowed(source);
    }

    let mut output = Cow::Borrowed(source);
    let mut opening = None;
    let mut in_code = false;
    let parser = Parser::new_ext(source, PARSE_OPTIONS | Options::ENABLE_MATH);
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code = true,
            Event::End(TagEnd::CodeBlock) => in_code = false,
            Event::Text(_) if !in_code => {
                let Some(start) = range.start.checked_sub(1) else {
                    continue;
                };
                let Some(marker) = source.get(start..range.start + 1) else {
                    continue;
                };
                match marker {
                    r"\(" => opening = Some((start, r"\)")),
                    r"\[" => opening = Some((start, r"\]")),
                    r"\)" | r"\]" => {
                        if let Some((offset, expected)) = opening.take()
                            && marker == expected
                            && start > offset + 2
                        {
                            output.to_mut().replace_range(offset..offset + 2, "$$");
                            output.to_mut().replace_range(start..start + 2, "$$");
                        }
                    }
                    _ => {}
                }
            }
            Event::End(
                TagEnd::Paragraph | TagEnd::Item | TagEnd::TableCell | TagEnd::Heading(_),
            )
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_) => opening = None,
            _ => {}
        }
    }
    output
}

#[derive(Clone, Debug, Default)]
pub(super) struct Formulas(Arc<HashMap<usize, Formula>>);

#[derive(Clone, Debug)]
pub(super) struct Formula {
    source: SharedString,
    color: Hsla,
    display: bool,
    width: f32,
    height: f32,
    image: Arc<Image>,
}

impl Formulas {
    pub(super) fn render(
        source: &str,
        events: &[(Range<usize>, MarkdownEvent)],
        previous: &Self,
        color: Hsla,
    ) -> Self {
        let mut formulas = HashMap::default();
        let mut remaining = 16_384;
        for (range, event) in events {
            if !matches!(event, MarkdownEvent::Math) {
                continue;
            }
            let Some(raw) = source.get(range.clone()) else {
                continue;
            };
            if raw.len() > 2048 || raw.len() > remaining {
                continue;
            }
            if raw.starts_with('$')
                && !raw.starts_with("$$")
                && source
                    .as_bytes()
                    .get(range.end)
                    .is_some_and(u8::is_ascii_digit)
            {
                continue;
            }
            remaining -= raw.len();
            if let Some(formula) = previous.get(range.start)
                && formula.color == color
                && formula.source.as_ref() == raw
            {
                formulas.insert(range.start, formula.clone());
            } else if let Some(formula) = Formula::render(raw, color) {
                formulas.insert(range.start, formula);
            }
        }
        Self(Arc::new(formulas))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn get(&self, offset: usize) -> Option<&Formula> {
        self.0.get(&offset)
    }

    pub(super) fn claim(&self, cx: &mut App) {
        for formula in self.0.values() {
            formula.image.claim_asset(cx);
        }
    }

    pub(super) fn release(&self, cx: &mut App) {
        for formula in self.0.values() {
            formula.image.clone().release_asset(cx);
        }
    }
}

impl Formula {
    fn render(raw: &str, color: Hsla) -> Option<Self> {
        static FONT: LazyLock<Result<MathFont, latex_rust::Error>> =
            LazyLock::new(MathFont::stix_two_math);
        let (expression, display) = [
            ("$$", "$$", true),
            (r"\[", r"\]", true),
            (r"\(", r"\)", false),
            ("$", "$", false),
        ]
        .into_iter()
        .find_map(|(start, end, display)| {
            Some((raw.strip_prefix(start)?.strip_suffix(end)?.trim(), display))
        })?;
        if expression.is_empty() || expression.contains('`') {
            return None;
        }
        let font = FONT.as_ref().ok()?;
        let style = if display {
            MathStyle::Display
        } else {
            MathStyle::Text
        };
        let options = ParseOptions::new()
            .with_unicode_symbols(true)
            .with_ascii_relations(true);
        let (node, _) = latex_rust::parse_with_options(expression, &options).ok()?;
        let layout = latex_rust::layout_with_max_depth(&node, font, style, 48).ok()?;
        let rgb = color.to_rgb();
        let channel = |value: f32| (value * 255.0).round() as u8;
        let options = SvgOptions {
            font_size_pt: Dim::from_i64(30),
            color: MathColor::rgb(channel(rgb.r), channel(rgb.g), channel(rgb.b)),
            display,
        };
        let svg = latex_rust::render_svg_with_metrics(&layout, font, &options).ok()?;
        let width = f32::from_bits(svg.width_pt.to_ieee32_bits()) / 30.0;
        let height = f32::from_bits(svg.height_pt.to_ieee32_bits()) / 30.0;
        // Cap both raster dimensions and area before GPUI decodes the image.
        if !(width > 0.0
            && width <= 100.0
            && height > 0.0
            && height <= 32.0
            && width * height <= 600.0)
        {
            return None;
        }
        Some(Self {
            source: raw.to_owned().into(),
            color,
            display,
            width,
            height,
            image: Arc::new(Image::from_bytes(ImageFormat::SVG, svg.svg.into_bytes())),
        })
    }

    pub(super) fn push(
        &self,
        builder: &mut MarkdownElementBuilder,
        range: Range<usize>,
        prevent_interaction: bool,
        window: &Window,
    ) {
        let em = builder.text_style().font_size.to_pixels(window.rem_size())
            * if self.display { 1.24 } else { 1.1 };
        let source = self.source.clone();
        let fallback = source.clone();
        builder.flush_text();
        let anchor = builder.render_source_anchor(range.clone());
        let element = div()
            .id(("markdown-formula", range.start))
            .relative()
            .flex()
            .min_w_0()
            .max_w_full()
            .items_center()
            .justify_center()
            .when(self.display, |this| this.w_full().py_2())
            .when(!self.display, |this| this.px(px(2.0)))
            .when(!prevent_interaction, |this| {
                this.cursor_pointer()
                    .tooltip(Tooltip::text("Copy LaTeX"))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(source.to_string()));
                        cx.stop_propagation();
                    })
            })
            .child(anchor)
            .child(
                img(self.image.clone())
                    .w(em * self.width)
                    .h(em * self.height)
                    .max_w_full()
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(move || div().child(fallback.clone()).into_any_element()),
            );
        builder.push_image_child(element);
        builder.modify_current_div(|parent| parent.items_center());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_markdown;
    use anyhow::{Context as _, Result};

    fn render(source: &str, previous: &Formulas) -> Formulas {
        let parsed = parse_markdown(source, false, false, true, true);
        Formulas::render(source, &parsed.events, previous, gpui::white())
    }

    #[test]
    fn renders_inline_and_display_equations_with_original_offsets() -> Result<()> {
        for (raw, display) in [
            (r"$x_i^{2} + \log_{2}(8)$", false),
            (r"\(\frac{1}{\sqrt{x}}\)", false),
            (r"$$\frac{-b\pm\sqrt{b^2-4ac}}{2a}$$", true),
            ("\\[\n\\sum_{i=1}^{n} i = \\frac{n(n+1)}{2}\n\\]", true),
            (r"$$\int_0^\pi \sin(x)\,dx = 2$$", true),
        ] {
            let source = format!("α **Answer** {raw} end");
            let formulas = render(&source, &Formulas::default());
            let start = source.find(raw).context("missing source")?;
            let formula = formulas
                .get(start)
                .with_context(|| format!("missing formula {raw}"))?;
            assert_eq!(formula.source.as_ref(), raw);
            assert_eq!(formula.display, display);
            assert!(std::str::from_utf8(&formula.image.bytes)?.contains("<path"));
            let streamed = render(&format!("{source} and $y^2$"), &formulas);
            let cached = streamed.get(start).context("missing cached formula")?;
            assert!(Arc::ptr_eq(&formula.image, &cached.image));
        }
        Ok(())
    }

    #[test]
    fn keeps_code_currency_escapes_and_unfinished_math_as_text() {
        let source = r"Prices $5 and $10, $25–$35. \$x\$.
`$a^2$` and `\(x\)`

```rust
let price = $x$;
\[x\]
```

$$\unknowncommand{1}$$

$\frac{1}{";
        assert!(render(source, &Formulas::default()).is_empty());
        assert_eq!(normalize_delimiters(source), source);
        let plain = parse_markdown(r"$x^2$", false, false, false, false);
        assert!(
            plain
                .events
                .iter()
                .all(|(_, event)| !matches!(event, MarkdownEvent::Math))
        );
    }

    #[test]
    fn respects_explicit_math_delimiters_near_prices() {
        let source = r"From $10 to $20. Use $x^2$ or \(\log_b x\) and $\frac{1}{2}$.";
        let formulas = render(source, &Formulas::default());
        assert_eq!(formulas.0.len(), 3);
    }
}
