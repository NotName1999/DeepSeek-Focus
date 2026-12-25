use super::*;
use std::cell::Cell;
use theme_settings::ThemeSettings;

const DISCLOSURE_DURATION: Duration = Duration::from_millis(180);
const PREVIEW_LINES: usize = 3;

pub(super) fn bubble_width(blocks: &[acp_v2::ContentBlock], window: &Window, cx: &App) -> Pixels {
    let [acp_v2::ContentBlock::Text(content)] = blocks else {
        return px(680.);
    };
    if content.text.len() > 512 || content.text.contains(['\r', '\n']) {
        return px(680.);
    }
    let settings = ThemeSettings::get_global(cx);
    let style = TextStyle {
        font_family: settings.agent_ui_font_family().clone(),
        font_fallbacks: settings.ui_font.fallbacks.clone(),
        font_features: settings.ui_font.features.clone(),
        font_weight: settings.ui_font.weight,
        ..Default::default()
    };
    let line = window.text_system().shape_line(
        content.text.clone().into(),
        settings.agent_ui_font_size(cx),
        &[style.to_run(content.text.len())],
        None,
    );
    (line.width.ceil() + px(56.)).max(px(76.))
}

pub(super) fn agent_label(entry: usize, native: bool, cx: &App) -> Div {
    let color = focus_accent(cx.theme().appearance == theme::Appearance::Light);
    h_flex()
        .gap_1p5()
        .pb_2()
        .debug_selector(move || format!("focus-agent-label-{entry}"))
        .child(
            Icon::new(if native {
                IconName::AiDeepSeek
            } else {
                IconName::Sparkle
            })
            .size(IconSize::Medium)
            .color(color),
        )
        .child(
            Label::new(if native {
                agent::NATIVE_AGENT_NAME
            } else {
                "Agent"
            })
            .size(LabelSize::Small)
            .weight(gpui::FontWeight::SEMIBOLD)
            .color(color),
        )
}

#[derive(Default, Clone)]
pub(super) struct ToolPreview {
    lines: Vec<String>,
    pub(super) files: Option<usize>,
    folders: usize,
    pub(super) code: Option<Rc<ReadCode>>,
    pub(super) preparing: bool,
}

pub(super) fn directory(call: &ToolCall, cx: &App) -> bool {
    call.tool_name.as_deref().or(call.name.as_deref()) == Some("list_directory")
        || call
            .label
            .read(cx)
            .source()
            .ends_with("directory's contents")
}

fn basename(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
}

fn path_for_call<'a>(call: &'a ToolCall, cx: &'a App) -> Option<&'a str> {
    call.raw_input
        .as_ref()
        .and_then(|value| value.get("path")?.as_str())
        .or_else(|| call.locations.first()?.path.to_str())
        .or_else(|| {
            call.label
                .read(cx)
                .source()
                .strip_prefix("List the ")?
                .strip_suffix(" directory's contents")
                .map(|path| path.trim_matches('`'))
        })
}

#[derive(IntoElement)]
pub(super) struct ToolViewport {
    pub id: ElementId,
    pub selector: String,
    pub handle: ScrollHandle,
    pub max_height: gpui::Rems,
    pub wide: bool,
    pub content: AnyElement,
}

impl RenderOnce for ToolViewport {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            selector,
            handle,
            max_height,
            wide,
            content,
        } = self;
        let axes = if wide {
            ui::ScrollAxes::Both
        } else {
            ui::ScrollAxes::Vertical
        };
        let body = div()
            .id(id.clone())
            .debug_selector(move || selector.clone())
            .w_full()
            .min_w_0()
            .max_h(max_height)
            .track_scroll(&handle)
            .restrict_scroll_to_axis()
            .map(|body| {
                if wide {
                    body.flex().items_start().overflow_scroll()
                } else {
                    body.overflow_y_scroll()
                }
            })
            .child(
                div()
                    .flex_none()
                    .when(!wide, |body| body.w_full())
                    .child(content),
            );
        let viewport = div()
            .w_full()
            .min_w_0()
            .relative()
            .child(body)
            .custom_scrollbars(
                ui::Scrollbars::always_visible(axes)
                    .id(id)
                    .tracked_scroll_handle(&handle)
                    .notify_content(),
                window,
                cx,
            );
        // The native scroll listener must update the offset before the outer list sees the event.
        div()
            .w_full()
            .min_w_0()
            .child(viewport)
            .on_scroll(move |event, _, cx| {
                let limit = handle.max_offset();
                let delta = event.delta.pixel_delta(px(1.));
                if (limit.y > px(0.) && delta.y != px(0.))
                    || (limit.x > px(0.) && delta.x != px(0.))
                {
                    cx.stop_propagation();
                }
            })
    }
}

