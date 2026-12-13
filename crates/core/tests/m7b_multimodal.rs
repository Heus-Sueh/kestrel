use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::domain::{
    AppSettings, AttachmentKind, CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent,
    ConversationId, ConversationRecord, ConversationSummary, FinishReason, ImageAttachment,
    ImagePart, MAX_IMAGE_ATTACHMENT_BYTES, Message, MessageFinalize, MessageId, MessageRole,
    ModelCapabilities, ModelCapabilityOverrides, ModelId, ModelInfo, ModelListFilter,
    ModelUserSettings, ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind,
    ProviderStatus, SamplingParams, SearchHit, SecretRef, StagedImageInput, StagedImageSource,
    StoredBlob, classify_attachment_bytes, detect_image_mime, validate_image_bytes,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream, ProviderFactory};
use kestrel_core::ports::storage::{
    BlobStore, ConversationRepository, FilePicker, ModelSettingsRepository, ProviderRepository,
    SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use tokio_util::sync::CancellationToken;

const SAMPLE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct MemSettings(Mutex<AppSettings>);
impl SettingsStore for MemSettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let s = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(s) })
    }
    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        *self.0.lock().unwrap() = settings.clone();
        Box::pin(async { Ok(()) })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let d = AppSettings::default();
        *self.0.lock().unwrap() = d.clone();
        Box::pin(async move { Ok(d) })
    }
}

