use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, ProjectId, SamplingParams, StagedEdit,
    StagedEditId, StagedEditStatus, ToolApprovalMode,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::permissions::{
    ApprovalMode, ApprovalSource, OperationCategory, PermissionAuditEvent, RiskLevel,
};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{AgentPanelTab, DiffViewMode, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-perm-diff-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-perm-diff-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1360.0, 860.0),
            )),
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| emitted.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, emitted)
}

fn collect_labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output
        .accesskit_update
        .as_ref()
        .map(|u| {
            u.nodes
                .iter()
                .flat_map(|(_, n)| n.label().into_iter().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn collect_painted_text(out: &egui::FullOutput) -> Vec<String> {
    out.shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn composer_has_approval_selector_no_diffs_button_and_workspace_hosts_integrated_diff_editor() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    let conv_id = ConversationId::new("conv-diff-ui");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Refactor math".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 100,
            updated_at: 100,
        },
        messages: Vec::new(),
    });

    let edit_id = StagedEditId::new("edit-ws-1");
    state.apply_control_event(ControlEvent::StagedEditsUpdated(vec![StagedEdit {
        id: edit_id.clone(),
        project_id: None,
        conversation_id: Some(conv_id),
        rel_path: "src/calc.rs".into(),
        description: "Fix addition bug".into(),
        original_sha256: Some("old-sha".into()),
        original_content: "pub fn add(a: i32, b: i32) -> i32 { a - b }\n".into(),
        proposed_content: "pub fn add(a: i32, b: i32) -> i32 { a + b }\n".into(),
        unified_diff: "--- a/src/calc.rs\n+++ b/src/calc.rs\n@@ -1,1 +1,1 @@\n-pub fn add(a: i32, b: i32) -> i32 { a - b }\n+pub fn add(a: i32, b: i32) -> i32 { a + b }\n".into(),
        status: StagedEditStatus::Pending,
        created_at: 100,
        backup_version_id: None,
        structural_diff_summary: None,
    }]));

    // A2: StagedEditsUpdated must NOT auto-open Agent Workspace panel.
    assert!(!state.agent_panel_open);

    let mut last_cmds = Vec::new();
    let mut last_out = None;
    for _ in 0..4 {
        let (out, cmds) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        last_cmds.extend(cmds);
        last_out = Some(out);
    }
    let out = last_out.unwrap();
    let labels = collect_labels(&out);

    // A1: Approval mode selector is present in the composer toolbar.
    assert!(
        labels
            .iter()
            .any(|l| l == "Approval mode: Ask for Approval"),
        "expected Approval mode selector in composer: {labels:?}"
    );
    // A2: Separate composer 'Review staged diffs' button is REMOVED.
    assert!(
        !labels.iter().any(|l| l == "Review staged diffs"),
        "old composer Diffs button must be removed"
    );
    // A2: Concise review notice strip in chat offers 'Review staged changes in Agent Workspace'.
    assert!(
        labels
            .iter()
            .any(|l| l == "Review staged changes in Agent Workspace"),
        "expected concise chat review notice button: {labels:?}"
    );
    // Opening chat never auto-applies staged edits.
    assert!(!last_cmds.iter().any(|c| matches!(
        c,
        AppCommand::ApplyStagedEdit { .. } | AppCommand::ApplyStagedHunk { .. }
    )));

    // Open integrated diff review in Agent Workspace -> Files (no apply emitted on open!).
    state.open_workspace_diff(Some(edit_id.clone()));
    assert!(state.agent_panel_open);
    assert_eq!(state.agent_panel_tab, AgentPanelTab::Files);

    let mut inspect_cmds = Vec::new();
    let mut ws_out = None;
    for mode in [
        DiffViewMode::SideBySide,
        DiffViewMode::Inline,
        DiffViewMode::Original,
        DiffViewMode::Proposed,
    ] {
        state.diff_view_mode = mode;
        for _ in 0..2 {
            let (out, cmds) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
            inspect_cmds.extend(cmds);
            ws_out = Some(out);
        }
    }
    // Switching diff view modes and inspecting NEVER applies edits automatically.
    assert!(!inspect_cmds.iter().any(|c| matches!(
        c,
        AppCommand::ApplyStagedEdit { .. } | AppCommand::ApplyStagedHunk { .. }
    )));

    state.diff_view_mode = DiffViewMode::SideBySide;
    for _ in 0..4 {
        let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        ws_out = Some(out);
    }
    let ws_out = ws_out.unwrap();
    let ws_labels = collect_labels(&ws_out);
    assert!(
        ws_labels
            .iter()
            .any(|l| l == "Accept and apply staged edit for src/calc.rs"),
        "expected Accept & Apply action in workspace diff editor: {ws_labels:?}"
    );
    assert!(
        ws_labels
            .iter()
            .any(|l| l == "Reject staged edit for src/calc.rs"),
        "expected Reject action in workspace diff editor: {ws_labels:?}"
    );
    assert!(
        ws_labels
            .iter()
            .any(|l| l == "Accept hunk 1 in src/calc.rs"),
        "expected hunk-level Accept Hunk button: {ws_labels:?}"
    );
    assert!(
        ws_labels
            .iter()
            .any(|l| l == "Reject hunk 1 in src/calc.rs"),
        "expected hunk-level Reject Hunk button: {ws_labels:?}"
    );
    assert!(
        ws_labels.iter().any(|l| l == "Side-by-side diff view")
            && ws_labels.iter().any(|l| l == "Inline diff view")
            && ws_labels.iter().any(|l| l == "Original diff view")
            && ws_labels.iter().any(|l| l == "Proposed diff view"),
        "expected all 4 diff view tabs: {ws_labels:?}"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "integrated diff editor must settle with zero idle repaints"
    );
}

#[test]
fn full_access_confirmation_modal_and_advanced_mode_audit_visibility_work_cleanly() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    state.apply_control_event(ControlEvent::PermissionAuditRecorded(
        PermissionAuditEvent::new(
            Some(ProjectId::new("p1")),
            None,
            ApprovalMode::ApproveForMe,
            OperationCategory::Read,
            "coding__read_file",
            Some("README.md".into()),
            "allow",
            ApprovalSource::AutomaticPolicy,
            RiskLevel::Low,
            "hash123",
            "Auto-approved safe read",
        ),
    ));

    // Simple mode: Permission audit log is hidden inside Agent Workspace -> Activity.
    state.agent_panel_open = true;
    state.agent_panel_tab = AgentPanelTab::Activity;
    state.settings.advanced_mode = false;
    let (out_simple, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let simple_text = collect_painted_text(&out_simple);
    assert!(
        !simple_text.iter().any(|t| t == "Permission audit"),
        "permission audit must be hidden in Simple Mode"
    );

    // Advanced mode: Permission audit log is visible inside Agent Workspace -> Activity.
    state.settings.advanced_mode = true;
    let (out_adv, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let adv_text = collect_painted_text(&out_adv);
    assert!(
        adv_text.iter().any(|t| t == "Permission audit"),
        "permission audit must be visible in Advanced Mode: {adv_text:?}"
    );

    // Full Access confirmation modal requires explicit confirmation.
    state.pending_full_access_confirm = Some(None);
    let (out_modal, cmds) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    assert!(cmds.is_empty());
    let modal_labels = collect_labels(&out_modal);
    assert!(
        modal_labels
            .iter()
            .any(|l| l == "Confirm enable Full Access"),
        "expected explicit Full Access confirm button: {modal_labels:?}"
    );
    assert_eq!(
        state.settings.tool_approval_mode,
        ToolApprovalMode::AskEveryAction
    );
}