#[derive(Clone)]
struct ReadWindow {
    rows: std::ops::Range<usize>,
    text: SharedString,
    gutter: Option<SharedString>,
}

pub(super) struct ReadCode {
    text: SharedString,
    first_number: Option<u32>,
    line_count: usize,
    line_starts: Vec<usize>,
    longest_line: usize,
    highlights: language::ResolvedHighlights,
    visible: RefCell<Option<ReadWindow>>,
}

#[derive(IntoElement)]
pub(super) struct ReadBody {
    pub entry: usize,
    pub code: Rc<ReadCode>,
    pub scroll: Option<ScrollHandle>,
}

impl RenderOnce for ReadBody {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        // The parent scrollbar advances its smooth wheel offset during layout.
        // Sample it here so a fast wheel gesture paints the current frame's rows.
        self.code
            .render(self.entry, false, self.scroll.as_ref(), cx)
    }
}

impl ReadCode {
    async fn prepare(
        source: SharedString,
        path: Option<PathBuf>,
        languages: Arc<language::LanguageRegistry>,
    ) -> Option<Self> {
        let (tag, raw) = parse_single_fenced_code_block(&source)
            .map(|(tag, code)| (tag.trim(), code))
            .unwrap_or(("", source.as_ref()));
        if raw.is_empty() || raw.starts_with("SUCCESS: File outline retrieved.") {
            return None;
        }
        let mut language = None;
        if let Some(path) = path.as_deref() {
            language = languages.load_language_for_file_path(path).await.ok();
        }
        if language.is_none() && !tag.is_empty() {
            language = languages
                .load_language_for_file_path(Path::new(tag))
                .await
                .ok();
            if language.is_none()
                && let Some(name) = tag.split_whitespace().next()
            {
                language = languages.language_for_name_or_extension(name).await.ok();
            }
        }
        if language.is_none()
            && path
                .as_deref()
                .and_then(Path::extension)
                .is_some_and(|extension| extension.eq_ignore_ascii_case("inl"))
        {
            language = languages.language_for_name_or_extension("cpp").await.ok();
        }
        let language = language.unwrap_or_else(|| language::PLAIN_TEXT.clone());
        let (text, first_number, line_count) = if let Some(parsed) = parse_cat_numbered_code(raw) {
            (
                SharedString::from(parsed.code),
                Some(parsed.first_number),
                parsed.line_count,
            )
        } else {
            (
                SharedString::from(raw.to_owned()),
                None,
                raw.lines().count(),
            )
        };
        let mut line_starts = Vec::with_capacity(line_count);
        let mut longest_line = 0;
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            line_starts.push(offset);
            let content = strip_line_ending(line);
            let columns = if content.is_ascii() && !content.as_bytes().contains(&b'\t') {
                content.len()
            } else {
                content
                    .chars()
                    .map(|character| match character {
                        '\t' => 8,
                        character if character.is_ascii() => 1,
                        _ => 2,
                    })
                    .sum::<usize>()
            };
            longest_line = longest_line.max(columns);
            offset += line.len();
        }
        // A numbered last row can be empty after stripping its line number.
        line_starts.resize(line_count, text.len());
        let highlights = language.highlight_text_resolved(text.as_ref(), 0..text.len());
        Some(Self {
            text,
            first_number,
            line_count,
            line_starts,
            longest_line,
            highlights,
            visible: RefCell::default(),
        })
    }

    pub(super) fn copy_button(&self, entry: usize) -> impl IntoElement + use<> {
        CopyButton::new(format!("copy-focus-code-{entry}"), self.text.clone())
            .tooltip_label("Copy Code")
    }

    fn visible_lines(&self, rows: std::ops::Range<usize>) -> ReadWindow {
        let mut visible = self.visible.borrow_mut();
        if let Some(window) = visible.as_ref().filter(|window| window.rows == rows) {
            return window.clone();
        }

        let text = if rows.start == 0 && rows.end == self.line_count {
            self.text.clone()
        } else {
            let start = self
                .line_starts
                .get(rows.start)
                .copied()
                .unwrap_or(self.text.len());
            let end = self.line_starts.get(rows.end).copied();
            let lines = self
                .text
                .get(start..end.unwrap_or(self.text.len()))
                .unwrap_or_default();
            SharedString::new(if end.is_some() {
                strip_line_ending(lines)
            } else {
                lines
            })
        };
        let gutter = self.first_number.map(|first| {
            let digits = first
                .saturating_add(self.line_count.saturating_sub(1) as u32)
                .to_string()
                .len();
            SharedString::from(
                rows.clone()
                    .map(|index| format!("{:>digits$}", first.saturating_add(index as u32)))
                    .join("\n"),
            )
        });
        let window = ReadWindow { rows, text, gutter };
        *visible = Some(window.clone());
        window
    }

    pub(super) fn render(
        &self,
        entry: usize,
        preview: bool,
        scroll: Option<&ScrollHandle>,
        cx: &App,
    ) -> AnyElement {
        let settings = ThemeSettings::get_global(cx);
        let font_size = settings.agent_buffer_font_size(cx);
        let line_height = ToolPreview::line_height(cx);
        let virtualized = !preview && self.line_count > 128 && scroll.is_some();
        let (start, end) = if virtualized && let Some(handle) = scroll {
            let top = (f32::from(-handle.offset().y) / f32::from(line_height)).max(0.) as usize;
            let visible =
                (f32::from(handle.bounds().size.height) / f32::from(line_height)).ceil() as usize;
            // Keep the same shaped text across small wheel movements and horizontal drags.
            const BLOCK: usize = 12;
            let anchor = top.min(self.line_count.saturating_sub(1)) / BLOCK * BLOCK;
            (
                anchor.saturating_sub(BLOCK),
                (anchor + visible.max(16) + 2 * BLOCK).min(self.line_count),
            )
        } else {
            (
                0,
                if preview {
                    self.line_count.min(PREVIEW_LINES)
                } else {
                    self.line_count
                },
            )
        };
        let start_byte = self.line_starts.get(start).copied().unwrap_or_default();
        let ReadWindow { text, gutter, .. } = self.visible_lines(start..end);
        let syntax = cx.theme().syntax();
        let style = TextStyle {
            font_family: settings.agent_buffer_font_family().clone(),
            font_fallbacks: settings.buffer_font.fallbacks.clone(),
            font_features: settings.buffer_font.features.clone(),
            font_weight: settings.buffer_font.weight,
            font_size: font_size.into(),
            color: cx.theme().colors().text,
            ..Default::default()
        };
        let mut runs = Vec::new();
        let mut offset = 0;
        let highlights = &self.highlights.runs;
        let first_run = highlights.partition_point(|(range, _)| range.end <= start_byte);
        for (range, highlight) in highlights
            .iter()
            .skip(first_run)
            .take_while(|(range, _)| range.start < start_byte + text.len())
        {
            let range =
                range.start.saturating_sub(start_byte)..range.end.saturating_sub(start_byte);
            if range.start > offset {
                runs.push(style.to_run(range.start - offset));
            }
            let end = range.end.min(text.len());
            let mut highlighted = style.clone();
            if let Some(color) = syntax.get(*highlight) {
                highlighted = highlighted.highlight(*color);
            }
            runs.push(highlighted.to_run(end - range.start));
            offset = end;
        }
        if offset < text.len() {
            runs.push(style.to_run(text.len() - offset));
        }
        let code = StyledText::new(text).with_runs(runs);
        h_flex()
            .debug_selector(move || format!("focus-code-{entry}-{preview}"))
            .when(preview, |this| this.w_full().min_w_0())
            .when(virtualized, |this| {
                // Keep the scroll extent stable when the widest line leaves the visible range.
                let width = cx
                    .text_system()
                    .ch_advance(cx.text_system().resolve_font(&style.font()), font_size)
                    .unwrap_or(font_size);
                this.h(line_height * self.line_count as f32 + px(24.))
                    .min_w(width * (self.longest_line + 12) as f32 + px(24.))
            })
            .items_start()
            .relative()
            .whitespace_nowrap()
            .text_size(font_size)
            .line_height(line_height)
            .when(!preview, |this| this.p(px(12.)))
            .when(virtualized, |this| {
                this.pt(px(12.) + line_height * start as f32)
            })
            .when_some(gutter, |this, gutter| {
                let mut muted = style.clone();
                muted.color = cx.theme().colors().text_muted;
                let run = muted.to_run(gutter.len());
                this.child(
                    div()
                        .flex_none()
                        .pr_3()
                        .child(StyledText::new(gutter).with_runs(vec![run])),
                )
            })
            .child(
                div()
                    .flex()
                    .when(preview, |this| this.flex_1().min_w_0().overflow_hidden())
                    .when(!preview, |this| this.flex_none())
                    .child(div().flex_none().child(code)),
            )
            .into_any_element()
    }
}

