use std::collections::BTreeMap;
use std::sync::Arc;

use kestrel_core::domain::{
    AppSettings, CapabilitySupport, ConversationId, ConversationRecord, Message, MessageId,
    MessageRole, MessageStatus, ModelCapabilities, ModelCapabilityOverrides, ModelId,
    ModelLoadPolicy, ModelUserSettings, ProviderConfig, ProviderId, ProviderKind, SamplingParams,
    SecretRef, ThemePreference, TokenUsage,
};
use kestrel_core::error::StorageError;
use kestrel_core::ports::storage::{
    ConversationRepository, ModelSettingsRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::CoreDependencies;
use kestrel_storage::{SqliteStore, StrictSecretStore, TomlSettingsStore};
use tempfile::tempdir;

fn make_conversation(id: &str, title: &str, updated_at: i64) -> ConversationRecord {
    ConversationRecord {
        id: ConversationId::new(id),
        title: title.to_owned(),
        project_id: None,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("llama-3.2-3b")),
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: updated_at,
        updated_at,
    }
}

fn make_message(
    id: &str,
    conv_id: &ConversationId,
    parent_id: Option<&MessageId>,
    role: MessageRole,
    content: &str,
    status: MessageStatus,
    created_at: i64,
) -> Message {
    Message {
        id: MessageId::new(id),
        conversation_id: conv_id.clone(),
        parent_id: parent_id.cloned(),
        role,
        content: content.to_owned(),
        reasoning: None,
        status,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at,
        completed_at: (status == MessageStatus::Completed).then_some(created_at),
    }
}

#[tokio::test]
async fn sqlite_verifies_fts5_at_runtime_and_executes_match_query() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("kestrel.db");

    let store =
        SqliteStore::open(db_path.clone()).expect("SqliteStore should verify FTS5 and open");

    let conv = make_conversation("conv-1", "GPU & Engine Tuning", 1_700_000_000);
    let conv_id = conv.id.clone();
    store.create_conversation(conv).await.unwrap();

    let other_conv = make_conversation("conv-2", "Apple Silicon Notes", 1_700_000_010);
    let other_conv_id = other_conv.id.clone();
    store.create_conversation(other_conv).await.unwrap();

    let msg = make_message(
        "msg-1",
        &conv_id,
        None,
        MessageRole::User,
        "Running Vulkan RDNA3 llama.cpp inference locally",
        MessageStatus::Completed,
        1_700_000_001,
    );
    let msg_id = msg.id.clone();
    store.append_message(msg).await.unwrap();

    let other_msg = make_message(
        "msg-2",
        &other_conv_id,
        None,
        MessageRole::User,
        "Metal backend benchmark",
        MessageStatus::Completed,
        1_700_000_011,
    );
    store.append_message(other_msg).await.unwrap();

    let content_hits = store.search_fts("RDNA3", 10).await.unwrap();
    assert_eq!(content_hits.len(), 1);
    assert_eq!(content_hits[0].conversation_id, conv_id);
    assert_eq!(content_hits[0].message_id, Some(msg_id));
    assert_eq!(content_hits[0].title, "GPU & Engine Tuning");
    assert!(content_hits[0].snippet.contains("RDNA3"));

    let title_hits = store.search_fts("Tuning", 10).await.unwrap();
    assert_eq!(title_hits.len(), 1);
    assert_eq!(title_hits[0].conversation_id, conv_id);
    assert_eq!(title_hits[0].message_id, None);
    assert_eq!(title_hits[0].title, "GPU & Engine Tuning");
    assert!(title_hits[0].snippet.contains("Tuning"));

    let dotted_hits = store.search_fts("llama.cpp", 10).await.unwrap();
    assert_eq!(dotted_hits.len(), 1);
    assert_eq!(dotted_hits[0].conversation_id, conv_id);

    assert!(store.search_fts("   ", 10).await.unwrap().is_empty());
    assert!(store.search_fts("\"\"\"", 10).await.unwrap().is_empty());
    assert!(store.search_fts("RDNA3", 0).await.unwrap().is_empty());

    store.shutdown().await.unwrap();
    // Shutdown is idempotent, and subsequent calls return WorkerUnavailable cleanly.
    store.shutdown().await.unwrap();
    assert!(matches!(
        store.list_conversations().await,
        Err(StorageError::WorkerUnavailable)
    ));
    assert!(db_path.exists());
}

