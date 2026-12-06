//! Incremental block-cached Markdown parser and pure-Rust `syntect` code highlighter.
//!
//! Enforces ADR-0004: historical messages reuse cached top-level blocks and `LayoutJob`s across
//! frames with zero re-parsing, while actively streaming messages freeze completed top-level
//! blocks and re-parse only the mutable trailing block on incoming deltas.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Stroke, Ui};
use fastframe_emoji::{Piece, pieces};
use fastframe_fonts::Weight;
use kestrel_core::domain::MessageId;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use crate::theme::ThemeTokens;
use crate::virtual_list::VirtualMessageListCache;

const WRAP_WIDTH_BUCKET_PX: f32 = 24.0;

static SYNTECT_ASSETS: OnceLock<(SyntaxSet, ThemeSet)> = OnceLock::new();

fn syntect_assets() -> &'static (SyntaxSet, ThemeSet) {
    SYNTECT_ASSETS.get_or_init(|| {
        (
            SyntaxSet::load_defaults_newlines(),
            ThemeSet::load_defaults(),
        )
    })
}

/// Visual layout parameters that govern cached Markdown `LayoutJob` validity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkdownRenderStyle {
    pub dark_mode: bool,
    pub font_scale: f32,
    pub wrap_width: f32,
}

impl MarkdownRenderStyle {
    fn key(self, has_weight_families: bool, emoji_available: bool) -> StyleCacheKey {
        let clamped_width = if self.wrap_width.is_finite() && self.wrap_width > 0.0 {
            self.wrap_width
        } else {
            640.0
        };
        let wrap_bucket = (clamped_width / WRAP_WIDTH_BUCKET_PX).round().max(1.0) as u32;
        let scale_centis = (self.font_scale.clamp(0.5, 3.0) * 100.0).round() as u32;
        StyleCacheKey {
            dark_mode: self.dark_mode,
            scale_centis,
            wrap_bucket,
            has_weight_families,
            emoji_available,
        }
    }

    fn effective_wrap_width(self) -> f32 {
        if self.wrap_width.is_finite() && self.wrap_width >= 120.0 {
            self.wrap_width
        } else {
            120.0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StyleCacheKey {
    dark_mode: bool,
    scale_centis: u32,
    wrap_bucket: u32,
    has_weight_families: bool,
    emoji_available: bool,
}

/// Observable cache metrics used by tests and performance diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkdownCacheMetrics {
    pub frozen_block_count: usize,
    pub has_trailing_block: bool,
    pub total_parses: u64,
    pub last_reparsed_bytes: usize,
}

/// Actions emitted when rendering a message's Markdown blocks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkdownRenderResponse {
    pub copied_code: Option<String>,
}

#[derive(Debug, Clone)]
enum CachedBlock {
    Heading {
        level: u8,
        job: Arc<LayoutJob>,
    },
    Paragraph(Arc<LayoutJob>),
    CodeBlock {
        language: String,
        code: String,
        job: Arc<LayoutJob>,
    },
    BlockQuote(Vec<CachedBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<Vec<CachedBlock>>,
    },
    Table {
        headers: Vec<Arc<LayoutJob>>,
        rows: Vec<Vec<Arc<LayoutJob>>>,
    },
    ThematicBreak,
}

struct MessageMarkdownEntry {
    style_key: StyleCacheKey,
    content_revision: u64,
    source_len: usize,
    frozen_prefix_len: usize,
    frozen_blocks: Vec<CachedBlock>,
    trailing_blocks: Vec<CachedBlock>,
    total_parses: u64,
    last_reparsed_bytes: usize,
}

/// Per-message incremental Markdown block cache paired with variable-height virtualization state.
#[derive(Default)]
pub struct MarkdownBlockCache {
    entries: HashMap<MessageId, MessageMarkdownEntry>,
    pub virtual_list: VirtualMessageListCache,
}

impl MarkdownBlockCache {
    /// Creates an empty [`MarkdownBlockCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Renders `source` for `(message_id, content_revision)`, updating only newly closed or
    /// trailing blocks when streaming deltas arrive.
    pub fn render_message(
        &mut self,
        ui: &mut Ui,
        tokens: &ThemeTokens,
        message_id: &MessageId,
        content_revision: u64,
        source: &str,
        style: MarkdownRenderStyle,
    ) -> MarkdownRenderResponse {
        self.ensure_parsed(
            ui.ctx(),
            tokens,
            message_id,
            content_revision,
            source,
            style,
        );

        let mut response = MarkdownRenderResponse::default();
        if let Some(entry) = self.entries.get(message_id) {
            let mut code_idx = 0usize;
            for block in &entry.frozen_blocks {
                render_block(
                    ui,
                    tokens,
                    message_id,
                    block,
                    &mut code_idx,
                    &mut response.copied_code,
                );
            }
            for block in &entry.trailing_blocks {
                render_block(
                    ui,
                    tokens,
                    message_id,
                    block,
                    &mut code_idx,
                    &mut response.copied_code,
                );
            }
        }
        response
    }