struct CachedPreview {
    source: SharedString,
    directory: bool,
    file: bool,
    path: Option<PathBuf>,
    preview: ToolPreview,
    _task: Option<Task<()>>,
}

pub(super) struct PreviewCache(RefCell<LruCache<acp_v2::ToolCallId, CachedPreview>>);

impl Default for PreviewCache {
    fn default() -> Self {
        Self(RefCell::new(LruCache::new(
            NonZeroUsize::new(48).unwrap_or(NonZeroUsize::MIN),
        )))
    }
}

impl PreviewCache {
    pub(super) fn get(
        &self,
        call: &ToolCall,
        project: &WeakEntity<Project>,
        cx: &Context<ThreadView>,
    ) -> ToolPreview {
        let directory = directory(call, cx);
        let [content] = call.content() else {
            return ToolPreview::read(
                call.content()
                    .iter()
                    .filter_map(|item| item.text_content(cx)),
                directory,
            );
        };
        let Some(markdown) = content
            .markdown()
            .filter(|_| content.text_content(cx).is_some())
        else {
            return ToolPreview::read(content.text_content(cx), directory);
        };
        let source = markdown.read(cx).source();
        let path = path_for_call(call, cx).map(Path::new);
        let file = !directory
            && call.status() == ToolCallStatus::Completed
            && (call.tool_name.as_deref().or(call.name.as_deref()) == Some("read_file")
                || (matches!(call.kind(), acp_v2::ToolKind::Read)
                    && (path.is_some() || source.starts_with("```"))));
        let mut cache = self.0.borrow_mut();
        if let Some(cached) = cache.get(&call.id)
            && &cached.source == source
            && cached.directory == directory
            && cached.file == file
            && cached.path.as_deref() == path
            && cached
                .preview
                .code
                .as_ref()
                .is_none_or(|code| code.highlights.is_current())
        {
            return cached.preview.clone();
        }
        let path = path.map(Path::to_path_buf);
        let mut preview = ToolPreview::default();
        let task = if file && let Some(project) = project.upgrade() {
            preview.preparing = true;
            let languages = project.read(cx).languages().clone();
            let id = call.id.clone();
            let source = source.clone();
            let path = path.clone();
            let prepare = cx
                .background_executor()
                .spawn(ReadCode::prepare(source, path, languages));
            Some(cx.spawn(async move |this, cx| {
                let code = prepare.await;
                this.update(cx, |this, cx| {
                    if let Some(cached) = this.tool_previews.0.borrow_mut().get_mut(&id) {
                        cached.preview = match code {
                            Some(code) => ToolPreview {
                                code: Some(Rc::new(code)),
                                ..Default::default()
                            },
                            None => ToolPreview::read([cached.source.as_ref()], false),
                        };
                        cx.notify();
                    }
                })
                .log_err();
            }))
        } else {
            preview = ToolPreview::read([source.as_ref()], directory);
            None
        };
        cache.put(
            call.id.clone(),
            CachedPreview {
                source: source.clone(),
                directory,
                file,
                path,
                preview: preview.clone(),
                _task: task,
            },
        );
        preview
    }
}

