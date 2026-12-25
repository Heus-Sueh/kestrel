//! M13 — Memory Inspector view (`ActiveView::Memory`).
//!
//! Pure passive `egui` renderer over `UiViewState`'s cached memory/decision snapshots.
//! Zero I/O, zero business logic, event-driven updates only (`0 idle repaints`), AccessKit labels,
//! and strict Dark/Light `ThemeTokens` parity.

use egui::accesskit::Role;
use egui::{Align, Button, Frame, Layout, RichText, Stroke, TextEdit, Ui, WidgetInfo};
use kestrel_core::domain::ProjectId;
use kestrel_core::events::AppCommand;
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryCapturePolicy, MemoryCategory, MemoryId,
    MemoryKind, MemoryOrigin, MemoryRecord, MemoryScopeFilter, conflict_pair_key,
    normalize_content_sha256,
};
use kestrel_core::state_store::EvidenceRef;

use crate::state::{ActiveView, MemoryScopeTab, MemoryViewTab, UiViewState};
use crate::theme::ThemeTokens;

fn draw_focus_ring(ui: &Ui, rect: egui::Rect, radius: u8, tokens: &ThemeTokens) {
    ui.painter().rect_stroke(
        rect.expand(2.0),
        egui::CornerRadius::same(radius),
        Stroke::new(2.0, tokens.focus_ring),
        egui::StrokeKind::Outside,
    );
}

