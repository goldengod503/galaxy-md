use std::path::PathBuf;

use cosmic::app::Settings;
use cosmic::iced::border;
use cosmic::iced_core::event::{self, Event};
use cosmic::iced_core::keyboard;
use cosmic::iced_core::layout::{self, Layout};
use cosmic::iced_core::mouse::{self, ScrollDelta};
use cosmic::iced_core::overlay;
use cosmic::iced_core::renderer;
use cosmic::iced_core::text::Highlight;
use cosmic::iced_core::time::Instant;
use cosmic::iced_core::touch;
use cosmic::iced_core::widget::operation::{self, Operation};
use cosmic::iced_core::widget::{tree, Id, Tree, Widget};
use cosmic::iced_core::window;
use cosmic::iced_core::{
    padding, Background, Clipboard, Color, Length, Rectangle, Shell, Size, Vector,
};
use cosmic::iced_runtime::Appearance;
use cosmic::iced_widget::container;
use cosmic::iced_widget::scrollable::AbsoluteOffset;
use cosmic::iced_widget::text_editor as ied_text_editor;
use cosmic::theme;
use cosmic::widget::{markdown, scrollable, text_editor};
use cosmic::{executor, prelude::*, Core};

// Tokyo Night palette (Night variant) — mirrors enkia.tokyo-night.
const fn tn(hex: u32) -> Color {
    Color {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: 1.0,
    }
}

// Cap on the markdown file size we will read into memory (10 MB).
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

// Smooth-scroll tuning. SCROLL_STEP is the distance per wheel line in logical
// pixels; SCROLL_INITIAL_FRACTION applies an immediate chunk on the wheel tick
// itself for zero input latency; SCROLL_DECAY_RATE is the per-second
// exponential decay rate (~135ms settle, identical across 60/120/144/240Hz).
const SCROLL_STEP: f32 = 80.0;
const SCROLL_INITIAL_FRACTION: f32 = 0.30;
const SCROLL_DECAY_RATE: f32 = 24.0;
const SCROLL_SNAP_THRESHOLD: f32 = 0.5;
const SCROLL_MAX_DT: f32 = 0.05;

// Accumulates a new wheel delta into the pending scroll distance. Reversing
// direction discards leftover opposite momentum so direction changes feel
// immediate with no dead-zone.
fn accumulate_scroll_delta(pending: f32, delta: f32) -> f32 {
    if pending != 0.0 && pending.signum() != delta.signum() {
        delta
    } else {
        pending + delta
    }
}

// Frame-rate-independent exponential easing step: returns `(step, remaining)`.
fn scroll_easing_step(pending: f32, dt_secs: f32) -> (f32, f32) {
    if pending.abs() <= SCROLL_SNAP_THRESHOLD {
        return (pending, 0.0);
    }
    let dt = dt_secs.clamp(0.0, SCROLL_MAX_DT);
    if dt == 0.0 {
        return (0.0, pending);
    }
    let alpha = 1.0 - (-SCROLL_DECAY_RATE * dt).exp();
    let step = pending * alpha;
    let remaining = pending - step;
    if remaining.abs() <= SCROLL_SNAP_THRESHOLD {
        (pending, 0.0)
    } else {
        (step, remaining)
    }
}

// Direct O(1) Operation that scrolls the wrapped outer Scrollable without
// recursing into the markdown subtree, and reports when the scroll hits an
// edge so easing terminates immediately instead of spinning against bounds.
struct ScrollStep {
    dy: f32,
    hit_edge: bool,
}

impl Operation for ScrollStep {
    fn container(
        &mut self,
        _id: Option<&Id>,
        _bounds: Rectangle,
        _operate_on_children: &mut dyn FnMut(&mut dyn Operation),
    ) {
        // Do not recurse into markdown children; the target Scrollable is our
        // immediate child widget.
    }

