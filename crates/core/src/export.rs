//! Trait-based conversation exporters (Markdown, JSON) and lossless backup validation/remapping.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::domain::{
    AssistantId, AssistantProfile, CURRENT_BACKUP_SCHEMA_VERSION, ConversationId,
    ConversationRecord, ExportFormat, ExportedConversation, KestrelBackupV1, Message, MessageId,
    MessageRole,
};
use crate::error::StorageError;

/// Maximum backup/import JSON payload size accepted from disk (32 MiB).
pub const MAX_IMPORT_BYTES: usize = 32 * 1024 * 1024;

/// Open extension trait for exporting a conversation into a serialized representation.
pub trait ConversationExporter: Send + Sync {
    /// Logical export format produced by this exporter.
    fn format(&self) -> ExportFormat;

    /// Canonical lowercase file extension without a leading dot.
    fn file_extension(&self) -> &'static str {
        self.format().extension()
    }

    /// Exports `conversation` using its active branch (for linear formats like Markdown) and/or
    /// `all_messages` (for lossless full-tree formats like JSON).
    fn export_conversation(
        &self,
        conversation: &ConversationRecord,
        active_branch: &[Message],
        all_messages: &[Message],
        assistant: Option<&AssistantProfile>,
        exported_at: i64,
    ) -> Result<String, StorageError>;
}

/// Exports the active branch of a conversation as a clean, readable Markdown transcript.
#[derive(Debug, Default, Clone, Copy)]
pub struct MarkdownExporter;

impl ConversationExporter for MarkdownExporter {
    fn format(&self) -> ExportFormat {
        ExportFormat::Markdown
    }

    fn export_conversation(
        &self,
        conversation: &ConversationRecord,
        active_branch: &[Message],
        _all_messages: &[Message],
        assistant: Option<&AssistantProfile>,
        exported_at: i64,
    ) -> Result<String, StorageError> {
        let mut out = String::new();
        let _ = writeln!(out, "# {}\n", conversation.title.trim());

        let mut meta = Vec::new();
        if let Some(a) = assistant {
            meta.push(format!("Assistant: {}", a.name.trim()));
        }
        if let Some(model) = conversation.model_id.as_ref() {
            meta.push(format!("Model: `{model}`"));
        }
        meta.push(format!("Exported: `{exported_at}`"));
        let _ = writeln!(out, "> {}\n", meta.join(" · "));

        let sys_prompt = if !conversation.system_prompt.trim().is_empty() {
            conversation.system_prompt.trim()
        } else if let Some(a) = assistant
            && !a.system_prompt.trim().is_empty()
        {
            a.system_prompt.trim()
        } else {
            ""
        };
        if !sys_prompt.is_empty() {
            let _ = writeln!(out, "## System Prompt\n\n{sys_prompt}\n");
        }

        for msg in active_branch {
            let heading = match msg.role {
                MessageRole::System => "System",
                MessageRole::User => "User",
                MessageRole::Assistant => "Assistant",
                MessageRole::Tool => "Tool",
            };
            if let Some(model) = msg.model_id.as_ref()
                && msg.role == MessageRole::Assistant
            {
                let _ = writeln!(out, "## {heading} (`{model}`)\n");
            } else {
                let _ = writeln!(out, "## {heading}\n");
            }

            if let Some(reasoning) = msg.reasoning.as_deref()
                && !reasoning.trim().is_empty()
            {
                let _ = writeln!(
                    out,
                    "<details>\n<summary>Reasoning</summary>\n\n{}\n\n</details>\n",
                    reasoning.trim()
                );
            }

            if !msg.content.is_empty() {
                let _ = writeln!(out, "{}\n", msg.content.trim_end());
            }

            if let Some(usage) = msg.usage.as_ref() {
                let mut parts = Vec::new();
                if let Some(tps) = usage.tokens_per_second {
                    parts.push(format!("{tps:.1} tok/s"));
                }
                if let Some(p) = usage.prompt_tokens {
                    parts.push(format!("{p} prompt"));
                }
                if let Some(c) = usage.completion_tokens {
                    parts.push(format!("{c} completion"));
                }
                if !parts.is_empty() {
                    let _ = writeln!(out, "*{}*\n", parts.join(" · "));
                }
            }
        }

        Ok(out)
    }
}

/// Exports a single conversation (full branched tree + bound assistant if any) as `KestrelBackupV1` JSON.
#[derive(Debug, Default, Clone, Copy)]
pub struct JsonExporter;

impl ConversationExporter for JsonExporter {
    fn format(&self) -> ExportFormat {
        ExportFormat::Json
    }