/// Renders the M13 Memory Inspector (`Memories` + `Decisions` sub-tabs).
pub fn render_memory_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let active_project = state.active_project().map(|p| p.id.clone());
    let active_scope = resolve_scope_filter(state.memory_scope_tab, active_project.as_ref());

    if !state.memory_loaded_once {
        state.memory_loaded_once = true;
        on_command(AppCommand::ListMemories {
            scope: active_scope.clone(),
            query: non_empty_opt(&state.memory_search_query),
            include_expired: false,
        });
        if let Some(pid) = active_project.clone() {
            on_command(AppCommand::ListDecisions {
                project_id: pid,
                status_filter: None,
            });
        }
    }

    ui.vertical(|ui| {
        // Header row.
        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Memory")
                        .font(fastframe_fonts::Weight::SemiBold.font_id(20.0 * font_scale))
                        .color(tokens.text_primary),
                );
                ui.label(
                    RichText::new(
                        "Durable facts, verified fixes, and project decisions. Never read or written in Temporary Chats.",
                    )
                    .size(12.5 * font_scale)
                    .color(tokens.text_secondary),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let consolidate_btn = ui
                    .add(Button::new("Consolidate now"))
                    .on_hover_text("Consolidate pending observations, purge expired non-pinned items, dedup paraphrases, and flag conflicts");
                consolidate_btn
                    .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Consolidate memories"));
                if consolidate_btn.has_focus() {
                    draw_focus_ring(ui, consolidate_btn.rect, 6, tokens);
                }
                if consolidate_btn.clicked() {
                    on_command(AppCommand::ConsolidateMemories {
                        scope: active_scope.clone(),
                    });
                }

                let audit_btn = ui
                    .add(Button::new("Audit"))
                    .on_hover_text("Read-only check for duplicates, contradictions, stale, or low-evidence memories (never auto-deletes)");
                audit_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Audit memories"));
                if audit_btn.clicked() {
                    on_command(AppCommand::AuditMemories {
                        scope: active_scope.clone(),
                    });
                }

                let export_btn = ui
                    .add(Button::new("Export MD"))
                    .on_hover_text("Export canonical SQLite memories and decisions to editable Markdown files");
                export_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Export memories to Markdown")
                });
                if export_btn.clicked() {
                    on_command(AppCommand::ExportMemoriesMarkdown {
                        scope: active_scope.clone(),
                        base_dir: None,
                    });
                }

                let import_btn = ui
                    .add(Button::new("Import MD"))
                    .on_hover_text("Explicitly validate and import edited Markdown files back into SQLite (reports conflicts without silent overwrite)");
                import_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Import memories from Markdown")
                });
                if import_btn.clicked() {
                    on_command(AppCommand::ImportMemoriesMarkdown {
                        base_dir: None,
                        overwrite_conflicts: false,
                    });
                }

                if state.settings.advanced_mode {
                    let rebuild_btn = ui
                        .add(Button::new("Rebuild index"))
                        .on_hover_text("Rebuild FTS5 search indexes from canonical SQLite tables");
                    rebuild_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Rebuild memory indexes")
                    });
                    if rebuild_btn.clicked() {
                        on_command(AppCommand::RebuildMemoryIndexes);
                    }
                }
            });
        });

        ui.add_space(10.0);

        // Capture policy strip.
        Frame::new()
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(8)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Capture policy:")
                            .font(fastframe_fonts::Weight::Medium.font_id(12.5 * font_scale))
                            .color(tokens.text_primary),
                    );
                    let current = state.settings.memory_capture_policy;
                    for policy in [
                        MemoryCapturePolicy::Ask,
                        MemoryCapturePolicy::AutoWithBadge,
                        MemoryCapturePolicy::Off,
                    ] {
                        let resp = ui.radio(current == policy, policy.label());
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::RadioButton, true, policy.label())
                        });
                        if resp.clicked() && current != policy {
                            state.settings.memory_capture_policy = policy;
                            on_command(AppCommand::SetMemoryCapturePolicy { policy });
                        }
                    }

                    ui.separator();
                    let mut mem_cfg = state.settings.memory_settings.clone();
                    let mut cfg_changed = false;
                    let obs_chk = ui
                        .checkbox(&mut mem_cfg.auto_observe_lifecycle, "Auto-observe")
                        .on_hover_text("Capture sanitized lifecycle observations without extra LLM calls");
                    obs_chk.widget_info(|| {
                        WidgetInfo::labeled(Role::CheckBox, true, "Auto-observe lifecycle")
                    });
                    if obs_chk.changed() {
                        cfg_changed = true;
                    }
                    let cons_chk = ui
                        .checkbox(&mut mem_cfg.auto_consolidation_enabled, "Auto-consolidate")
                        .on_hover_text("Run deferred observation consolidation in the background");
                    cons_chk.widget_info(|| {
                        WidgetInfo::labeled(Role::CheckBox, true, "Auto-consolidate")
                    });
                    if cons_chk.changed() {
                        cfg_changed = true;
                    }
                    let sem_chk = ui
                        .checkbox(&mut mem_cfg.semantic_extraction_enabled, "Semantic extraction")
                        .on_hover_text("Allow bounded semantic extraction during deferred consolidation (never per-turn)");
                    sem_chk.widget_info(|| {
                        WidgetInfo::labeled(Role::CheckBox, true, "Semantic extraction")
                    });
                    if sem_chk.changed() {
                        cfg_changed = true;
                    }
                    if cfg_changed {
                        state.settings.memory_settings = mem_cfg.clone();
                        on_command(AppCommand::UpdateMemoryRuntimeSettings { settings: mem_cfg });
                    }
                });
            });

        if let Some(audit) = state.last_memory_audit.clone() {
            ui.add_space(6.0);
            Frame::new()
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(8)
                .inner_margin(10.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Audit findings ({} checked · {} findings — no automatic deletions)",
                                audit.audited_count,
                                audit.findings.len()
                            ))
                            .font(fastframe_fonts::Weight::SemiBold.font_id(12.5 * font_scale))
                            .color(tokens.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Close audit").clicked() {
                                state.last_memory_audit = None;
                            }
                        });
                    });
                    if audit.findings.is_empty() {
                        ui.label(
                            RichText::new("No duplicates, contradictions, or stale entries detected.")
                                .size(12.0 * font_scale)
                                .color(tokens.text_secondary),
                        );
                    } else {
                        for finding in audit.findings.iter().take(6) {
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(format!(
                                    "[{}] {} — {}",
                                    finding.kind.label(),
                                    finding.summary,
                                    finding.recommendation
                                ))
                                .size(11.5 * font_scale)
                                .color(tokens.text_secondary),
                            );
                        }
                    }
                });
        }

        if let Some(notice) = state.memory_status_notice.clone() {
            ui.add_space(6.0);
            Frame::new()
                .fill(tokens.accent_primary.gamma_multiply(0.10))
                .stroke(Stroke::new(1.0, tokens.accent_primary.gamma_multiply(0.40)))
                .corner_radius(6)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(notice).size(12.0 * font_scale).color(tokens.text_primary));
                        if ui.button("Dismiss").clicked() {
                            state.memory_status_notice = None;
                        }
                    });
                });
        }

        ui.add_space(10.0);

        // Tabs + scope filter + search.
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in [
                (MemoryViewTab::Memories, "Memories"),
                (MemoryViewTab::Decisions, "Decisions"),
            ] {
                let selected = state.memory_view_tab == tab;
                let resp = ui.selectable_label(selected, label);
                resp.widget_info(|| WidgetInfo::labeled(Role::Tab, true, label));
                if resp.clicked() {
                    state.memory_view_tab = tab;
                    if tab == MemoryViewTab::Decisions
                        && let Some(pid) = active_project.clone()
                    {
                        on_command(AppCommand::ListDecisions {
                            project_id: pid,
                            status_filter: None,
                        });
                    }
                }
            }

            if state.memory_view_tab == MemoryViewTab::Memories {
                ui.separator();
                for (scope_tab, label) in [
                    (MemoryScopeTab::Global, "Global"),
                    (MemoryScopeTab::Project, "Active Project"),
                    (MemoryScopeTab::All, "All"),
                ] {
                    let selected = state.memory_scope_tab == scope_tab;
                    let resp = ui.selectable_label(selected, label);
                    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
                    if resp.clicked() && state.memory_scope_tab != scope_tab {
                        state.memory_scope_tab = scope_tab;
                        let next_scope = resolve_scope_filter(scope_tab, active_project.as_ref());
                        on_command(AppCommand::ListMemories {
                            scope: next_scope,
                            query: non_empty_opt(&state.memory_search_query),
                            include_expired: false,
                        });
                    }
                }
                ui.separator();
                let search = ui.add(
                    TextEdit::singleline(&mut state.memory_search_query)
                        .hint_text("Search memories...")
                        .desired_width(180.0),
                );
                search.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Search memories"));
                if ui.button("Search").clicked()
                    || (search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    on_command(AppCommand::ListMemories {
                        scope: active_scope.clone(),
                        query: non_empty_opt(&state.memory_search_query),
                        include_expired: false,
                    });
                }
            }
        });

        ui.add_space(10.0);

        // Render directly inside app.rs's outer `kestrel_workspace_scroll` — never nest a second
        // `ScrollArea::vertical()` here or egui clips the form & list vertically.
        match state.memory_view_tab {
            MemoryViewTab::Memories => {
                render_memories_tab(
                    ui,
                    state,
                    active_project.as_ref(),
                    tokens,
                    font_scale,
                    on_command,
                );
            }
            MemoryViewTab::Decisions => {
                render_decisions_tab(
                    ui,
                    state,
                    active_project.as_ref(),
                    tokens,
                    font_scale,
                    on_command,
                );
            }
        }
    });
}