struct MemSecrets;
impl SecretStore for MemSecrets {
    fn resolve<'a>(
        &'a self,
        _: &'a ProviderId,
        _: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn store_keyring<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_keyring<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn set_session_secret<'a>(
        &'a self,
        _: &'a ProviderId,
        _: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_session_secret<'a>(
        &'a self,
        _: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct MemProviders(Mutex<Vec<ProviderConfig>>);
impl ProviderRepository for MemProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        g.retain(|p| p.id != provider.id);
        g.push(provider);
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().retain(|p| &p.id != id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemModelSettings(Mutex<HashMap<(ProviderId, ModelId), ModelUserSettings>>);
impl ModelSettingsRepository for MemModelSettings {
    fn get_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>> {
        let val = self
            .0
            .lock()
            .unwrap()
            .get(&(provider_id.clone(), model_id.clone()))
            .cloned();
        Box::pin(async move { Ok(val) })
    }
    fn upsert_model_settings(
        &self,
        settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.0.lock().unwrap().insert(
            (settings.provider_id.clone(), settings.model_id.clone()),
            settings,
        );
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemBlobStore {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    files: Mutex<HashMap<String, Vec<u8>>>,
    writes: Mutex<usize>,
}

impl MemBlobStore {
    fn write_count(&self) -> usize {
        *self.writes.lock().unwrap()
    }
}

impl BlobStore for MemBlobStore {
    fn store_image_bytes(&self, bytes: Vec<u8>) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        Box::pin(async move {
            let mime = validate_image_bytes(&bytes)
                .map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
            let hash = format!("{:064x}", bytes.len());
            let rel_path = format!("blobs/{hash}");
            let size_bytes = bytes.len() as u64;
            self.blobs.lock().unwrap().insert(rel_path.clone(), bytes);
            *self.writes.lock().unwrap() += 1;
            Ok(StoredBlob {
                sha256: hash,
                rel_path,
                mime_type: mime.to_owned(),
                size_bytes,
            })
        })
    }

    fn store_attachment_bytes(
        &self,
        filename: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        Box::pin(async move {
            let (_, mime) = classify_attachment_bytes(&filename, &bytes)?;
            let hash = format!("{:064x}", bytes.len() + filename.len() * 1000);
            let rel_path = format!("blobs/{hash}");
            let size_bytes = bytes.len() as u64;
            self.blobs.lock().unwrap().insert(rel_path.clone(), bytes);
            *self.writes.lock().unwrap() += 1;
            Ok(StoredBlob {
                sha256: hash,
                rel_path,
                mime_type: mime.to_owned(),
                size_bytes,
            })
        })
    }

    fn read_blob<'a>(&'a self, rel_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        let found = self.blobs.lock().unwrap().get(rel_path).cloned();
        Box::pin(async move {
            found.ok_or_else(|| StorageError::NotFound(format!("blob '{rel_path}'")))
        })
    }

    fn read_file_bounded<'a>(
        &'a self,
        path: &'a Path,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        let key = path.to_string_lossy().into_owned();
        let found = self.files.lock().unwrap().get(&key).cloned();
        Box::pin(async move {
            let data = found.ok_or(StorageError::NotFound(key))?;
            if data.len() > max_bytes {
                return Err(StorageError::InvalidConfig("file too large".to_owned()));
            }
            Ok(data)
        })
    }
}

#[derive(Default)]
struct MemConversations {
    convs: Mutex<HashMap<ConversationId, ConversationRecord>>,
    msgs: Mutex<HashMap<ConversationId, Vec<Message>>>,
    attachments: Mutex<Vec<ImageAttachment>>,
    writes: Mutex<usize>,
}

impl MemConversations {
    fn write_count(&self) -> usize {
        *self.writes.lock().unwrap()
    }
}

impl ConversationRepository for MemConversations {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        *self.writes.lock().unwrap() += 1;
        self.convs.lock().unwrap().insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }
    fn get_conversation<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        let c = self.convs.lock().unwrap().get(id).cloned();
        Box::pin(async move { Ok(c) })
    }
    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        *self.writes.lock().unwrap() += 1;
        self.convs.lock().unwrap().insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }
    fn delete_conversation<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        *self.writes.lock().unwrap() += 1;
        self.convs.lock().unwrap().remove(id);
        self.msgs.lock().unwrap().remove(id);
        Box::pin(async { Ok(()) })
    }
    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        let summaries = self
            .convs
            .lock()
            .unwrap()
            .values()
            .map(|c| ConversationSummary {
                id: c.id.clone(),
                title: c.title.clone(),
                project_id: c.project_id.clone(),
                provider_id: c.provider_id.clone(),
                model_id: c.model_id.clone(),
                active_leaf_message_id: c.active_leaf_message_id.clone(),
                archived: c.archived,
                created_at: c.created_at,
                updated_at: c.updated_at,
            })
            .collect();
        Box::pin(async move { Ok(summaries) })
    }
    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        *self.writes.lock().unwrap() += 1;
        if let Some(c) = self.convs.lock().unwrap().get_mut(&msg.conversation_id) {
            c.active_leaf_message_id = Some(msg.id.clone());
        }
        self.msgs
            .lock()
            .unwrap()
            .entry(msg.conversation_id.clone())
            .or_default()
            .push(msg);
        Box::pin(async { Ok(()) })
    }
    fn checkpoint_message<'a>(
        &'a self,
        _: &'a MessageId,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        *self.writes.lock().unwrap() += 1;
        if let Some(list) = self.msgs.lock().unwrap().get_mut(&update.conversation_id)
            && let Some(m) = list.iter_mut().find(|m| m.id == update.message_id)
        {
            m.content = update.content;
            m.status = update.status;
            m.error_code = update.error_code;
            m.error_message = update.error_message;
        }
        Box::pin(async { Ok(()) })
    }
    fn list_active_branch<'a>(
        &'a self,
        cid: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let list = self
            .msgs
            .lock()
            .unwrap()
            .get(cid)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(list) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async { Err(StorageError::NotFound("unused".into())) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        cid: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let list = self
            .msgs
            .lock()
            .unwrap()
            .get(cid)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(list) })
    }
    fn delete_message_subtree<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn search_fts<'a>(
        &'a self,
        _: &'a str,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn attach_images(
        &self,
        attachments: Vec<ImageAttachment>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        *self.writes.lock().unwrap() += 1;
        self.attachments.lock().unwrap().extend(attachments);
        Box::pin(async { Ok(()) })
    }
    fn list_conversation_attachments<'a>(
        &'a self,
        cid: &'a ConversationId,
    ) -> BoxFuture<'a, Result<BTreeMap<MessageId, Vec<ImageAttachment>>, StorageError>> {
        let msg_ids: Vec<MessageId> = self
            .msgs
            .lock()
            .unwrap()
            .get(cid)
            .map(|list| list.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default();
        let mut grouped: BTreeMap<MessageId, Vec<ImageAttachment>> = BTreeMap::new();
        for att in self.attachments.lock().unwrap().iter() {
            if msg_ids.contains(&att.message_id) {
                grouped
                    .entry(att.message_id.clone())
                    .or_default()
                    .push(att.clone());
            }
        }
        Box::pin(async move { Ok(grouped) })
    }
}

