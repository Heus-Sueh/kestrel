use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, SamplingParams,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::harness::HarnessId;
use kestrel_core::plan_mode::{
    PlanItemStatus, PlanLifecycleState, PlanManager, PlanOperationClass, PlanStepItem,
};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::UiViewState;

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-96410-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-96410-ui-test/settings.toml"),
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
                Vec2::new(1360.0, 1400.0),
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

fn collect_text(out: &egui::FullOutput) -> Vec<String> {
    out.shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn harness_toggle_and_progressive_checklist_ui_hide_raw_dag_until_inspector_opened() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    let conv_id = ConversationId::new("conv-96410-ui");
    let msg_id = MessageId::new("msg-96410-ui");
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Work Report".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: Some(msg_id.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 100,
            updated_at: 100,
        },
        messages: vec![Message {
            id: msg_id,
            conversation_id: conv_id.clone(),
            parent_id: None,
            role: MessageRole::User,
            content: "Analyze quarterly.xlsx and generate report.".into(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: 100,
            completed_at: Some(100),
        }],
    });
    state.apply_control_event(ControlEvent::HarnessSelected {
        conversation_id: conv_id.clone(),
        harness: HarnessId::Work,
        explicit: true,
    });

    let mut plan = PlanManager::create_plan(
        None,
        Some(conv_id.clone()),
        None,
        "Quarterly Report".into(),
        "Analyze XLSX and produce DOCX".into(),
        "Two steps".into(),
        Vec::new(),
        vec![
            PlanStepItem {
                id: "dag-node-1".into(),
                order: 1,
                title: "Inspect spreadsheet".into(),
                short_description: "Read sheets".into(),
                detailed_description: String::new(),
                expected_actions: Vec::new(),
                operation_class: PlanOperationClass::ReadOnly,
                depends_on: Vec::new(),
                expected_files: Vec::new(),
                risks: Vec::new(),
                completion_criteria: Vec::new(),
                status: PlanItemStatus::Completed,
                actual_summary: None,
                non_idempotent: false,
                evidence: Vec::new(),
                blocked_reason: None,
            },
            PlanStepItem {
                id: "dag-node-2".into(),
                order: 2,
                title: "Generate DOCX summary".into(),
                short_description: "Render doc".into(),
                detailed_description: String::new(),
                expected_actions: Vec::new(),
                operation_class: PlanOperationClass::FileCreation,
                depends_on: vec!["dag-node-1".into()],
                expected_files: Vec::new(),
                risks: Vec::new(),
                completion_criteria: Vec::new(),
                status: PlanItemStatus::Pending,
                actual_summary: None,
                non_idempotent: false,
                evidence: Vec::new(),
                blocked_reason: None,
            },
        ],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    plan.state = PlanLifecycleState::Review;
    let plan_id = plan.id.clone();
    state.apply_control_event(ControlEvent::ExecutionPlanUpdated {
        conversation_id: conv_id,
        plan: Some(plan),
    });

    for _ in 0..4 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_collapsed, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let labels = collect_labels(&out_collapsed);
    let text = collect_text(&out_collapsed);

    // 1. Simple Mode hides manual Chat/Code/Work/Learn toggle and shows only a subtle status badge.
    assert!(
        !labels.iter().any(|l| l == "Execution harness: Work"),
        "manual harness toggle must stay hidden in Simple Mode: {labels:?}"
    );
    assert!(
        text.iter().any(|t| t == "Analisando documento"),
        "expected subtle auto-harness status pill in Simple Mode: {text:?}"
    );
    // 2. Clean linear progress checklist ('1 of 2 steps completed').
    assert!(
        text.iter().any(|t| t.contains("1 of 2 steps completed")),
        "expected progressive checklist summary: {text:?}"
    );
    // 3. Raw DAG IDs & deps stay hidden until Advanced / Inspector is opened.
    assert!(
        !text
            .iter()
            .any(|t| t.contains("dag-node-2 [Pending] deps=[dag-node-1]")),
        "raw DAG node metadata must stay hidden before expanding inspector"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "progressive checklist must settle with zero idle repaints"
    );

    // 4. Advanced Mode surfaces optional manual harness override and inspector reveals raw DAG IDs.
    state.settings.advanced_mode = true;
    state.expanded_plan_dag_inspectors.insert(plan_id);
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_open, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let open_labels = collect_labels(&out_open);
    let open_text = collect_text(&out_open);
    assert!(
        open_labels.iter().any(|l| l == "Execution harness: Work"),
        "expected optional manual harness override inside Advanced Mode: {open_labels:?}"
    );
    assert!(
        open_text
            .iter()
            .any(|t| t.contains("dag-node-2 [Pending] deps=[dag-node-1]")),
        "expected raw DAG metadata inside Advanced / Inspector: {open_text:?}"
    );
}
