use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, AttachmentId, CapabilitySupport, ConversationId, ConversationRecord,
    ImageAttachment, Message, MessageId, MessageRole, MessageStatus, ModelCapabilities,
    ModelCapabilityOverrides, ModelId, ModelInfo, ModelUserSettings, ProviderConfig, ProviderId,
    ProviderKind, SamplingParams, StagedImageSource,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::UiViewState;

const SAMPLE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[derive(Debug)]
struct FakeDroppedFile(PathBuf);

impl egui::DroppedFile for FakeDroppedFile {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        Err("UI must never synchronously read dropped file bytes on the UI thread".to_owned())
    }
}

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m7b-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m7b-ui-test/settings.toml"),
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
    dropped_files: Vec<Arc<dyn egui::DroppedFile + Send + Sync>>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            )),
            dropped_files,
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

fn find_accesskit_node(output: &egui::FullOutput, label: &str) -> Option<bool> {
    let update = output.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find_map(|(_, node)| {
        if node.label() == Some(label) || node.value() == Some(label) {
            Some(!node.is_disabled())
        } else {
            None
        }
    })
}

#[test]
fn vision_gating_staging_drag_drop_and_attachment_badges_with_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    kestrel_ui::icons::install_icons(&ctx);
    let info = launch_info();
    let mut cache = MarkdownBlockCache::default();
    let mut ime = false;
    let mut state = UiViewState::default();

    let pid = ProviderId::new("lemonade-local");
    let text_mid = ModelId::new("qwen-text");
    let vision_mid = ModelId::new("gemma-vision");

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: vec![ProviderConfig {
            id: pid.clone(),
            display_name: "Lemonade".into(),
            kind: ProviderKind::Lemonade,
            base_url: "http://127.0.0.1:13305".into(),
            api_prefix: "/v1".into(),
            api_key_ref: None,
            allow_insecure_http: true,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            enabled: true,
            created_at: 0,
            updated_at: 0,
        }],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: pid.clone(),
        models: vec![
            ModelInfo {
                id: text_mid.clone(),
                provider_id: pid.clone(),
                display_name: "Qwen Text".into(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: true,
                labels: Vec::new(),
                capabilities: ModelCapabilities {
                    supports_vision: CapabilitySupport::Unsupported,
                    ..Default::default()
                },
            },
            ModelInfo {
                id: vision_mid.clone(),
                provider_id: pid.clone(),
                display_name: "Gemma Vision".into(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: false,
                labels: vec!["vision".into()],
                capabilities: ModelCapabilities {
                    supports_vision: CapabilitySupport::Supported,
                    ..Default::default()
                },
            },
        ],
    });

    // 1. Text-only model STILL enables Attach files (for PDFs & documents), while the
    //    redundant composer sliders ("Toggle composer parameters") button is removed.
    state.selected_model = Some((pid.clone(), text_mid.clone()));
    assert!(!state.active_model_supports_vision());
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    assert_eq!(
        find_accesskit_node(&out, "Attach files"),
        Some(true),
        "Attach files button must be enabled for text-only models (documents/PDFs)"
    );
    assert_eq!(
        find_accesskit_node(&out, "Toggle composer parameters"),
        None,
        "Redundant composer parameters sliders button must be removed"
    );

    // Dropping a document + a photo on a text-only model stages the document and rejects the photo.
    let mixed_drop: Vec<Arc<dyn egui::DroppedFile + Send + Sync>> = vec![
        Arc::new(FakeDroppedFile(PathBuf::from("/tmp/notes.md"))),
        Arc::new(FakeDroppedFile(PathBuf::from("/tmp/photo.png"))),
    ];
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, mixed_drop);
    assert_eq!(state.active_chat.staged_images.len(), 1);
    assert_eq!(state.active_chat.staged_images[0].filename, "notes.md");
    assert!(!state.active_chat.staged_images[0].is_image);
    assert!(
        state
            .error_banner
            .as_deref()
            .is_some_and(|e| e.contains("vision")),
        "expected vision warning when dropping photo onto text-only model"
    );
    state.active_chat.staged_images.clear();
    state.error_banner = None;

    // 2. Saving a Vision -> Supported override unlocks image staging immediately.
    state.apply_control_event(ControlEvent::ModelOptionsSaved {
        provider_id: pid.clone(),
        model_id: text_mid.clone(),
        reload_required: false,
        user_settings: ModelUserSettings {
            provider_id: pid.clone(),
            model_id: text_mid.clone(),
            sampling_params: SamplingParams::default(),
            capability_overrides: ModelCapabilityOverrides {
                supports_vision: Some(CapabilitySupport::Supported),
                ..Default::default()
            },
            context_length_override: None,
            updated_at: 1,
        },
    });
    assert!(state.active_model_supports_vision());

    // 3. Multi-file native picker event stages multiple attachments (photo + document) cleanly.
    state.apply_control_event(ControlEvent::AttachmentsPicked {
        paths: vec![
            PathBuf::from("/tmp/picked.md"),
            PathBuf::from("/tmp/picked.png"),
        ],
    });
    assert_eq!(state.active_chat.staged_images.len(), 2);
    state.active_chat.staged_images.clear();

    // 4. Drag-and-drop stages file paths without calling DroppedFile::bytes() (zero UI disk I/O).
    state.selected_model = Some((pid.clone(), vision_mid.clone()));
    let dropped: Vec<Arc<dyn egui::DroppedFile + Send + Sync>> = vec![
        Arc::new(FakeDroppedFile(PathBuf::from("/tmp/diagram.png"))),
        Arc::new(FakeDroppedFile(PathBuf::from("/tmp/spec.pdf"))),
    ];
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, dropped);
    assert_eq!(state.active_chat.staged_images.len(), 2);
    assert_eq!(state.active_chat.staged_images[0].filename, "diagram.png");
    assert_eq!(state.active_chat.staged_images[1].filename, "spec.pdf");
    assert!(matches!(
        state.active_chat.staged_images[0].source,
        StagedImageSource::FilePath(_)
    ));
    let (out2, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    assert_eq!(find_accesskit_node(&out2, "Remove diagram.png"), Some(true));
    assert_eq!(find_accesskit_node(&out2, "Remove spec.pdf"), Some(true));
    let _ = out;

    // 5. Submit attachments-only message emits SendMessageWithImages and clears staged list.
    let mut cmds = Vec::new();
    state.submit_composer(&mut cmds);
    assert!(state.active_chat.staged_images.is_empty());
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::SendMessageWithImages { images, .. }] if images.len() == 2
    ));

    // 5. Hydrating ConversationAttachments renders attachment chips on the message bubble.
    let cid = ConversationId::new("conv-m7b");
    let mid = MessageId::new("msg-m7b-1");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: cid.clone(),
            title: "Vision Chat".into(),
            project_id: None,
            provider_id: Some(pid.clone()),
            model_id: Some(vision_mid.clone()),
            assistant_id: None,
            active_leaf_message_id: Some(mid.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 10,
            updated_at: 10,
        },
        messages: vec![Message {
            id: mid.clone(),
            conversation_id: cid.clone(),
            parent_id: None,
            role: MessageRole::User,
            content: "Check this screenshot".into(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: 10,
            completed_at: Some(10),
        }],
    });
    let mut att_map = BTreeMap::new();
    att_map.insert(
        mid.clone(),
        vec![ImageAttachment {
            id: AttachmentId::new("att-1"),
            message_id: mid,
            filename: "diagram.png".into(),
            mime_type: "image/png".into(),
            size_bytes: SAMPLE_PNG.len() as u64,
            sha256: "a".repeat(64),
            rel_path: format!("blobs/{}", "a".repeat(64)),
            created_at: 10,
        }],
    );
    state.apply_control_event(ControlEvent::ConversationAttachments {
        conversation_id: cid,
        attachments: att_map,
    });

    // Settle layout then verify fastframe Attachment rendering, removed top bar controls,
    // and zero idle repaints.
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    }
    let (settled, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    assert_eq!(
        find_accesskit_node(&settled, "Toggle conversation parameters drawer"),
        None,
        "cluttered top Params button must be removed"
    );
    assert_eq!(
        find_accesskit_node(&settled, "Rename active conversation"),
        None,
        "cluttered top Rename button must be removed"
    );
    let has_attachment_card = settled
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes.iter().any(|(_, n)| {
                n.label().is_some_and(|l| l.contains("diagram.png"))
                    || n.value().is_some_and(|v| v.contains("diagram.png"))
            })
        });
    assert!(
        has_attachment_card,
        "expected fastframe Attachment AccessKit node for diagram.png"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "expected zero idle repaints after settling, causes: {:?}",
        ctx.repaint_causes()
    );
}
