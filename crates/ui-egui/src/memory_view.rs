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
    DecisionId, DecisionRecord, DecisionStatus, MemoryCapturePolicy, MemoryId, MemoryKind,
    MemoryRecord, MemoryScopeFilter, conflict_pair_key, normalize_content_sha256,
};
use kestrel_core::state_store::EvidenceRef;

use crate::state::{MemoryScopeTab, MemoryViewTab, UiViewState};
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
                    .on_hover_text("Purge expired non-pinned items, dedup exact matches, and flag conflicts");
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
                });
            });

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
    // Pending Ask-mode candidates scoped strictly to active project.
    let visible_candidates: Vec<_> = state
        .pending_memory_candidates
        .iter()
        .filter(|c| c.project_id.as_ref() == active_project || c.project_id.is_none())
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
                            RichText::new(format!("[{}] {}", cand.kind.label(), cand.title))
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
                    let badge = format!(
                        "{}{}",
                        mem.kind.label(),
                        if mem.pinned { " · Pinned" } else { "" }
                    );
                    ui.label(
                        RichText::new(badge)
                            .size(11.0 * font_scale)
                            .color(tokens.accent_primary),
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
                            on_command(AppCommand::DeleteMemory { id: mem.id.clone() });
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
                            "id={} · source={} · uses={}",
                            mem.id.as_str(),
                            mem.source_ref,
                            mem.access_count
                        ))
                        .size(10.5 * font_scale)
                        .color(tokens.text_secondary),
                    );
                }
            });
        ui.add_space(6.0);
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
    let Some(pid) = active_project else {
        ui.label(
            RichText::new("Select or open a project to manage its decision history.")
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
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Delete").clicked() {
                            on_command(AppCommand::DeleteDecision { id: dec.id.clone() });
                        }
                        if dec.status == DecisionStatus::Active && ui.button("Deprecate").clicked()
                        {
                            let mut updated = dec.clone();
                            updated.status = DecisionStatus::Deprecated;
                            on_command(AppCommand::SaveDecision { record: updated });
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