    /// Returns diagnostic cache counters for `message_id` if cached.
    #[must_use]
    pub fn metrics_for(&self, message_id: &MessageId) -> Option<MarkdownCacheMetrics> {
        self.entries.get(message_id).map(|e| MarkdownCacheMetrics {
            frozen_block_count: e.frozen_blocks.len(),
            has_trailing_block: !e.trailing_blocks.is_empty(),
            total_parses: e.total_parses,
            last_reparsed_bytes: e.last_reparsed_bytes,
        })
    }

    /// Evicts cache entries whose message IDs are no longer in the active conversation.
    pub fn retain_messages(&mut self, active_ids: &HashSet<MessageId>) {
        self.entries.retain(|id, _| active_ids.contains(id));
        self.virtual_list.retain_messages(active_ids);
    }

    /// Clears all cached message blocks.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn ensure_parsed(
        &mut self,
        ctx: &egui::Context,
        tokens: &ThemeTokens,
        message_id: &MessageId,
        content_revision: u64,
        source: &str,
        style: MarkdownRenderStyle,
    ) {
        let has_weight_families =
            ctx.fonts(|fonts| fonts.families().contains(&Weight::SemiBold.family()));
        let emoji_available = fastframe_emoji::available();
        let style_key = style.key(has_weight_families, emoji_available);
        let needs_full_rebuild = match self.entries.get(message_id) {
            None => true,
            Some(entry) => {
                if entry.style_key == style_key
                    && entry.content_revision == content_revision
                    && entry.source_len == source.len()
                {
                    return;
                }
                entry.style_key != style_key
                    || source.len() < entry.frozen_prefix_len
                    || !source.is_char_boundary(entry.frozen_prefix_len)
            }
        };

        if needs_full_rebuild {
            let prev_parses = self.entries.get(message_id).map_or(0, |e| e.total_parses);
            let frozen_end = split_completed_prefix(source);
            let frozen_slice = &source[..frozen_end];
            let trailing_slice = &source[frozen_end..];

            let frozen_blocks = if frozen_slice.trim().is_empty() {
                Vec::new()
            } else {
                parse_markdown_blocks(
                    ctx,
                    frozen_slice,
                    tokens,
                    style,
                    has_weight_families,
                    emoji_available,
                )
            };
            let trailing_blocks = if trailing_slice.trim().is_empty() {
                Vec::new()
            } else {
                parse_markdown_blocks(
                    ctx,
                    trailing_slice,
                    tokens,
                    style,
                    has_weight_families,
                    emoji_available,
                )
            };

            self.entries.insert(
                message_id.clone(),
                MessageMarkdownEntry {
                    style_key,
                    content_revision,
                    source_len: source.len(),
                    frozen_prefix_len: frozen_end,
                    frozen_blocks,
                    trailing_blocks,
                    total_parses: prev_parses + 1,
                    last_reparsed_bytes: source.len(),
                },
            );
            return;
        }

        let entry = self
            .entries
            .get_mut(message_id)
            .expect("entry checked above");
        let tail = &source[entry.frozen_prefix_len..];
        let newly_frozen_rel = split_completed_prefix(tail);
        let reparsed_bytes = tail.len();

        if newly_frozen_rel > 0 {
            let newly_frozen_slice = &tail[..newly_frozen_rel];
            if !newly_frozen_slice.trim().is_empty() {
                entry.frozen_blocks.extend(parse_markdown_blocks(
                    ctx,
                    newly_frozen_slice,
                    tokens,
                    style,
                    has_weight_families,
                    emoji_available,
                ));
            }
            entry.frozen_prefix_len += newly_frozen_rel;
        }

        let remaining_tail = &source[entry.frozen_prefix_len..];
        entry.trailing_blocks = if remaining_tail.trim().is_empty() {
            Vec::new()
        } else {
            parse_markdown_blocks(
                ctx,
                remaining_tail,
                tokens,
                style,
                has_weight_families,
                emoji_available,
            )
        };
        entry.content_revision = content_revision;
        entry.source_len = source.len();
        entry.total_parses += 1;
        entry.last_reparsed_bytes = reparsed_bytes;
    }
}