    fn export_conversation(
        &self,
        conversation: &ConversationRecord,
        _active_branch: &[Message],
        all_messages: &[Message],
        assistant: Option<&AssistantProfile>,
        exported_at: i64,
    ) -> Result<String, StorageError> {
        let assistants = assistant.cloned().into_iter().collect();
        let conversations = vec![ExportedConversation {
            conversation: conversation.clone(),
            messages: all_messages.to_vec(),
        }];
        serialize_backup(assistants, conversations, exported_at)
    }
}

/// Returns the built-in exporter for `format`.
#[must_use]
pub fn exporter_for(format: ExportFormat) -> Box<dyn ConversationExporter> {
    match format {
        ExportFormat::Markdown => Box::new(MarkdownExporter),
        ExportFormat::Json => Box::new(JsonExporter),
    }
}

/// Serializes assistants and full-tree conversations into a pretty-printed `KestrelBackupV1` JSON string.
///
/// Zero provider secrets or API keys are ever included in backup payloads.
pub fn serialize_backup(
    assistants: Vec<AssistantProfile>,
    conversations: Vec<ExportedConversation>,
    exported_at: i64,
) -> Result<String, StorageError> {
    let bundle = KestrelBackupV1 {
        schema_version: CURRENT_BACKUP_SCHEMA_VERSION,
        exported_at,
        assistants,
        conversations,
    };
    serde_json::to_string_pretty(&bundle)
        .map_err(|err| StorageError::Serialization(format!("failed to serialize backup: {err}")))
}

/// Parses and strictly validates a `KestrelBackupV1` JSON payload prior to persistence.
pub fn parse_and_validate_backup(raw_json: &str) -> Result<KestrelBackupV1, StorageError> {
    if raw_json.len() > MAX_IMPORT_BYTES {
        return Err(StorageError::InvalidConfig(format!(
            "backup payload exceeds maximum supported size ({MAX_IMPORT_BYTES} bytes)"
        )));
    }
    let backup: KestrelBackupV1 = serde_json::from_str(raw_json)
        .map_err(|err| StorageError::Serialization(format!("invalid backup JSON: {err}")))?;

    if backup.schema_version != CURRENT_BACKUP_SCHEMA_VERSION {
        return Err(StorageError::UnsupportedSchemaVersion {
            found: backup.schema_version,
            supported: CURRENT_BACKUP_SCHEMA_VERSION,
        });
    }

    let mut seen_assistant_ids = HashSet::new();
    for assistant in &backup.assistants {
        assistant.validate()?;
        if !seen_assistant_ids.insert(assistant.id.as_str().to_owned()) {
            return Err(StorageError::InvalidConfig(format!(
                "duplicate assistant id '{}' in backup",
                assistant.id
            )));
        }
    }

    let mut seen_conv_ids = HashSet::new();
    let mut seen_global_msg_ids = HashSet::new();
    for entry in &backup.conversations {
        let conv = &entry.conversation;
        if conv.id.as_str().trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "conversation id must not be empty in backup".to_owned(),
            ));
        }
        if !seen_conv_ids.insert(conv.id.as_str().to_owned()) {
            return Err(StorageError::InvalidConfig(format!(
                "duplicate conversation id '{}' in backup",
                conv.id
            )));
        }
        conv.params.validate()?;

        let mut local_msg_ids = HashSet::new();
        let mut parent_by_id: HashMap<&str, Option<&str>> = HashMap::new();
        for msg in &entry.messages {
            if msg.id.as_str().trim().is_empty() {
                return Err(StorageError::InvalidConfig(
                    "message id must not be empty in backup".to_owned(),
                ));
            }
            if msg.conversation_id != conv.id {
                return Err(StorageError::InvalidConfig(format!(
                    "message '{}' belongs to conversation '{}' instead of '{}'",
                    msg.id, msg.conversation_id, conv.id
                )));
            }
            if !seen_global_msg_ids.insert(msg.id.as_str().to_owned()) {
                return Err(StorageError::InvalidConfig(format!(
                    "duplicate message id '{}' in backup",
                    msg.id
                )));
            }
            local_msg_ids.insert(msg.id.as_str());
            parent_by_id.insert(msg.id.as_str(), msg.parent_id.as_ref().map(|p| p.as_str()));
        }

        // Verify parent links stay within the conversation and form a cycle-free forest.
        for msg in &entry.messages {
            if let Some(parent) = msg.parent_id.as_ref()
                && !local_msg_ids.contains(parent.as_str())
            {
                return Err(StorageError::InvalidConfig(format!(
                    "message '{}' references missing parent '{}' in conversation '{}'",
                    msg.id, parent, conv.id
                )));
            }
            let mut visited = HashSet::new();
            let mut cursor = Some(msg.id.as_str());
            while let Some(id) = cursor {
                if !visited.insert(id) {
                    return Err(StorageError::InvalidConfig(format!(
                        "cycle detected in message parent chain at '{}' in conversation '{}'",
                        id, conv.id
                    )));
                }
                cursor = parent_by_id.get(id).copied().flatten();
            }
        }

        if let Some(leaf) = conv.active_leaf_message_id.as_ref()
            && !local_msg_ids.contains(leaf.as_str())
        {
            return Err(StorageError::InvalidConfig(format!(
                "active_leaf_message_id '{}' not found in conversation '{}'",
                leaf, conv.id
            )));
        }
    }

    Ok(backup)
}

