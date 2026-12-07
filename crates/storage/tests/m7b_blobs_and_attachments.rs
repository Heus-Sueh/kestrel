use kestrel_core::domain::{
    AttachmentId, ConversationId, ConversationRecord, ImageAttachment, Message, MessageId,
    MessageRole, MessageStatus, SamplingParams,
};
use kestrel_core::ports::storage::{BlobStore, ConversationRepository};
use kestrel_storage::{LocalBlobStore, SqliteStore};
use tempfile::tempdir;

const SAMPLE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[tokio::test]
async fn local_blob_store_deduplicates_sha256_and_rejects_traversal() {
    let dir = tempdir().unwrap();
    let blobs_dir = dir.path().join("blobs");
    let store = LocalBlobStore::new(blobs_dir.clone());

    let first = store
        .store_image_bytes(SAMPLE_PNG.to_vec())
        .await
        .expect("store png");
    assert_eq!(first.mime_type, "image/png");
    assert_eq!(first.size_bytes, SAMPLE_PNG.len() as u64);
    assert_eq!(first.sha256.len(), 64);
    assert_eq!(first.rel_path, format!("blobs/{}", first.sha256));
    assert!(blobs_dir.join(&first.sha256).is_file());

    // Storing identical bytes deduplicates to the exact same file.
    let second = store
        .store_image_bytes(SAMPLE_PNG.to_vec())
        .await
        .expect("dedup png");
    assert_eq!(first, second);
    let entries: Vec<_> = std::fs::read_dir(&blobs_dir).unwrap().collect();
    assert_eq!(entries.len(), 1);

    // Round-trip read returns exact original bytes.
    let loaded = store.read_blob(&first.rel_path).await.expect("read blob");
    assert_eq!(loaded, SAMPLE_PNG);

    // Non-image bytes are rejected.
    assert!(
        store
            .store_image_bytes(b"not an image".to_vec())
            .await
            .is_err()
    );

    // Path traversal attempts are strictly rejected.
    for bad in [
        "../secret",
        "blobs/../../etc/passwd",
        "blobs/not-64-hex",
        "/etc/passwd",
        "blobs/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    ] {
        assert!(
            store.read_blob(bad).await.is_err(),
            "expected traversal path '{bad}' to be rejected"
        );
    }

    // Bounded external file read enforces max_bytes.
    let ext_file = dir.path().join("photo.png");
    std::fs::write(&ext_file, SAMPLE_PNG).unwrap();
    let ok_bytes = store.read_file_bounded(&ext_file, 1024).await.unwrap();
    assert_eq!(ok_bytes, SAMPLE_PNG);
    assert!(store.read_file_bounded(&ext_file, 10).await.is_err());

    // Document attachment storage & UTF-8 text extraction round-trip.
    let md_bytes = b"# Release Plan\n- Ship attachments\n".to_vec();
    let stored_doc = store
        .store_attachment_bytes("plan.md".into(), md_bytes.clone())
        .await
        .expect("store markdown doc");
    assert_eq!(stored_doc.mime_type, "text/markdown");
    let raw_doc = store.read_blob(&stored_doc.rel_path).await.unwrap();
    assert_eq!(raw_doc, md_bytes);
    let extracted = store
        .extract_document_text(stored_doc.mime_type, raw_doc)
        .await
        .expect("extract markdown text");
    assert_eq!(extracted, "# Release Plan\n- Ship attachments\n");
}

#[tokio::test]
async fn sqlite_attachments_round_trip_and_cascade_on_delete() {
    let dir = tempdir().unwrap();
    let db = SqliteStore::open(dir.path().join("kestrel.db")).expect("open sqlite");

    let cid = ConversationId::new_ulid();
    db.create_conversation(ConversationRecord {
        id: cid.clone(),
        title: "Vision Thread".into(),
        project_id: None,
        provider_id: None,
        model_id: None,
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 100,
        updated_at: 100,
    })
    .await
    .unwrap();

    let mid = MessageId::new_ulid();
    db.append_message(Message {
        id: mid.clone(),
        conversation_id: cid.clone(),
        parent_id: None,
        role: MessageRole::User,
        content: "Look at these".into(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 101,
        completed_at: Some(101),
    })
    .await
    .unwrap();

    let a1 = ImageAttachment {
        id: AttachmentId::new_ulid(),
        message_id: mid.clone(),
        filename: "first.png".into(),
        mime_type: "image/png".into(),
        size_bytes: 67,
        sha256: "a".repeat(64),
        rel_path: format!("blobs/{}", "a".repeat(64)),
        created_at: 101,
    };
    let a2 = ImageAttachment {
        id: AttachmentId::new_ulid(),
        message_id: mid.clone(),
        filename: "second.jpg".into(),
        mime_type: "image/jpeg".into(),
        size_bytes: 128,
        sha256: "b".repeat(64),
        rel_path: format!("blobs/{}", "b".repeat(64)),
        created_at: 101,
    };

    db.attach_images(vec![a1.clone(), a2.clone()])
        .await
        .expect("attach images");

    let listed = db.list_conversation_attachments(&cid).await.unwrap();
    assert_eq!(listed.get(&mid), Some(&vec![a1, a2]));

    // Deleting the conversation cascades and deletes attachment rows.
    db.delete_conversation(&cid).await.unwrap();
    let after_delete = db.list_conversation_attachments(&cid).await.unwrap();
    assert!(after_delete.is_empty());

    db.shutdown().await.unwrap();
}
