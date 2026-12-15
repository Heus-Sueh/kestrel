use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Context, Event, Key, Modifiers, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, CapabilitySupport, ConversationId, ConversationRecord, McpServerConfig,
    McpServerId, McpServerStatus, Message, MessageId, MessageRole, MessageStatus,
    ModelCapabilities, ModelId, ModelInfo, PendingToolApproval, ProviderConfig, ProviderId,
    ProviderKind, SamplingParams, ToolApprovalDecision, ToolDefinition, qualify_mcp_tool_name,
};
use kestrel_core::events::{AppCommand, ControlEvent, ToolActivityPhase};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{ActiveView, SettingsTab, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m7c-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m7c-ui-test/settings.toml"),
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
    events: Vec<Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1200.0, 820.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| emitted.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, emitted)
}

#[test]
fn m7c_ui_renders_tools_settings_approval_modal_and_tool_cards_with_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    let pid = ProviderId::new("lemonade-local");
    let mid = ModelId::new("gemma-4-tools");
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: vec![ProviderConfig {
            id: pid.clone(),
            kind: ProviderKind::Lemonade,
            display_name: "Lemonade".into(),
            base_url: "http://127.0.0.1:13305".into(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 1,
            updated_at: 1,
        }],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: pid.clone(),
        models: vec![ModelInfo {
            id: mid.clone(),
            display_name: "Gemma 4 Tools".into(),
            provider_id: pid.clone(),
            recipe: None,
            backend: None,
            size_bytes: None,
            downloaded: true,
            loaded: true,
            capabilities: ModelCapabilities {
                supports_tools: CapabilitySupport::Supported,
                ..Default::default()
            },
            labels: vec!["tools".into()],
        }],
    });
    // Sole installed model is auto-selected as default (M10.5); clearing selection reports false.
    assert_eq!(state.selected_model, Some((pid.clone(), mid.clone())));
    assert!(state.active_model_supports_tools());
    state.selected_model = None;
    assert!(!state.active_model_supports_tools());
    state.selected_model = Some((pid.clone(), mid.clone()));
    assert!(state.active_model_supports_tools());

    // 1. Settings -> Tools renders MCP server status + discovered tools + draft form cleanly.
    let srv_id = McpServerId::new("fs-srv");
    let srv = McpServerConfig {
        id: srv_id.clone(),
        name: "Filesystem".into(),
        command: "npx".into(),
        args: vec!["-y".into(), "mcp-fs".into()],
        env: BTreeMap::new(),
        enabled: true,
        created_at: 10,
        updated_at: 10,
    };
    state.apply_control_event(ControlEvent::McpServersUpdated(vec![srv.clone()]));
    state.apply_control_event(ControlEvent::McpServerStatusUpdated {
        server_id: srv_id.clone(),
        status: McpServerStatus::Connected {
            tools: vec![ToolDefinition {
                server_id: srv_id.clone(),
                server_name: "Filesystem".into(),
                name: "read_file".into(),
                qualified_name: qualify_mcp_tool_name(&srv_id, "read_file"),
                description: "Reads a file".into(),
                input_schema: "{\"type\":\"object\"}".parse().unwrap(),
            }],
        },
    });
    assert_eq!(state.connected_mcp_tool_count(), 1);

    state.open_settings(SettingsTab::Tools);
    state.begin_new_mcp_server();
    if let Some(draft) = state.mcp_draft.as_mut() {
        draft.name = "Git MCP".into();
        draft.command = "uvx".into();
        draft.args_text = "mcp-server-git\n--repo\n.".into();
        draft.env_text = "GIT_TOKEN=env:GIT_TOKEN".into();
    }
    let mut cmds = Vec::new();
    state.submit_mcp_draft(&mut cmds);
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        AppCommand::UpsertMcpServer(saved) => {
            assert_eq!(saved.name, "Git MCP");
            assert_eq!(saved.command, "uvx");
            assert_eq!(saved.args, vec!["mcp-server-git", "--repo", "."]);
            assert_eq!(
                saved.env.get("GIT_TOKEN").map(String::as_str),
                Some("env:GIT_TOKEN")
            );
        }
        other => panic!("expected UpsertMcpServer, got {other:?}"),
    }

    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    }
    let (out_idle, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let has_add_btn = out_idle
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Add MCP Server"))
        });
    assert!(has_add_btn, "expected AccessKit label 'Add MCP Server'");
    assert!(
        !ctx.has_requested_repaint(),
        "Settings -> Tools must have zero idle repaints, causes: {:?}",
        ctx.repaint_causes()
    );

    // 2. Chat view renders assistant tool_calls pill and collapsible MessageRole::Tool card.
    let conv_id = ConversationId::new("conv-ui-tools");
    let asst_tc_id = MessageId::new("m-asst-tc");
    let tool_msg_id = MessageId::new("m-tool-res");
    state.active_view = ActiveView::Home;
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Tool Chat".into(),
            project_id: None,
            provider_id: Some(pid.clone()),
            model_id: Some(mid.clone()),
            assistant_id: None,
            active_leaf_message_id: Some(tool_msg_id.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 1,
        },
        messages: vec![
            Message {
                id: asst_tc_id.clone(),
                conversation_id: conv_id.clone(),
                parent_id: None,
                role: MessageRole::Assistant,
                content: String::new(),
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: Some(pid.clone()),
                model_id: Some(mid.clone()),
                error_code: None,
                error_message: None,
                usage: None,
                metadata: "{\"tool_calls\":[{\"id\":\"c1\",\"name\":\"mcp__fs__read_file\",\"arguments_json\":\"{}\"}]}".parse().unwrap(),
                created_at: 2,
                completed_at: Some(2),
            },
            Message {
                id: tool_msg_id.clone(),
                conversation_id: conv_id.clone(),
                parent_id: Some(asst_tc_id),
                role: MessageRole::Tool,
                content: "file contents here".into(),
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: Some(pid),
                model_id: Some(mid),
                error_code: None,
                error_message: None,
                usage: None,
                metadata: "{\"tool_call_id\":\"c1\",\"tool_name\":\"read_file\",\"is_error\":false}".parse().unwrap(),
                created_at: 3,
                completed_at: Some(3),
            },
        ],
    });
    state.toggle_tool_message_expanded(&tool_msg_id);
    let (tool_card, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let painted_text = tool_card
        .shapes
        .iter()
        .flat_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => vec![text.galley.job.text.clone()],
            _ => Vec::new(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !painted_text.contains("Tool · read_file")
            && !painted_text.contains("Requested tool:")
            && !painted_text.contains("mcp__fs__read_file"),
        "chat tool updates should use a plain-language summary, not internal tool names: {painted_text}"
    );

    // 3. ToolApprovalRequested modal renders and pressing Escape denies cleanly.
    state.apply_control_event(ControlEvent::ToolApprovalRequested(PendingToolApproval {
        approval_id: "appr-1".into(),
        conversation_id: conv_id,
        tool_call_id: "c1".into(),
        server_id: srv_id,
        server_name: "Filesystem".into(),
        tool_name: "read_file".into(),
        qualified_name: "mcp__fs-srv__read_file".into(),
        arguments_pretty: "{\n  \"path\": \"README.md\"\n}".into(),
        operation_category: None,
        target_resource: None,
        project_label: None,
        risk_level: None,
        reversible: None,
        binding_hash: None,
        preview_excerpt: None,
    }));
    let active_conversation_id = state.active_chat.conversation.as_ref().unwrap().id.clone();
    state.apply_control_event(ControlEvent::ToolActivityUpdated {
        conversation_id: active_conversation_id.clone(),
        tool_call_id: "c1".into(),
        server_name: "Filesystem".into(),
        tool_name: "read_file".into(),
        action_summary: "Read README.md".into(),
        phase: ToolActivityPhase::AwaitingApproval,
    });
    state.apply_control_event(ControlEvent::ToolActivityUpdated {
        conversation_id: active_conversation_id.clone(),
        tool_call_id: "c1".into(),
        server_name: "Filesystem".into(),
        tool_name: "read_file".into(),
        action_summary: "Read README.md".into(),
        phase: ToolActivityPhase::Running,
    });
    state.apply_control_event(ControlEvent::ToolActivityUpdated {
        conversation_id: active_conversation_id.clone(),
        tool_call_id: "c1".into(),
        server_name: "Filesystem".into(),
        tool_name: "read_file".into(),
        action_summary: "Read README.md".into(),
        phase: ToolActivityPhase::AwaitingApproval,
    });
    let other_conversation_id = ConversationId::new("other-chat");
    state.apply_control_event(ControlEvent::ToolActivityUpdated {
        conversation_id: other_conversation_id.clone(),
        tool_call_id: "c2".into(),
        server_name: "Filesystem".into(),
        tool_name: "read_file".into(),
        action_summary: "Read another chat's file".into(),
        phase: ToolActivityPhase::Completed,
    });
    assert_eq!(
        state.tool_activity_order,
        vec![
            (active_conversation_id, "c1".into()),
            (other_conversation_id, "c2".into())
        ]
    );
    let (approval_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let approval_text = approval_out
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    for expected in [
        "Read README.md",
        "Waiting for approval",
        "Allow file read?",
        "Filesystem wants to read README.md",
        "Allow once",
        "Deny",
        "Details",
    ] {
        assert!(
            approval_text.contains(&expected),
            "approval dialog should present {expected:?}; saw {approval_text:?}"
        );
    }
    assert!(
        !approval_text.contains(&"{\n  \"path\": \"README.md\"\n}"),
        "raw JSON arguments should stay collapsed inside Details by default"
    );
    assert!(!approval_text.contains(&"Read another chat's file"));
    let (_, esc_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(
        esc_cmds.iter().any(|c| matches!(
            c,
            AppCommand::RespondToolApproval {
                approval_id,
                decision: ToolApprovalDecision::Deny { .. }
            } if approval_id == "appr-1"
        )),
        "Escape must deny active tool approval modal cleanly"
    );
    assert!(state.pending_tool_approvals.is_empty());

    state.agent_panel_open = true;
    let (activity_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let activity_text = activity_out
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(activity_text.contains(&"Read README.md"));
    assert!(
        activity_text.contains(&"Needs approval"),
        "activity panel text: {activity_text:?}"
    );
    assert!(!activity_text.contains(&"Read another chat's file"));
}