    fn scrollable(
        &mut self,
        state: &mut dyn operation::Scrollable,
        _id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
    ) {
        let max_y = (content_bounds.height - bounds.height).max(0.0);
        if (self.dy < 0.0 && translation.y <= 0.0)
            || (self.dy > 0.0 && translation.y >= max_y)
        {
            self.hit_edge = true;
            return;
        }
        state.scroll_by(
            AbsoluteOffset { x: 0.0, y: self.dy },
            bounds,
            content_bounds,
        );
        let next_y = (translation.y + self.dy).clamp(0.0, max_y);
        if (self.dy < 0.0 && next_y <= 0.0)
            || (self.dy > 0.0 && next_y >= max_y)
        {
            self.hit_edge = true;
        }
    }
}

#[derive(Default)]
struct SmoothScrollState {
    pending_y: f32,
    last_frame: Option<Instant>,
    modifiers: keyboard::Modifiers,
}

// Wraps a vertical Scrollable to ease discrete mouse-wheel detents entirely
// inside the widget event loop. Because no App::Message is emitted, scrolling
// never triggers App::view(), widget-tree diffing, or full-document layout.
struct SmoothScroll<'a, Message> {
    content: Element<'a, Message>,
}

impl<'a, Message> SmoothScroll<'a, Message> {
    fn new(content: impl Into<Element<'a, Message>>) -> Self {
        Self {
            content: content.into(),
        }
    }

    fn apply_step(
        &self,
        child_tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
        dy: f32,
    ) -> bool {
        let mut op = ScrollStep {
            dy,
            hit_edge: false,
        };
        self.content
            .as_widget()
            .operate(child_tree, layout, renderer, &mut op);
        op.hit_edge
    }
}

impl<'a, Message> Widget<Message, cosmic::Theme, cosmic::Renderer>
    for SmoothScroll<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<SmoothScrollState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(SmoothScrollState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_mut(&mut self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &self,
        tree: &mut Tree,
        renderer: &cosmic::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn on_event(
        &mut self,
        tree: &mut Tree,
        event: Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &cosmic::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) -> event::Status {
        let state = tree.state.downcast_mut::<SmoothScrollState>();

        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
                state.modifiers = modifiers;
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. }) => {
                // Cancel residual wheel easing so scrollbar drags / touch
                // input never fight momentum.
                state.pending_y = 0.0;
                state.last_frame = None;
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta })
                if cursor.is_over(layout.bounds()) =>
            {
                match delta {
                    ScrollDelta::Lines { y, .. }
                        if y != 0.0 && !state.modifiers.shift() =>
                    {
                        let delta_y = -y * SCROLL_STEP;
                        state.pending_y =
                            accumulate_scroll_delta(state.pending_y, delta_y);

                        let (initial, remaining) =
                            if state.pending_y.abs() <= SCROLL_SNAP_THRESHOLD {
                                (state.pending_y, 0.0)
                            } else {
                                let s = state.pending_y * SCROLL_INITIAL_FRACTION;
                                (s, state.pending_y - s)
                            };

                        let hit_edge = self.apply_step(
                            &mut tree.children[0],
                            layout,
                            renderer,
                            initial,
                        );
                        if hit_edge || remaining.abs() <= SCROLL_SNAP_THRESHOLD {
                            state.pending_y = 0.0;
                            state.last_frame = None;
                        } else {
                            state.pending_y = remaining;
                            state.last_frame = Some(Instant::now());
                            shell.request_redraw(window::RedrawRequest::NextFrame);
                        }
                        return event::Status::Captured;
                    }
                    ScrollDelta::Pixels { .. } => {
                        state.pending_y = 0.0;
                        state.last_frame = None;
                    }
                    _ => {}
                }
            }
            Event::Window(window::Event::RedrawRequested(now))
                if state.pending_y != 0.0 =>
            {
                let dt = state
                    .last_frame
                    .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32());
                state.last_frame = Some(now);

                let (step, remaining) = scroll_easing_step(state.pending_y, dt);
                let hit_edge = if step != 0.0 {
                    self.apply_step(&mut tree.children[0], layout, renderer, step)
                } else {
                    false
                };

                if hit_edge || remaining == 0.0 {
                    state.pending_y = 0.0;
                    state.last_frame = None;
                } else {
                    state.pending_y = remaining;
                    shell.request_redraw(window::RedrawRequest::NextFrame);
                }
            }
            _ => {}
        }

        self.content.as_widget_mut().on_event(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        )
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &cosmic::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut cosmic::Renderer,
        theme: &cosmic::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, cosmic::Theme, cosmic::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            translation,
        )
    }

    fn drag_destinations(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        renderer: &cosmic::Renderer,
        dnd_rectangles: &mut cosmic::iced_core::clipboard::DndDestinationRectangles,
    ) {
        self.content.as_widget().drag_destinations(
            &tree.children[0],
            layout,
            renderer,
            dnd_rectangles,
        );
    }
}