/// Finds the largest UTF-8 byte boundary at the end of completed top-level Markdown blocks.
///
/// Unclosed fenced code blocks, trailing active paragraphs, and open tables/lists without a
/// terminating blank line remain in the mutable suffix so streaming tokens never freeze
/// half-formed syntax.
fn split_completed_prefix(source: &str) -> usize {
    if source.is_empty() {
        return 0;
    }

    let mut lines: Vec<(usize, usize, &str)> = Vec::new();
    let mut offset = 0usize;
    for chunk in source.split_inclusive('\n') {
        let start = offset;
        offset += chunk.len();
        lines.push((start, offset, chunk));
    }

    let mut in_fence: Option<(u8, usize)> = None;
    let mut seen_content_since_boundary = false;
    let mut block_is_quote = false;
    let mut last_safe_boundary = 0usize;

    for idx in 0..lines.len() {
        let (_, line_end, raw_line) = lines[idx];
        let has_newline = raw_line.ends_with('\n');
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if let Some((fence_ch, fence_len)) = in_fence {
            if has_newline && is_closing_fence(line, fence_ch, fence_len) {
                in_fence = None;
                seen_content_since_boundary = false;
                block_is_quote = false;
                last_safe_boundary = line_end;
            }
            continue;
        }

        if line.trim().is_empty() {
            if seen_content_since_boundary {
                let next_non_blank = lines[idx + 1..]
                    .iter()
                    .map(|(_, _, l)| l.trim_end_matches(['\r', '\n']))
                    .find(|l| !l.trim().is_empty());

                let continues_block = match next_non_blank {
                    Some(next) => {
                        let leading_spaces = next.bytes().take_while(|&b| b == b' ').count();
                        leading_spaces >= 2
                            || next.starts_with('\t')
                            || (block_is_quote && next.trim_start().starts_with('>'))
                    }
                    None => false,
                };

                if !continues_block {
                    last_safe_boundary = line_end;
                    seen_content_since_boundary = false;
                    block_is_quote = false;
                }
            } else if last_safe_boundary > 0 {
                // Consume consecutive blank lines right after an existing boundary so the
                // trailing block starts cleanly at the first content byte.
                last_safe_boundary = line_end;
            }
            continue;
        }

        if let Some((fence_ch, fence_len)) = parse_opening_fence(line) {
            in_fence = Some((fence_ch, fence_len));
            seen_content_since_boundary = true;
            block_is_quote = false;
            continue;
        }

        if !seen_content_since_boundary {
            block_is_quote = line.trim_start().starts_with('>');
        }
        seen_content_since_boundary = true;
    }

    last_safe_boundary
}

fn parse_opening_fence(line: &str) -> Option<(u8, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    let first = *rest.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = rest.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let info = &rest[count..];
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(line: &str, fence_ch: u8, min_len: usize) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let rest = &line[leading_spaces..];
    let count = rest.bytes().take_while(|&b| b == fence_ch).count();
    if count < min_len {
        return false;
    }
    rest[count..].trim().is_empty()
}

#[derive(Default)]
struct InlineStyleState {
    strong: usize,
    emphasis: usize,
    strikethrough: usize,
    link: usize,
    heading_level: Option<u8>,
    table_head: bool,
}

