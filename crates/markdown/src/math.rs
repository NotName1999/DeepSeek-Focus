use std::{
    borrow::Cow,
    ops::Range,
    sync::{Arc, LazyLock},
};

use collections::HashMap;
use gpui::{
    App, Asset, ClipboardItem, DevicePixels, Global, Hsla, Image, ImageCacheError, ImageFormat,
    RenderImage, ScrollHandle, Size, StyledImage, SvgSize, Window, img, size,
};
use latex_rust::{Color as MathColor, Dim, MathFont, MathStyle, ParseOptions, SvgOptions};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use ui::{ScrollAxes, Scrollbars, Tooltip, WithScrollbar, prelude::*};

use crate::{
    MarkdownElementBuilder,
    parser::{MarkdownEvent, PARSE_OPTIONS},
};

const MAX_FORMULA_BYTES: usize = 12 * 1024;
const MAX_DEPTH: usize = 96;

// A blank line or a Markdown list marker can split a display before the inline
// math parser sees it. Mask the interior with the same byte length. The renderer
// and clipboard always use the original source.
fn protect_displays(source: &str) -> Cow<'_, str> {
    let mut output = Cow::Borrowed(source);
    if !source.contains('\n') || !(source.contains("$$") || source.contains(r"\[")) {
        return output;
    }
    let mut code = Parser::new_ext(source, PARSE_OPTIONS)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            matches!(event, Event::Start(Tag::CodeBlock(_)) | Event::Code(_)).then_some(range)
        })
        .peekable();
    let mut opening = None;
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let start = offset + line.len() - line.trim_start().len();
        offset += line.len();
        let marker = line.trim();
        if !matches!(marker, "$$" | r"\[" | r"\]") {
            continue;
        }
        while code.peek().is_some_and(|range| range.end <= start) {
            code.next();
        }
        if code.peek().is_some_and(|range| range.contains(&start)) {
            opening = None;
            continue;
        }
        if let Some((begin, closing)) = opening.take()
            && marker == closing
            && start > begin + 2
            && start + 2 - begin <= MAX_FORMULA_BYTES
        {
            let body = &source[begin + 2..start];
            if !body.contains('`') && !body.contains("$$") && !body.trim().is_empty() {
                output
                    .to_mut()
                    .replace_range(begin..start + 2, &format!("$${}$$", "x".repeat(body.len())));
            }
        } else if marker != r"\]" {
            opening = Some((start, if marker == "$$" { "$$" } else { r"\]" }));
        }
    }
    output
}