impl<'a, Message: 'a> From<SmoothScroll<'a, Message>> for Element<'a, Message> {
    fn from(widget: SmoothScroll<'a, Message>) -> Self {
        Element::new(widget)
    }
}

const TN_BG: Color = tn(0x1a1b26);
const TN_BG_DARK: Color = tn(0x16161e);
const TN_BG_LIGHT: Color = tn(0x24283b);
const TN_FG: Color = tn(0xc0caf5);
const TN_COMMENT: Color = tn(0x565f89);
const TN_BLUE: Color = tn(0x7aa2f7);
const TN_ORANGE: Color = tn(0xcc8966);
const TN_SELECTION: Color = Color {
    r: 0x36 as f32 / 255.0,
    g: 0x4a as f32 / 255.0,
    b: 0x82 as f32 / 255.0,
    a: 0.6,
};

struct App {
    core: Core,
    items: Vec<markdown::Item>,
    // Lazily built plain-text buffer for Select Text mode, cached and keyed on
    // `source`: None means "not built for the current source". Invalidated in
    // App::load so a stale buffer never outlives its source.
    editor_content: Option<text_editor::Content>,
    source: String,
    path: PathBuf,
    selectable_mode: bool,
}

#[derive(Clone, Debug)]
enum Message {
    LinkClicked(markdown::Url),
    FileChanged,
    // Result of the async reload read. Err carries the stringified io::Error
    // (io::Error is not Clone, which Message requires).
    FileLoaded(Result<String, String>),
    EditorAction(text_editor::Action),
    ToggleSelectable,
}

// Group markdown items into sections (heading + following body) so the body
// can be wrapped in a lighter container — visually breaks up content under
// each heading.
fn render_sections<'a>(
    items: &'a [markdown::Item],
    settings: markdown::Settings,
    style: markdown::Style,
) -> Element<'a, markdown::Url> {
    use cosmic::widget::Column;

    let mut sections: Vec<Element<'a, markdown::Url>> = Vec::new();
    let mut pending_heading: Option<Element<'a, markdown::Url>> = None;
    let mut pending_body: Vec<Element<'a, markdown::Url>> = Vec::new();

    fn flush<'a>(
        sections: &mut Vec<Element<'a, markdown::Url>>,
        heading: Option<Element<'a, markdown::Url>>,
        body: Vec<Element<'a, markdown::Url>>,
    ) {
        match (heading, body.is_empty()) {
            (Some(h), true) => sections.push(h),
            (Some(h), false) => {
                let body_col = Column::with_children(body).spacing(8);
                let boxed = cosmic::widget::container(body_col)
                    .padding([14, 18])
                    .width(Length::Fill)
                    .style(|_theme| container::Style {
                        background: Some(Background::Color(TN_BG_LIGHT)),
                        text_color: Some(TN_FG),
                        border: border::rounded(8),
                        ..Default::default()
                    });
                sections.push(
                    Column::with_children(vec![h, boxed.into()])
                        .spacing(8)
                        .into(),
                );
            }
            (None, true) => {}
            (None, false) => {
                sections.push(Column::with_children(body).spacing(8).into());
            }
        }
    }

    for (idx, item) in items.iter().enumerate() {
        match item {
            markdown::Item::Heading(_, _) => {
                flush(
                    &mut sections,
                    pending_heading.take(),
                    std::mem::take(&mut pending_body),
                );
                pending_heading = Some(item.view(settings, style, idx));
            }
            _ => {
                pending_body.push(item.view(settings, style, idx));
            }
        }
    }
    flush(&mut sections, pending_heading.take(), pending_body);

    Column::with_children(sections).spacing(16).into()
}