impl InlineStyleState {
    fn text_format(
        &self,
        tokens: &ThemeTokens,
        scale: f32,
        monospace: bool,
        has_weight_families: bool,
    ) -> TextFormat {
        let base_size = match self.heading_level {
            Some(1) => 22.0,
            Some(2) => 19.0,
            Some(3) => 17.0,
            Some(_) => 15.5,
            None if monospace => 14.0,
            None => 15.0,
        } * scale;

        let family = if monospace {
            FontFamily::Monospace
        } else if has_weight_families {
            if matches!(self.heading_level, Some(1))
                || (self.heading_level.is_some() && self.strong > 0)
            {
                Weight::Bold.family()
            } else if self.heading_level.is_some() || self.strong > 0 || self.table_head {
                Weight::SemiBold.family()
            } else {
                FontFamily::Proportional
            }
        } else {
            FontFamily::Proportional
        };

        let link_color = tokens.visuals(tokens.bg_canvas.r() < 128).hyperlink_color;
        let color = if self.link > 0 {
            link_color
        } else {
            tokens.text_primary
        };

        let mut fmt = TextFormat {
            font_id: FontId::new(base_size, family),
            color,
            italics: self.emphasis > 0,
            underline: if self.link > 0 {
                Stroke::new(1.0, link_color)
            } else {
                Stroke::NONE
            },
            strikethrough: if self.strikethrough > 0 {
                Stroke::new(1.0, tokens.text_secondary)
            } else {
                Stroke::NONE
            },
            ..Default::default()
        };

        if monospace {
            fmt.background = tokens.bg_elevated;
        }
        if (self.strong > 0 || self.heading_level.is_some() || self.table_head) && self.link == 0 {
            // Preserve link contrast when bold/heading links appear; use primary ink otherwise.
            fmt.color = tokens.text_primary;
        }
        fmt
    }
}

/// Appends Markdown text to `job`, preserving real UTF-8 emoji clusters (so selection and
/// copy/paste stay native) while ensuring each emoji's layout width is wide enough for
/// `fastframe-emoji`'s `EmojiPlugin` to paint it at full inline size.
fn append_markdown_text(
    ctx: &egui::Context,
    job: &mut LayoutJob,
    text: &str,
    fmt: TextFormat,
    emoji_available: bool,
) {
    if !emoji_available || text.is_ascii() {
        job.append(text, 0.0, fmt);
        return;
    }

    for piece in pieces(text) {
        match piece {
            Piece::Text(run) => job.append(run, 0.0, fmt.clone()),
            Piece::Emoji(cluster) => {
                let emoji_fmt = sized_emoji_format(ctx, cluster, &fmt);
                job.append(cluster, 0.0, emoji_fmt);
            }
        }
    }
}

fn sized_emoji_format(ctx: &egui::Context, cluster: &str, base: &TextFormat) -> TextFormat {
    let (row_height, shaped_width) = ctx.fonts_mut(|fonts| {
        let shaped = fonts.layout_no_wrap(
            cluster.to_owned(),
            base.font_id.clone(),
            Color32::TRANSPARENT,
        );
        (fonts.row_height(&base.font_id), shaped.size().x)
    });
    // Colour emoji fonts (e.g. Noto Color Emoji) have ~1.25 width/height aspect ratio, and
    // EmojiPlugin paints at 1.08x row height when the cluster box is wide enough.
    let target_width = row_height * 1.25;
    let mut emoji_fmt = base.clone();
    if shaped_width > 0.0 && shaped_width < target_width {
        let scale_up = (target_width / shaped_width).clamp(1.0, 3.0);
        emoji_fmt.font_id.size *= scale_up;
        emoji_fmt.line_height = Some(base.line_height.unwrap_or(row_height));
    }
    emoji_fmt
}

enum Container {
    Root(Vec<CachedBlock>),
    BlockQuote(Vec<CachedBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<Vec<CachedBlock>>,
    },
    ListItem(Vec<CachedBlock>),
}

impl Container {
    fn push_block(&mut self, block: CachedBlock) {
        match self {
            Self::Root(blocks) | Self::BlockQuote(blocks) | Self::ListItem(blocks) => {
                blocks.push(block);
            }
            Self::List { items, .. } => {
                if let Some(last) = items.last_mut() {
                    last.push(block);
                } else {
                    items.push(vec![block]);
                }
            }
        }
    }
}