impl ToolPreview {
    pub(super) fn read<'a>(blocks: impl IntoIterator<Item = &'a str>, directory: bool) -> Self {
        let mut preview = Self::default();
        let mut files = false;
        for line in blocks.into_iter().flat_map(str::lines) {
            let line = line.trim_end();
            if line.is_empty() || line.starts_with("```") {
                continue;
            }
            if directory {
                match line {
                    "# Folders:" | "# Files:" => {
                        files = line == "# Files:";
                        preview.files.get_or_insert(0);
                        continue;
                    }
                    _ if line.ends_with(" is empty.") => preview.files = Some(0),
                    _ if files => {
                        *preview.files.get_or_insert(0) += 1;
                    }
                    _ if preview.files.is_some() => preview.folders += 1,
                    _ => {}
                }
            }
            if preview.lines.len() < PREVIEW_LINES {
                let mut characters = line.chars();
                let mut text: String = characters.by_ref().take(260).collect();
                if characters.next().is_some() {
                    text.push('…');
                }
                preview.lines.push(text);
            }
            if !directory && preview.lines.len() == PREVIEW_LINES {
                break;
            }
        }
        preview
    }

    fn line_height(cx: &App) -> Pixels {
        (ThemeSettings::get_global(cx).agent_buffer_font_size(cx) * 1.4).ceil()
    }

    fn height(&self, cx: &App) -> Pixels {
        let count = self
            .code
            .as_ref()
            .map_or(self.lines.len(), |code| code.line_count.min(PREVIEW_LINES));
        if count == 0 {
            return px(0.);
        }
        px(16.) + Self::line_height(cx) * count as f32
    }

    fn render(
        self,
        entry: usize,
        id: &acp_v2::ToolCallId,
        failed: bool,
        cx: &Context<ThreadView>,
    ) -> Option<AnyElement> {
        if self.lines.is_empty() && self.code.is_none() {
            return None;
        }
        let light = cx.theme().appearance == theme::Appearance::Light;
        let accent = focus_accent(light);
        let hover = accent.color(cx).opacity(0.05);
        let settings = ThemeSettings::get_global(cx);
        let mut font = settings.buffer_font.clone();
        font.family = settings.agent_buffer_font_family().clone();
        let line_height = Self::line_height(cx);
        let directory = self.files.is_some();
        let height = self.height(cx);
        let text_color = if failed {
            cx.theme().status().error
        } else {
            cx.theme().colors().text
        };
        let content = if let Some(code) = self.code {
            code.render(entry, true, None, cx)
        } else {
            v_flex()
                .w_full()
                .min_w_0()
                .font(font)
                .text_size(settings.agent_buffer_font_size(cx))
                .line_height(line_height)
                .text_color(text_color)
                .children(self.lines.into_iter().enumerate().map(|(index, line)| {
                    let folder = index < self.folders;
                    let label = if directory {
                        basename(&line).to_owned()
                    } else {
                        line
                    };
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .h(line_height)
                        .gap_2()
                        .when(directory, |row| {
                            row.child(
                                Icon::new(if folder {
                                    IconName::Folder
                                } else {
                                    IconName::File
                                })
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                            )
                        })
                        .child(div().flex_1().min_w_0().truncate().child(label))
                }))
                .into_any_element()
        };
        Some(
            v_flex()
                .id(("focus-tool-preview", entry))
                .debug_selector(move || format!("focus-tool-preview-{entry}"))
                .h(height)
                .w_full()
                .px_3()
                .py(px(8.))
                .min_w_0()
                .overflow_hidden()
                .hover(move |style| style.bg(hover))
                .cursor_pointer()
                .child(content)
                .on_click(toggle(entry, id, cx))
                .into_any_element(),
        )
    }
}