/// Validated and collision-remapped entities ready for atomic SQLite persistence.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedImportBundle {
    pub assistants: Vec<AssistantProfile>,
    pub conversations: Vec<(ConversationRecord, Vec<Message>)>,
    pub remapped_ids: usize,
}

/// Remaps any assistant, conversation, or message IDs in `backup` that collide with
/// `existing_assistant_ids` or `existing_conversation_ids`, preserving all internal parent,
/// active-leaf, and assistant references.
#[must_use]
pub fn prepare_backup_for_import(
    backup: KestrelBackupV1,
    existing_assistant_ids: &HashSet<String>,
    existing_conversation_ids: &HashSet<String>,
) -> PreparedImportBundle {
    let mut remapped_ids = 0usize;
    let mut assistant_id_map: HashMap<String, AssistantId> = HashMap::new();
    let mut out_assistants = Vec::with_capacity(backup.assistants.len());

    for mut assistant in backup.assistants {
        let old_id = assistant.id.as_str().to_owned();
        if existing_assistant_ids.contains(&old_id) {
            let new_id = AssistantId::new_ulid();
            assistant_id_map.insert(old_id, new_id.clone());
            assistant.id = new_id;
            remapped_ids += 1;
        }
        out_assistants.push(assistant);
    }

    let mut out_conversations = Vec::with_capacity(backup.conversations.len());
    for entry in backup.conversations {
        let mut conv = entry.conversation;
        let conv_collides = existing_conversation_ids.contains(conv.id.as_str());
        if conv_collides {
            conv.id = ConversationId::new_ulid();
            remapped_ids += 1;
        }
        if let Some(ref old_aid) = conv.assistant_id
            && let Some(new_aid) = assistant_id_map.get(old_aid)
        {
            conv.assistant_id = Some(new_aid.as_str().to_owned());
        }

        // If the conversation ID collided, remap all its message IDs too so primary keys never clash.
        let mut msg_id_map: HashMap<String, MessageId> = HashMap::new();
        if conv_collides {
            for msg in &entry.messages {
                let new_mid = MessageId::new_ulid();
                msg_id_map.insert(msg.id.as_str().to_owned(), new_mid);
                remapped_ids += 1;
            }
        }

        if let Some(ref leaf) = conv.active_leaf_message_id
            && let Some(new_leaf) = msg_id_map.get(leaf.as_str())
        {
            conv.active_leaf_message_id = Some(new_leaf.clone());
        }

        let mut remapped_messages = Vec::with_capacity(entry.messages.len());
        for mut msg in entry.messages {
            msg.conversation_id = conv.id.clone();
            if let Some(new_mid) = msg_id_map.get(msg.id.as_str()) {
                msg.id = new_mid.clone();
            }
            if let Some(ref parent) = msg.parent_id
                && let Some(new_parent) = msg_id_map.get(parent.as_str())
            {
                msg.parent_id = Some(new_parent.clone());
            }
            remapped_messages.push(msg);
        }

        // Topologically sort messages (parents before children) so SQLite FK checks always succeed.
        let sorted_messages = topological_sort_messages(remapped_messages);
        out_conversations.push((conv, sorted_messages));
    }

    PreparedImportBundle {
        assistants: out_assistants,
        conversations: out_conversations,
        remapped_ids,
    }
}

fn topological_sort_messages(mut messages: Vec<Message>) -> Vec<Message> {
    messages.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    let mut emitted = HashSet::with_capacity(messages.len());
    let mut ordered = Vec::with_capacity(messages.len());
    let mut remaining = messages;

    while !remaining.is_empty() {
        let mut next_round = Vec::new();
        let before = ordered.len();
        for msg in remaining {
            let ready = msg
                .parent_id
                .as_ref()
                .is_none_or(|pid| emitted.contains(pid.as_str()));
            if ready {
                emitted.insert(msg.id.as_str().to_owned());
                ordered.push(msg);
            } else {
                next_round.push(msg);
            }
        }
        if ordered.len() == before {
            // Defensive fallback: validated backups are acyclic, so this only fires if called directly.
            ordered.extend(next_round);
            break;
        }
        remaining = next_round;
    }
    ordered
}

/// Produces a safe, portable ASCII export filename (`<slug>-<timestamp>.<ext>`).
#[must_use]
pub fn suggested_export_filename(title: &str, format: ExportFormat, timestamp: i64) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let base = if slug.is_empty() { "chat" } else { slug };
    format!("{base}-{timestamp}.{}", format.extension())
}
