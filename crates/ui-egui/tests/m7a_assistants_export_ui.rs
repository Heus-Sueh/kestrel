use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    AppSettings, AssistantId, AssistantProfile, ConversationId, ConversationRecord, ExportFormat,
    Message, MessageId, MessageRole, MessageStatus, ModelId, ProviderId, SamplingParams,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{ActiveView, SettingsTab, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m7a-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m7a-ui-test/settings.toml"),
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
    screen: Rect,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(screen),
            events,
            focused: true,
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| emitted.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, emitted)
}

fn find_button_center(output: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
    let update = output.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find_map(|(_, node)| {
        if node.label() == Some(label) || node.value() == Some(label) {
            let b = node.bounds()?;
            Some(pos2(
                ((b.x0 + b.x1) * 0.5) as f32,
                ((b.y0 + b.y1) * 0.5) as f32,
            ))
        } else {
            None
        }
    })
}

fn click_labeled(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    screen: Rect,
    label: &str,
) -> Vec<AppCommand> {
    let (out, _) = run_frame(ctx, state, info, cache, ime, screen, Vec::new());
    let center = find_button_center(&out, label)
        .unwrap_or_else(|| panic!("AccessKit control '{label}' not found"));
    let (_, cmds) = run_frame(
        ctx,
        state,
        info,
        cache,
        ime,
        screen,
        vec![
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
    );
    cmds
}

fn sample_assistant() -> AssistantProfile {
    AssistantProfile {
        id: AssistantId::new("asst-ui-1"),
        name: "Rust Reviewer".to_owned(),
        description: "Strict systems code review".to_owned(),
        system_prompt: "Check borrow safety and allocations.".to_owned(),
        default_provider_id: Some(ProviderId::new("lemonade-local")),
        default_model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        params: SamplingParams {
            temperature: Some(0.25),
            ..SamplingParams::default()
        },
        created_at: 100,
        updated_at: 100,
    }
}

#[test]
fn assistants_view_crud_delete_dialog_launch_chat_and_compact_settle() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let screen = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(1200.0, 800.0));

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::AssistantsUpdated(vec![sample_assistant()]));
    state.open_assistants();

    for _ in 0..3 {
        let _ = run_frame(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            screen,
            Vec::new(),
        );
    }
    assert!(
        !ctx.has_requested_repaint(),
        "Assistants view requested idle repaint: {:?}",
        ctx.repaint_causes()
    );

    // Clicking Delete opens fastframe_ui::Dialog confirmation (never deletes immediately).
    let pre_delete = click_labeled(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Delete assistant Rust Reviewer",
    );
    assert!(pre_delete.is_empty());
    assert!(state.pending_confirmation.is_some());

    let confirmed = click_labeled(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Confirm Delete Assistant",
    );
    assert!(confirmed.iter().any(|c| matches!(
        c,
        AppCommand::DeleteAssistant { assistant_id } if assistant_id.as_str() == "asst-ui-1"
    )));

    // Starting a chat with an assistant prefills its default model lazily on the Home screen
    // without creating an empty SQLite conversation until the first message is sent.
    let launch_cmds = click_labeled(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Start chat with assistant Rust Reviewer",
    );
    assert_eq!(state.active_view, ActiveView::Home);
    assert!(
        launch_cmds.is_empty(),
        "starting with an assistant must stay lazy until first message: {launch_cmds:?}"
    );
    assert_eq!(
        state
            .active_chat
            .pending_assistant_id
            .as_ref()
            .map(|a| a.as_str()),
        Some("asst-ui-1")
    );
    assert_eq!(
        state.selected_model,
        Some((
            ProviderId::new("lemonade-local"),
            ModelId::new("Gemma-4-E4B-it-GGUF")
        ))
    );
    state.active_chat.composer_text = "Review this function".into();
    let mut first_send = Vec::new();
    state.submit_composer(&mut first_send);
    assert!(first_send.iter().any(|c| matches!(
        c,
        AppCommand::SendMessageWithImages {
            conversation_id: None,
            assistant_id: Some(aid),
            ..
        } if aid.as_str() == "asst-ui-1"
    )));

    // Compact 320x240 viewport on Assistants view settles with zero idle repaints.
    state.open_assistants();
    let compact = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(320.0, 240.0));
    for _ in 0..3 {
        let _ = run_frame(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            compact,
            Vec::new(),
        );
    }
    assert!(
        !ctx.has_requested_repaint(),
        "compact 320x240 Assistants view requested idle repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn settings_backup_restore_and_clipboard_export_notice_work_without_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let screen = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(1200.0, 800.0));

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.open_settings(SettingsTab::General);

    let export_cmds = click_labeled(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Export All Backup",
    );
    assert!(
        export_cmds
            .iter()
            .any(|c| matches!(c, AppCommand::ExportAllBackup { .. })),
        "clicking Export All Backup must emit ExportAllBackup; got {export_cmds:?}"
    );

    // Receiving ConversationExported without saved_path flushes content into egui CopyText command.
    let conv_id = ConversationId::new("conv-exp-1");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Export Test".to_owned(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: Some(MessageId::new("m1")),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 1,
        },
        messages: vec![Message {
            id: MessageId::new("m1"),
            conversation_id: conv_id.clone(),
            parent_id: None,
            role: MessageRole::User,
            content: "Hello export".to_owned(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: 1,
            completed_at: Some(1),
        }],
    });
    state.apply_control_event(ControlEvent::ConversationExported {
        conversation_id: conv_id,
        format: ExportFormat::Markdown,
        content: "# Export Test\n\nHello export\n".to_owned(),
        saved_path: None,
    });
    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    assert!(out.platform_output.commands.iter().any(|c| matches!(
        c,
        egui::OutputCommand::CopyText(text) if text.contains("# Export Test")
    )));
    assert!(state.export_status_notice.is_some());

    for _ in 0..3 {
        let _ = run_frame(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            screen,
            Vec::new(),
        );
    }
    assert!(
        !ctx.has_requested_repaint(),
        "export notice banner requested idle repaint: {:?}",
        ctx.repaint_causes()
    );
}
