//! Deterministic `wiremock` contract tests for M10 `/v1/embeddings` and `/v1/rerank`
//! across `LemonadeProvider` and `OpenAiCompatibleProvider`.

use kestrel_core::domain::{ModelId, ProviderConfig, ProviderId, ProviderKind};
use kestrel_core::ports::provider::AiProvider;
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn lemonade_and_openai_compatible_call_embeddings_and_rerank_endpoints() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "index": 1, "embedding": [0.0, 1.0] },
                { "index": 0, "embedding": [1.0, 0.0] }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/rerank"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                { "index": 1, "relevance_score": 0.94 },
                { "index": 0, "relevance_score": 0.22 }
            ]
        })))
        .mount(&server)
        .await;

    let make_cfg = |id: &str, kind: ProviderKind| ProviderConfig {
        id: ProviderId::new(id),
        kind,
        display_name: id.into(),
        base_url: server.uri(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: true,
        custom_headers: Default::default(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    };

    let lemonade = LemonadeProvider::new(make_cfg("lem", ProviderKind::Lemonade), None).unwrap();
    let openai =
        OpenAiCompatibleProvider::new(make_cfg("oai", ProviderKind::OpenAiCompatible), None)
            .unwrap();

    let inputs = vec!["first doc".to_owned(), "second doc".to_owned()];
    let embed_model = ModelId::new("nomic-embed-text");
    let rerank_model = ModelId::new("bge-reranker-v2-m3");

    for provider in [&lemonade as &dyn AiProvider, &openai as &dyn AiProvider] {
        let vecs = provider
            .as_embedding_provider()
            .expect("EmbeddingProvider supported")
            .embed(&embed_model, &inputs, CancellationToken::new())
            .await
            .unwrap();
        // Sorted by `index` even when server returned index 1 before index 0!
        assert_eq!(vecs, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);

        let scores = provider
            .as_rerank_provider()
            .expect("RerankProvider supported")
            .rerank(
                &rerank_model,
                "query",
                &inputs,
                Some(2),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(scores.len(), 2);
        assert_eq!(scores[0].index, 1);
        assert!((scores[0].relevance_score - 0.94).abs() < 1e-4);
    }
}
