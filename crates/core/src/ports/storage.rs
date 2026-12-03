//! Persistence and secret-management port traits implemented by `kestrel-storage`.

use crate::domain::{
    AppSettings, ConversationId, ConversationRecord, ConversationSummary, Message, MessageFinalize,
    MessageId, ModelId, ModelUserSettings, ProviderConfig, ProviderId, SearchHit, SecretRef,
};
use crate::error::StorageError;
use crate::ports::BoxFuture;

/// Repository port for conversations, branched message trees, and FTS5 search.
pub trait ConversationRepository: Send + Sync {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>>;

    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>>;

    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>>;

    /// Persists an in-progress streaming checkpoint (`content` and `reasoning`)
    /// without altering `status` or mutating `search_fts`.
    fn checkpoint_message<'a>(
        &'a self,
        message_id: &'a MessageId,
        content: &'a str,
        reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Atomically commits terminal message state (`completed`, `stopped`, or `error`),
    /// updates conversation `updated_at`, and synchronizes `search_fts`.
    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>>;

    /// Atomically transitions a `stopped` assistant message back to `streaming` for
    /// capability-gated continuation and sets `active_leaf_message_id` to `message_id`.
    fn reopen_stopped_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>>;

    fn list_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>>;

    /// Reconstructs the root-to-`message_id` branch within `conversation_id`.
    fn list_branch_to_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>>;

    /// Deletes `message_id` and its downstream subtree, returning the updated
    /// `active_leaf_message_id` for the conversation.
    fn delete_message_subtree<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>>;

    fn search_fts<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>>;
}

/// Repository port for configured AI providers.
pub trait ProviderRepository: Send + Sync {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>>;

    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_provider<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// Repository port for durable user-authored per-model overrides.
pub trait ModelSettingsRepository: Send + Sync {
    fn get_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>>;

    fn upsert_model_settings(
        &self,
        settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_model_settings<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Port for atomic loading, saving, and resetting of `AppSettings`.
pub trait SettingsStore: Send + Sync {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>>;

    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>>;

    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>>;
}

/// Port for zero-disk credential resolution (`keyring:<id>`, `env:<VAR>`, session memory).
pub trait SecretStore: Send + Sync {
    fn resolve<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>>;

    fn store_keyring<'a>(
        &'a self,
        key: &'a str,
        secret: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn delete_keyring<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), StorageError>>;

    fn set_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret: String,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn clear_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}