pub(super) fn directory_title(call: &ToolCall, cx: &App) -> Div {
    let accent = focus_accent(cx.theme().appearance == theme::Appearance::Light);
    let directory = path_for_call(call, cx)
        .map(basename)
        .filter(|path| !path.is_empty());
    h_flex()
        .flex_1()
        .min_w_0()
        .gap_2()
        .overflow_hidden()
        .child(
            Icon::new(IconName::Folder)
                .color(accent)
                .size(IconSize::Small),
        )
        .child(Label::new("List directory").weight(gpui::FontWeight::SEMIBOLD))
        .when_some(directory, |this, path| {
            this.child(
                div().min_w_0().truncate().child(
                    Label::new(path.to_owned())
                        .color(Color::Muted)
                        .buffer_font(cx),
                ),
            )
        })
}

fn summary_text(source: &str) -> String {
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("```"));
    let Some(first) = lines.next() else {
        return String::new();
    };
    let mut text = first.chars().take(140).collect::<String>();
    if text.len() < first.len() || lines.next().is_some() {
        text.push('…');
    }
    text
}

fn read_summary(label: &str) -> (&str, Option<&str>) {
    let text = label.strip_prefix("Read file ").unwrap_or(label);
    let (file, range) = match text.rsplit_once(" (") {
        Some((file, suffix))
            if suffix.ends_with(')')
                && (suffix.starts_with("lines ") || suffix.starts_with("from line ")) =>
        {
            (file, suffix.strip_suffix(')'))
        }
        _ => (text, None),
    };
    (file.trim_matches('`'), range)
}