struct RecordingProvider {
    id: ProviderId,
    models: Vec<ModelInfo>,
    requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl AiProvider for RecordingProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }
    fn display_name(&self) -> &str {
        "Test Provider"
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn health_check(
        &self,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: Some("test".to_owned()),
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }
    fn list_models(
        &self,
        _: ModelListFilter,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        let models = self.models.clone();
        Box::pin(async move { Ok(models) })
    }
    fn chat_stream(
        &self,
        request: ChatRequest,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        self.requests.lock().unwrap().push(request);
        let events = vec![
            Ok(ChatStreamEvent::ContentDelta("I see a 1x1 PNG.".to_owned())),
            Ok(ChatStreamEvent::Finished {
                finish_reason: FinishReason::Stop,
            }),
        ];
        Box::pin(async move { Ok(Box::pin(stream::iter(events)) as ChatEventStream) })
    }
}

struct StaticFactory(Arc<RecordingProvider>);
impl ProviderFactory for StaticFactory {
    fn build(
        &self,
        _: &ProviderConfig,
        _: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(self.0.clone())
    }
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> Vec<ControlEvent>
where
    F: FnMut(&ControlEvent) -> bool,
{
    let mut out = Vec::new();
    for _ in 0..64 {
        let ev = tokio::time::timeout(Duration::from_secs(3), handle.recv_control())
            .await
            .expect("timeout")
            .expect("closed");
        let matched = pred(&ev);
        out.push(ev);
        if matched {
            return out;
        }
    }
    panic!("predicate not met: {out:?}");
}

#[test]
fn magic_byte_mime_detection_and_size_caps_are_strict() {
    assert_eq!(detect_image_mime(SAMPLE_PNG), Some("image/png"));
    assert_eq!(
        detect_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]),
        Some("image/jpeg")
    );
    assert_eq!(detect_image_mime(b"GIF89a\x01\x00"), Some("image/gif"));
    assert_eq!(
        detect_image_mime(b"RIFF\x12\x00\x00\x00WEBPVP8 "),
        Some("image/webp")
    );

    assert_eq!(detect_image_mime(b""), None);
    assert_eq!(detect_image_mime(b"<html>not an image</html>"), None);
    assert_eq!(detect_image_mime(b"%PDF-1.7"), None);

    assert!(validate_image_bytes(SAMPLE_PNG).is_ok());
    assert!(validate_image_bytes(b"").is_err());
    assert!(validate_image_bytes(b"plain text").is_err());

    let mut oversized = vec![0u8; MAX_IMAGE_ATTACHMENT_BYTES + 1];
    oversized[..8].copy_from_slice(&SAMPLE_PNG[..8]);
    assert!(validate_image_bytes(&oversized).is_err());

    // General attachment classification: images, PDFs, UTF-8 documents, reject binaries.
    assert_eq!(
        classify_attachment_bytes("notes.md", b"# Hello\nworld").unwrap(),
        (AttachmentKind::Document, "text/markdown")
    );
    assert_eq!(
        classify_attachment_bytes("data.json", b"{\"ok\":true}").unwrap(),
        (AttachmentKind::Document, "application/json")
    );
    assert_eq!(
        classify_attachment_bytes("spec.pdf", b"%PDF-1.7\n1 0 obj").unwrap(),
        (AttachmentKind::Document, "application/pdf")
    );
    assert_eq!(
        classify_attachment_bytes("shot.png", SAMPLE_PNG).unwrap(),
        (AttachmentKind::Image, "image/png")
    );
    assert!(classify_attachment_bytes("app.bin", &[0x00, 0xFF, 0xFE, 0x00]).is_err());
}