// Mirror the option set used by cosmic::widget::markdown::parse so that the
// Select Text view interprets the same syntax the formatted view does.
// Source: libcosmic iced/widget/src/markdown.rs:586-589 (rev a37be90).
fn parser_options() -> pulldown_cmark::Options {
    use pulldown_cmark::Options;
    Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
        | Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
}

// The full-window Tokyo Night background wrapper shared by both view() modes.
fn root_container<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    cosmic::widget::container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(TN_BG)),
            text_color: Some(TN_FG),
            ..Default::default()
        })
        .into()
}

fn markdown_to_plain_text(source: &str) -> String {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};

    let parser = Parser::new_ext(source, parser_options());
    let mut output = String::new();
    let mut list_index: Option<u64> = None;
    // Front matter is parsed (so it isn't mistaken for a rule/heading) but
    // hidden, mirroring the formatted view which renders nothing for it.
    let mut in_metadata = false;
    // Table cells accumulate into `cell`; each completed row is joined with
    // " | " so a table copies as readable pipe-separated rows rather than a
    // run-on string.
    let mut row: Vec<String> = Vec::new();
    let mut cell: Option<String> = None;

    for event in parser {
        match event {
            Event::Start(Tag::MetadataBlock(_)) => in_metadata = true,
            Event::End(TagEnd::MetadataBlock(_)) => in_metadata = false,
            _ if in_metadata => {}

            Event::Start(Tag::TableCell) => cell = Some(String::new()),
            Event::End(TagEnd::TableCell) => {
                row.push(cell.take().unwrap_or_default().trim().to_string());
            }
            Event::End(TagEnd::TableHead) | Event::End(TagEnd::TableRow) => {
                output.push_str(&row.join(" | "));
                output.push('\n');
                row.clear();
            }
            Event::End(TagEnd::Table) => output.push('\n'),

            Event::Text(text) | Event::Code(text) => match cell.as_mut() {
                Some(c) => c.push_str(&text),
                None => output.push_str(&text),
            },
            Event::SoftBreak => match cell.as_mut() {
                Some(c) => c.push(' '),
                None => output.push(' '),
            },
            Event::HardBreak => match cell.as_mut() {
                Some(c) => c.push(' '),
                None => output.push('\n'),
            },
            Event::Start(Tag::Heading { .. }) => {
                if !output.is_empty() && !output.ends_with('\n') {
                    output.push('\n');
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                output.push('\n');
            }
            Event::Start(Tag::Paragraph) => {}
            Event::End(TagEnd::Paragraph) => {
                output.push_str("\n\n");
            }
            Event::Start(Tag::CodeBlock(_)) => {}
            Event::End(TagEnd::CodeBlock) => {
                if !output.ends_with('\n') {
                    output.push('\n');
                }
                output.push('\n');
            }
            Event::Start(Tag::List(ordered)) => {
                list_index = ordered;
            }
            Event::End(TagEnd::List(_)) => {
                list_index = None;
                if !output.ends_with('\n') {
                    output.push('\n');
                }
            }
            Event::Start(Tag::Item) => {
                if let Some(idx) = &mut list_index {
                    output.push_str(&format!("  {idx}. "));
                    *idx += 1;
                } else {
                    output.push_str("  • ");
                }
            }
            Event::End(TagEnd::Item) => {
                if !output.ends_with('\n') {
                    output.push('\n');
                }
            }
            _ => {}
        }
    }

    output.trim_end().to_string()
}

impl App {
    // The single place the source -> derived-state invariant lives. Every code
    // path that changes the document (startup, live reload) funnels through
    // here so items and source can never drift out of sync.
    fn load(&mut self, source: String) {
        self.items = markdown::parse(&source).collect();
        self.source = source;
        // Invalidate the cached plain-text buffer. Rebuild it eagerly only if
        // Select Text is currently on screen; otherwise defer to first toggle.
        self.editor_content = None;
        if self.selectable_mode {
            self.rebuild_editor_content();
        }
    }

    fn rebuild_editor_content(&mut self) {
        let plain_text = markdown_to_plain_text(&self.source);
        self.editor_content = Some(text_editor::Content::with_text(&plain_text));
    }
}

impl cosmic::Application for App {
    type Executor = executor::Default;
    type Flags = (String, String, PathBuf);
    type Message = Message;