pub(super) fn completed_row(entry: usize, call: &ToolCall, cx: &Context<ThreadView>) -> AnyElement {
    let command = matches!(call.kind(), acp_v2::ToolKind::Execute);
    let source = call.label.read(cx).source();
    let (target, detail) = if command {
        let command = call
            .raw_input
            .as_ref()
            .and_then(|input| input.get("command")?.as_str())
            .unwrap_or(source);
        let elapsed = call.terminals().next().and_then(|terminal| {
            let terminal = terminal.read(cx);
            let duration = terminal
                .output()?
                .ended_at
                .duration_since(terminal.started_at());
            Some(if duration < Duration::from_secs(1) {
                format!("{} ms", duration.as_millis())
            } else {
                duration_alt_display(duration).to_string()
            })
        });
        (summary_text(command), elapsed)
    } else {
        let (label, range) = read_summary(source);
        let path = path_for_call(call, cx).unwrap_or(label);
        let range = range.map(str::to_owned).or_else(|| {
            let input = call.raw_input.as_ref()?;
            let start = input
                .get("start_line")
                .and_then(|line| line.as_u64())
                .unwrap_or(1);
            let end = input.get("end_line")?.as_u64()?;
            Some(format!("lines {start}-{end}"))
        });
        (
            if path == "Read file" {
                String::new()
            } else {
                summary_text(basename(path))
            },
            range,
        )
    };
    let colors = cx.theme().colors();
    h_flex()
        .id(("completed-tool", entry))
        .debug_selector(move || format!("completed-tool-{entry}"))
        .mx_5()
        .my_1()
        .px_3()
        .h(px(34.))
        .gap_2()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(9.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface_background)
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(colors.element_hover)
                .border_color(colors.text_accent.opacity(0.45))
        })
        .child(
            Icon::new(if command {
                IconName::Terminal
            } else {
                IconName::File
            })
            .size(IconSize::Small)
            .color(Color::Accent),
        )
        .child(
            div().flex_none().child(
                Label::new(if command { "Run" } else { "Read" })
                    .weight(gpui::FontWeight::SEMIBOLD)
                    .size(LabelSize::Small),
            ),
        )
        .child(
            div().flex_1().min_w_0().overflow_hidden().child(
                Label::new(target)
                    .color(Color::Muted)
                    .buffer_font(cx)
                    .truncate(),
            ),
        )
        .when_some(detail, |row, detail| {
            row.child(
                div()
                    .flex_none()
                    .rounded_md()
                    .px_1p5()
                    .py_0p5()
                    .bg(colors.text.opacity(0.055))
                    .child(
                        Label::new(detail)
                            .color(Color::Muted)
                            .size(LabelSize::XSmall),
                    ),
            )
        })
        .child(
            Icon::new(IconName::Check)
                .size(IconSize::Small)
                .color(Color::Success),
        )
        .child(
            Icon::new(IconName::ChevronDown)
                .color(Color::Muted)
                .size(IconSize::Small),
        )
        .on_click(toggle(entry, &call.id, cx))
        .into_any_element()
}

pub(super) fn card(this: Div, failed: bool, cx: &App) -> Div {
    this.my_1()
        .rounded(px(9.))
        .border_1()
        .overflow_hidden()
        .border_color(if failed {
            cx.theme().status().error.opacity(0.55)
        } else {
            cx.theme().colors().border
        })
        .bg(cx.theme().colors().surface_background)
}

fn status_label(status: ToolCallStatus) -> (&'static str, IconName, Color) {
    match status {
        ToolCallStatus::Pending => ("Pending", IconName::Circle, Color::Muted),
        ToolCallStatus::InProgress => ("Running", IconName::LoadCircle, Color::Accent),
        ToolCallStatus::Completed => ("Completed", IconName::Check, Color::Success),
        ToolCallStatus::WaitingForConfirmation => {
            ("Awaiting approval", IconName::Lock, Color::Warning)
        }
        ToolCallStatus::Paused => ("Paused", IconName::DebugPause, Color::Warning),
        ToolCallStatus::Failed => ("Failed", IconName::XCircle, Color::Error),
        ToolCallStatus::Rejected => ("Rejected", IconName::XCircle, Color::Warning),
        ToolCallStatus::Canceled => ("Canceled", IconName::Stop, Color::Muted),
    }
}

pub(super) fn status(status: ToolCallStatus, files: Option<usize>, cx: &App) -> Div {
    let (label, icon, color) = status_label(status);
    let running = status == ToolCallStatus::InProgress;
    let accent = cx.theme().colors().text_accent;
    h_flex()
        .flex_none()
        .gap_1()
        .px_1()
        .child(
            div()
                .rounded_full()
                .when(running, |this| {
                    this.bg(accent.opacity(0.10)).shadow(vec![
                        gpui::BoxShadow::new(px(0.), px(0.), accent.opacity(0.25))
                            .blur_radius(px(7.)),
                    ])
                })
                .child(
                    Icon::new(icon)
                        .size(IconSize::XSmall)
                        .color(color)
                        .when(running && !cx.reduce_motion(), |icon| {
                            icon.with_rotate_animation(1)
                        }),
                ),
        )
        .child(
            Label::new(match files {
                Some(count) if status == ToolCallStatus::Completed => {
                    format!("{count} {}", pluralize("file", count))
                }
                _ => label.to_owned(),
            })
            .size(LabelSize::Small)
            .color(color),
        )
}

