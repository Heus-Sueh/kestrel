use egui::{Context, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::MessageId;
use kestrel_ui::ThemeTokens;
use kestrel_ui::markdown::{MarkdownBlockCache, MarkdownRenderStyle};

fn run_markdown_frame(
    ctx: &Context,
    cache: &mut MarkdownBlockCache,
    tokens: &ThemeTokens,
    msg_id: &MessageId,
    rev: u64,
    source: &str,
    style: MarkdownRenderStyle,
) -> (egui::FullOutput, Option<String>) {
    let mut copied = None;
    let mut output = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(800.0, 600.0))),
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let resp = cache.render_message(ui, tokens, msg_id, rev, source, style);
                copied = resp.copied_code;
            });
        },
    );
    output.textures_delta.clear();
    (output, copied)
}

#[test]
fn historical_message_reuses_cache_with_zero_reparses_and_invalidates_on_theme_or_width() {
    let ctx = Context::default();
    let mut cache = MarkdownBlockCache::new();
    let msg_id = MessageId::new("msg-hist");
    let source =
        "# Heading\n\nA paragraph with **bold** and `inline`.\n\n```rust\nfn main() {}\n```\n";

    let dark_style = MarkdownRenderStyle {
        dark_mode: true,
        font_scale: 1.0,
        wrap_width: 680.0,
    };

    for _ in 0..3 {
        let _ = run_markdown_frame(
            &ctx,
            &mut cache,
            &ThemeTokens::dark(),
            &msg_id,
            1,
            source,
            dark_style,
        );
    }

    let metrics = cache
        .metrics_for(&msg_id)
        .expect("cache entry should exist");
    assert_eq!(
        metrics.total_parses, 1,
        "historical message must not re-parse across frames"
    );
    assert!(metrics.frozen_block_count >= 3);

    // Theme change invalidates cache and triggers exactly one re-parse.
    let light_style = MarkdownRenderStyle {
        dark_mode: false,
        ..dark_style
    };
    let _ = run_markdown_frame(
        &ctx,
        &mut cache,
        &ThemeTokens::light(),
        &msg_id,
        1,
        source,
        light_style,
    );
    assert_eq!(cache.metrics_for(&msg_id).unwrap().total_parses, 2);

    // Wrap width change beyond bucket invalidates and re-parses once.
    let narrow_style = MarkdownRenderStyle {
        wrap_width: 360.0,
        ..light_style
    };
    let _ = run_markdown_frame(
        &ctx,
        &mut cache,
        &ThemeTokens::light(),
        &msg_id,
        1,
        source,
        narrow_style,
    );
    assert_eq!(cache.metrics_for(&msg_id).unwrap().total_parses, 3);
}

#[test]
fn streaming_append_freezes_completed_blocks_and_reparses_only_trailing_block() {
    let ctx = Context::default();
    let mut cache = MarkdownBlockCache::new();
    let tokens = ThemeTokens::dark();
    let msg_id = MessageId::new("msg-stream");
    let style = MarkdownRenderStyle {
        dark_mode: true,
        font_scale: 1.0,
        wrap_width: 680.0,
    };

    let prefix = "# Title\n\nFirst completed paragraph with enough text to be clearly larger than the trailing token.\n\n```rust\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n```\n\n";
    let mut source = format!("{prefix}Trailing");

    let _ = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 1, &source, style);
    let m1 = cache.metrics_for(&msg_id).unwrap();
    assert_eq!(m1.frozen_block_count, 3);
    assert!(m1.has_trailing_block);

    source.push_str(" delta one");
    let _ = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 2, &source, style);
    let m2 = cache.metrics_for(&msg_id).unwrap();
    assert_eq!(m2.frozen_block_count, 3);
    assert!(
        m2.last_reparsed_bytes < source.len() / 2,
        "expected incremental trailing re-parse only, got {} of {} bytes",
        m2.last_reparsed_bytes,
        source.len()
    );

    source.push_str(" delta two");
    let _ = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 3, &source, style);
    let m3 = cache.metrics_for(&msg_id).unwrap();
    assert_eq!(m3.frozen_block_count, 3);
    assert_eq!(m3.last_reparsed_bytes, "Trailing delta one delta two".len());
}

