use std::collections::HashSet;

use kestrel_core::domain::{
    AssistantId, AssistantProfile, CURRENT_BACKUP_SCHEMA_VERSION, ConversationId,
    ConversationRecord, ExportFormat, ExportedConversation, KestrelBackupV1, Message, MessageId,
    MessageRole, MessageStatus, ModelId, ProviderId, SamplingParams, TokenUsage,
};
use kestrel_core::error::StorageError;
use kestrel_core::export::{
    ConversationExporter, JsonExporter, MarkdownExporter, parse_and_validate_backup,
    prepare_backup_for_import, serialize_backup, suggested_export_filename,
};

fn sample_assistant(id: &str, name: &str) -> AssistantProfile {
    AssistantProfile {
        id: AssistantId::new(id),
        name: name.to_owned(),
        description: "Strict Rust systems reviewer".to_owned(),
        system_prompt: "Review Rust code for soundness, ergonomics, and performance.".to_owned(),
        default_provider_id: Some(ProviderId::new("lemonade-local")),
        default_model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        params: SamplingParams {
            temperature: Some(0.25),
            top_p: Some(0.85),
            max_tokens: Some(2048),
            ..SamplingParams::default()
        },
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
    }
}

fn sample_conv_and_branched_messages() -> (ConversationRecord, Vec<Message>, Vec<Message>) {
    let conv_id = ConversationId::new("conv-m7a-1");
    let u1 = MessageId::new("msg-u1");
    let a1 = MessageId::new("msg-a1");
    let a2 = MessageId::new("msg-a2");

    let conv = ConversationRecord {
        id: conv_id.clone(),
        title: "Rust Lifetimes Review".to_owned(),
        project_id: None,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        assistant_id: Some("asst-rust".to_owned()),
        active_leaf_message_id: Some(a2.clone()),
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 1_700_000_001,
        updated_at: 1_700_000_010,
    };

    let msg_u1 = Message {
        id: u1.clone(),
        conversation_id: conv_id.clone(),
        parent_id: None,
        role: MessageRole::User,
        content: "Explain variance in Rust.".to_owned(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 1_700_000_002,
        completed_at: Some(1_700_000_002),
    };
    let msg_a1 = Message {
        id: a1,
        conversation_id: conv_id.clone(),
        parent_id: Some(u1.clone()),
        role: MessageRole::Assistant,
        content: "First draft answer.".to_owned(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 1_700_000_003,
        completed_at: Some(1_700_000_004),
    };
    let msg_a2 = Message {
        id: a2,
        conversation_id: conv_id,
        parent_id: Some(u1),
        role: MessageRole::Assistant,
        content: "Covariance, contravariance, and invariance explained clearly.".to_owned(),
        reasoning: Some("Start from subtyping rules on &'a T vs &'a mut T.".to_owned()),
        status: MessageStatus::Completed,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        error_code: None,
        error_message: None,
        usage: Some(TokenUsage {
            prompt_tokens: Some(42),
            completion_tokens: Some(128),
            total_tokens: Some(170),
            tokens_per_second: Some(54.2),
        }),
        metadata: serde_json::json!({}),
        created_at: 1_700_000_005,
        completed_at: Some(1_700_000_006),
    };

    let active_branch = vec![msg_u1.clone(), msg_a2.clone()];
    let all_messages = vec![msg_u1, msg_a1, msg_a2];
    (conv, active_branch, all_messages)
}

#[test]
fn assistant_profile_validation_enforces_name_and_provider_pairing() {
    let valid = sample_assistant("asst-1", "Rust Reviewer");
    assert!(valid.validate().is_ok());

    let mut empty_name = valid.clone();
    empty_name.name = "   ".to_owned();
    assert!(matches!(
        empty_name.validate(),
        Err(StorageError::InvalidConfig(_))
    ));

    let mut model_without_provider = valid;
    model_without_provider.default_provider_id = None;
    assert!(matches!(
        model_without_provider.validate(),
        Err(StorageError::InvalidConfig(_))
    ));
}

#[test]
fn markdown_and_json_exporters_preserve_active_transcript_and_full_tree() {
    let assistant = sample_assistant("asst-rust", "Rust Reviewer");
    let (conv, active_branch, all_messages) = sample_conv_and_branched_messages();

    let md = MarkdownExporter
        .export_conversation(
            &conv,
            &active_branch,
            &all_messages,
            Some(&assistant),
            12345,
        )
        .unwrap();
    assert!(md.contains("# Rust Lifetimes Review"));
    assert!(md.contains("Assistant: Rust Reviewer"));
    assert!(md.contains("## System Prompt"));
    assert!(md.contains("<summary>Reasoning</summary>"));
    assert!(md.contains("54.2 tok/s"));
    assert!(md.contains("Covariance, contravariance"));
    assert!(
        !md.contains("First draft answer."),
        "Markdown exporter should only emit the active branch"
    );

    let json = JsonExporter
        .export_conversation(
            &conv,
            &active_branch,
            &all_messages,
            Some(&assistant),
            12345,
        )
        .unwrap();
    let parsed = parse_and_validate_backup(&json).unwrap();
    assert_eq!(parsed.schema_version, CURRENT_BACKUP_SCHEMA_VERSION);
    assert_eq!(parsed.assistants.len(), 1);
    assert_eq!(parsed.conversations.len(), 1);
    assert_eq!(
        parsed.conversations[0].messages.len(),
        3,
        "JSON exporter must preserve all branches losslessly"
    );
}

#[test]
fn backup_validator_rejects_future_schema_missing_parent_and_cycles() {
    let assistant = sample_assistant("asst-rust", "Rust Reviewer");
    let (conv, _, mut all_messages) = sample_conv_and_branched_messages();

    // Unsupported future schema version.
    let future = serde_json::to_string(&KestrelBackupV1 {
        schema_version: 99,
        exported_at: 1,
        assistants: vec![assistant.clone()],
        conversations: Vec::new(),
    })
    .unwrap();
    assert!(matches!(
        parse_and_validate_backup(&future),
        Err(StorageError::UnsupportedSchemaVersion {
            found: 99,
            supported: 1
        })
    ));

    // Missing parent_id.
    all_messages[1].parent_id = Some(MessageId::new("nonexistent-parent"));
    let broken_parent = serialize_backup(
        vec![assistant.clone()],
        vec![ExportedConversation {
            conversation: conv.clone(),
            messages: all_messages.clone(),
        }],
        1,
    )
    .unwrap();
    assert!(matches!(
        parse_and_validate_backup(&broken_parent),
        Err(StorageError::InvalidConfig(_))
    ));

    // Cycle between two messages.
    let (_, _, mut cyclic_msgs) = sample_conv_and_branched_messages();
    cyclic_msgs[0].parent_id = Some(cyclic_msgs[1].id.clone());
    let cyclic_json = serialize_backup(
        vec![assistant],
        vec![ExportedConversation {
            conversation: conv,
            messages: cyclic_msgs,
        }],
        1,
    )
    .unwrap();
    assert!(matches!(
        parse_and_validate_backup(&cyclic_json),
        Err(StorageError::InvalidConfig(_))
    ));
}

#[test]
fn prepare_backup_for_import_remaps_colliding_ids_while_preserving_links() {
    let assistant = sample_assistant("asst-rust", "Rust Reviewer");
    let (conv, _, all_messages) = sample_conv_and_branched_messages();
    let json = serialize_backup(
        vec![assistant.clone()],
        vec![ExportedConversation {
            conversation: conv.clone(),
            messages: all_messages,
        }],
        100,
    )
    .unwrap();
    let backup = parse_and_validate_backup(&json).unwrap();

    let existing_assistants: HashSet<String> = ["asst-rust".to_owned()].into_iter().collect();
    let existing_convs: HashSet<String> = ["conv-m7a-1".to_owned()].into_iter().collect();

    let prepared = prepare_backup_for_import(backup, &existing_assistants, &existing_convs);
    assert_eq!(
        prepared.remapped_ids, 5,
        "1 assistant + 1 conversation + 3 messages"
    );
    assert_ne!(prepared.assistants[0].id, assistant.id);

    let (new_conv, new_msgs) = &prepared.conversations[0];
    assert_ne!(new_conv.id, conv.id);
    assert_eq!(
        new_conv.assistant_id.as_deref(),
        Some(prepared.assistants[0].id.as_str()),
        "remapped conversation must point to remapped assistant id"
    );
    let leaf_id = new_conv.active_leaf_message_id.as_ref().unwrap();
    assert!(
        new_msgs.iter().any(|m| &m.id == leaf_id),
        "remapped active_leaf_message_id must exist in remapped messages"
    );
    assert_eq!(new_msgs[0].parent_id, None, "root parent sorted first");
    let root_id = &new_msgs[0].id;
    assert_eq!(new_msgs[1].parent_id.as_ref(), Some(root_id));
    assert_eq!(new_msgs[2].parent_id.as_ref(), Some(root_id));
}

#[test]
fn suggested_export_filename_sanitizes_unicode_and_path_separators() {
    assert_eq!(
        suggested_export_filename("../My Chat: Rust/SQLite?", ExportFormat::Markdown, 1700),
        "my-chat-rust-sqlite-1700.md"
    );
    assert_eq!(
        suggested_export_filename("   ///   ", ExportFormat::Json, 42),
        "chat-42.json"
    );
}

#[test]
fn default_assistant_profiles_are_valid_unique_and_inherit_active_model() {
    let presets = kestrel_core::domain::default_assistant_profiles(1_700_000_000);
    assert!(presets.len() >= 5);
    let mut ids = HashSet::new();
    for preset in &presets {
        preset.validate().unwrap();
        assert!(ids.insert(preset.id.as_str().to_owned()));
        assert!(preset.default_provider_id.is_none());
        assert!(preset.default_model_id.is_none());
        assert!(!preset.system_prompt.trim().is_empty());
    }
}