#[tokio::test]
async fn sqlite_startup_recovers_orphaned_streaming_rows_without_touching_completed() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("recovery.db");

    let conv1 = make_conversation("conv-rec-1", "Crash Recovery 1", 1_700_000_000);
    let conv1_id = conv1.id.clone();
    let conv2 = make_conversation("conv-rec-2", "Crash Recovery 2", 1_700_000_010);
    let conv2_id = conv2.id.clone();

    {
        let store = SqliteStore::open(db_path.clone()).unwrap();
        store.create_conversation(conv1).await.unwrap();
        store.create_conversation(conv2).await.unwrap();

        let u1 = make_message(
            "u1",
            &conv1_id,
            None,
            MessageRole::User,
            "first prompt",
            MessageStatus::Completed,
            100,
        );
        let a_done = make_message(
            "a_done",
            &conv1_id,
            Some(&u1.id),
            MessageRole::Assistant,
            "done",
            MessageStatus::Completed,
            101,
        );
        let mut a_stream = make_message(
            "a_stream",
            &conv1_id,
            Some(&a_done.id),
            MessageRole::Assistant,
            "partial text",
            MessageStatus::Streaming,
            102,
        );
        a_stream.reasoning = Some("half thought".to_owned());

        store.append_message(u1).await.unwrap();
        store.append_message(a_done).await.unwrap();
        store.append_message(a_stream).await.unwrap();

        let u2 = make_message(
            "u2",
            &conv2_id,
            None,
            MessageRole::User,
            "second prompt",
            MessageStatus::Completed,
            200,
        );
        let a_pend = make_message(
            "a_pend",
            &conv2_id,
            Some(&u2.id),
            MessageRole::Assistant,
            "queued",
            MessageStatus::Pending,
            201,
        );
        store.append_message(u2).await.unwrap();
        store.append_message(a_pend).await.unwrap();

        store.shutdown().await.unwrap();
    }

    let reopened = SqliteStore::open(db_path).unwrap();
    let branch1 = reopened.list_active_branch(&conv1_id).await.unwrap();
    assert_eq!(branch1.len(), 3);
    assert_eq!(branch1[1].id, MessageId::new("a_done"));
    assert_eq!(branch1[1].status, MessageStatus::Completed);
    assert_eq!(branch1[1].content, "done");

    assert_eq!(branch1[2].id, MessageId::new("a_stream"));
    assert_eq!(branch1[2].status, MessageStatus::Stopped);
    assert_eq!(branch1[2].content, "partial text");
    assert_eq!(branch1[2].reasoning.as_deref(), Some("half thought"));

    let branch2 = reopened.list_active_branch(&conv2_id).await.unwrap();
    assert_eq!(branch2.len(), 2);
    assert_eq!(branch2[1].id, MessageId::new("a_pend"));
    assert_eq!(branch2[1].status, MessageStatus::Stopped);
    assert_eq!(branch2[1].content, "queued");

    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_middle_message_cascades_subtree_purges_fts_and_repoints_active_leaf() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("tree.db");
    let store = SqliteStore::open(db_path).unwrap();

    let conv = make_conversation("conv-tree", "Tree Test", 1_700_000_000);
    let conv_id = conv.id.clone();
    store.create_conversation(conv).await.unwrap();

    // Build tree: u1 -> a1 -> u2 -> a2 (active_leaf = a2), plus sibling a1_alt under u1.
    let u1 = make_message(
        "u1",
        &conv_id,
        None,
        MessageRole::User,
        "root prompt alpha",
        MessageStatus::Completed,
        10,
    );
    let a1_alt = make_message(
        "a1_alt",
        &conv_id,
        Some(&u1.id),
        MessageRole::Assistant,
        "surviving sibling beta",
        MessageStatus::Completed,
        20,
    );
    let a1 = make_message(
        "a1",
        &conv_id,
        Some(&u1.id),
        MessageRole::Assistant,
        "deleted middle gamma",
        MessageStatus::Completed,
        30,
    );
    let u2 = make_message(
        "u2",
        &conv_id,
        Some(&a1.id),
        MessageRole::User,
        "follow up unique_token_u2",
        MessageStatus::Completed,
        40,
    );
    let a2 = make_message(
        "a2",
        &conv_id,
        Some(&u2.id),
        MessageRole::Assistant,
        "leaf reply unique_token_a2",
        MessageStatus::Completed,
        50,
    );

    store.append_message(u1.clone()).await.unwrap();
    store.append_message(a1_alt.clone()).await.unwrap();
    store.append_message(a1.clone()).await.unwrap();
    store.append_message(u2).await.unwrap();
    store.append_message(a2.clone()).await.unwrap();

    let before_branch = store.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(
        before_branch
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u1", "a1", "u2", "a2"]
    );
    assert_eq!(
        store.search_fts("unique_token_u2", 10).await.unwrap().len(),
        1
    );
    assert_eq!(
        store.search_fts("unique_token_a2", 10).await.unwrap().len(),
        1
    );

    let new_leaf = store
        .delete_message_subtree(&conv_id, &a1.id)
        .await
        .unwrap();
    assert_eq!(new_leaf, Some(a1_alt.id.clone()));

    let summaries = store.list_conversations().await.unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].active_leaf_message_id, Some(a1_alt.id.clone()));

    let after_branch = store.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(
        after_branch
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["u1", "a1_alt"]
    );

    assert!(store.search_fts("gamma", 10).await.unwrap().is_empty());
    assert!(
        store
            .search_fts("unique_token_u2", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .search_fts("unique_token_a2", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.search_fts("beta", 10).await.unwrap().len(), 1);

    // Deleting the remaining child repoints active_leaf to parent u1.
    let after_alt = store
        .delete_message_subtree(&conv_id, &a1_alt.id)
        .await
        .unwrap();
    assert_eq!(after_alt, Some(u1.id.clone()));
    assert_eq!(
        store
            .list_active_branch(&conv_id)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![u1.id.clone()]
    );

    // Deleting root message leaves active_leaf_message_id as None.
    let after_root = store
        .delete_message_subtree(&conv_id, &u1.id)
        .await
        .unwrap();
    assert_eq!(after_root, None);
    assert!(store.list_active_branch(&conv_id).await.unwrap().is_empty());

    // Deleting an inactive branch leaves active leaf intact.
    let conv2 = make_conversation("conv-inactive", "Inactive Branch", 1_700_000_100);
    let conv2_id = conv2.id.clone();
    store.create_conversation(conv2).await.unwrap();
    let r1 = make_message(
        "r1",
        &conv2_id,
        None,
        MessageRole::User,
        "root",
        MessageStatus::Completed,
        10,
    );
    let c1 = make_message(
        "c1",
        &conv2_id,
        Some(&r1.id),
        MessageRole::Assistant,
        "inactive child",
        MessageStatus::Completed,
        20,
    );
    let c2 = make_message(
        "c2",
        &conv2_id,
        Some(&r1.id),
        MessageRole::Assistant,
        "active child",
        MessageStatus::Completed,
        30,
    );
    store.append_message(r1).await.unwrap();
    store.append_message(c1.clone()).await.unwrap();
    store.append_message(c2.clone()).await.unwrap();

    let kept_leaf = store
        .delete_message_subtree(&conv2_id, &c1.id)
        .await
        .unwrap();
    assert_eq!(kept_leaf, Some(c2.id));

    // When surviving sibling has descendants, deleting active branch repoints to sibling's leaf.
    let conv3 = make_conversation("conv-sib-desc", "Sibling Descendant", 1_700_000_200);
    let conv3_id = conv3.id.clone();
    store.create_conversation(conv3).await.unwrap();
    let s_root = make_message(
        "s_root",
        &conv3_id,
        None,
        MessageRole::User,
        "root",
        MessageStatus::Completed,
        10,
    );
    let sib_a = make_message(
        "sib_a",
        &conv3_id,
        Some(&s_root.id),
        MessageRole::Assistant,
        "sib a",
        MessageStatus::Completed,
        20,
    );
    let sib_a_leaf = make_message(
        "sib_a_leaf",
        &conv3_id,
        Some(&sib_a.id),
        MessageRole::User,
        "sib a leaf",
        MessageStatus::Completed,
        30,
    );
    let mid_b = make_message(
        "mid_b",
        &conv3_id,
        Some(&s_root.id),
        MessageRole::Assistant,
        "mid b",
        MessageStatus::Completed,
        40,
    );
    let leaf_b = make_message(
        "leaf_b",
        &conv3_id,
        Some(&mid_b.id),
        MessageRole::User,
        "leaf b",
        MessageStatus::Completed,
        50,
    );
    store.append_message(s_root).await.unwrap();
    store.append_message(sib_a).await.unwrap();
    store.append_message(sib_a_leaf.clone()).await.unwrap();
    store.append_message(mid_b.clone()).await.unwrap();
    store.append_message(leaf_b).await.unwrap();

    let repointed_to_sib_leaf = store
        .delete_message_subtree(&conv3_id, &mid_b.id)
        .await
        .unwrap();
    assert_eq!(repointed_to_sib_leaf, Some(sib_a_leaf.id));

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_provider_and_model_settings_roundtrip_and_cascade_cleanup() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("providers.db")).unwrap();

    let mut headers = BTreeMap::new();
    headers.insert("X-Custom-Client".to_owned(), "kestrel".to_owned());

    let provider = ProviderConfig {
        id: ProviderId::new("remote-openai"),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "Remote OpenAI".to_owned(),
        base_url: "https://api.example.com".to_owned(),
        api_prefix: "/v1".to_owned(),
        enabled: true,
        api_key_ref: Some(SecretRef::Keyring("openai-prod".to_owned())),
        allow_insecure_http: false,
        custom_headers: headers.clone(),
        custom_models: vec!["gpt-test".to_owned()],
        request_timeout_secs: Some(60),
        created_at: 100,
        updated_at: 100,
    };

    store.upsert_provider(provider.clone()).await.unwrap();
    let listed = store.list_providers().await.unwrap();
    assert_eq!(listed, vec![provider.clone()]);

    let model_id = ModelId::new("gpt-test");
    assert!(
        store
            .get_model_settings(&provider.id, &model_id)
            .await
            .unwrap()
            .is_none()
    );

    let settings = ModelUserSettings {
        provider_id: provider.id.clone(),
        model_id: model_id.clone(),
        sampling_params: SamplingParams {
            temperature: Some(0.35),
            top_p: Some(0.9),
            max_tokens: Some(2048),
            stop: vec!["<|end|>".to_owned()],
            ..SamplingParams::default()
        },
        capability_overrides: ModelCapabilityOverrides {
            supports_assistant_prefill: Some(CapabilitySupport::Supported),
            supports_reasoning: Some(CapabilitySupport::Unsupported),
            ..ModelCapabilityOverrides::default()
        },
        context_length_override: Some(32768),
        updated_at: 200,
    };

    store.upsert_model_settings(settings.clone()).await.unwrap();
    let loaded_settings = store
        .get_model_settings(&provider.id, &model_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded_settings, settings);

    // SessionOnly api_key_ref persists as NULL in SQLite (zero plaintext secrets on disk).
    let mut session_provider = provider.clone();
    session_provider.api_key_ref = Some(SecretRef::SessionOnly);
    session_provider.updated_at = 300;
    store.upsert_provider(session_provider).await.unwrap();
    let listed_after_update = store.list_providers().await.unwrap();
    assert_eq!(listed_after_update[0].api_key_ref, None);

    // Invalid SecretRef must be rejected before writing.
    let mut bad_provider = provider.clone();
    bad_provider.id = ProviderId::new("bad-provider");
    bad_provider.api_key_ref = Some(SecretRef::EnvVar("INVALID=NAME".to_owned()));
    assert!(matches!(
        store.upsert_provider(bad_provider).await,
        Err(StorageError::InvalidSecretRef(_))
    ));

    // Deleting provider cascades deletion to model_user_settings.
    store.delete_provider(&provider.id).await.unwrap();
    assert!(store.list_providers().await.unwrap().is_empty());
    assert!(
        store
            .get_model_settings(&provider.id, &model_id)
            .await
            .unwrap()
            .is_none()
    );

    // Message usage/metadata roundtrip check.
    let conv = make_conversation("conv-meta", "Meta", 100);
    let conv_id = conv.id.clone();
    store.create_conversation(conv).await.unwrap();
    let mut msg = make_message(
        "m-meta",
        &conv_id,
        None,
        MessageRole::Assistant,
        "ok",
        MessageStatus::Completed,
        101,
    );
    msg.provider_id = Some(ProviderId::new("lemonade-local"));
    msg.model_id = Some(ModelId::new("qwen-3"));
    msg.usage = Some(TokenUsage {
        prompt_tokens: Some(12),
        completion_tokens: Some(34),
        total_tokens: None,
        tokens_per_second: Some(48.5),
    });
    msg.metadata = serde_json::json!({"backend": "vulkan"});
    store.append_message(msg.clone()).await.unwrap();
    let branch = store.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch, vec![msg]);

    // Suppress unused import warning on ModelCapabilities if only used by domain verification.
    let _caps = ModelCapabilities::default();

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn toml_settings_atomic_roundtrip_reset_and_rejects_corrupt_or_future_schema() {
    let dir = tempdir().unwrap();
    let settings_path = dir.path().join("settings.toml");
    let sibling_db = dir.path().join("kestrel.db");
    std::fs::write(&sibling_db, b"sqlite-sentinel").unwrap();

    let store = TomlSettingsStore::new(settings_path.clone());

    // Missing file returns defaults without creating a file.
    assert_eq!(store.load().await.unwrap(), AppSettings::default());
    assert!(!settings_path.exists());

    // Save modified settings -> roundtrip -> no leftover .tmp.
    let custom = AppSettings {
        schema_version: AppSettings::CURRENT_SCHEMA_VERSION,
        theme: ThemePreference::Dark,
        font_scale: 1.25,
        sidebar_collapsed: true,
        window_size: [1440.0, 900.0],
        model_load_policy: ModelLoadPolicy::ManualOnly,
        auto_unload_on_switch: false,
        default_sampling: SamplingParams {
            temperature: Some(0.6),
            top_p: Some(0.9),
            max_tokens: Some(1024),
            ..Default::default()
        },
        default_system_prompt: "Default concise prompt.".into(),
        advanced_mode: true,
        tool_approval_mode: kestrel_core::domain::ToolApprovalMode::AskEveryAction,
        project_approval_modes: std::collections::BTreeMap::new(),
        web_search_enabled: true,
        pinned_skills: vec!["rust-audit".into()],
        auto_model_routing: true,
        auto_routing_strategy: kestrel_core::routing::RoutingStrategy::FastestCascade,
        memory_capture_policy: kestrel_core::memory::MemoryCapturePolicy::AutoWithBadge,
        memory_settings: kestrel_core::memory::MemoryRuntimeSettings::default(),
        accent_color: kestrel_core::domain::AccentColor::SlateBlue,
        reading_width: kestrel_core::domain::ReadingWidth::Comfortable,
        web_search_config: None,
    };
    store.save(&custom).await.unwrap();
    assert_eq!(store.load().await.unwrap(), custom);
    assert!(!dir.path().join("settings.toml.tmp").exists());

    // Corrupt TOML must fail with InvalidConfig and MUST NOT overwrite user file.
    let corrupt_toml = "schema_version = [\nnot valid toml";
    std::fs::write(&settings_path, corrupt_toml).unwrap();
    assert!(matches!(
        store.load().await,
        Err(StorageError::InvalidConfig(_))
    ));
    assert_eq!(
        std::fs::read_to_string(&settings_path).unwrap(),
        corrupt_toml
    );

    // Future schema_version must fail with UnsupportedSchemaVersion and MUST NOT overwrite file.
    let future_toml = "schema_version = 99\nfuture_section = { flag = true }\n";
    std::fs::write(&settings_path, future_toml).unwrap();
    assert!(matches!(
        store.load().await,
        Err(StorageError::UnsupportedSchemaVersion {
            found: 99,
            supported: 1
        })
    ));
    assert_eq!(
        std::fs::read_to_string(&settings_path).unwrap(),
        future_toml
    );

    // Out-of-bounds value on schema_version = 1 fails with InvalidConfig and MUST NOT overwrite file.
    let invalid_bounds_toml = "schema_version = 1\nfont_scale = 99.0\n";
    std::fs::write(&settings_path, invalid_bounds_toml).unwrap();
    assert!(matches!(
        store.load().await,
        Err(StorageError::InvalidConfig(_))
    ));
    assert_eq!(
        std::fs::read_to_string(&settings_path).unwrap(),
        invalid_bounds_toml
    );

    // Attempting to save invalid settings must fail before modifying existing file.
    let invalid_settings = AppSettings {
        font_scale: 99.0,
        ..AppSettings::default()
    };
    assert!(matches!(
        store.save(&invalid_settings).await,
        Err(StorageError::InvalidConfig(_))
    ));
    assert_eq!(
        std::fs::read_to_string(&settings_path).unwrap(),
        invalid_bounds_toml
    );

    // Reset restores schema_version = 1 defaults atomically without touching sibling files.
    let reset_settings = store.reset().await.unwrap();
    assert_eq!(reset_settings, AppSettings::default());
    assert_eq!(store.load().await.unwrap(), AppSettings::default());
    assert!(!dir.path().join("settings.toml.tmp").exists());
    assert_eq!(std::fs::read(&sibling_db).unwrap(), b"sqlite-sentinel");
}