#[test]
fn streaming_unclosed_fence_and_partial_table_stay_incremental() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut cache = MarkdownBlockCache::new();
    let tokens = ThemeTokens::dark();
    let msg_id = MessageId::new("msg-edge");
    let style = MarkdownRenderStyle {
        dark_mode: true,
        font_scale: 1.0,
        wrap_width: 680.0,
    };

    // Unclosed fenced code block must remain mutable in trailing_block.
    let mut source = String::from("Intro paragraph.\n\n```rust\nfn hello() {\n    let x = 42;\n");
    let _ = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 1, &source, style);
    let m1 = cache.metrics_for(&msg_id).unwrap();
    assert_eq!(m1.frozen_block_count, 1);
    assert!(m1.has_trailing_block);

    // Closing fence + blank line freezes the code block cleanly.
    source.push_str("}\n```\n\n| Col A | Col B |\n| --- | --- |\n| 1 | 2 |\n");
    let _ = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 2, &source, style);
    let m2 = cache.metrics_for(&msg_id).unwrap();
    assert_eq!(m2.frozen_block_count, 2);
    assert!(m2.has_trailing_block);

    // Row-by-row table append + nested tight list renders cleanly, preserves all parent/child
    // item text in AccessKit, and settles to zero idle repaints.
    source.push_str("| 3 | 4 |\n\n- outer\n  - inner item\n    - deep\n");
    let mut last_out = None;
    for _ in 0..4 {
        let (out, _) = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 3, &source, style);
        last_out = Some(out);
    }
    let tree = last_out
        .expect("at least one frame")
        .platform_output
        .accesskit_update
        .expect("accesskit tree");
    let labels: Vec<String> = tree
        .nodes
        .iter()
        .flat_map(|(_, node)| {
            node.label()
                .into_iter()
                .chain(node.value())
                .map(str::to_owned)
        })
        .collect();
    for expected in ["outer", "inner item", "deep"] {
        assert!(
            labels.iter().any(|l| l.contains(expected)),
            "nested tight list dropped '{expected}'; rendered labels: {labels:?}"
        );
    }
    assert!(
        !ctx.has_requested_repaint(),
        "settled Markdown frame requested repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn code_block_copy_button_triggers_clipboard_copy() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut cache = MarkdownBlockCache::new();
    let tokens = ThemeTokens::dark();
    let msg_id = MessageId::new("msg-copy");
    let style = MarkdownRenderStyle {
        dark_mode: true,
        font_scale: 1.0,
        wrap_width: 680.0,
    };
    let source = "```rust\nprintln!(\"hello\");\n```\n";

    // Frame 1: locate the Copy button in the AccessKit tree.
    let (out1, _) = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 1, source, style);
    let tree = out1
        .platform_output
        .accesskit_update
        .expect("accesskit tree");
    let copy_node = tree
        .nodes
        .iter()
        .find(|(_, node)| {
            node.label()
                .is_some_and(|l| l == "Copy rust code block 0 in message msg-copy")
        })
        .expect("code block must expose a message-scoped AccessKit Copy button");
    let bounds = copy_node.1.bounds().expect("copy button bounds");
    let center = pos2(
        ((bounds.x0 + bounds.x1) * 0.5) as f32,
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    );

    // Frame 2: click the Copy button.
    let mut copied = None;
    let mut out2 = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(800.0, 600.0))),
            events: vec![
                egui::Event::PointerMoved(center),
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let resp = cache.render_message(ui, &tokens, &msg_id, 1, source, style);
                copied = resp.copied_code;
            });
        },
    );
    out2.textures_delta.clear();

    assert_eq!(copied.as_deref(), Some("println!(\"hello\");"));
    assert!(out2.platform_output.commands.iter().any(|cmd| {
        matches!(cmd, egui::OutputCommand::CopyText(text) if text == "println!(\"hello\");")
    }));
}