pub(super) fn normalize_delimiters(source: &str) -> Cow<'_, str> {
    let mut output = protect_displays(source);
    if !(output.contains(r"\(") && output.contains(r"\)")
        || output.contains(r"\[") && output.contains(r"\]"))
    {
        return output;
    }

    let mut replacements = Vec::new();
    let mut opening = None;
    let mut in_code = false;
    let parser = Parser::new_ext(&output, PARSE_OPTIONS | Options::ENABLE_MATH);
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code = true,
            Event::End(TagEnd::CodeBlock) => in_code = false,
            Event::Text(_) if !in_code => {
                let Some(start) = range.start.checked_sub(1) else {
                    continue;
                };
                let Some(marker) = output.get(start..range.start + 1) else {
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
                            replacements.extend([offset, start]);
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
    for offset in replacements {
        output.to_mut().replace_range(offset..offset + 2, "$$");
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
        let mut remaining = 48 * 1024;
        for (range, event) in events {
            if !matches!(event, MarkdownEvent::Math) {
                continue;
            }
            let Some(raw) = source.get(range.clone()) else {
                continue;
            };
            if raw.len() > MAX_FORMULA_BYTES || raw.len() > remaining {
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
            cx.default_global::<RasterCache>()
                .0
                .entry(formula.image.id)
                .or_default()
                .users += 1;
        }
    }

    pub(super) fn release(&self, cx: &mut App) {
        for formula in self.0.values() {
            let cache = &mut cx.default_global::<RasterCache>().0;
            if let Some(entry) = cache.get_mut(&formula.image.id) {
                entry.users = entry.users.saturating_sub(1);
                if entry.users == 0
                    && let Some(entry) = cache.remove(&formula.image.id)
                {
                    for dimensions in entry.sizes {
                        cx.remove_asset::<FormulaRaster>(&(formula.image.clone(), dimensions));
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct RasterCache(HashMap<u64, RasterEntry>);

impl Global for RasterCache {}

#[derive(Default)]
struct RasterEntry {
    users: usize,
    sizes: Vec<Size<DevicePixels>>,
}

struct FormulaRaster;

impl Asset for FormulaRaster {
    type Source = (Arc<Image>, Size<DevicePixels>);
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        (image, dimensions): Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        async move {
            let tree = renderer.parse_svg(&image.bytes)?;
            Ok(renderer.render_parsed(&tree, SvgSize::ExactSize(dimensions))?)
        }
    }
}

fn normalize_row_spacing(expression: &str) -> Cow<'_, str> {
    // latex-rust treats a TeX row gap such as \\[2em] as math in the next cell.
    let mut result = Cow::Borrowed(expression);
    for (offset, _) in expression.rmatch_indices(r"\\[") {
        let tail = &expression[offset + 3..];
        if let Some((gap, _)) = tail.split_once(']')
            && ["em", "ex", "pt", "mm", "cm", "mu", "in"]
                .iter()
                .any(|unit| {
                    gap.trim()
                        .strip_suffix(unit)
                        .is_some_and(|number| number.trim().parse::<f32>().is_ok())
                })
        {
            result
                .to_mut()
                .replace_range(offset + 2..offset + 4 + gap.len(), "");
        }
    }
    result
}

fn without_size_declarations(expression: &str) -> Cow<'_, str> {
    // latex-rust only supports math styles. Ignore text-size declarations in the
    // render copy, keeping token boundaries, escaped backslashes and source intact.
    let mut result = String::new();
    let mut start = 0;
    let mut characters = expression.char_indices().peekable();
    while let Some((offset, character)) = characters.next() {
        if character != '\\' {
            continue;
        }
        if !characters
            .peek()
            .is_some_and(|(_, next)| next.is_ascii_alphabetic())
        {
            characters.next();
            continue;
        }
        while characters
            .next_if(|(_, next)| next.is_ascii_alphabetic())
            .is_some()
        {}
        let end = characters
            .peek()
            .map_or(expression.len(), |(index, _)| *index);
        if matches!(
            &expression[offset..end],
            r"\tiny"
                | r"\scriptsize"
                | r"\footnotesize"
                | r"\small"
                | r"\normalsize"
                | r"\large"
                | r"\Large"
                | r"\LARGE"
                | r"\huge"
                | r"\Huge"
        ) {
            result.push_str(&expression[start..offset]);
            result.push(' ');
            start = end;
        }
    }
    if start == 0 {
        return Cow::Borrowed(expression);
    }
    result.push_str(&expression[start..]);
    Cow::Owned(result)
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
            .with_max_depth(MAX_DEPTH)
            .with_unicode_symbols(true)
            .with_ascii_relations(true);
        let expression = normalize_row_spacing(expression);
        let (node, _) = match latex_rust::parse_with_options(&expression, &options) {
            Ok(parsed) => parsed,
            Err(latex_rust::ParseError::Unknown(_)) => {
                let Cow::Owned(normalized) = without_size_declarations(&expression) else {
                    return None;
                };
                latex_rust::parse_with_options(&normalized, &options).ok()?
            }
            Err(_) => return None,
        };
        let layout = latex_rust::layout_with_max_depth(&node, font, style, MAX_DEPTH).ok()?;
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
            && width <= 240.0
            && height > 0.0
            && height <= 180.0
            && width * height <= 12_000.0)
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
        window: &mut Window,
        cx: &mut App,
    ) {
        let em = builder.text_style().font_size.to_pixels(window.rem_size())
            * if self.display { 1.35 } else { 1.15 };
        let scale = window.scale_factor();
        let desired = size(em * self.width, em * self.height).to_device_pixels(scale);
        let logical = desired.to_pixels(scale);
        let width = desired.width.0.max(1) as f32;
        let height = desired.height.0.max(1) as f32;
        let limit = (6144. / width.max(height))
            .min((8_000_000. / (width * height)).sqrt())
            .min(1.);
        let dimensions =
            desired.map(|value| DevicePixels(((value.0 as f32 * limit).round() as i32).max(1)));
        let image = self.image.clone();
        if let Some(entry) = cx.default_global::<RasterCache>().0.get_mut(&image.id)
            && !entry.sizes.contains(&dimensions)
        {
            entry.sizes.push(dimensions);
            // Keep two DPIs for windows on different monitors, not every zoom level.
            if entry.sizes.len() > 2 {
                let old = entry.sizes.remove(0);
                cx.remove_asset::<FormulaRaster>(&(image.clone(), old));
            }
        }
        let source = self.source.clone();
        let fallback = source.clone();
        builder.flush_text();
        let anchor = builder.render_source_anchor(range.clone());
        let raster = (image, dimensions);
        let artwork = img(move |window: &mut Window, cx: &mut App| {
            window.use_asset::<FormulaRaster>(&raster, cx)
        })
        .flex_none()
        .w(logical.width)
        .h(logical.height)
        .with_fallback(move || div().child(fallback.clone()).into_any_element());
        let scroll = window.use_keyed_state(("formula-scroll", range.start), cx, |_, _| {
            ScrollHandle::new()
        });
        let scroll = scroll.read(cx).clone();
        let element = div()
            .id(("markdown-formula", range.start))
            .relative()
            .min_w_0()
            .max_w_full()
            .when(self.display, |this| this.w_full().py_2())
            .when(!self.display, |this| {
                this.w(logical.width + px(4.)).px(px(2.0))
            })
            .when(!prevent_interaction, |this| {
                this.cursor_pointer()
                    .tooltip(Tooltip::text("Copy LaTeX"))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(source.to_string()));
                        cx.stop_propagation();
                    })
            })
            .child(anchor)
            .when(!prevent_interaction && self.display, |this| {
                this.custom_scrollbars(
                    Scrollbars::always_visible(ScrollAxes::Horizontal)
                        .id(("formula-bar", range.start))
                        .tracked_scroll_handle(&scroll)
                        .notify_content(),
                    window,
                    cx,
                )
            })
            .child(
                div()
                    .id(("formula-viewport", range.start))
                    .w_full()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&scroll)
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .w_full()
                            .min_w(logical.width)
                            .child(artwork),
                    ),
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
    fn long_aligned_display_survives_paragraphs_and_preserves_offsets() -> Result<()> {
        let mut raw = String::from(
            r"$$
\boxed{
\begin{aligned}
\mathfrak{X}_{\infty}
={}&\exp\!\left[
\frac{4i\sqrt{1+2\sqrt{1+3\sqrt{1+4\sqrt{1+\cdots}}}}}
{3\left(1+\cfrac{1^2}{2+\cfrac{3^2}{2+\cfrac{5^2}{2+\cfrac{7^2}{2+\cfrac{9^2}{2+\cfrac{11^2}{2+\cfrac{13^2}{2+\ddots}}}}}}}\right)}
\right]\\[2em]

",
        );
        for _ in 0..24 {
            raw.push_str(r"&+\frac{2\sqrt{2}}{9801}\left(\sum_{k=0}^{\infty}\frac{(4k)!(1103+26390k)}{(k!)^4 396^{4k}}\right)\\[1em]");
            raw.push('\n');
        }
        raw.push_str("\\end{aligned}}\n$$");
        assert!(raw.len() > 2048);
        let source = format!("Answer\n\n{raw}\n\nAfter $x$");
        assert_eq!(normalize_delimiters(&source).len(), source.len());
        let formulas = render(&source, &Formulas::default());
        let display = formulas
            .get("Answer\n\n".len())
            .context("missing long aligned display")?;
        assert_eq!(display.source.as_ref(), raw);
        assert!(display.height > 32.);
        assert!(
            formulas
                .get(source.find("$x$").context("missing tail")?)
                .is_some()
        );
        assert_eq!(normalize_row_spacing(r"x\\[2em]y\\[1ex]z"), r"x\\y\\z");
        Ok(())
    }

    #[test]
    fn boxed_display_with_size_declarations_preserves_source() -> Result<()> {
        let raw = r"$$
\boxed{
\begin{aligned}
&\exp\left\{
\frac{i}{2}
\sqrt[1013]{
\frac{
(1013!)^{2026}\,\mathcal{I}_{2026}
}{
\displaystyle\prod_{j=1}^{2026}(1013j)!
}
}
\right\}
\\[12pt]
&\qquad+\sum_{n=1}^{\infty}
\frac{6}{\pi^2n^2}
\\[14pt]
&=e^{i\pi}+1
\\[10pt]
&=\Huge 0
\end{aligned}
}
$$";
        let prefix = "Final result ✨\n\n";
        let source = format!("{prefix}{raw}\n\nNext $y$");
        let formulas = render(&source, &Formulas::default());
        let display = formulas.get(prefix.len()).context("missing boxed result")?;
        assert!(display.display && display.width > 0. && display.height > 0.);
        assert_eq!(display.source.as_ref(), raw);
        assert!(formulas.get(source.find("$y$").context("tail")?).is_some());
        assert_eq!(
            without_size_declarations(r"\\Huge\HugeX\Large{α}\tiny2"),
            r"\\Huge\HugeX {α} 2"
        );
        assert!(Formula::render(r"$$\Huge\unknownSymbol$$", gpui::white()).is_none());
        Ok(())
    }

    #[gpui::test]
    fn product_raster_matches_device_pixels(cx: &mut gpui::TestAppContext) {
        let formula = Formula::render(
            r"$$K=\prod_{k=1}^{\infty}\left(1+\frac{1}{k(k+2)}\right)^{\log_2 k}\approx 2.68545\ldots$$",
            gpui::white(),
        ).expect("valid product");
        for scale in [1., 1.25, 1.5, 2.] {
            let dimensions =
                size(px(20. * formula.width), px(20. * formula.height)).to_device_pixels(scale);
            let raster = (formula.image.clone(), dimensions);
            assert!(
                cx.update(|cx| cx.fetch_asset::<FormulaRaster>(&raster))
                    .is_none()
            );
            cx.run_until_parked();
            let image = cx
                .update(|cx| cx.fetch_asset::<FormulaRaster>(&raster))
                .expect("raster loaded")
                .expect("render product");
            assert_eq!(image.size(0), dimensions);
            let pixels = image.as_bytes(0).expect("first frame");
            assert!(
                pixels
                    .iter()
                    .skip(3)
                    .step_by(4)
                    .filter(|alpha| (1..255).contains(*alpha))
                    .count()
                    > 100
            );
        }
    }

    #[test]
    fn keeps_fenced_displays_and_streaming_source_intact() {
        let fenced = "~~~tex\n$$\nabc\n$$\n~~~\n\n$$\nunfinished";
        assert_eq!(normalize_delimiters(fenced), fenced);
        assert!(render(fenced, &Formulas::default()).is_empty());
        let oversized = format!("$$\n{}\n$$", "x".repeat(MAX_FORMULA_BYTES));
        assert!(render(&oversized, &Formulas::default()).is_empty());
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