    const APP_ID: &'static str = "com.galaxy.md-viewer";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(mut core: Core, flags: Self::Flags) -> (Self, cosmic::app::Task<Self::Message>) {
        let (title, source, path) = flags;
        core.set_header_title(title);
        let mut app = App {
            core,
            items: Vec::new(),
            editor_content: None,
            source: String::new(),
            path,
            selectable_mode: false,
        };
        app.load(source);
        (app, cosmic::app::Task::none())
    }

    fn header_end(&self) -> Vec<Element<'_, Self::Message>> {
        let label = if self.selectable_mode {
            "Formatted"
        } else {
            "Select Text"
        };
        vec![
            cosmic::widget::button::text(label)
                .on_press(Message::ToggleSelectable)
                .into(),
        ]
    }

    fn style(&self) -> Option<Appearance> {
        Some(Appearance {
            background_color: TN_BG,
            text_color: TN_FG,
            icon_color: TN_FG,
        })
    }

    fn update(&mut self, message: Self::Message) -> cosmic::app::Task<Self::Message> {
        match message {
            Message::LinkClicked(url) => {
                // Links come from untrusted .md content, so only hand known-safe
                // schemes to the OS opener; anything else (file, javascript,
                // custom app handlers, ...) is logged and ignored.
                match url.scheme() {
                    "http" | "https" | "mailto" => {
                        if let Err(e) = open::that(url.as_str()) {
                            eprintln!("Failed to open {url}: {e}");
                        }
                    }
                    other => {
                        eprintln!("Ignoring link with unsupported scheme '{other}': {url}")
                    }
                }
            }
            Message::FileChanged => {
                // Read off the update loop so a slow disk can't stall
                // rendering. At most one reload is in flight per change event;
                // if several overlap they all read the same on-disk file, so
                // out-of-order completion just re-applies the current content.
                let path = self.path.clone();
                return cosmic::app::Task::perform(
                    async move { std::fs::read_to_string(&path).map_err(|e| e.to_string()) },
                    |result| cosmic::action::app(Message::FileLoaded(result)),
                );
            }
            Message::FileLoaded(result) => match result {
                Ok(source) => self.load(source),
                // An editor's truncate-then-write can race the read; surface it
                // rather than silently keeping stale content.
                Err(e) => eprintln!("Failed to reload {}: {e}", self.path.display()),
            },
            Message::EditorAction(action) => {
                if let Some(content) = &mut self.editor_content
                    && !action.is_edit()
                {
                    content.perform(action);
                }
            }
            Message::ToggleSelectable => {
                self.selectable_mode = !self.selectable_mode;
                // Build the buffer only if it isn't already cached for the
                // current source, so toggling back and forth keeps the cursor
                // and selection intact.
                if self.selectable_mode && self.editor_content.is_none() {
                    self.rebuild_editor_content();
                }
            }
        }
        cosmic::app::Task::none()
    }

    fn subscription(&self) -> cosmic::iced::Subscription<Self::Message> {
        let target = self.path.clone();
        cosmic::iced::Subscription::run_with_id(
            "file-watcher",
            cosmic::iced_futures::stream::channel(1, move |mut sender| {
                let target = target.clone();
                async move {
                    use cosmic::iced_futures::futures::SinkExt;
                    use notify::Watcher;

                    // Watch the PARENT directory rather than the file itself.
                    // Editors that save via write-temp+rename (Vim safe-write,
                    // VS Code) replace the file's inode; a watch bound to the
                    // old inode goes deaf after the first save. Watching the
                    // directory and filtering by the target path survives the
                    // rename, so Create/Modify/Remove-then-Create at the path
                    // all keep reload working.
                    let dir = target
                        .parent()
                        .map(std::path::Path::to_path_buf)
                        .unwrap_or_else(|| std::path::PathBuf::from("."));

                    let (tx, mut rx) = cosmic::iced::futures::channel::mpsc::channel(1);
                    let filter_target = target.clone();
                    let watcher = notify::recommended_watcher(
                        move |event: Result<notify::Event, notify::Error>| {
                            if let Ok(event) = event {
                                let touches_target =
                                    event.paths.iter().any(|p| p == &filter_target);
                                let relevant_kind = matches!(
                                    event.kind,
                                    notify::EventKind::Modify(_)
                                        | notify::EventKind::Create(_)
                                        | notify::EventKind::Remove(_)
                                );
                                if touches_target && relevant_kind {
                                    let _ = tx.clone().try_send(());
                                }
                            }
                        },
                    );

                    // Degrade to a static viewer rather than panicking: inotify
                    // watch exhaustion (ENOSPC) is a real failure mode and the
                    // app is still fully usable without live reload.
                    let mut watcher = match watcher {
                        Ok(w) => w,
                        Err(e) => {
                            eprintln!("Live reload disabled: {e}");
                            return;
                        }
                    };

                    if let Err(e) = watcher.watch(&dir, notify::RecursiveMode::NonRecursive) {
                        eprintln!("Live reload disabled: {e}");
                        return;
                    }

                    loop {
                        use cosmic::iced::futures::StreamExt;
                        if rx.next().await.is_some() {
                            let _ = sender.send(Message::FileChanged).await;
                        }
                    }
                }
            }),
        )
    }

    fn view(&self) -> Element<'_, Self::Message> {
        // In selectable mode the cache is always populated (ToggleSelectable
        // and App::load both build it); as_ref lets view stay non-mutating.
        if let (true, Some(content)) = (self.selectable_mode, self.editor_content.as_ref()) {
            let editor = cosmic::widget::TextEditor::new(content)
                .on_action(Message::EditorAction)
                .padding(24)
                .size(16)
                .class(theme::iced::TextEditor::Custom(Box::new(
                    |_theme, _status| ied_text_editor::Style {
                        background: Background::Color(TN_BG),
                        border: border::rounded(0),
                        icon: TN_FG,
                        placeholder: TN_COMMENT,
                        value: TN_FG,
                        selection: TN_SELECTION,
                    },
                )));

            root_container(editor)
        } else {
            let style = markdown::Style {
                inline_code_highlight: Highlight {
                    background: Background::Color(TN_BG_DARK),
                    border: border::rounded(4),
                },
                inline_code_padding: padding::left(6).right(6),
                inline_code_color: TN_ORANGE,
                link_color: TN_BLUE,
            };

            let settings = markdown::Settings::with_text_size(16);
            let content = render_sections(&self.items, settings, style)
                .map(Message::LinkClicked);

            let body = cosmic::widget::container(content)
                .padding(24)
                .width(Length::Fill);

            root_container(SmoothScroll::new(scrollable(body)))
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("galaxy-md — a fast, minimal markdown viewer for COSMIC");
        println!();
        println!("Usage: galaxy-md <file.md>");
        return Ok(());
    }

    let path = match args.first() {
        Some(arg) => PathBuf::from(arg),
        None => {
            eprintln!("Usage: galaxy-md <file.md>");
            std::process::exit(1);
        }
    };

    if args.len() > 1 {
        eprintln!("Ignoring extra arguments: {}", args[1..].join(", "));
    }

    let path = std::fs::canonicalize(&path).unwrap_or_else(|e| {
        eprintln!("Failed to resolve {}: {e}", path.display());
        std::process::exit(1);
    });

    // Guard against loading a huge file into memory: galaxy-md is registered
    // as the default .md handler, so a stray multi-gigabyte file could be
    // opened by accident. Fail closed rather than risk exhausting memory.
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > MAX_FILE_BYTES
    {
        eprintln!(
            "Refusing to open {}: {} bytes exceeds the {} MB limit",
            path.display(),
            meta.len(),
            MAX_FILE_BYTES / (1024 * 1024)
        );
        std::process::exit(1);
    }

    let source = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        eprintln!("Failed to read {}: {e}", path.display());
        std::process::exit(1);
    });

    let title = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Markdown Viewer".into());

    let settings = Settings::default()
        .size(cosmic::iced::Size::new(900.0, 700.0));

    cosmic::app::run::<App>(settings, (title, source, path))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{accumulate_scroll_delta, markdown_to_plain_text, scroll_easing_step};

    #[test]
    fn table_serializes_as_pipe_separated_rows() {
        let md = "| A | B |\n|---|---|\n| 1 | 2 |";

        let out = markdown_to_plain_text(md);

        assert_eq!(out, "A | B\n1 | 2");
    }

    #[test]
    fn table_does_not_run_cells_together() {
        // Regression: with tables disabled a 2x2 table copied as the run-on
        // string "AB12". Cells must stay separated.
        let out = markdown_to_plain_text("| A | B |\n|---|---|\n| 1 | 2 |");

        assert!(!out.contains("AB12"), "cells ran together: {out:?}");
        assert!(out.contains(" | "), "missing cell separator: {out:?}");
    }

    #[test]
    fn strikethrough_keeps_inner_text_without_markers() {
        let out = markdown_to_plain_text("~~gone~~ and here");

        assert_eq!(out, "gone and here");
    }

    #[test]
    fn task_list_items_render_literal_checkboxes() {
        // The formatted view does not enable ENABLE_TASKLISTS, so checkboxes
        // stay literal text here too — the two views agree.
        let out = markdown_to_plain_text("- [ ] todo\n- [x] done");

        assert_eq!(out, "  • [ ] todo\n  • [x] done");
    }

    #[test]
    fn nested_lists_render_every_item() {
        let out = markdown_to_plain_text("- a\n  - b\n- c");

        assert!(out.contains("• a"), "{out:?}");
        assert!(out.contains("• b"), "{out:?}");
        assert!(out.contains("• c"), "{out:?}");
    }

    #[test]
    fn ordered_list_numbers_items() {
        let out = markdown_to_plain_text("1. first\n2. second");

        assert_eq!(out, "  1. first\n  2. second");
    }

    #[test]
    fn code_block_preserves_content() {
        let out = markdown_to_plain_text("```rust\nlet x = 1;\n```");

        assert_eq!(out, "let x = 1;");
    }

    #[test]
    fn yaml_front_matter_is_hidden() {
        // Mirrors the formatted view, which renders nothing for front matter.
        let out = markdown_to_plain_text("---\ntitle: Hidden\n---\n\nBody text");

        assert_eq!(out, "Body text");
    }

    #[test]
    fn scroll_easing_is_framerate_independent() {
        let start = 80.0_f32;
        let dt_60hz = 1.0 / 60.0;
        let dt_120hz = 1.0 / 120.0;

        let (step_60, rem_60) = scroll_easing_step(start, dt_60hz);
        let (step_120_a, rem_120_a) = scroll_easing_step(start, dt_120hz);
        let (step_120_b, rem_120_b) = scroll_easing_step(rem_120_a, dt_120hz);

        assert!((step_60 - (step_120_a + step_120_b)).abs() < 1e-4);
        assert!((rem_60 - rem_120_b).abs() < 1e-4);
    }

    #[test]
    fn scroll_easing_settles_snappily_to_zero() {
        let mut pending = 80.0_f32;
        let mut total = 0.0_f32;
        let mut frames = 0;

        while pending != 0.0 && frames < 30 {
            let (step, next) = scroll_easing_step(pending, 1.0 / 60.0);
            total += step;
            pending = next;
            frames += 1;
        }

        assert_eq!(pending, 0.0);
        assert!((total - 80.0).abs() < 1e-4);
        assert!(frames <= 15, "settled too slowly: {frames} frames");
    }

    #[test]
    fn scroll_easing_zero_dt_does_not_double_step() {
        let (step, remaining) = scroll_easing_step(60.0, 0.0);

        assert_eq!(step, 0.0);
        assert_eq!(remaining, 60.0);
    }

    #[test]
    fn scroll_easing_is_symmetric_for_up_and_down() {
        let (down_step, down_rem) = scroll_easing_step(80.0, 1.0 / 60.0);
        let (up_step, up_rem) = scroll_easing_step(-80.0, 1.0 / 60.0);

        assert_eq!(down_step, -up_step);
        assert_eq!(down_rem, -up_rem);
    }

    #[test]
    fn scroll_accumulation_resets_immediately_on_direction_reversal() {
        let same_dir = accumulate_scroll_delta(80.0, 80.0);
        let reversed = accumulate_scroll_delta(80.0, -80.0);

        assert_eq!(same_dir, 160.0);
        assert_eq!(reversed, -80.0);
    }
}