#[test]
fn markdown_uses_inter_weights_and_gives_inline_emoji_full_room() {
    use fastframe_fonts::Weight;
    use kestrel_core::domain::AppSettings;
    use kestrel_ui::theme::apply_theme;

    let ctx = Context::default();
    apply_theme(&ctx, &AppSettings::default());
    let mut cache = MarkdownBlockCache::new();
    let msg_id = MessageId::new("msg-emoji-weights");
    let source = "### 📄 Opção 1: Tabela\n\nTexto com **negrito** e 💻 ✅ 📋.\n\n| Coluna | Valor |\n|---|---|\n| A | 1 |\n";
    let style = MarkdownRenderStyle {
        dark_mode: true,
        font_scale: 1.0,
        wrap_width: 680.0,
    };

    let (output, _) = run_markdown_frame(
        &ctx,
        &mut cache,
        &ThemeTokens::dark(),
        &msg_id,
        1,
        source,
        style,
    );

    let mut found_semibold_heading = false;
    let mut found_semibold_bold = false;
    let mut found_semibold_table_head = false;
    let mut found_full_width_page_emoji = false;

    fn visit_shape(
        shape: &egui::Shape,
        found_semibold_heading: &mut bool,
        found_semibold_bold: &mut bool,
        found_semibold_table_head: &mut bool,
        found_full_width_page_emoji: &mut bool,
    ) {
        match shape {
            egui::Shape::Text(text) => {
                let job = &text.galley.job;
                if job.text.contains("Opção 1") {
                    if job.sections.iter().any(|s| {
                        s.format.font_id.family == Weight::SemiBold.family()
                            && s.format.font_id.size >= 16.5
                    }) {
                        *found_semibold_heading = true;
                    }
                    // Verify real UTF-8 emoji is preserved for copy/paste and gets full room
                    // when a colour emoji font is available on the host.
                    assert!(job.text.contains('📄'));
                    if let Some(first_row) = text.galley.rows.first()
                        && let Some(emoji_glyph) =
                            first_row.row.glyphs.iter().find(|g| g.chr == '📄')
                    {
                        if fastframe_emoji::available() {
                            assert!(
                                emoji_glyph.advance_width >= first_row.row.size.y * 0.95,
                                "page emoji advance {} too narrow for row height {}",
                                emoji_glyph.advance_width,
                                first_row.row.size.y
                            );
                        }
                        *found_full_width_page_emoji = true;
                    }
                }
                if job.text.contains("negrito")
                    && job
                        .sections
                        .iter()
                        .any(|s| s.format.font_id.family == Weight::SemiBold.family())
                {
                    *found_semibold_bold = true;
                }
                if job.text == "Coluna"
                    && job
                        .sections
                        .iter()
                        .any(|s| s.format.font_id.family == Weight::SemiBold.family())
                {
                    *found_semibold_table_head = true;
                }
            }
            egui::Shape::Vec(inner) => {
                for s in inner {
                    visit_shape(
                        s,
                        found_semibold_heading,
                        found_semibold_bold,
                        found_semibold_table_head,
                        found_full_width_page_emoji,
                    );
                }
            }
            _ => {}
        }
    }

    for clipped in &output.shapes {
        visit_shape(
            &clipped.shape,
            &mut found_semibold_heading,
            &mut found_semibold_bold,
            &mut found_semibold_table_head,
            &mut found_full_width_page_emoji,
        );
    }

    assert!(
        found_semibold_heading,
        "H3 heading should use Inter SemiBold >= 17pt"
    );
    assert!(
        found_semibold_bold,
        "Markdown **bold** should use Inter SemiBold"
    );
    assert!(
        found_semibold_table_head,
        "Markdown table header should use Inter SemiBold"
    );
    assert!(
        found_full_width_page_emoji,
        "Markdown heading should contain 📄 glyph"
    );
}