struct FakeFilePicker(Vec<PathBuf>);
impl FilePicker for FakeFilePicker {
    fn pick_attachments(
        &self,
        _allow_images: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<PathBuf>, StorageError>> {
        let paths = self.0.clone();
        Box::pin(async move { Ok(paths) })
    }
}

#[tokio::test]
async fn text_only_model_accepts_documents_and_file_picker_emits_picked_paths() {
    let pid = ProviderId::new("p1");
    let text_model = ModelId::new("text-only");
    let provider = Arc::new(RecordingProvider {
        id: pid.clone(),
        models: vec![ModelInfo {
            id: text_model.clone(),
            provider_id: pid.clone(),
            display_name: "Text Only".into(),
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
        }],
        requests: Arc::new(Mutex::new(Vec::new())),
    });

    let convs = Arc::new(MemConversations::default());
    let blobs = Arc::new(MemBlobStore::default());
    let providers = Arc::new(MemProviders(Mutex::new(vec![ProviderConfig {
        id: pid.clone(),
        display_name: "Test Provider".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://example.invalid".into(),
        api_prefix: "/v1".into(),
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        enabled: true,
        created_at: 0,
        updated_at: 0,
    }])));

    let picked = vec![PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.json")];
    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        convs,
        providers,
        Arc::new(MemSecrets),
    )
    .with_blobs(blobs)
    .with_file_picker(Arc::new(FakeFilePicker(picked.clone())))
    .with_provider_factory(Arc::new(StaticFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. OpenAttachmentPicker runs asynchronously and returns multiple paths.
    handle
        .send_command(AppCommand::OpenAttachmentPicker {
            allow_images: false,
        })
        .unwrap();
    let picker_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::AttachmentsPicked { .. })
    })
    .await;
    let got_paths = picker_events.into_iter().find_map(|e| match e {
        ControlEvent::AttachmentsPicked { paths } => Some(paths),
        _ => None,
    });
    assert_eq!(got_paths, Some(picked));

