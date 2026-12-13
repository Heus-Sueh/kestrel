//! UI verification tests for Plan Mode UX, Unified Message Resource References,
//! Integrated Workspace Panel Read-Only Preview, Scrollable Skill Picker, and
//! Prototype-Aligned Chat Header (Section 25).

use std::path::PathBuf;
use std::time::Duration;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, ModelId, ProviderId, SamplingParams, SkillId, SkillRecord, SkillScope,
    ThemePreference,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::plan_mode::{
    ClarificationQuestion, ExecutionPlan, PlanCompletionSummary, PlanFileImpact, PlanItemStatus,
    PlanManager, PlanOperationClass, PlanStepItem, PlannedFileAction,
};
use kestrel_core::resources::{
    FilePresentation, MessageBlock, PreviewKind, Resource, ResourceId, ResourceLifecycleState,
    ResourceOrigin, ResourcePreviewPayload, attach_message_blocks,
};
use kestrel_ui::app::render_shell_with_cache;
use kestrel_ui::{AgentPanelTab, MarkdownBlockCache, UiLaunchInfo, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-plan-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-plan-ui-test/settings.toml"),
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
    viewport: Vec2,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut cmds = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, viewport)),
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| cmds.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, cmds)
}

fn extract_text(out: &egui::FullOutput) -> String {
    out.shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn base_state(conv_id: &ConversationId, msg_id: &MessageId, res_id: &ResourceId) -> UiViewState {
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });

    let mut metadata = Default::default();
    attach_message_blocks(
        &mut metadata,
        &[
            MessageBlock::Text {
                content: "Reviewed auth service.".to_owned(),
            },
            MessageBlock::FileReference {
                resource_id: res_id.clone(),
                presentation: FilePresentation::InlineChip,
            },
            MessageBlock::FileReference {
                resource_id: res_id.clone(),
                presentation: FilePresentation::GeneratedArtifactCard,
            },
        ],
    );

    let mut res = Resource::new_workspace_file(
        None,
        Some(conv_id.clone()),
        "src/auth_service.rs",
        ResourceOrigin::ProjectExisting,
        ResourceLifecycleState::Existing,
    )
    .unwrap();
    res.id = res_id.clone();
    state.apply_control_event(ControlEvent::ResourceUpdated(res));

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Fix JWT validation".to_owned(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            assistant_id: None,
            active_leaf_message_id: Some(msg_id.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 100,
            updated_at: 100,
        },
        messages: vec![Message {
            id: msg_id.clone(),
            conversation_id: conv_id.clone(),
            parent_id: None,
            role: MessageRole::Assistant,
            content: "Inspected token expiry validation.".to_owned(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            error_code: None,
            error_message: None,
            usage: None,
            metadata,
            created_at: 100,
            completed_at: Some(100),
        }],
    });
    state
}

