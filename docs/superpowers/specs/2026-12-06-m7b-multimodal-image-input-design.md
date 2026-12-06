# M7b Design Spec — Multimodal & Image Input

**Date:** 2026-12-06  
**Milestone:** `M7b` (second sequential sub-milestone of `M7 — Advanced Capabilities`)  
**Branch:** `feat/m7b-multimodal-image-input`

## 1. Goals & Non-Goals

### Goals
1. **Content-Addressed Blob Store (`blobs/<sha256>`):**
   - Pure-Rust `BlobStore` port in `kestrel-core` implemented by `LocalBlobStore` in `kestrel-storage`.
   - Validates image magic bytes (`image/png`, `image/jpeg`, `image/webp`, `image/gif`) and enforces a strict 16 MiB size cap per attachment (`MAX_IMAGE_ATTACHMENT_BYTES`).
   - Computes SHA-256 digest (`sha2`), deduplicates identical images, writes atomically to `<data_dir>/blobs/<sha256>` with `sync_all` + rename, and rejects path traversal on reads.
2. **SQLite Attachment Persistence (`attachments` table, zero schema bump):**
   - Uses the existing `attachments` table from `MIGRATION_V1_SQL` (`id, message_id, filename, mime_type, size_bytes, sha256, rel_path, created_at`) with `ON DELETE CASCADE` when a message or conversation is deleted.
   - Emits `ControlEvent::ConversationAttachments { conversation_id, attachments }` alongside `ConversationLoaded` and `MessagePersisted` so the UI displays attached image badges/previews on historical and active turns.
3. **Strict Capability Gating (`ModelCapabilities::supports_vision`):**
   - Both core (`runtime.rs`) and UI (`chat_view.rs`) gate image sending on resolved effective capabilities (`Provider -> Model -> ModelUserSettings override -> supports_vision == CapabilitySupport::Supported`).
   - Sending images to a model without `supports_vision == Supported` is rejected cleanly in core with an actionable error message pointing to `Models → Options` if the user wants to override capability detection for a remote model.
4. **OpenAI & Lemonade Multimodal Wire Encoding:**
   - Shared `openai_chat.rs` encodes text-only messages identically as `"content": "..."` (100% backward-compatible with all existing text-only servers & tests) and encodes messages containing `images` as OpenAI standard content parts:
     `[{"type": "text", "text": "..."}, {"type": "image_url", "image_url": {"url": "data:<mime>;base64,<b64>"}}]`.
5. **Native Zero-Bloat UI (`kestrel-ui` + `fastframe-ui` + `fastframe-icons`):**
   - Vision-gated attach control (`Icon::Image`) in the chat composer: disabled with clear tooltip when active model lacks `supports_vision == Supported`.
   - Supports **drag-and-drop image files** onto the window (`egui` `dropped_files` — works on Wayland/X11/macOS/Windows without GTK C-FFI!), **attach by file path** inline popover, and **staged attachment preview chips** with remove (`×`) button before sending.
   - Message bubbles display clean attached image metadata chips (`filename · size`) and inline PNG thumbnails when staged/cached.
   - Ephemeral chats carry `ChatMessage::images` in memory only — **zero writes to SQLite or `blobs/`**!

### Non-Goals (Deferred)
- Audio / video / PDF multimodal input
- Garbage-collection sweeps for unreferenced blobs on disk (safe follow-up task)
- Heavy native C-FFI file picker crates (`rfd`/`gtk-sys`)

## 2. Verification Criteria

1. `kestrel-core`: magic-byte MIME detection (`PNG`, `JPEG`, `WebP`, `GIF`, reject non-image & >16 MiB), vision capability gating (`Supported` vs `Unsupported`/`Unknown`), user override unlocking vision.
2. `kestrel-storage`: `LocalBlobStore` SHA-256 deduplication, atomic write, path traversal guard, SQLite `attachments` insert/list/cascade-delete.
3. `kestrel-providers`: contract tests verifying text-only messages still serialize `"content": "string"` while multimodal messages serialize OpenAI `content: [{type:"text"}, {type:"image_url", image_url:{url:"data:image/png;base64,..."}}]` for both `LemonadeProvider` and `OpenAiCompatibleProvider`.
4. `kestrel-ui`: vision gating (attach button disabled for text-only model, enabled for vision model), staging/removing image chips, drag-and-drop image staging, zero idle repaints, AccessKit labels.
5. `kestrel-desktop` E2E: attach PNG to vision-capable model -> persists to `blobs/<sha256>` + SQLite `attachments` -> outgoing HTTP payload contains exact `data:image/png;base64,...` -> reload conversation hydrates attachments -> delete conversation cascades `attachments` rows cleanly.