fn parse_markdown_blocks(
    ctx: &egui::Context,
    source: &str,
    tokens: &ThemeTokens,
    style: MarkdownRenderStyle,
    has_weight_families: bool,
    emoji_available: bool,
) -> Vec<CachedBlock> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(source, options);

    let mut containers = vec![Container::Root(Vec::new())];
    let mut inline_state = InlineStyleState::default();
    let mut active_job: Option<LayoutJob> = None;
    let mut active_heading: Option<u8> = None;
    let mut active_code: Option<(String, String)> = None;

    let mut in_table = false;
    let mut in_table_head = false;
    let mut table_headers: Vec<Arc<LayoutJob>> = Vec::new();
    let mut table_rows: Vec<Vec<Arc<LayoutJob>>> = Vec::new();
    let mut current_row: Vec<Arc<LayoutJob>> = Vec::new();

    let wrap_width = style.effective_wrap_width();

    let make_job = |max_width: f32| {
        let mut job = LayoutJob::default();
        job.wrap.max_width = max_width;
        job
    };
    let flush_active_job = |active_job: &mut Option<LayoutJob>, containers: &mut [Container]| {
        if let Some(job) = active_job.take()
            && !job.is_empty()
            && let Some(container) = containers.last_mut()
        {
            container.push_block(CachedBlock::Paragraph(Arc::new(job)));
        }
    };

    for event in parser {
        match event {
            Event::Start(Tag::Paragraph) => {
                flush_active_job(&mut active_job, &mut containers);
                active_job = Some(make_job(wrap_width));
            }
            Event::End(TagEnd::Paragraph) => {
                flush_active_job(&mut active_job, &mut containers);
            }
            Event::Start(Tag::Heading { level, .. }) => {
                flush_active_job(&mut active_job, &mut containers);
                let lvl = heading_level_num(level);
                active_heading = Some(lvl);
                inline_state.heading_level = Some(lvl);
                active_job = Some(make_job(wrap_width));
            }
            Event::End(TagEnd::Heading(_)) => {
                inline_state.heading_level = None;
                let lvl = active_heading.take().unwrap_or(2);
                if let Some(job) = active_job.take()
                    && !job.is_empty()
                {
                    containers.last_mut().expect("root container").push_block(
                        CachedBlock::Heading {
                            level: lvl,
                            job: Arc::new(job),
                        },
                    );
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                flush_active_job(&mut active_job, &mut containers);
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    CodeBlockKind::Indented => String::new(),
                };
                active_code = Some((lang, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((language, mut code)) = active_code.take() {
                    if code.ends_with('\n') {
                        code.pop();
                        if code.ends_with('\r') {
                            code.pop();
                        }
                    }
                    let job = Arc::new(highlight_code_job(&language, &code, tokens, style));
                    containers.last_mut().expect("root container").push_block(
                        CachedBlock::CodeBlock {
                            language,
                            code,
                            job,
                        },
                    );
                }
            }
            Event::Start(Tag::BlockQuote(_)) => {
                flush_active_job(&mut active_job, &mut containers);
                containers.push(Container::BlockQuote(Vec::new()));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                if let Some(Container::BlockQuote(blocks)) = containers.pop() {
                    containers
                        .last_mut()
                        .expect("root container")
                        .push_block(CachedBlock::BlockQuote(blocks));
                }
            }
            Event::Start(Tag::List(start)) => {
                flush_active_job(&mut active_job, &mut containers);
                containers.push(Container::List {
                    ordered_start: start,
                    items: Vec::new(),
                });
            }
            Event::End(TagEnd::List(_)) => {
                if let Some(Container::List {
                    ordered_start,
                    items,
                }) = containers.pop()
                {
                    containers
                        .last_mut()
                        .expect("root container")
                        .push_block(CachedBlock::List {
                            ordered_start,
                            items,
                        });
                }
            }
            Event::Start(Tag::Item) => {
                flush_active_job(&mut active_job, &mut containers);
                containers.push(Container::ListItem(Vec::new()));
                active_job = Some(make_job((wrap_width - 24.0).max(120.0)));
            }
            Event::End(TagEnd::Item) => {
                flush_active_job(&mut active_job, &mut containers);
                if let Some(Container::ListItem(item_blocks)) = containers.pop()
                    && let Some(Container::List { items, .. }) = containers.last_mut()
                {
                    items.push(item_blocks);
                }
            }
            Event::Start(Tag::Table(_)) => {
                flush_active_job(&mut active_job, &mut containers);
                in_table = true;
                table_headers.clear();
                table_rows.clear();
            }
            Event::End(TagEnd::Table) => {
                in_table = false;
                let headers = std::mem::take(&mut table_headers);
                let rows = std::mem::take(&mut table_rows);
                containers
                    .last_mut()
                    .expect("root container")
                    .push_block(CachedBlock::Table { headers, rows });
            }
            Event::Start(Tag::TableHead) => {
                in_table_head = true;
                inline_state.table_head = true;
                current_row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                in_table_head = false;
                inline_state.table_head = false;
                table_headers = std::mem::take(&mut current_row);
            }
            Event::Start(Tag::TableRow) => {
                current_row.clear();
            }
            Event::End(TagEnd::TableRow) => {
                if !in_table_head {
                    table_rows.push(std::mem::take(&mut current_row));
                }
            }
            Event::Start(Tag::TableCell) => {
                active_job = Some(make_job(f32::INFINITY));
            }
            Event::End(TagEnd::TableCell) => {
                let cell = active_job.take().unwrap_or_default();
                current_row.push(Arc::new(cell));
            }
            Event::Start(Tag::Strong) => inline_state.strong += 1,
            Event::End(TagEnd::Strong) => {
                inline_state.strong = inline_state.strong.saturating_sub(1);
            }
            Event::Start(Tag::Emphasis) => inline_state.emphasis += 1,
            Event::End(TagEnd::Emphasis) => {
                inline_state.emphasis = inline_state.emphasis.saturating_sub(1);
            }
            Event::Start(Tag::Strikethrough) => inline_state.strikethrough += 1,
            Event::End(TagEnd::Strikethrough) => {
                inline_state.strikethrough = inline_state.strikethrough.saturating_sub(1);
            }
            Event::Start(Tag::Link { .. }) => inline_state.link += 1,
            Event::End(TagEnd::Link) => {
                inline_state.link = inline_state.link.saturating_sub(1);
            }
            Event::Text(text) => {
                if let Some((_, ref mut buf)) = active_code {
                    buf.push_str(&text);
                } else {
                    let job = active_job.get_or_insert_with(|| make_job(wrap_width));
                    let fmt = inline_state.text_format(
                        tokens,
                        style.font_scale,
                        false,
                        has_weight_families,
                    );
                    append_markdown_text(ctx, job, &text, fmt, emoji_available);
                }
            }
            Event::Code(code) => {
                let job = active_job.get_or_insert_with(|| make_job(wrap_width));
                let fmt =
                    inline_state.text_format(tokens, style.font_scale, true, has_weight_families);
                job.append(&format!(" {code} "), 0.0, fmt);
            }
            Event::SoftBreak => {
                if let Some((_, ref mut buf)) = active_code {
                    buf.push('\n');
                } else if let Some(job) = active_job.as_mut() {
                    let fmt = inline_state.text_format(
                        tokens,
                        style.font_scale,
                        false,
                        has_weight_families,
                    );
                    job.append(" ", 0.0, fmt);
                }
            }
            Event::HardBreak => {
                if let Some((_, ref mut buf)) = active_code {
                    buf.push('\n');
                } else if let Some(job) = active_job.as_mut() {
                    let fmt = inline_state.text_format(
                        tokens,
                        style.font_scale,
                        false,
                        has_weight_families,
                    );
                    job.append("\n", 0.0, fmt);
                }
            }
            Event::Rule => {
                flush_active_job(&mut active_job, &mut containers);
                containers
                    .last_mut()
                    .expect("root container")
                    .push_block(CachedBlock::ThematicBreak);
            }
            Event::TaskListMarker(checked) => {
                let job = active_job.get_or_insert_with(|| make_job(wrap_width));
                let fmt =
                    inline_state.text_format(tokens, style.font_scale, true, has_weight_families);
                job.append(if checked { "[x] " } else { "[ ] " }, 0.0, fmt);
            }
            Event::Html(raw) | Event::InlineHtml(raw) if !in_table => {
                let job = active_job.get_or_insert_with(|| make_job(wrap_width));
                let fmt =
                    inline_state.text_format(tokens, style.font_scale, true, has_weight_families);
                job.append(&raw, 0.0, fmt);
            }
            _ => {}
        }
    }

    // Flush any unclosed streaming code block or trailing inline text cleanly.
    if let Some((language, mut code)) = active_code.take() {
        if code.ends_with('\n') {
            code.pop();
            if code.ends_with('\r') {
                code.pop();
            }
        }
        let job = Arc::new(highlight_code_job(&language, &code, tokens, style));
        containers
            .last_mut()
            .expect("root container")
            .push_block(CachedBlock::CodeBlock {
                language,
                code,
                job,
            });
    } else if let Some(job) = active_job.take()
        && !job.is_empty()
    {
        containers
            .last_mut()
            .expect("root container")
            .push_block(CachedBlock::Paragraph(Arc::new(job)));
    }

    while containers.len() > 1 {
        match containers.pop().expect("len > 1") {
            Container::BlockQuote(blocks) => {
                containers
                    .last_mut()
                    .expect("parent")
                    .push_block(CachedBlock::BlockQuote(blocks));
            }
            Container::List {
                ordered_start,
                items,
            } => {
                containers
                    .last_mut()
                    .expect("parent")
                    .push_block(CachedBlock::List {
                        ordered_start,
                        items,
                    });
            }
            Container::ListItem(item_blocks) => {
                if let Some(Container::List { items, .. }) = containers.last_mut() {
                    items.push(item_blocks);
                } else {
                    for b in item_blocks {
                        containers.last_mut().expect("parent").push_block(b);
                    }
                }
            }
            Container::Root(blocks) => return blocks,
        }
    }

    match containers.pop() {
        Some(Container::Root(blocks)) => blocks,
        _ => Vec::new(),
    }
}

fn heading_level_num(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn highlight_code_job(
    language: &str,
    code: &str,
    tokens: &ThemeTokens,
    style: MarkdownRenderStyle,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let font_id = FontId::new(14.0 * style.font_scale, FontFamily::Monospace);

    if code.is_empty() {
        return job;
    }

    let (syntax_set, theme_set) = syntect_assets();
    let syntax = if language.is_empty() {
        None
    } else {
        syntax_set
            .find_syntax_by_token(language)
            .or_else(|| syntax_set.find_syntax_by_name(language))
    };

    let theme_name = if style.dark_mode {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    };
    let theme = theme_set
        .themes
        .get(theme_name)
        .or_else(|| theme_set.themes.values().next());

    if let (Some(syntax), Some(theme)) = (syntax, theme) {
        let mut highlighter = HighlightLines::new(syntax, theme);
        for line in LinesWithEndings::from(code) {
            match highlighter.highlight_line(line, syntax_set) {
                Ok(ranges) => {
                    for (syn_style, segment) in ranges {
                        let fg = Color32::from_rgb(
                            syn_style.foreground.r,
                            syn_style.foreground.g,
                            syn_style.foreground.b,
                        );
                        let fmt = TextFormat {
                            font_id: font_id.clone(),
                            color: fg,
                            italics: syn_style.font_style.contains(FontStyle::ITALIC),
                            underline: if syn_style.font_style.contains(FontStyle::UNDERLINE) {
                                Stroke::new(1.0, fg)
                            } else {
                                Stroke::NONE
                            },
                            ..Default::default()
                        };
                        job.append(segment, 0.0, fmt);
                    }
                }
                Err(_) => {
                    job.append(
                        line,
                        0.0,
                        TextFormat {
                            font_id: font_id.clone(),
                            color: tokens.text_primary,
                            ..Default::default()
                        },
                    );
                }
            }
        }
    } else {
        job.append(
            code,
            0.0,
            TextFormat {
                font_id,
                color: tokens.text_primary,
                ..Default::default()
            },
        );
    }

    job
}

fn render_block(
    ui: &mut Ui,
    tokens: &ThemeTokens,
    message_id: &MessageId,
    block: &CachedBlock,
    code_idx: &mut usize,
    copied_code: &mut Option<String>,
) {
    match block {
        CachedBlock::Heading { level, job } => {
            let top_pad = if *level <= 2 { 8.0 } else { 4.0 };
            ui.add_space(top_pad);
            ui.add(egui::Label::new(Arc::clone(job)).selectable(true));
            ui.add_space(4.0);
        }
        CachedBlock::Paragraph(job) => {
            ui.add(egui::Label::new(Arc::clone(job)).selectable(true));
            ui.add_space(6.0);
        }
        CachedBlock::CodeBlock {
            language,
            code,
            job,
        } => {
            let idx = *code_idx;
            *code_idx += 1;
            let lang_label = if language.is_empty() {
                "text"
            } else {
                language.as_str()
            };

            Frame::new()
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(lang_label)
                                .monospace()
                                .small()
                                .color(tokens.text_secondary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn = ui.add(
                                egui::Button::new(
                                    egui::RichText::new("Copy")
                                        .small()
                                        .color(tokens.text_secondary),
                                )
                                .frame(false),
                            );
                            if btn.has_focus() {
                                ui.painter().rect_stroke(
                                    btn.rect,
                                    CornerRadius::same(4),
                                    Stroke::new(2.0, tokens.focus_ring),
                                    egui::StrokeKind::Outside,
                                );
                            }
                            let access_label = format!(
                                "Copy {lang_label} code block {idx} in message {message_id}"
                            );
                            btn.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    ui.is_enabled(),
                                    access_label.clone(),
                                )
                            });
                            if btn.clicked() {
                                ui.ctx().copy_text(code.clone());
                                *copied_code = Some(code.clone());
                            }
                        });
                    });
                    ui.separator();
                    egui::ScrollArea::horizontal()
                        .id_salt(("code_block", message_id.as_str(), idx))
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(Arc::clone(job)).selectable(true));
                        });
                });
            ui.add_space(6.0);
        }
        CachedBlock::BlockQuote(blocks) => {
            Frame::new()
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin {
                    left: 12,
                    right: 8,
                    top: 6,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    for inner in blocks {
                        render_block(ui, tokens, message_id, inner, code_idx, copied_code);
                    }
                });
            ui.add_space(6.0);
        }
        CachedBlock::List {
            ordered_start,
            items,
        } => {
            for (i, item_blocks) in items.iter().enumerate() {
                let marker = match ordered_start {
                    Some(start) => format!("{}.", start.saturating_add(i as u64)),
                    None => "•".to_owned(),
                };
                ui.horizontal_top(|ui| {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(marker).color(tokens.text_secondary));
                    ui.vertical(|ui| {
                        for inner in item_blocks {
                            render_block(ui, tokens, message_id, inner, code_idx, copied_code);
                        }
                    });
                });
            }
            ui.add_space(4.0);
        }
        CachedBlock::Table { headers, rows } => {
            Frame::new()
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt(("md_table", message_id.as_str(), *code_idx))
                        .show(ui, |ui| {
                            egui::Grid::new(("md_table_grid", message_id.as_str(), *code_idx))
                                .striped(true)
                                .spacing([12.0, 4.0])
                                .show(ui, |ui| {
                                    if !headers.is_empty() {
                                        for h in headers {
                                            ui.add(
                                                egui::Label::new(Arc::clone(h)).selectable(true),
                                            );
                                        }
                                        ui.end_row();
                                    }
                                    for row in rows {
                                        for cell in row {
                                            ui.add(
                                                egui::Label::new(Arc::clone(cell)).selectable(true),
                                            );
                                        }
                                        ui.end_row();
                                    }
                                });
                        });
                });
            *code_idx += 1;
            ui.add_space(6.0);
        }
        CachedBlock::ThematicBreak => {
            ui.separator();
            ui.add_space(4.0);
        }
    }
}