    // 2. Sending a UTF-8 Markdown document on a text-only model succeeds and injects XML context.
    handle
        .send_command(AppCommand::SendMessageWithImages {
            conversation_id: None,
            provider_id: pid,
            model_id: text_model,
            assistant_id: None,
            project_id: None,
            content: "Summarize the doc".into(),
            images: vec![StagedImageInput {
                filename: "notes.md".into(),
                source: StagedImageSource::Bytes(b"# Notes\nImportant point".to_vec()),
            }],
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;

    {
        let reqs = provider.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let user_msg = &reqs[0].messages[0];
        assert!(user_msg.images.is_empty());
        assert!(
            user_msg
                .content
                .contains("<attachment filename=\"notes.md\" mime=\"text/markdown\">")
        );
        assert!(user_msg.content.contains("# Notes\nImportant point"));
        assert!(user_msg.content.contains("Summarize the doc"));
    }

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn vision_capability_gates_persisted_override_and_ephemeral_zero_disk() {
    let pid = ProviderId::new("p1");
    let text_model = ModelId::new("text-only");
    let vision_model = ModelId::new("vision-native");
    let unknown_model = ModelId::new("remote-unknown");

    let provider = Arc::new(RecordingProvider {
        id: pid.clone(),
        models: vec![
            ModelInfo {
                id: text_model.clone(),
                provider_id: pid.clone(),
                display_name: "Text Only".into(),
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
                id: vision_model.clone(),
                provider_id: pid.clone(),
                display_name: "Vision Native".into(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: true,
                labels: vec!["vision".into()],
                capabilities: ModelCapabilities {
                    supports_vision: CapabilitySupport::Supported,
                    ..Default::default()
                },
            },
            ModelInfo {
                id: unknown_model.clone(),
                provider_id: pid.clone(),
                display_name: "Remote Unknown".into(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: true,
                labels: Vec::new(),
                capabilities: ModelCapabilities {
                    supports_vision: CapabilitySupport::Unknown,
                    ..Default::default()
                },
            },
        ],
        requests: Arc::new(Mutex::new(Vec::new())),
    });

    let convs = Arc::new(MemConversations::default());
    let blobs = Arc::new(MemBlobStore::default());
    let model_settings = Arc::new(MemModelSettings::default());
    let providers = Arc::new(MemProviders(Mutex::new(vec![ProviderConfig {
        id: pid.clone(),
        display_name: "Test Provider".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://example.invalid".into(),
        api_prefix: "/v1".into(),
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        enabled: true,
        created_at: 0,
        updated_at: 0,
    }])));

    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        convs.clone(),
        providers,
        Arc::new(MemSecrets),
    )
    .with_model_settings(model_settings.clone())
    .with_blobs(blobs.clone())
    .with_provider_factory(Arc::new(StaticFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;
    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: pid.clone(),
            filter: ModelListFilter::InstalledOnly,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    // 1. Text-only model rejects image attachments with ZERO blob or DB writes.
    handle
        .send_command(AppCommand::SendMessageWithImages {
            conversation_id: None,
            provider_id: pid.clone(),
            model_id: text_model.clone(),
            assistant_id: None,
            project_id: None,
            content: "What is in this image?".into(),
            images: vec![StagedImageInput {
                filename: "dot.png".into(),
                source: StagedImageSource::Bytes(SAMPLE_PNG.to_vec()),
            }],
        })
        .unwrap();
    let errs = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    let banner = errs.into_iter().find_map(|e| match e {
        ControlEvent::ErrorBanner(m) => Some(m),
        _ => None,
    });
    assert!(
        banner.unwrap_or_default().contains("vision"),
        "expected actionable vision error"
    );
    assert_eq!(blobs.write_count(), 0);
    assert_eq!(convs.write_count(), 0);

    // 2. Ephemeral chat with vision model succeeds with ZERO blob or SQLite writes!
    handle
        .send_command(AppCommand::SendEphemeralMessage {
            conversation_id: ConversationId::new("eph-vision-1"),
            assistant_message_id: MessageId::new("eph-asst-1"),
            provider_id: pid.clone(),
            model_id: vision_model.clone(),
            history: vec![ChatMessage {
                role: MessageRole::User,
                content: "Describe this".into(),
                images: vec![ImagePart {
                    mime_type: "image/png".into(),
                    bytes: SAMPLE_PNG.to_vec(),
                }],
                tool_calls: Vec::new(),
                tool_call_id: None,
            }],
            system_prompt: String::new(),
            params: SamplingParams::default(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    assert_eq!(
        blobs.write_count(),
        0,
        "ephemeral vision must not write blobs"
    );
    assert_eq!(
        convs.write_count(),
        0,
        "ephemeral vision must not write SQLite"
    );
    {
        let reqs = provider.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].messages[0].images.len(), 1);
        assert_eq!(reqs[0].messages[0].images[0].bytes, SAMPLE_PNG);
    }

    // 3. Unknown model rejects until user overrides Vision -> Supported via ModelSettingsRepository.
    model_settings
        .upsert_model_settings(ModelUserSettings {
            provider_id: pid.clone(),
            model_id: unknown_model.clone(),
            sampling_params: SamplingParams::default(),
            capability_overrides: ModelCapabilityOverrides {
                supports_vision: Some(CapabilitySupport::Supported),
                ..Default::default()
            },
            context_length_override: None,
            updated_at: 1,
        })
        .await
        .unwrap();

    handle
        .send_command(AppCommand::SendMessageWithImages {
            conversation_id: None,
            provider_id: pid.clone(),
            model_id: unknown_model.clone(),
            assistant_id: None,
            project_id: None,
            content: "Analyze".into(),
            images: vec![StagedImageInput {
                filename: "pixel.png".into(),
                source: StagedImageSource::Bytes(SAMPLE_PNG.to_vec()),
            }],
        })
        .unwrap();
    let events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ControlEvent::ConversationAttachments { attachments, .. } if !attachments.is_empty())),
        "expected ConversationAttachments event after persisted multimodal send"
    );
    assert_eq!(blobs.write_count(), 1);
    let conv_id = events
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded { conversation, .. } => Some(conversation.id.clone()),
            _ => None,
        })
        .expect("conversation loaded");

    // 4. Switching the existing vision conversation to a text-only model fails cleanly.
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: Some(conv_id),
            provider_id: pid,
            model_id: text_model,
            content: "Follow-up on the image".into(),
        })
        .unwrap();
    let fail_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationFailed { .. })
    })
    .await;
    let fail_msg = fail_events
        .into_iter()
        .find_map(|e| match e {
            ControlEvent::GenerationFailed { error, .. } => Some(error),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        fail_msg.contains("vision"),
        "expected vision failure when switching thread to text-only model, got: {fail_msg}"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}