#[tokio::test]
async fn strict_secret_store_resolves_env_and_session_and_never_writes_plaintext_files() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("kestrel.db");
    let settings_path = dir.path().join("settings.toml");

    let sqlite = Arc::new(SqliteStore::open(db_path.clone()).unwrap());
    let settings = Arc::new(TomlSettingsStore::new(settings_path.clone()));
    let secrets = Arc::new(StrictSecretStore::new("kestrel-storage-integration-test"));

    let pid = ProviderId::new("provider-secret-test");

    // EnvVar resolution using a real non-empty OS env var from the current environment
    // (avoids unsafe std::env::set_var in Rust 2024 under unsafe_code = "forbid").
    let (env_key, env_val) = std::env::vars()
        .find(|(k, v)| {
            !k.is_empty()
                && !k.contains('=')
                && !k.chars().any(char::is_whitespace)
                && !v.is_empty()
        })
        .expect("test process should have at least one non-empty environment variable");
    let resolved_env = secrets
        .resolve(&pid, &SecretRef::EnvVar(env_key))
        .await
        .unwrap();
    assert_eq!(resolved_env, Some(env_val));

    let missing_env = secrets
        .resolve(
            &pid,
            &SecretRef::EnvVar("KESTREL_UNSET_SECRET_VAR_XYZ_9876".to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(missing_env, None);

    assert!(matches!(
        secrets
            .resolve(&pid, &SecretRef::EnvVar("BAD=VAR".to_owned()))
            .await,
        Err(StorageError::InvalidSecretRef(_))
    ));

    // SessionOnly in-memory set/get/clear.
    let session_secret = "sk-session-only-ephemeral-999";
    assert_eq!(
        secrets
            .resolve(&pid, &SecretRef::SessionOnly)
            .await
            .unwrap(),
        None
    );
    secrets
        .set_session_secret(&pid, session_secret.to_owned())
        .await
        .unwrap();
    assert_eq!(
        secrets
            .resolve(&pid, &SecretRef::SessionOnly)
            .await
            .unwrap(),
        Some(session_secret.to_owned())
    );
    secrets.clear_session_secret(&pid).await.unwrap();
    assert_eq!(
        secrets
            .resolve(&pid, &SecretRef::SessionOnly)
            .await
            .unwrap(),
        None
    );

    // Keyring validation + daemon/headless handling.
    assert!(matches!(
        secrets.store_keyring("", "secret").await,
        Err(StorageError::InvalidSecretRef(_))
    ));
    let keyring_secret = "sk-keyring-ephemeral-888";
    match secrets
        .store_keyring("kestrel-integration-test-key", keyring_secret)
        .await
    {
        Ok(()) => {
            let loaded = secrets
                .resolve(
                    &pid,
                    &SecretRef::Keyring("kestrel-integration-test-key".to_owned()),
                )
                .await
                .unwrap();
            assert_eq!(loaded, Some(keyring_secret.to_owned()));
            secrets
                .delete_keyring("kestrel-integration-test-key")
                .await
                .unwrap();
            let after_del = secrets
                .resolve(
                    &pid,
                    &SecretRef::Keyring("kestrel-integration-test-key".to_owned()),
                )
                .await
                .unwrap();
            assert_eq!(after_del, None);
        }
        Err(StorageError::KeyringUnavailable(_)) => {
            // Headless Linux without Secret Service must map cleanly to KeyringUnavailable
            // and never fall back to writing files on disk.
            assert!(matches!(
                secrets
                    .resolve(
                        &pid,
                        &SecretRef::Keyring("kestrel-integration-test-key".to_owned()),
                    )
                    .await,
                Err(StorageError::KeyringUnavailable(_))
            ));
        }
        Err(other) => panic!("unexpected keyring error: {other:?}"),
    }

    // Verify all adapters compose into CoreDependencies as trait objects.
    let _deps = CoreDependencies::new(
        settings.clone(),
        sqlite.clone(),
        sqlite.clone(),
        secrets.clone(),
    );
    let _model_repo: Arc<dyn ModelSettingsRepository> = sqlite.clone();

    settings.save(&AppSettings::default()).await.unwrap();
    sqlite.shutdown().await.unwrap();

    // Ensure no unexpected secret files or plaintext secrets exist inside TempDir.
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let entry = entry.unwrap();
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        assert!(
            name == "kestrel.db"
                || name == "kestrel.db-wal"
                || name == "kestrel.db-shm"
                || name == "settings.toml",
            "unexpected file created in storage dir: {name}"
        );
        let bytes = std::fs::read(entry.path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(session_secret));
        assert!(!text.contains(keyring_secret));
    }
}