pub(super) struct DisclosureMotion {
    started: gpui::Instant,
    from: f32,
    opening: bool,
    pub(super) keep_heading: bool,
    height: Rc<Cell<Option<Pixels>>>,
}

impl DisclosureMotion {
    fn new(opening: bool, previous: Option<&Self>, now: gpui::Instant) -> Self {
        Self {
            started: now,
            from: previous.map_or(if opening { 0. } else { 1. }, |motion| motion.progress(now)),
            opening,
            keep_heading: opening,
            height: previous
                .map(|motion| motion.height.clone())
                .unwrap_or_default(),
        }
    }

    fn progress(&self, now: gpui::Instant) -> f32 {
        let time = ((now - self.started).as_secs_f32() / DISCLOSURE_DURATION.as_secs_f32()).min(1.);
        let eased = time * time * (3. - 2. * time);
        let target = if self.opening { 1. } else { 0. };
        self.from + (target - self.from) * eased
    }

    pub(super) fn active(&self, now: gpui::Instant) -> bool {
        now - self.started < DISCLOSURE_DURATION
    }
}

pub(super) fn toggle(
    entry: usize,
    id: &acp_v2::ToolCallId,
    cx: &Context<ThreadView>,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let id = id.clone();
    cx.listener(move |this, _, window, cx| {
        cx.stop_propagation();
        let opening = this.entry_view_state.update(cx, |state, _| {
            state.toggle_tool_call_expansion(&id);
            state.is_tool_call_expanded(&id)
        });
        if workspace::video_skin::installed(cx) {
            if opening {
                this.list_state.pause_following_tail();
            } else if this.list_state.logical_scroll_top().item_ix == entry {
                this.list_state.scroll_to(ListOffset {
                    item_ix: entry,
                    offset_in_item: px(0.),
                });
            }
            this.pending_scroll_save = true;
            this.schedule_save(cx);
            if !cx.reduce_motion() {
                let motion = DisclosureMotion::new(
                    opening,
                    this.tool_motion.get(&id),
                    cx.background_executor().now(),
                );
                this.tool_motion.insert(id.clone(), motion);
            }
        }
        if opening {
            this.materialize_tool_call_views(entry, window, cx);
        }
        this.refresh_thread_search(window, cx);
        cx.notify();
    })
}