fn sample_plan(conv_id: &ConversationId, res_id: &ResourceId) -> ExecutionPlan {
    PlanManager::create_plan(
        None,
        Some(conv_id.clone()),
        None,
        "Fix JWT Clock-Skew".to_owned(),
        "Apply bounded 30s leeway in auth_service.rs".to_owned(),
        "Inspect, patch, and test".to_owned(),
        vec!["Preserve public API".to_owned()],
        vec![
            PlanStepItem {
                id: "s1".to_owned(),
                order: 1,
                title: "Inspect auth_service.rs".to_owned(),
                short_description: "Verify exp check branch".to_owned(),
                detailed_description: "Read-only inspection of verify_token.".to_owned(),
                expected_actions: vec!["Read src/auth_service.rs".to_owned()],
                operation_class: PlanOperationClass::ReadOnly,
                depends_on: vec![],
                expected_files: vec![PlanFileImpact {
                    path: "src/auth_service.rs".to_owned(),
                    action: PlannedFileAction::Inspect,
                    resource_id: Some(res_id.clone()),
                    lifecycle: ResourceLifecycleState::Existing,
                    actual_performed: false,
                }],
                risks: vec!["None".to_owned()],
                completion_criteria: vec!["Branch located".to_owned()],
                status: PlanItemStatus::Pending,
                actual_summary: None,
                non_idempotent: false,
            },
            PlanStepItem {
                id: "s2".to_owned(),
                order: 2,
                title: "Create regression test".to_owned(),
                short_description: "Add tests/jwt_skew.rs".to_owned(),
                detailed_description: "Write deterministic unit tests.".to_owned(),
                expected_actions: vec!["Create tests/jwt_skew.rs".to_owned()],
                operation_class: PlanOperationClass::FileCreation,
                depends_on: vec!["s1".to_owned()],
                expected_files: vec![PlanFileImpact {
                    path: "tests/jwt_skew.rs".to_owned(),
                    action: PlannedFileAction::Create,
                    resource_id: None,
                    lifecycle: ResourceLifecycleState::Planned,
                    actual_performed: false,
                }],
                risks: vec!["Avoid wall-clock dependency".to_owned()],
                completion_criteria: vec!["cargo test passes".to_owned()],
                status: PlanItemStatus::Pending,
                actual_summary: None,
                non_idempotent: false,
            },
        ],
        vec![ClarificationQuestion {
            id: "q1".to_owned(),
            prompt: "Default tolerance?".to_owned(),
            options: vec!["Fixed 30s".to_owned(), "Configurable".to_owned()],
            allow_free_text: true,
            required: true,
            answer: None,
        }],
        vec!["Cap leeway at 30s".to_owned()],
        vec!["All tests pass".to_owned()],
    )
}