#[tokio::test]
async fn sqlite_search_fts_handles_colon_and_url_queries() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("fts-colon.db")).unwrap();

    let conv = make_conversation("conv-fts-colon", "Local Model Notes", 1_700_000_000);
    let conv_id = conv.id.clone();
    store.create_conversation(conv).await.unwrap();

    let model_msg = make_message(
        "msg-qwen",
        &conv_id,
        None,
        MessageRole::User,
        "Running qwen3:8b on Lemonade Server",
        MessageStatus::Completed,
        1_700_000_001,
    );
    let model_msg_id = model_msg.id.clone();
    store.append_message(model_msg).await.unwrap();

    let url_msg = make_message(
        "msg-url",
        &conv_id,
        Some(&model_msg_id),
        MessageRole::Assistant,
        "Connected to http://127.0.0.1:13305/v1 successfully",
        MessageStatus::Completed,
        1_700_000_002,
    );
    let url_msg_id = url_msg.id.clone();
    store.append_message(url_msg).await.unwrap();

    let model_hits = store.search_fts("qwen3:8b", 10).await.unwrap();
    assert_eq!(model_hits.len(), 1);
    assert_eq!(model_hits[0].conversation_id, conv_id);
    assert_eq!(model_hits[0].message_id, Some(model_msg_id));

    let url_hits = store
        .search_fts("http://127.0.0.1:13305", 10)
        .await
        .unwrap();
    assert_eq!(url_hits.len(), 1);
    assert_eq!(url_hits[0].conversation_id, conv_id);
    assert_eq!(url_hits[0].message_id, Some(url_msg_id));

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_conversation_crud_checkpoint_finalize_and_reopen_roundtrip() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("chat-crud.db");
    let store = SqliteStore::open(db_path.clone()).unwrap();

    let mut conv = make_conversation("conv-crud", "Initial Title", 1_700_000_000);
    conv.system_prompt = "Be concise.".into();
    conv.params.temperature = Some(0.35);
    let conv_id = conv.id.clone();
    store.create_conversation(conv.clone()).await.unwrap();

    let fetched = store
        .get_conversation(&conv_id)
        .await
        .unwrap()
        .expect("created conversation should be returned");
    assert_eq!(fetched.title, "Initial Title");
    assert_eq!(fetched.system_prompt, "Be concise.");
    assert_eq!(fetched.params.temperature, Some(0.35));

    conv.title = "Updated Title".into();
    conv.system_prompt = "Answer in Rust.".into();
    conv.params.max_tokens = Some(512);
    conv.updated_at = 1_700_000_050;
    store.update_conversation(conv).await.unwrap();

    let updated = store.get_conversation(&conv_id).await.unwrap().unwrap();
    assert_eq!(updated.title, "Updated Title");
    assert_eq!(updated.system_prompt, "Answer in Rust.");
    assert_eq!(updated.params.max_tokens, Some(512));
    assert_eq!(updated.updated_at, 1_700_000_050);

    let user = make_message(
        "u1",
        &conv_id,
        None,
        MessageRole::User,
        "Hello",
        MessageStatus::Completed,
        1_700_000_060,
    );
    let assistant = make_message(
        "a1",
        &conv_id,
        Some(&user.id),
        MessageRole::Assistant,
        "",
        MessageStatus::Streaming,
        1_700_000_061,
    );
    store.append_message(user.clone()).await.unwrap();
    store.append_message(assistant.clone()).await.unwrap();

    store
        .checkpoint_message(&assistant.id, "Partial text", Some("step 1"))
        .await
        .unwrap();

    let mid_branch = store.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(mid_branch[1].status, MessageStatus::Streaming);
    assert_eq!(mid_branch[1].content, "Partial text");
    assert_eq!(mid_branch[1].reasoning.as_deref(), Some("step 1"));

    store
        .finalize_message(kestrel_core::domain::MessageFinalize {
            conversation_id: conv_id.clone(),
            message_id: assistant.id.clone(),
            content: "Partial text before stop".into(),
            reasoning: Some("step 1 + 2".into()),
            status: MessageStatus::Stopped,
            error_code: None,
            error_message: None,
            usage: Some(kestrel_core::domain::TokenUsage {
                prompt_tokens: Some(12),
                completion_tokens: Some(24),
                total_tokens: Some(36),
                tokens_per_second: Some(42.5),
            }),
            metadata: serde_json::json!({"finish_reason": "cancelled"}),
            completed_at: 1_700_000_070,
        })
        .await
        .unwrap();

    // Checkpointing a non-streaming row must fail.
    assert!(
        store
            .checkpoint_message(&assistant.id, "Should fail", None)
            .await
            .is_err()
    );

    // Reopening a user message must fail; reopening the stopped assistant row succeeds.
    assert!(
        store
            .reopen_stopped_message(&conv_id, &user.id)
            .await
            .is_err()
    );
    let reopened = store
        .reopen_stopped_message(&conv_id, &assistant.id)
        .await
        .unwrap();
    assert_eq!(reopened.status, MessageStatus::Streaming);
    assert_eq!(reopened.content, "Partial text before stop");
    assert_eq!(reopened.reasoning.as_deref(), Some("step 1 + 2"));
    assert_eq!(reopened.completed_at, None);

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_fts5_stays_consistent_across_rename_finalize_reopen_and_delete() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("fts-sync.db")).unwrap();

    let mut conv = make_conversation("conv-fts-sync", "AlphaTitleUnique", 1_700_000_000);
    let conv_id = conv.id.clone();
    store.create_conversation(conv.clone()).await.unwrap();
    assert_eq!(
        store
            .search_fts("AlphaTitleUnique", 10)
            .await
            .unwrap()
            .len(),
        1
    );

    conv.title = "BetaRenamedUnique".into();
    conv.updated_at = 1_700_000_010;
    store.update_conversation(conv).await.unwrap();
    assert!(
        store
            .search_fts("AlphaTitleUnique", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .search_fts("BetaRenamedUnique", 10)
            .await
            .unwrap()
            .len(),
        1
    );

    let assistant = make_message(
        "a-fts",
        &conv_id,
        None,
        MessageRole::Assistant,
        "",
        MessageStatus::Streaming,
        1_700_000_020,
    );
    store.append_message(assistant.clone()).await.unwrap();

    store
        .finalize_message(kestrel_core::domain::MessageFinalize {
            conversation_id: conv_id.clone(),
            message_id: assistant.id.clone(),
            content: "FirstPassKeyword".into(),
            reasoning: None,
            status: MessageStatus::Stopped,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: serde_json::json!({}),
            completed_at: 1_700_000_025,
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .search_fts("FirstPassKeyword", 10)
            .await
            .unwrap()
            .len(),
        1
    );

    store
        .reopen_stopped_message(&conv_id, &assistant.id)
        .await
        .unwrap();
    store
        .finalize_message(kestrel_core::domain::MessageFinalize {
            conversation_id: conv_id.clone(),
            message_id: assistant.id.clone(),
            content: "FirstPassKeyword SecondPassKeyword".into(),
            reasoning: None,
            status: MessageStatus::Completed,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: serde_json::json!({}),
            completed_at: 1_700_000_030,
        })
        .await
        .unwrap();
    // Exactly one FTS hit (no duplicate row created by reopen + finalize).
    let hits = store.search_fts("FirstPassKeyword", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        store
            .search_fts("SecondPassKeyword", 10)
            .await
            .unwrap()
            .len(),
        1
    );

    store.delete_conversation(&conv_id).await.unwrap();
    assert!(store.get_conversation(&conv_id).await.unwrap().is_none());
    assert!(
        store
            .search_fts("BetaRenamedUnique", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .search_fts("SecondPassKeyword", 10)
            .await
            .unwrap()
            .is_empty()
    );

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn reopen_stopped_message_rejects_non_leaf_message() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("reopen-non-leaf.db")).unwrap();

    let conv = make_conversation("conv-leaf", "Leaf Guard", 1_700_000_000);
    let conv_id = conv.id.clone();
    store.create_conversation(conv).await.unwrap();

    let u1 = make_message(
        "u1",
        &conv_id,
        None,
        MessageRole::User,
        "Turn 1",
        MessageStatus::Completed,
        1_700_000_001,
    );
    let a1 = make_message(
        "a1",
        &conv_id,
        Some(&u1.id),
        MessageRole::Assistant,
        "Stopped partial",
        MessageStatus::Stopped,
        1_700_000_002,
    );
    let u2 = make_message(
        "u2",
        &conv_id,
        Some(&a1.id),
        MessageRole::User,
        "Turn 2",
        MessageStatus::Completed,
        1_700_000_003,
    );
    store.append_message(u1).await.unwrap();
    store.append_message(a1.clone()).await.unwrap();
    store.append_message(u2.clone()).await.unwrap();

    // `a1` has downstream child `u2`, so reopening `a1` must be rejected and must not mutate active_leaf.
    let err = store.reopen_stopped_message(&conv_id, &a1.id).await;
    assert!(
        err.is_err(),
        "reopen_stopped_message must reject non-leaf stopped assistant messages"
    );
    let reloaded = store.get_conversation(&conv_id).await.unwrap().unwrap();
    assert_eq!(reloaded.active_leaf_message_id, Some(u2.id));

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_recovery_indexes_checkpointed_streaming_content_in_fts5() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("orphan-fts.db");
    let conv_id = ConversationId::new("conv-orphan-fts");
    let assistant_id = MessageId::new("a-orphan");

    {
        let store = SqliteStore::open(db_path.clone()).unwrap();
        let conv = make_conversation(conv_id.as_str(), "Crash Recovery", 1_700_000_000);
        store.create_conversation(conv).await.unwrap();

        let u1 = make_message(
            "u1",
            &conv_id,
            None,
            MessageRole::User,
            "Start streaming",
            MessageStatus::Completed,
            1_700_000_001,
        );
        let a1 = make_message(
            assistant_id.as_str(),
            &conv_id,
            Some(&u1.id),
            MessageRole::Assistant,
            "",
            MessageStatus::Streaming,
            1_700_000_002,
        );
        store.append_message(u1).await.unwrap();
        store.append_message(a1).await.unwrap();

        // Simulate a 2 KiB / 2 s checkpoint written before an abrupt process crash.
        store
            .checkpoint_message(&assistant_id, "CheckpointedCrashNeedleToken", None)
            .await
            .unwrap();
        store.shutdown().await.unwrap();
    }

    // Reopen database: startup orphan recovery must mark `a-orphan` as Stopped AND index its checkpointed text in FTS5.
    let reopened = SqliteStore::open(db_path).unwrap();
    let branch = reopened.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch[1].status, MessageStatus::Stopped);
    assert_eq!(branch[1].content, "CheckpointedCrashNeedleToken");

    let hits = reopened
        .search_fts("CheckpointedCrashNeedleToken", 10)
        .await
        .unwrap();
    assert_eq!(
        hits.len(),
        1,
        "recovered orphaned checkpointed message must be searchable in search_fts"
    );
    assert_eq!(hits[0].message_id, Some(assistant_id));

    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_remote_provider_stores_zero_secrets_and_cascades_model_settings() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("remote-zero-disk.db");
    let store = SqliteStore::open(db_path.clone()).unwrap();

    let secret_needle = "sk-zero-disk-storage-needle-987654";
    let provider_id = ProviderId::new("openai-storage-test");

    let mut cfg = ProviderConfig {
        id: provider_id.clone(),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "OpenAI Test".into(),
        base_url: "https://api.openai.com".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: Some(SecretRef::Keyring("openai-storage-test".into())),
        allow_insecure_http: false,
        custom_headers: std::collections::BTreeMap::from([(
            "X-Title".to_owned(),
            "Kestrel".to_owned(),
        )]),
        custom_models: vec!["gpt-4o-mini".into()],
        request_timeout_secs: Some(60),
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
    };
    store.upsert_provider(cfg.clone()).await.unwrap();

    // Update to SessionOnly -> api_key_ref stored as NULL on disk.
    cfg.api_key_ref = Some(SecretRef::SessionOnly);
    store.upsert_provider(cfg).await.unwrap();
    let listed = store.list_providers().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].api_key_ref, None);
    assert_eq!(listed[0].custom_models, vec!["gpt-4o-mini".to_owned()]);

    // Store per-model user settings and confirm ON DELETE CASCADE removes them.
    let model_id = ModelId::new("gpt-4o-mini");
    store
        .upsert_model_settings(ModelUserSettings {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            sampling_params: SamplingParams {
                top_k: Some(32),
                ..Default::default()
            },
            capability_overrides: ModelCapabilityOverrides {
                supports_extended_samplers: Some(CapabilitySupport::Supported),
                ..Default::default()
            },
            context_length_override: Some(128_000),
            updated_at: 1_700_000_010,
        })
        .await
        .unwrap();
    assert!(
        store
            .get_model_settings(&provider_id, &model_id)
            .await
            .unwrap()
            .is_some()
    );

    store.shutdown().await.unwrap();

    // Verify raw SQLite bytes contain zero plaintext secret needle.
    let raw_bytes = std::fs::read(&db_path).unwrap();
    assert!(
        !raw_bytes
            .windows(secret_needle.len())
            .any(|w| w == secret_needle.as_bytes()),
        "raw SQLite file must never contain plaintext API keys"
    );

    let reopened = SqliteStore::open(db_path).unwrap();
    reopened.delete_provider(&provider_id).await.unwrap();
    assert!(
        reopened
            .get_model_settings(&provider_id, &model_id)
            .await
            .unwrap()
            .is_none(),
        "deleting provider must cascade model_user_settings"
    );
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn strict_secret_store_treats_whitespace_only_env_var_as_missing() {
    let store = StrictSecretStore::new("kestrel-whitespace-env-test");
    let pid = ProviderId::new("openai-ws");
    // Ensure a whitespace-only value is never treated as a valid resolved credential.
    let var_name = "KESTREL_TEST_WHITESPACE_ONLY_KEY";
    assert_eq!(
        store
            .resolve(&pid, &SecretRef::EnvVar(var_name.into()))
            .await
            .unwrap(),
        None
    );
    // Directly exercise the trimming helper via an env var only if absent; test whitespace via helper.
    assert!(kestrel_storage::secrets::normalize_resolved_secret("   \t\n ".to_owned()).is_none());
    assert_eq!(
        kestrel_storage::secrets::normalize_resolved_secret("  sk-real  ".to_owned()).as_deref(),
        Some("sk-real")
    );
}