fn render_memories_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    active_project: Option<&ProjectId>,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    // Pending Ask-mode candidates scoped strictly to active project (matching backend approval scope).
    let visible_candidates: Vec<_> = state
        .pending_memory_candidates
        .iter()
        .filter(|c| c.project_id.as_ref() == active_project)
        .cloned()
        .collect();
    if !visible_candidates.is_empty() {
        ui.label(
            RichText::new(format!("Pending approval ({})", visible_candidates.len()))
                .font(fastframe_fonts::Weight::SemiBold.font_id(13.0 * font_scale))
                .color(tokens.text_primary),
        );
        ui.add_space(4.0);
        for cand in visible_candidates {
            Frame::new()
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.accent_primary.gamma_multiply(0.5)))
                .corner_radius(8)
                .inner_margin(10.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "[{} · {}] {}",
                                cand.origin.label(),
                                cand.category.label(),
                                cand.title
                            ))
                            .strong()
                            .color(tokens.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                on_command(AppCommand::DismissMemoryCandidate {
                                    candidate_id: cand.id.clone(),
                                });
                            }
                            if ui.button("Approve").clicked() {
                                on_command(AppCommand::ApproveMemoryCandidate {
                                    candidate_id: cand.id.clone(),
                                    active_project_id: active_project.cloned(),
                                });
                            }
                        });
                    });
                    ui.label(
                        RichText::new(&cand.content)
                            .size(12.0 * font_scale)
                            .color(tokens.text_secondary),
                    );
                });
            ui.add_space(6.0);
        }
        ui.add_space(6.0);
    }

    // Manual add memory form.
    Frame::new()
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(8)
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Add verified memory")
                    .font(fastframe_fonts::Weight::Medium.font_id(13.0 * font_scale))
                    .color(tokens.text_primary),
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    TextEdit::singleline(&mut state.memory_draft_title)
                        .hint_text("Short title")
                        .desired_width(220.0),
                );
                ui.radio_value(&mut state.memory_draft_global, true, "Global");
                ui.add_enabled_ui(active_project.is_some(), |ui| {
                    ui.radio_value(&mut state.memory_draft_global, false, "Active Project");
                });
                ui.checkbox(&mut state.memory_draft_pinned, "Pin");
            });
            ui.add_space(4.0);
            ui.add(
                TextEdit::multiline(&mut state.memory_draft_content)
                    .hint_text("Durable fact, constraint, or confirmed rule...")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(6.0);
            let can_save = !state.memory_draft_title.trim().is_empty()
                && !state.memory_draft_content.trim().is_empty()
                && (state.memory_draft_global || active_project.is_some());
            if ui
                .add_enabled(can_save, Button::new("Save memory"))
                .clicked()
            {
                let is_global = state.memory_draft_global || active_project.is_none();
                let content = state.memory_draft_content.trim().to_owned();
                let rec = MemoryRecord {
                    id: MemoryId::new_ulid(),
                    kind: if is_global {
                        MemoryKind::Global
                    } else {
                        MemoryKind::Project
                    },
                    project_id: if is_global {
                        None
                    } else {
                        active_project.cloned()
                    },
                    category: if is_global {
                        state.memory_draft_category
                    } else {
                        MemoryCategory::ProjectContext
                    },
                    origin: kestrel_core::memory::MemoryOrigin::Explicit,
                    durability: kestrel_core::memory::MemoryDurability::Permanent,
                    confidence: 1.0,
                    revision: 1,
                    source_observation_ids: Vec::new(),
                    title: state.memory_draft_title.trim().to_owned(),
                    content_sha256: normalize_content_sha256(&content),
                    content,
                    source_ref: "user:manual".to_owned(),
                    evidence_ref: Some(EvidenceRef::UserConfirmed),
                    pinned: state.memory_draft_pinned,
                    conflict_group_id: None,
                    expires_at: None,
                    access_count: 0,
                    last_used_at: None,
                    created_at: 0,
                    updated_at: 0,
                };
                state.memory_draft_title.clear();
                state.memory_draft_content.clear();
                state.memory_draft_pinned = false;
                on_command(AppCommand::SaveMemory { record: rec });
            }
        });

    ui.add_space(10.0);

    if state.memories.is_empty() {
        ui.label(
            RichText::new("No memories saved in this scope yet.").color(tokens.text_secondary),
        );
        return;
    }

    let snapshot = state.memories.clone();
    for mem in &snapshot {
        let is_editing = state.memory_editing_id.as_ref() == Some(&mem.id);
        Frame::new()
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(
                1.0,
                if mem.conflict_group_id.is_some() {
                    tokens.status_error.gamma_multiply(0.55)
                } else {
                    tokens.border_subtle
                },
            ))
            .corner_radius(8)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let scope_label = match mem.kind {
                        MemoryKind::Global => "Global",
                        MemoryKind::Project => "Project",
                        MemoryKind::Episodic => "Episodic",
                    };
                    let origin_color = if mem.origin == MemoryOrigin::Explicit {
                        tokens.accent_primary
                    } else {
                        tokens.text_secondary
                    };
                    ui.label(
                        RichText::new(mem.origin.label())
                            .size(11.0 * font_scale)
                            .color(origin_color),
                    );
                    let meta_badge = format!(
                        "{} · {}{}",
                        scope_label,
                        mem.category.label(),
                        if mem.pinned { " · Pinned" } else { "" }
                    );
                    ui.label(
                        RichText::new(meta_badge)
                            .size(11.0 * font_scale)
                            .color(tokens.text_secondary),
                    );
                    if mem.conflict_group_id.is_some() {
                        ui.label(
                            RichText::new("Conflict")
                                .size(11.0 * font_scale)
                                .color(tokens.status_error),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let del_btn = ui.button("Delete");
                        del_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Delete memory {}", mem.title),
                            )
                        });
                        if del_btn.clicked() {
                            if is_editing {
                                state.memory_editing_id = None;
                            }
                            state.pending_confirmation =
                                Some(crate::state::PendingConfirmation::DeleteMemory {
                                    id: mem.id.clone(),
                                    title: mem.title.clone(),
                                });
                        }
                        let edit_btn = ui.button(if is_editing { "Cancel" } else { "Edit" });
                        edit_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Edit memory {}", mem.title),
                            )
                        });
                        if edit_btn.clicked() {
                            if is_editing {
                                state.memory_editing_id = None;
                            } else {
                                state.memory_editing_id = Some(mem.id.clone());
                                state.memory_edit_title = mem.title.clone();
                                state.memory_edit_content = mem.content.clone();
                                state.memory_edit_category = mem.category;
                            }
                        }
                        let pin_label = if mem.pinned { "Unpin" } else { "Pin" };
                        if ui.button(pin_label).clicked() {
                            on_command(AppCommand::TogglePinMemory {
                                id: mem.id.clone(),
                                pinned: !mem.pinned,
                            });
                        }
                        if let Some(ref gid) = mem.conflict_group_id
                            && let Some(peer) = snapshot.iter().find(|o| {
                                o.id != mem.id && o.conflict_group_id.as_deref() == Some(gid)
                            })
                            && ui.button("Not a conflict").clicked()
                        {
                            on_command(AppCommand::DismissMemoryConflict {
                                group_id: gid.clone(),
                                pair_key: conflict_pair_key(&mem.id, &peer.id),
                            });
                        }
                    });
                });
                if is_editing {
                    ui.add_space(6.0);
                    ui.add(
                        TextEdit::singleline(&mut state.memory_edit_title)
                            .hint_text("Memory title")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        TextEdit::multiline(&mut state.memory_edit_content)
                            .hint_text("Updated memory content")
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for cat in [
                            MemoryCategory::Preference,
                            MemoryCategory::Instruction,
                            MemoryCategory::PersonalFact,
                            MemoryCategory::TechnicalContext,
                            MemoryCategory::ProjectContext,
                        ] {
                            ui.radio_value(&mut state.memory_edit_category, cat, cat.label());
                        }
                    });
                    ui.add_space(4.0);
                    let can_save_edit = !state.memory_edit_title.trim().is_empty()
                        && !state.memory_edit_content.trim().is_empty();
                    if ui
                        .add_enabled(can_save_edit, Button::new("Save changes"))
                        .clicked()
                    {
                        let mut updated = mem.clone();
                        updated.title = state.memory_edit_title.trim().to_owned();
                        updated.content = state.memory_edit_content.trim().to_owned();
                        updated.content_sha256 = normalize_content_sha256(&updated.content);
                        updated.category = state.memory_edit_category;
                        updated.origin = MemoryOrigin::Explicit;
                        updated.confidence = 1.0;
                        updated.revision = updated.revision.saturating_add(1);
                        state.memory_editing_id = None;
                        on_command(AppCommand::SaveMemory { record: updated });
                    }
                } else {
                    ui.label(
                        RichText::new(&mem.title)
                            .font(fastframe_fonts::Weight::SemiBold.font_id(13.5 * font_scale))
                            .color(tokens.text_primary),
                    );
                    ui.label(
                        RichText::new(&mem.content)
                            .size(12.5 * font_scale)
                            .color(tokens.text_secondary),
                    );
                    if state.settings.advanced_mode {
                        ui.label(
                            RichText::new(format!(
                                "id={} · rev={} · conf={:.2} · source={} · uses={}",
                                mem.id.as_str(),
                                mem.revision,
                                mem.confidence,
                                mem.source_ref,
                                mem.access_count
                            ))
                            .size(10.5 * font_scale)
                            .color(tokens.text_secondary),
                        );
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "Source: {}",
                                human_source_label(&mem.source_ref)
                            ))
                            .size(11.0 * font_scale)
                            .color(tokens.text_muted),
                        );
                    }
                }
            });
        ui.add_space(6.0);
    }
}