impl ThreadView {
    pub(super) fn tool_output(
        &self,
        entry: usize,
        call: &ToolCall,
        preview: ToolPreview,
        content: Option<AnyElement>,
        expanded: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let failed = call.status() == ToolCallStatus::Failed;
        let Some(motion) = self
            .tool_motion
            .get(&call.id)
            .filter(|motion| motion.opening == expanded)
        else {
            return if expanded {
                content
            } else {
                preview.render(entry, &call.id, failed, cx)
            };
        };
        let progress = motion.progress(cx.background_executor().now());
        let compact =
            crate::entry_view_state::finished_successfully(call, cx) && !directory(call, cx);
        let preview_height = if compact { px(0.) } else { preview.height(cx) };
        let measured = motion.height.clone();
        let full_height = measured.get();
        let height = full_height
            .map(|height| preview_height + (height - preview_height) * progress)
            .or_else(|| expanded.then_some(preview_height));
        // Measure the actual Markdown layout inside a clipped container. Wrapped text,
        // code and deferred parsing make estimated line counts unreliable here.
        Some(
            v_flex()
                .relative()
                .w_full()
                .overflow_hidden()
                .when_some(height, |this, height| this.h(height))
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        measured.set(Some(bounds.size.height));
                    }
                })
                .child(
                    div()
                        .w_full()
                        .flex_none()
                        .opacity(progress)
                        .children(content),
                )
                .when(!compact && progress < 1., |this| {
                    this.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .opacity(1. - progress)
                            .children(preview.render(entry, &call.id, failed, cx)),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_summary_is_a_single_unicode_safe_line() {
        assert_eq!(
            summary_text("```\r\n  cargo build\r\nnext\r\n```"),
            "cargo build…"
        );
        assert_eq!(summary_text(&"文".repeat(400)).chars().count(), 141);
        assert_eq!(summary_text("README.md"), "README.md");
        assert_eq!(
            read_summary("Read file `docs/界.md` (lines 1-65)"),
            ("docs/界.md", Some("lines 1-65"))
        );
        assert_eq!(
            read_summary("Read file `a (copy).rs`"),
            ("a (copy).rs", None)
        );
        assert_eq!(summary_text("echo `date`"), "echo `date`");
    }

    #[test]
    fn focus_preview_counts_files_and_keeps_three_lines() {
        let paths = (0..120)
            .map(|index| format!("CppSDK/file-{index}.hpp"))
            .join("\n");
        let preview = ToolPreview::read(["# Files:", paths.as_str()], true);
        assert_eq!(preview.files, Some(120));
        assert_eq!(basename("CppSDK\\Assertions.inl"), "Assertions.inl");
        assert_eq!(basename("CppSDK/BasicType.h"), "BasicType.h");
        assert_eq!(
            preview.lines,
            [
                "CppSDK/file-0.hpp",
                "CppSDK/file-1.hpp",
                "CppSDK/file-2.hpp"
            ]
        );
        let mixed = ToolPreview::read(["# Folders:\r\na\r\nb\r\n\r\n# Files:\r\nabc.rs\r\n"], true);
        assert_eq!(mixed.files, Some(1));
        assert_eq!(mixed.lines, ["a", "b", "abc.rs"]);
        assert_eq!(ToolPreview::read(["# Folders:\nonly"], true).files, Some(0));
        assert_eq!(ToolPreview::read(["empty is empty."], true).files, Some(0));
        let text = ToolPreview::read(["error", "a\nb\nc\nd"], false);
        assert_eq!(text.lines, ["error", "a", "b"]);
        assert_eq!(text.files, None);
    }

    #[test]
    fn focus_code_accepts_windows_fences_without_final_newline() {
        let result = parse_single_fenced_code_block("```cpp\r\nint main() {}\r\n```");
        assert_eq!(result, Some(("cpp", "int main() {}")));
    }

    #[gpui::test]
    async fn focus_code_highlights_numbered_source_before_clipping(cx: &mut gpui::TestAppContext) {
        crate::test_support::init_test(cx);
        let language = language::rust_lang();
        cx.update(|cx| language.set_theme(cx.theme().syntax()));
        let languages = Arc::new(language::LanguageRegistry::test(cx.executor()));
        languages.add(language);
        let source = "```demo/main.rs\n    41\tfn main() {\n    42\t    /* Hello\n    43\t       world */\n    44\t}\n```\n";
        let code = ReadCode::prepare(source.into(), None, languages)
            .await
            .expect("Rust");
        assert_eq!(code.first_number, Some(41));
        assert_eq!(code.line_count, 4);
        let preview = code.visible_lines(0..3).text;
        assert_eq!(
            preview.as_ref(),
            "fn main() {\n    /* Hello\n       world */"
        );
        assert_eq!(
            code.visible_lines(0..code.line_count).text.as_ref(),
            "fn main() {\n    /* Hello\n       world */\n}"
        );
        assert!(
            code.highlights
                .runs
                .iter()
                .any(|(range, _)| range.start < preview.len())
        );
    }

    #[gpui::test]
    async fn focus_read_window_reuses_text_and_keeps_empty_last_row(cx: &mut gpui::TestAppContext) {
        crate::test_support::init_test(cx);
        let languages = Arc::new(language::LanguageRegistry::test(cx.executor()));
        let source = "     8\tfirst\n     9\tTiếng Việt with a long Unicode line\n    10\t";
        let code = ReadCode::prepare(source.into(), None, languages)
            .await
            .expect("plain text");
        let window = code.visible_lines(1..3);
        assert_eq!(
            window.text.as_str(),
            "Tiếng Việt with a long Unicode line\n"
        );
        assert_eq!(window.gutter.as_deref(), Some(" 9\n10"));
        assert!(std::ptr::eq(
            window.text.as_str(),
            code.visible_lines(1..3).text.as_str()
        ));
        assert_eq!(code.visible_lines(2..3).text.as_str(), "");
        assert_eq!(code.visible_lines(0..1).text.as_str(), "first");
    }

    #[gpui::test]
    fn focus_motion_reverses_and_respects_reduced_motion(cx: &mut gpui::TestAppContext) {
        let start = cx.background_executor.now();
        let open = DisclosureMotion::new(true, None, start);
        cx.executor().advance_clock(Duration::from_millis(90));
        let half = cx.background_executor.now();
        assert!((open.progress(half) - 0.5).abs() < 0.001);
        let close = DisclosureMotion::new(false, Some(&open), half);
        assert_eq!(open.progress(half), close.progress(half));
        cx.update(|cx| {
            assert!((0.0..1.0).contains(&session_motion(Some(start), cx)));
            cx.set_reduce_motion(true);
            assert_eq!(session_motion(Some(half), cx), 0.);
        });
        cx.executor().advance_clock(DISCLOSURE_DURATION);
        let end = cx.background_executor.now();
        assert!(!close.active(end));
        assert_eq!(close.progress(end), 0.);
        assert_eq!(open.progress(end), 1.);
    }
}