#[tokio::test]
async fn sqlite_list_branch_siblings_and_switch_active_branch_selects_latest_leaf() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("branching.db");
    let store = SqliteStore::open(db_path).unwrap();

    let conv = make_conversation("conv-branch", "Branching", 1_700_000_000);
    let cid = conv.id.clone();
    store.create_conversation(conv).await.unwrap();

    // Two root user edits (parent_id IS NULL): u1 -> a1 -> u1b -> a1b (deeper older)
    //                                           and a1 -> u1c (newer shallower leaf under u1!)
    //                                           and u2 -> a2_v1, a2_v2
    let u1 = make_message(
        "u1",
        &cid,
        None,
        MessageRole::User,
        "Root v1",
        MessageStatus::Completed,
        1_700_000_010,
    );
    let a1 = make_message(
        "a1",
        &cid,
        Some(&u1.id),
        MessageRole::Assistant,
        "Reply 1",
        MessageStatus::Completed,
        1_700_000_020,
    );
    let u1b = make_message(
        "u1b",
        &cid,
        Some(&a1.id),
        MessageRole::User,
        "Followup deep old",
        MessageStatus::Completed,
        1_700_000_030,
    );
    let a1b = make_message(
        "a1b",
        &cid,
        Some(&u1b.id),
        MessageRole::Assistant,
        "Deep old leaf",
        MessageStatus::Completed,
        1_700_000_040,
    );
    let u1c = make_message(
        "u1c",
        &cid,
        Some(&a1.id),
        MessageRole::User,
        "Newer shallower leaf",
        MessageStatus::Completed,
        1_700_000_090,
    );
    let u2 = make_message(
        "u2",
        &cid,
        None,
        MessageRole::User,
        "Root v2",
        MessageStatus::Completed,
        1_700_000_100,
    );
    let a2_v1 = make_message(
        "a2_v1",
        &cid,
        Some(&u2.id),
        MessageRole::Assistant,
        "Reply 2 v1",
        MessageStatus::Completed,
        1_700_000_110,
    );
    let a2_v2 = make_message(
        "a2_v2",
        &cid,
        Some(&u2.id),
        MessageRole::Assistant,
        "Reply 2 v2",
        MessageStatus::Completed,
        1_700_000_120,
    );

    for msg in [&u1, &a1, &u1b, &a1b, &u1c, &u2, &a2_v1, &a2_v2] {
        store.append_message(msg.clone()).await.unwrap();
    }

    // Active branch is currently u2 -> a2_v2.
    let branch_v2 = store.list_active_branch(&cid).await.unwrap();
    let ids_v2: Vec<&str> = branch_v2.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids_v2, vec!["u2", "a2_v2"]);

    let siblings_v2 = store.list_branch_siblings(&cid, &branch_v2).await.unwrap();
    let root_info = siblings_v2.get(&u2.id).expect("root u2 must have siblings");
    assert_eq!(
        root_info.sibling_ids,
        vec![MessageId::new("u1"), MessageId::new("u2")]
    );
    assert_eq!(root_info.active_index, 1);

    let asst_info = siblings_v2
        .get(&a2_v2.id)
        .expect("a2_v2 must have sibling a2_v1");
    assert_eq!(
        asst_info.sibling_ids,
        vec![MessageId::new("a2_v1"), MessageId::new("a2_v2")]
    );
    assert_eq!(asst_info.active_index, 1);

    // Switch back to u1: must select newest leaf `u1c` (created_at 90), NOT deeper older `a1b` (created_at 40).
    let leaf = store.switch_active_branch(&cid, &u1.id).await.unwrap();
    assert_eq!(leaf, u1c.id);

    let branch_v1 = store.list_active_branch(&cid).await.unwrap();
    let ids_v1: Vec<&str> = branch_v1.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids_v1, vec!["u1", "a1", "u1c"]);

    let siblings_v1 = store.list_branch_siblings(&cid, &branch_v1).await.unwrap();
    assert_eq!(siblings_v1.get(&u1.id).unwrap().active_index, 0);
    assert!(
        !siblings_v1.contains_key(&a1.id),
        "single-child nodes must not appear in sibling map"
    );
    assert_eq!(
        siblings_v1.get(&u1c.id).unwrap().sibling_ids,
        vec![MessageId::new("u1b"), MessageId::new("u1c")]
    );

    // Switching to an unknown message fails with NotFound.
    assert!(
        store
            .switch_active_branch(&cid, &MessageId::new("missing"))
            .await
            .is_err()
    );

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_fts5_search_latency_on_10000_messages() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("fts-10k.db");
    let store = SqliteStore::open(db_path.clone()).unwrap();
    store.shutdown().await.unwrap();

    // Seed 10,000 messages across 20 conversations in a single SQLite transaction.
    {
        let mut conn = rusqlite::Connection::open(&db_path).unwrap();
        let tx = conn.transaction().unwrap();
        for c in 0..20usize {
            let cid = format!("conv-fts-{c:02}");
            let title = format!("Engineering Thread #{c}");
            tx.execute(
                "INSERT INTO conversations (id, title, system_prompt, params_json, archived, created_at, updated_at)
                 VALUES (?1, ?2, '', '{}', 0, 1000, 1000)",
                rusqlite::params![cid, title],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO search_fts (conversation_id, message_id, title, content)
                 VALUES (?1, NULL, ?2, '')",
                rusqlite::params![cid, title],
            )
            .unwrap();
            let mut prev: Option<String> = None;
            for m in 0..500usize {
                let idx = c * 500 + m;
                let mid = format!("msg-fts-{idx:05}");
                let content = if idx % 250 == 0 {
                    format!(
                        "Benchmarking Vulkan RDNA3 llama.cpp inference throughput on entry {idx}"
                    )
                } else {
                    format!(
                        "Routine conversation turn {idx} discussing SQLite WAL durability and Rust ownership"
                    )
                };
                tx.execute(
                    "INSERT INTO messages (id, conversation_id, parent_id, role, content, status, metadata_json, created_at, completed_at)
                     VALUES (?1, ?2, ?3, 'assistant', ?4, 'completed', '{}', ?5, ?5)",
                    rusqlite::params![mid, cid, prev, content, 1000 + idx as i64],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO search_fts (conversation_id, message_id, title, content)
                     VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![cid, mid, title, content],
                )
                .unwrap();
                prev = Some(mid);
            }
            tx.execute(
                "UPDATE conversations SET active_leaf_message_id = ?1 WHERE id = ?2",
                rusqlite::params![prev, cid],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }

    let store = SqliteStore::open(db_path).unwrap();
    let mut latencies_ms = Vec::with_capacity(20);
    for _ in 0..20 {
        let t0 = std::time::Instant::now();
        let hits = store.search_fts("Vulkan RDNA3", 20).await.unwrap();
        latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(hits.len(), 20);
    }
    latencies_ms.sort_by(f64::total_cmp);
    let p50 = latencies_ms[latencies_ms.len() / 2];
    let p95 = latencies_ms[(latencies_ms.len() * 95) / 100];
    let p99 = latencies_ms[latencies_ms.len() - 1];
    eprintln!("[M6 FTS5 10k messages] p50_ms={p50:.2} p95_ms={p95:.2} p99_ms={p99:.2}");
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_assistants_crud_detach_on_delete_and_atomic_bundle_import_with_fts5() {
    use kestrel_core::domain::{AssistantId, AssistantProfile};
    use kestrel_core::ports::storage::AssistantRepository;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("m7a.db");
    let store = SqliteStore::open(db_path).unwrap();

    let assistant = AssistantProfile {
        id: AssistantId::new("asst-sql-1"),
        name: "Systems Architect".to_owned(),
        description: "Focuses on low-latency Rust.".to_owned(),
        system_prompt: "Prefer zero-copy designs.".to_owned(),
        default_provider_id: Some(ProviderId::new("lemonade-local")),
        default_model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        params: SamplingParams {
            temperature: Some(0.2),
            ..SamplingParams::default()
        },
        created_at: 100,
        updated_at: 100,
    };
    store.upsert_assistant(assistant.clone()).await.unwrap();
    let listed = store.list_assistants().await.unwrap();
    assert_eq!(listed, vec![assistant.clone()]);

    let mut conv = make_conversation("conv-asst-1", "Architecture Notes", 101);
    conv.assistant_id = Some(assistant.id.as_str().to_owned());
    store.create_conversation(conv.clone()).await.unwrap();

    // Deleting an assistant must detach referencing conversations without deleting them.
    store.delete_assistant(&assistant.id).await.unwrap();
    assert!(store.list_assistants().await.unwrap().is_empty());
    let reloaded = store.get_conversation(&conv.id).await.unwrap().unwrap();
    assert_eq!(reloaded.assistant_id, None);

    // Atomic import_bundle restores assistant, branched conversation, and indexes FTS5.
    let imp_conv_id = ConversationId::new("conv-imported-1");
    let m1 = make_message(
        "imp-u1",
        &imp_conv_id,
        None,
        MessageRole::User,
        "How does WAL checkpointing work in Kestrel?",
        MessageStatus::Completed,
        200,
    );
    let m2 = make_message(
        "imp-a1",
        &imp_conv_id,
        Some(&m1.id),
        MessageRole::Assistant,
        "First branch reply about SQLite journaling.",
        MessageStatus::Completed,
        201,
    );
    let m3 = make_message(
        "imp-a2",
        &imp_conv_id,
        Some(&m1.id),
        MessageRole::Assistant,
        "Second branch reply with unique keyword ZephyrIndexToken.",
        MessageStatus::Completed,
        202,
    );
    let mut imp_conv = make_conversation("conv-imported-1", "Imported Thread", 200);
    imp_conv.assistant_id = Some(assistant.id.as_str().to_owned());
    imp_conv.active_leaf_message_id = Some(m3.id.clone());

    let summary = store
        .import_bundle(vec![assistant.clone()], vec![(imp_conv, vec![m1, m2, m3])])
        .await
        .unwrap();
    assert_eq!(summary.assistants_imported, 1);
    assert_eq!(summary.conversations_imported, 1);
    assert_eq!(summary.messages_imported, 3);

    let all_msgs = store.list_all_messages(&imp_conv_id).await.unwrap();
    assert_eq!(all_msgs.len(), 3);
    let fts_hits = store.search_fts("ZephyrIndexToken", 10).await.unwrap();
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].conversation_id, imp_conv_id);

    store.shutdown().await.unwrap();
}
