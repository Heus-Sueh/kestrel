use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use kestrel_core::domain::{ChatStreamEvent, FinishReason, TokenUsage};
use kestrel_core::error::ProviderError;
use kestrel_providers::http::{HttpTimeouts, ProviderHttpClient};
use kestrel_providers::security::validate_endpoint;
use kestrel_providers::sse::{ThinkTagSplitter, parse_openai_sse_stream};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn test_client(base_url: &str, api_prefix: &str, api_key: Option<&str>) -> ProviderHttpClient {
    let endpoint = validate_endpoint(base_url, api_prefix).expect("valid test endpoint");
    ProviderHttpClient::new(
        endpoint,
        api_key.map(str::to_owned),
        false,
        BTreeMap::new(),
        Duration::from_secs(2),
    )
    .expect("client construction should succeed")
}

async fn spawn_chunked_sse_server(
    chunks: Vec<(&'static str, Duration)>,
    hold_open_after: Option<Duration>,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback TCP listener");
    let addr = listener.local_addr().expect("listener local addr");

    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut req_buf = [0u8; 4096];
            let _ = socket.read(&mut req_buf).await;

            let headers = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Cache-Control: no-cache\r\n",
                "Transfer-Encoding: chunked\r\n",
                "Connection: close\r\n",
                "\r\n",
            );
            if socket.write_all(headers.as_bytes()).await.is_err() {
                return;
            }
            let _ = socket.flush().await;

            for (chunk, delay) in chunks {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let frame = format!("{:x}\r\n{}\r\n", chunk.len(), chunk);
                if socket.write_all(frame.as_bytes()).await.is_err() {
                    return;
                }
                if socket.flush().await.is_err() {
                    return;
                }
            }

            if let Some(hold) = hold_open_after {
                tokio::time::sleep(hold).await;
            }

            let _ = socket.write_all(b"0\r\n\r\n").await;
            let _ = socket.flush().await;
        }
    });

    addr
}