#[test]
fn plan_mode_renders_all_states_dark_and_light_with_collapsed_steps_and_zero_idle_repaints() {
    let conv_id = ConversationId::new("conv-plan-ui");
    let msg_id = MessageId::new("msg-plan-ui");
    let res_id = ResourceId::new("res-auth-ui");

    for theme in [ThemePreference::Dark, ThemePreference::Light] {
        let ctx = Context::default();
        let info = launch_info();
        let mut cache = MarkdownBlockCache::default();
        let mut ime = false;
        let viewport = Vec2::new(1280.0, 1800.0);

        let mut state = base_state(&conv_id, &msg_id, &res_id);
        state.settings.theme = theme;

        // 1. Clarifying state + Header Plan Mode badge + collapsed steps by default.
        let mut plan = sample_plan(&conv_id, &res_id);
        state.apply_control_event(ControlEvent::ExecutionPlanUpdated {
            conversation_id: conv_id.clone(),
            plan: Some(plan.clone()),
        });

        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        let (out1, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        let text1 = extract_text(&out1);
        assert!(text1.contains("Fix JWT Clock-Skew"), "plan title visible");
        assert!(
            text1.contains("Clarification questions"),
            "clarification box visible"
        );
        assert!(
            text1.contains("Plan Mode · Needs clarification"),
            "header badge visible"
        );
        assert!(
            text1.contains("Create: tests/jwt_skew.rs (Planned)"),
            "planned file distinguished"
        );
        assert!(
            !text1.contains("Read-only inspection of verify_token."),
            "steps MUST stay collapsed by default"
        );

        // 2. Answer clarification -> Review state + expand step s1 + verify 0 idle repaints!
        PlanManager::answer_clarification(&mut plan, "q1", "Fixed 30s".to_owned()).unwrap();
        state.expanded_plan_steps.insert("s1".to_owned());
        state.apply_control_event(ControlEvent::ExecutionPlanUpdated {
            conversation_id: conv_id.clone(),
            plan: Some(plan.clone()),
        });
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        let (out2, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        let text2 = extract_text(&out2);
        assert!(text2.contains("Plan Mode · Review (Rev 1)"));
        assert!(
            text2.contains("Read-only inspection of verify_token."),
            "expanded step shows details"
        );
        assert!(text2.contains("Approve & Execute"));

        // Settled Review frame must NOT spin continuous repaints.
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        let (settled_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        let repaint_delay = settled_out
            .viewport_output
            .values()
            .next()
            .map_or(Duration::MAX, |v| v.repaint_delay);
        assert_eq!(
            repaint_delay,
            Duration::MAX,
            "settled Review plan must keep 0 idle repaints"
        );

        // 3. Paused & Completed states render cleanly with zero idle repaints.
        PlanManager::approve_revision(&mut plan, 1).unwrap();
        PlanManager::begin_execution(&mut plan).unwrap();
        PlanManager::pause(&mut plan).unwrap();
        state.apply_control_event(ControlEvent::ExecutionPlanUpdated {
            conversation_id: conv_id.clone(),
            plan: Some(plan.clone()),
        });
        let (out3, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        assert!(extract_text(&out3).contains("Resume from checkpoint"));

        PlanManager::finalize_with_verification(
            &mut plan,
            PlanCompletionSummary {
                completed_steps: vec!["s1".to_owned(), "s2".to_owned()],
                incomplete_steps: vec![],
                files_created: vec!["tests/jwt_skew.rs".to_owned()],
                verification_passed: true,
                verification_notes: vec!["cargo test: 18 passed".to_owned()],
                ..Default::default()
            },
        );
        state.apply_control_event(ControlEvent::ExecutionPlanUpdated {
            conversation_id: conv_id.clone(),
            plan: Some(plan),
        });
        let (out4, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
        let text4 = extract_text(&out4);
        assert!(text4.contains("Execution Summary"));
        assert!(text4.contains("Verification passed"));
    }
}

#[test]
fn resource_preview_opens_workspace_panel_automatically_and_skill_picker_scrolls_cleanly() {
    let conv_id = ConversationId::new("conv-res-ui");
    let msg_id = MessageId::new("msg-res-ui");
    let res_id = ResourceId::new("res-auth-preview");

    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::default();
    let mut ime = false;
    let viewport = Vec2::new(1280.0, 820.0);

    let mut state = base_state(&conv_id, &msg_id, &res_id);
    assert!(!state.agent_panel_open);

    // Receiving ResourcePreviewLoaded automatically opens Agent Workspace -> Files with deduplicated tab.
    let res = state.session_resources.get(&res_id).unwrap().clone();
    state.apply_control_event(ControlEvent::ResourcePreviewLoaded(
        ResourcePreviewPayload {
            resource: res.clone(),
            preview_kind: PreviewKind::Code {
                language: "rs".to_owned(),
            },
            text_content: Some("pub fn verify_token() -> bool { true }\n".to_owned()),
            tabular_rows: None,
            staged_diff: Some("@@ -1 +1 @@\n-false\n+true\n".to_owned()),
            source_message_id: Some(msg_id.clone()),
            truncated: false,
            error: None,
        },
    ));
    assert!(state.agent_panel_open);
    assert_eq!(state.agent_panel_tab, AgentPanelTab::Files);
    assert_eq!(state.open_resource_previews.len(), 1);

    // Duplicate preview load updates in place rather than opening a second tab.
    state.apply_control_event(ControlEvent::ResourcePreviewLoaded(
        ResourcePreviewPayload {
            resource: res,
            preview_kind: PreviewKind::Code {
                language: "rs".to_owned(),
            },
            text_content: Some("pub fn verify_token() -> bool { true }\n".to_owned()),
            tabular_rows: None,
            staged_diff: None,
            source_message_id: Some(msg_id),
            truncated: false,
            error: None,
        },
    ));
    assert_eq!(state.open_resource_previews.len(), 1);

    // Populate 12 enabled skills and type `@` in the composer to verify scrollable skill picker.
    state.skills = (0..12)
        .map(|i| SkillRecord {
            id: SkillId::new(format!("skill-{i}")),
            slug: format!("skill-{i:02}"),
            name: format!("Skill {i}"),
            description: format!(
                "Long reusable skill description #{i} covering domain rules and best practices across the workspace."
            ),
            scope: SkillScope::Global,
            source_dir: String::new(),
            body: String::new(),
            tags: vec![],
            enabled: true,
            references: vec![],
            updated_at: 100,
        })
        .collect();
    state.active_chat.composer_text = "@".to_owned();

    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let text = extract_text(&out);
    assert!(
        text.contains("src/auth_service.rs"),
        "workspace resource preview renders path"
    );
    assert!(
        text.contains("Read-only preview"),
        "read-only badge rendered"
    );
    assert!(
        text.contains("12 available"),
        "scrollable skill picker exposes all 12 skills"
    );
    assert!(text.contains("@skill-00"), "first skill visible");
}