fn human_source_label(source_ref: &str) -> &str {
    if source_ref.starts_with("user:manual") {
        "Added manually"
    } else if source_ref.starts_with("markdown:") {
        "Imported from Markdown"
    } else if source_ref.starts_with("obs:") || source_ref.starts_with("consolidation:") {
        "Consolidated from recurring usage"
    } else if source_ref.starts_with("conv:") {
        "Conversation"
    } else {
        "Verified runtime evidence"
    }
}

fn render_decisions_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    active_project: Option<&ProjectId>,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    // Compact project selector right inside Decisions so users never have to bounce back to Projects.
    let available_projects: Vec<(ProjectId, String)> = state
        .projects
        .iter()
        .filter(|p| !p.archived)
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    if available_projects.is_empty() {
        Frame::new()
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(8)
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("No projects yet. Decisions are scoped per project.")
                        .color(tokens.text_secondary),
                );
                ui.add_space(6.0);
                if ui.button("Open Projects").clicked() {
                    state.active_view = ActiveView::Projects;
                }
            });
        return;
    }

    let mut selected_pid: Option<ProjectId> = active_project.cloned();
    let selected_label = selected_pid
        .as_ref()
        .and_then(|id| available_projects.iter().find(|(pid, _)| pid == id))
        .map(|(_, name)| name.as_str())
        .unwrap_or("Select project...");
    let mut project_changed_to: Option<ProjectId> = None;

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new("Project:")
                .font(fastframe_fonts::Weight::Medium.font_id(12.5 * font_scale))
                .color(tokens.text_secondary),
        );
        let combo = egui::ComboBox::from_id_salt("memory_decisions_project_picker")
            .selected_text(selected_label)
            .show_ui(ui, |ui| {
                for (pid, name) in &available_projects {
                    let is_sel = selected_pid.as_ref() == Some(pid);
                    if ui.selectable_label(is_sel, name).clicked() && !is_sel {
                        selected_pid = Some(pid.clone());
                        project_changed_to = Some(pid.clone());
                    }
                }
            });
        combo
            .response
            .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Decision project selector"));
    });
    if let Some(new_pid) = project_changed_to {
        state.active_project_id = Some(new_pid.clone());
        state.decision_superseding_id = None;
        state.supersede_draft_title.clear();
        state.supersede_draft_summary.clear();
        state.supersede_draft_rationale.clear();
        on_command(AppCommand::ListDecisions {
            project_id: new_pid.clone(),
            status_filter: None,
        });
        let scope = resolve_scope_filter(state.memory_scope_tab, Some(&new_pid));
        on_command(AppCommand::ListMemories {
            scope,
            query: non_empty_opt(&state.memory_search_query),
            include_expired: false,
        });
    }
    ui.add_space(8.0);

    let Some(pid) = selected_pid else {
        ui.label(
            RichText::new("Choose a project above to view or record its decisions.")
                .color(tokens.text_secondary),
        );
        return;
    };

    Frame::new()
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(8)
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Record project decision")
                    .font(fastframe_fonts::Weight::Medium.font_id(13.0 * font_scale))
                    .color(tokens.text_primary),
            );
            ui.add_space(4.0);
            ui.add(
                TextEdit::singleline(&mut state.decision_draft_title)
                    .hint_text("Decision title")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            ui.add(
                TextEdit::multiline(&mut state.decision_draft_summary)
                    .hint_text("Decision summary")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            ui.add(
                TextEdit::singleline(&mut state.decision_draft_rationale)
                    .hint_text("Rationale (optional)")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(6.0);
            let can_save = !state.decision_draft_title.trim().is_empty()
                && !state.decision_draft_summary.trim().is_empty();
            if ui
                .add_enabled(can_save, Button::new("Save decision"))
                .clicked()
            {
                let dec = DecisionRecord {
                    id: DecisionId::new_ulid(),
                    project_id: pid.clone(),
                    title: state.decision_draft_title.trim().to_owned(),
                    summary: state.decision_draft_summary.trim().to_owned(),
                    rationale: state.decision_draft_rationale.trim().to_owned(),
                    status: DecisionStatus::Active,
                    superseded_by: None,
                    source_ref: "user:manual".to_owned(),
                    evidence_ref: Some(EvidenceRef::UserConfirmed),
                    created_at: 0,
                    updated_at: 0,
                };
                state.decision_draft_title.clear();
                state.decision_draft_summary.clear();
                state.decision_draft_rationale.clear();
                on_command(AppCommand::SaveDecision { record: dec });
            }
        });

    ui.add_space(10.0);

    if state.decisions.is_empty() {
        ui.label(
            RichText::new("No decisions recorded for this project yet.")
                .color(tokens.text_secondary),
        );
        return;
    }

    let snapshot = state.decisions.clone();
    for dec in snapshot {
        let is_superseding = state.decision_superseding_id.as_ref() == Some(&dec.id);
        Frame::new()
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(8)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let status_color = match dec.status {
                        DecisionStatus::Active => tokens.accent_primary,
                        DecisionStatus::Superseded | DecisionStatus::Deprecated => {
                            tokens.text_secondary
                        }
                    };
                    ui.label(
                        RichText::new(dec.status.label())
                            .size(11.0 * font_scale)
                            .color(status_color),
                    );
                    if dec.status == DecisionStatus::Superseded {
                        let replaced_note = if state.settings.advanced_mode {
                            dec.superseded_by
                                .as_ref()
                                .map(|id| {
                                    let s = id.as_str();
                                    format!("(superseded_by={})", &s[..s.len().min(8)])
                                })
                                .unwrap_or_default()
                        } else {
                            "(replaced by newer decision)".to_owned()
                        };
                        if !replaced_note.is_empty() {
                            ui.label(
                                RichText::new(replaced_note)
                                    .size(10.5 * font_scale)
                                    .color(tokens.text_muted),
                            );
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Delete").clicked() {
                            state.pending_confirmation =
                                Some(crate::state::PendingConfirmation::DeleteDecision {
                                    id: dec.id.clone(),
                                    title: dec.title.clone(),
                                });
                        }
                        if dec.status == DecisionStatus::Active && ui.button("Deprecate").clicked()
                        {
                            if is_superseding {
                                state.decision_superseding_id = None;
                            }
                            let mut updated = dec.clone();
                            updated.status = DecisionStatus::Deprecated;
                            on_command(AppCommand::SaveDecision { record: updated });
                        }
                        if dec.status == DecisionStatus::Active
                            && ui
                                .button(if is_superseding {
                                    "Cancel supersede"
                                } else {
                                    "Supersede"
                                })
                                .clicked()
                        {
                            if is_superseding {
                                state.decision_superseding_id = None;
                            } else {
                                state.decision_superseding_id = Some(dec.id.clone());
                                state.supersede_draft_title = dec.title.clone();
                                state.supersede_draft_summary.clear();
                                state.supersede_draft_rationale.clear();
                            }
                        }
                    });
                });
                ui.label(
                    RichText::new(&dec.title)
                        .font(fastframe_fonts::Weight::SemiBold.font_id(13.5 * font_scale))
                        .color(tokens.text_primary),
                );
                ui.label(
                    RichText::new(&dec.summary)
                        .size(12.5 * font_scale)
                        .color(tokens.text_secondary),
                );
                if !dec.rationale.trim().is_empty() {
                    ui.label(
                        RichText::new(format!("Rationale: {}", dec.rationale))
                            .size(11.5 * font_scale)
                            .color(tokens.text_secondary),
                    );
                }
                if is_superseding {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Replace with newer decision")
                            .font(fastframe_fonts::Weight::Medium.font_id(12.0 * font_scale))
                            .color(tokens.text_primary),
                    );
                    ui.add(
                        TextEdit::singleline(&mut state.supersede_draft_title)
                            .hint_text("New decision title")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        TextEdit::multiline(&mut state.supersede_draft_summary)
                            .hint_text("New decision summary")
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        TextEdit::singleline(&mut state.supersede_draft_rationale)
                            .hint_text("Rationale for replacing (optional)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(6.0);
                    let can_confirm = !state.supersede_draft_title.trim().is_empty()
                        && !state.supersede_draft_summary.trim().is_empty();
                    if ui
                        .add_enabled(can_confirm, Button::new("Confirm supersede"))
                        .clicked()
                    {
                        let new_decision = DecisionRecord {
                            id: DecisionId::new_ulid(),
                            project_id: pid.clone(),
                            title: state.supersede_draft_title.trim().to_owned(),
                            summary: state.supersede_draft_summary.trim().to_owned(),
                            rationale: state.supersede_draft_rationale.trim().to_owned(),
                            status: DecisionStatus::Active,
                            superseded_by: None,
                            source_ref: "user:manual".to_owned(),
                            evidence_ref: Some(EvidenceRef::UserConfirmed),
                            created_at: 0,
                            updated_at: 0,
                        };
                        state.decision_superseding_id = None;
                        state.supersede_draft_title.clear();
                        state.supersede_draft_summary.clear();
                        state.supersede_draft_rationale.clear();
                        on_command(AppCommand::SupersedeDecision {
                            old_id: dec.id.clone(),
                            new_decision,
                        });
                    }
                }
            });
        ui.add_space(6.0);
    }
}

fn resolve_scope_filter(
    tab: MemoryScopeTab,
    active_project: Option<&ProjectId>,
) -> MemoryScopeFilter {
    match (tab, active_project) {
        (MemoryScopeTab::Global, _) => MemoryScopeFilter::GlobalOnly,
        (MemoryScopeTab::Project, Some(pid)) => MemoryScopeFilter::ProjectOnly(pid.clone()),
        (MemoryScopeTab::All, Some(pid)) => MemoryScopeFilter::GlobalAndProject(pid.clone()),
        (MemoryScopeTab::Project | MemoryScopeTab::All, None) => MemoryScopeFilter::GlobalOnly,
    }
}

fn non_empty_opt(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}