#[tokio::test]
async fn sse_parser_handles_fragmented_chunks_and_cross_chunk_think_tags() {
    let sse_chunks = vec![
        ("da", Duration::ZERO),
        (
            "ta: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"<thi\"},\"finish_reason\":null}]}\n\n",
            Duration::from_millis(5),
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"nk>pl\"},\"finish_reason\":null}]}\n\n",
            Duration::from_millis(5),
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"an</th\"},\"finish_reason\":null}]}\n\n",
            Duration::from_millis(5),
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"ink>Hello \"},\"finish_reason\":null}]}\n\n",
            Duration::from_millis(5),
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}]}\n\n",
            Duration::from_millis(5),
        ),
        (
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17}}\n\n",
            Duration::from_millis(5),
        ),
        ("data: [DONE]\n\n", Duration::from_millis(5)),
    ];

    let addr = spawn_chunked_sse_server(sse_chunks, None).await;
    let client = test_client(&format!("http://{addr}"), "/v1", None);
    let url = client.build_url("chat/completions");

    let mut stream = client
        .post_sse_stream(
            url,
            &json!({"model": "test", "stream": true}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .expect("SSE stream should open");

    let mut reasoning = String::new();
    let mut content = String::new();
    let mut usage = None;
    let mut finished = None;

    while let Some(item) = stream.next().await {
        match item.expect("stream event should succeed") {
            ChatStreamEvent::ReasoningDelta(text) => reasoning.push_str(&text),
            ChatStreamEvent::ContentDelta(text) => content.push_str(&text),
            ChatStreamEvent::Usage(u) => usage = Some(u),
            ChatStreamEvent::Finished { finish_reason } => finished = Some(finish_reason),
            ChatStreamEvent::ToolCallDelta { .. } => {}
        }
    }

    assert_eq!(reasoning, "plan");
    assert_eq!(content, "Hello world");
    assert_eq!(
        usage,
        Some(TokenUsage {
            prompt_tokens: Some(12),
            completion_tokens: Some(5),
            total_tokens: Some(17),
            tokens_per_second: None,
        })
    );
    assert_eq!(finished, Some(FinishReason::Stop));
}

#[tokio::test]
async fn sse_parser_handles_reasoning_content_field_and_cancellation() {
    let sse_chunks = vec![
        (
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step 1 \"},\"finish_reason\":null}]}\n\n",
            Duration::ZERO,
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"step 2\"},\"finish_reason\":null}]}\n\n",
            Duration::from_millis(5),
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"Answer\"},\"finish_reason\":null}]}\n\n",
            Duration::from_millis(5),
        ),
    ];

    let addr = spawn_chunked_sse_server(sse_chunks, Some(Duration::from_secs(10))).await;
    let client = test_client(&format!("http://{addr}"), "/v1", None);
    let url = client.build_url("chat/completions");
    let cancel = CancellationToken::new();

    let mut stream = client
        .post_sse_stream(
            url,
            &json!({"model": "test", "stream": true}),
            Duration::from_secs(5),
            cancel.clone(),
        )
        .await
        .expect("SSE stream should open");

    let first = stream.next().await.unwrap().unwrap();
    let second = stream.next().await.unwrap().unwrap();
    let third = stream.next().await.unwrap().unwrap();
    assert_eq!(first, ChatStreamEvent::ReasoningDelta("step 1 ".into()));
    assert_eq!(second, ChatStreamEvent::ReasoningDelta("step 2".into()));
    assert_eq!(third, ChatStreamEvent::ContentDelta("Answer".into()));

    let started = Instant::now();
    cancel.cancel();
    let fourth = stream.next().await.expect("should yield Cancelled error");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "cancellation took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(fourth, Err(ProviderError::Cancelled));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn sse_parser_flushes_partial_think_tag_on_finish_and_enforces_idle_timeout() {
    let flush_chunks = vec![
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello <thi\"},\"finish_reason\":\"stop\"}]}\n\n",
            Duration::ZERO,
        ),
        ("data: [DONE]\n\n", Duration::ZERO),
    ];
    let flush_addr = spawn_chunked_sse_server(flush_chunks, None).await;
    let flush_client = test_client(&format!("http://{flush_addr}"), "/v1", None);
    let mut flush_stream = flush_client
        .post_sse_stream(
            flush_client.build_url("chat/completions"),
            &json!({"stream": true}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Also pin parse_openai_sse_stream direct signature on a reqwest::Response.
    let direct_addr = spawn_chunked_sse_server(
        vec![
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
                Duration::ZERO,
            ),
            ("data: [DONE]\n\n", Duration::ZERO),
        ],
        None,
    )
    .await;
    let raw_resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{direct_addr}/v1/chat/completions"))
        .send()
        .await
        .unwrap();
    let mut direct_stream =
        parse_openai_sse_stream(raw_resp, Duration::from_secs(2), CancellationToken::new());
    assert_eq!(
        direct_stream.next().await.unwrap().unwrap(),
        ChatStreamEvent::ContentDelta("hi".into())
    );
    assert_eq!(
        direct_stream.next().await.unwrap().unwrap(),
        ChatStreamEvent::Finished {
            finish_reason: FinishReason::Stop
        }
    );
    assert!(direct_stream.next().await.is_none());

    let mut collected = String::new();
    let mut finish = None;
    while let Some(ev) = flush_stream.next().await {
        match ev.unwrap() {
            ChatStreamEvent::ContentDelta(t) => collected.push_str(&t),
            ChatStreamEvent::Finished { finish_reason } => finish = Some(finish_reason),
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(collected, "Hello <thi");
    assert_eq!(finish, Some(FinishReason::Stop));

    let stall_chunks = vec![(
        "data: {\"choices\":[{\"delta\":{\"content\":\"first\"},\"finish_reason\":null}]}\n\n",
        Duration::ZERO,
    )];
    let stall_addr = spawn_chunked_sse_server(stall_chunks, Some(Duration::from_secs(5))).await;
    let stall_client = test_client(&format!("http://{stall_addr}"), "/v1", None);
    let mut stall_stream = stall_client
        .post_sse_stream(
            stall_client.build_url("chat/completions"),
            &json!({"stream": true}),
            Duration::from_millis(80),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(
        stall_stream.next().await.unwrap().unwrap(),
        ChatStreamEvent::ContentDelta("first".into())
    );
    let err = stall_stream.next().await.unwrap().unwrap_err();
    assert!(
        matches!(err, ProviderError::Timeout { .. }),
        "expected Timeout on stalled stream, got {err:?}"
    );
}

#[test]
fn think_tag_splitter_handles_false_prefixes_and_overlapping_open_tags() {
    let mut splitter = ThinkTagSplitter::new();
    let mut events = Vec::new();
    events.extend(splitter.push("2 < 3 and <this> "));
    events.extend(splitter.push("<th<think>secret </that>"));
    events.extend(splitter.push("still</th"));
    events.extend(splitter.push("ink>done<th"));
    events.extend(splitter.finish());

    let mut reasoning = String::new();
    let mut content = String::new();
    for ev in events {
        match ev {
            ChatStreamEvent::ReasoningDelta(s) => reasoning.push_str(&s),
            ChatStreamEvent::ContentDelta(s) => content.push_str(&s),
            other => panic!("unexpected event {other:?}"),
        }
    }

    assert_eq!(reasoning, "secret </that>still");
    assert_eq!(content, "2 < 3 and <this> <thdone<th");
}

#[tokio::test]
async fn http_error_mapping_classifies_auth_oom_context_rate_limit_and_timeout() {
    let server = MockServer::start().await;
    let client = test_client(&server.uri(), "/v1", Some("sk-secret-value"));

    Mock::given(method("GET"))
        .and(path("/v1/auth-401"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let err = client
        .get_json::<serde_json::Value>(
            client.build_url("auth-401"),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, ProviderError::Unauthorized { status: 401 });

    Mock::given(method("GET"))
        .and(path("/v1/auth-403"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let err = client
        .get_json::<serde_json::Value>(
            client.build_url("auth-403"),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, ProviderError::Unauthorized { status: 403 });

    Mock::given(method("POST"))
        .and(path("/v1/not-found"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": { "message": "model 'qwen3-8b' not found" }
        })))
        .mount(&server)
        .await;
    let err = client
        .post_json::<_, serde_json::Value>(
            client.build_url("not-found"),
            &json!({}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::ModelNotFound { .. }),
        "expected ModelNotFound, got {err:?}"
    );

    Mock::given(method("POST"))
        .and(path("/v1/rate-limited"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "5"))
        .mount(&server)
        .await;
    let err = client
        .post_json::<_, serde_json::Value>(
            client.build_url("rate-limited"),
            &json!({}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ProviderError::RateLimited {
            retry_after_secs: Some(5)
        }
    );

    Mock::given(method("POST"))
        .and(path("/v1/context-limit"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": { "message": "This model's maximum context length exceeded: 4096 tokens" }
        })))
        .mount(&server)
        .await;
    let err = client
        .post_json::<_, serde_json::Value>(
            client.build_url("context-limit"),
            &json!({}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::ContextLimitExceeded { .. }),
        "expected ContextLimitExceeded, got {err:?}"
    );

    Mock::given(method("POST"))
        .and(path("/v1/oom"))
        .respond_with(ResponseTemplate::new(500).set_body_string("CUDA out of memory"))
        .mount(&server)
        .await;
    let err = client
        .post_json::<_, serde_json::Value>(
            client.build_url("oom"),
            &json!({}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::OutOfMemory { .. }),
        "expected OutOfMemory, got {err:?}"
    );

    Mock::given(method("GET"))
        .and(path("/v1/slow"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(400)))
        .mount(&server)
        .await;
    let err = client
        .get_json::<serde_json::Value>(
            client.build_url("slow"),
            Duration::from_millis(60),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );

    Mock::given(method("GET"))
        .and(path("/v1/bad-gateway"))
        .respond_with(ResponseTemplate::new(502).set_body_string("upstream error"))
        .mount(&server)
        .await;
    let err = client
        .get_json::<serde_json::Value>(
            client.build_url("bad-gateway"),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            ProviderError::ProtocolError {
                status: Some(502),
                ..
            }
        ),
        "expected ProtocolError(502), got {err:?}"
    );

    // Closed TCP port should map to Unreachable
    let unused_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unused_addr = unused_listener.local_addr().unwrap();
    drop(unused_listener);
    let dead_client = test_client(&format!("http://{unused_addr}"), "/v1", None);
    let err = dead_client
        .get_json::<serde_json::Value>(
            dead_client.build_url("health"),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Unreachable { .. }),
        "expected Unreachable, got {err:?}"
    );
}

#[tokio::test]
async fn http_client_builds_query_urls_sends_headers_and_redacts_secrets_from_debug() {
    let timeouts = HttpTimeouts::default();
    assert!(timeouts.connect > Duration::ZERO);
    assert!(timeouts.request > Duration::ZERO);
    assert!(timeouts.stream_idle > Duration::ZERO);

    let remote_http = validate_endpoint("http://api.example.com", "/v1").unwrap();
    let blocked = ProviderHttpClient::new(
        remote_http.clone(),
        Some("sk-super-secret".into()),
        false,
        BTreeMap::new(),
        Duration::from_secs(2),
    );
    assert!(matches!(
        blocked,
        Err(ProviderError::InsecureEndpointBlocked { .. })
    ));

    let server = MockServer::start().await;
    let endpoint = validate_endpoint(&format!("{}/proxy", server.uri()), "/api/v1").unwrap();
    let mut headers = BTreeMap::new();
    headers.insert("X-Custom-Header".into(), "custom-value".into());

    let client = ProviderHttpClient::new(
        endpoint,
        Some("sk-super-secret".into()),
        false,
        headers,
        Duration::from_secs(2),
    )
    .unwrap();

    let debug_str = format!("{client:?}");
    assert!(
        !debug_str.contains("sk-super-secret"),
        "Debug output leaked API key: {debug_str}"
    );

    let url = client.build_url_with_query("models", &[("show_all", "true")]);
    assert_eq!(
        url.as_str(),
        format!("{}/proxy/api/v1/models?show_all=true", server.uri())
    );

    Mock::given(method("GET"))
        .and(path("/proxy/api/v1/models"))
        .and(query_param("show_all", "true"))
        .and(header("authorization", "Bearer sk-super-secret"))
        .and(header("x-custom-header", "custom-value"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
        .mount(&server)
        .await;

    let res: serde_json::Value = client
        .get_json(url, Duration::from_secs(2), CancellationToken::new())
        .await
        .expect("GET with query and headers should succeed");
    assert_eq!(res, json!({"data": []}));

    // Sensitive custom headers must also be redacted in Debug and blocked over insecure remote HTTP.
    let mut sensitive_headers = BTreeMap::new();
    sensitive_headers.insert("X-Api-Key".into(), "secret-header-value".into());
    let blocked_header = ProviderHttpClient::new(
        remote_http.clone(),
        None,
        false,
        sensitive_headers.clone(),
        Duration::from_secs(2),
    );
    assert!(matches!(
        blocked_header,
        Err(ProviderError::InsecureEndpointBlocked { .. })
    ));

    let allowed_insecure = ProviderHttpClient::new(
        remote_http,
        Some("sk-super-secret".into()),
        true,
        sensitive_headers,
        Duration::from_secs(2),
    )
    .expect("allow_insecure_http=true should allow credentials");
    let insecure_debug = format!("{allowed_insecure:?}");
    assert!(
        !insecure_debug.contains("sk-super-secret")
            && !insecure_debug.contains("secret-header-value"),
        "Debug leaked credential: {insecure_debug}"
    );
}

#[tokio::test]
async fn sse_parser_handles_split_utf8_finish_reasons_timings_and_error_frames() {
    // 1. Multi-byte UTF-8 ("你好🚀") split across TCP chunks + llama.cpp timings + finish_reason::Length.
    let raw_payload = "data: {\"choices\":[{\"delta\":{\"content\":\"你好🚀\"},\"finish_reason\":\"length\"}],\"timings\":{\"predicted_per_second\":42.5}}\n\ndata: [DONE]\n\n";
    let split_at = raw_payload.find("🚀").unwrap() + 2; // intentionally split inside 4-byte UTF-8 sequence
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let part1 = raw_payload.as_bytes()[..split_at].to_vec();
    let part2 = raw_payload.as_bytes()[split_at..].to_vec();

    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut req_buf = [0u8; 4096];
            let _ = socket.read(&mut req_buf).await;
            let headers =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(headers.as_bytes()).await;
            let _ = socket.write_all(&part1).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = socket.write_all(&part2).await;
            let _ = socket.flush().await;
        }
    });

    let client = test_client(&format!("http://{addr}"), "/v1", None);
    let mut stream = client
        .post_sse_stream(
            client.build_url("chat/completions"),
            &json!({"stream": true}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let mut content = String::new();
    let mut usage = None;
    let mut finish = None;
    while let Some(ev) = stream.next().await {
        match ev.unwrap() {
            ChatStreamEvent::ContentDelta(t) => content.push_str(&t),
            ChatStreamEvent::Usage(u) => usage = Some(u),
            ChatStreamEvent::Finished { finish_reason } => finish = Some(finish_reason),
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(content, "你好🚀");
    assert_eq!(
        usage,
        Some(TokenUsage {
            prompt_tokens: None,
            completion_tokens: None,
            total_tokens: None,
            tokens_per_second: Some(42.5),
        })
    );
    assert_eq!(finish, Some(FinishReason::Length));

    // 2. Truncated SSE stream without [DONE] or finish_reason yields ProtocolError.
    let truncated_addr = spawn_chunked_sse_server(
        vec![(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n",
            Duration::ZERO,
        )],
        None,
    )
    .await;
    let trunc_client = test_client(&format!("http://{truncated_addr}"), "/v1", None);
    let mut trunc_stream = trunc_client
        .post_sse_stream(
            trunc_client.build_url("chat/completions"),
            &json!({"stream": true}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        trunc_stream.next().await.unwrap().unwrap(),
        ChatStreamEvent::ContentDelta("partial".into())
    );
    assert!(matches!(
        trunc_stream.next().await.unwrap(),
        Err(ProviderError::ProtocolError { status: None, .. })
    ));

    // 3. Mid-stream SSE JSON error object classifies context limit / OOM accurately.
    let err_addr = spawn_chunked_sse_server(
        vec![(
            "data: {\"error\":{\"message\":\"context length exceeded\"}}\n\n",
            Duration::ZERO,
        )],
        None,
    )
    .await;
    let err_client = test_client(&format!("http://{err_addr}"), "/v1", None);
    let mut err_stream = err_client
        .post_sse_stream(
            err_client.build_url("chat/completions"),
            &json!({"stream": true}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(
        err_stream.next().await.unwrap(),
        Err(ProviderError::ContextLimitExceeded { .. })
    ));
}

#[tokio::test]
async fn http_edge_cases_cover_empty_404_missing_retry_after_oom_word_boundary_and_cancel() {
    let server = MockServer::start().await;
    let client = test_client(&server.uri(), "/v1", None);

    Mock::given(method("GET"))
        .and(path("/v1/empty-404"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let err = client
        .get_json::<serde_json::Value>(
            client.build_url("empty-404"),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ProviderError::ModelNotFound {
            model: "unknown".into()
        }
    );

    Mock::given(method("POST"))
        .and(path("/v1/rate-limit-no-header"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let Err(err) = client
        .post_sse_stream(
            client.build_url("rate-limit-no-header"),
            &json!({"stream": true}),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
    else {
        panic!("expected RateLimited error");
    };
    assert_eq!(
        err,
        ProviderError::RateLimited {
            retry_after_secs: None
        }
    );

    // "room" must NOT false-positive as OOM.
    Mock::given(method("GET"))
        .and(path("/v1/room-error"))
        .respond_with(ResponseTemplate::new(500).set_body_string("server room thermal limit"))
        .mount(&server)
        .await;
    let err = client
        .get_json::<serde_json::Value>(
            client.build_url("room-error"),
            Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ProviderError::ProtocolError {
            status: Some(500),
            ..
        }
    ));

    // Pre-cancelled token returns Cancelled immediately.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = client
        .get_json::<serde_json::Value>(
            client.build_url("room-error"),
            Duration::from_secs(2),
            cancel,
        )
        .await
        .unwrap_err();
    assert_eq!(err, ProviderError::Cancelled);
}