#[test]
fn ordered_lists_keep_marker_gap_and_code_editor_settles_with_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut cache = MarkdownBlockCache::new();
    let tokens = ThemeTokens::dark();
    let msg_id = MessageId::new("msg-list-and-code");
    let style = MarkdownRenderStyle {
        dark_mode: true,
        font_scale: 1.0,
        wrap_width: 640.0,
    };
    let source = "1. Implementar `gui.py`\n2. Conectar ao gerenciador\n\n```rust\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n```\n";

    let mut last_out = None;
    for _ in 0..4 {
        let (out, _) = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 1, source, style);
        last_out = Some(out);
    }
    let output = last_out.expect("at least one frame");

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(text) => {
                out.push((
                    text.galley.job.text.clone(),
                    Rect::from_min_size(text.pos, text.galley.size()),
                ));
            }
            egui::Shape::Vec(inner) => {
                for s in inner {
                    collect_text(s, out);
                }
            }
            _ => {}
        }
    }

    let mut texts = Vec::new();
    for clipped in &output.shapes {
        collect_text(&clipped.shape, &mut texts);
    }

    // Verify ordered-list marker "1." has clear horizontal breathing room before "Implementar".
    let (_, marker_rect) = texts
        .iter()
        .find(|(text, _)| text == "1.")
        .expect("ordered list marker '1.' is painted");
    let (_, item_rect) = texts
        .iter()
        .find(|(text, _)| text.contains("Implementar"))
        .expect("ordered list item 'Implementar' is painted");
    assert!(
        item_rect.left() - marker_rect.right() >= 4.0,
        "ordered list marker glued to item text: marker={marker_rect:?}, item={item_rect:?}"
    );

    // Verify fenced code block renders through CodeEditor with code text & line numbers.
    assert!(
        texts.iter().any(|(text, _)| text.contains("fn add")),
        "code block content should be painted inside CodeEditor"
    );
    assert!(
        texts.iter().any(|(text, _)| text == "1"),
        "CodeEditor gutter should paint line number 1"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "settled Markdown with CodeEditor requested idle repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn markdown_links_open_safe_http_urls_and_reject_unsafe_schemes() {
    let ctx = Context::default();
    let tokens = ThemeTokens::dark();
    let mut cache = MarkdownBlockCache::new();
    let msg_id = MessageId::new("msg-links");
    let source =
        "Veja [GTA Inside](https://www.gtainside.com/mods) ou [Perigo](javascript:alert(1)).";
    let style = MarkdownRenderStyle {
        dark_mode: true,
        font_scale: 1.0,
        wrap_width: 640.0,
    };

    let (out1, _) = run_markdown_frame(&ctx, &mut cache, &tokens, &msg_id, 1, source, style);
    let find_word_pos = |needle: &str| -> egui::Pos2 {
        out1.shapes
            .iter()
            .find_map(|clipped| {
                let egui::Shape::Text(text) = &clipped.shape else {
                    return None;
                };
                let byte_idx = text.galley.job.text.find(needle)?;
                let char_idx = text.galley.job.text[..byte_idx].chars().count() + 1;
                let r = text
                    .galley
                    .pos_from_cursor(egui::text::CCursor::new(char_idx));
                Some(text.pos + r.center().to_vec2())
            })
            .expect("target link word must be painted")
    };

    let safe_pos = find_word_pos("GTA Inside");
    let mut opened_safe = None;
    let mut out_safe = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(800.0, 400.0),
            )),
            events: vec![
                egui::Event::PointerMoved(safe_pos),
                egui::Event::PointerButton {
                    pos: safe_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: safe_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let resp = cache.render_message(ui, &tokens, &msg_id, 1, source, style);
                opened_safe = resp.opened_url;
            });
        },
    );
    out_safe.textures_delta.clear();
    assert_eq!(
        opened_safe.as_deref(),
        Some("https://www.gtainside.com/mods")
    );
    assert!(out_safe.platform_output.commands.iter().any(|cmd| {
        matches!(cmd, egui::OutputCommand::OpenUrl(u) if u.url == "https://www.gtainside.com/mods")
    }));

    // Unsafe javascript: link must never open.
    let unsafe_pos = find_word_pos("Perigo");
    let mut opened_unsafe = None;
    let mut out_unsafe = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(800.0, 400.0),
            )),
            events: vec![
                egui::Event::PointerMoved(unsafe_pos),
                egui::Event::PointerButton {
                    pos: unsafe_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: unsafe_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let resp = cache.render_message(ui, &tokens, &msg_id, 1, source, style);
                opened_unsafe = resp.opened_url;
            });
        },
    );
    out_unsafe.textures_delta.clear();
    assert_eq!(opened_unsafe, None);
}
