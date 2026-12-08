//! M10.5 Managed Local Runtime Supervisor integration tests (`ManagedLemonadeRuntime`):
//! 1. Adopts an already-running healthy local server (`AdoptedExternal`) without spawning duplicates.
//! 2. Spawns, health-checks, restarts, and cleanly terminates a managed child server (`RunningManaged`).
//! 3. Reports `NotInstalled` cleanly when no binary is available.
//! 4. Detects host RAM and recommended backend without external FFI.

use std::fs;
use std::net::TcpListener;
use std::time::Duration;

use kestrel_core::domain::RuntimeLifecycleState;
use kestrel_core::ports::provider::ManagedRuntimeController;
use kestrel_providers::{ManagedLemonadeRuntime, ManagedRuntimeConfig, detect_host_hardware_sync};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn managed_runtime_adopts_existing_healthy_server_without_spawning_duplicate() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    let cfg = ManagedRuntimeConfig {
        endpoint_url: server.uri(),
        api_prefix: "/v1".into(),
        runtime_dir: tmp.path().to_path_buf(),
        binary_override: Some(tmp.path().join("nonexistent-binary")),
        extra_args: Vec::new(),
        readiness_timeout: Duration::from_secs(3),
    };
    let manager = ManagedLemonadeRuntime::new(cfg);

    let status = manager.ensure_started(CancellationToken::new()).await;
    assert_eq!(status.state, RuntimeLifecycleState::AdoptedExternal);
    assert!(status.state.is_ready());

    // Shutdown must NOT disturb the externally owned server.
    manager.shutdown().await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = http
        .get(format!("{}/v1/health", server.uri()))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
}

#[tokio::test]
async fn managed_runtime_spawns_supervises_restarts_and_cleans_up_child_server() {
    // Allocate a guaranteed free ephemeral localhost port.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("mock_lemond.py");
    fs::write(
        &script,
        r#"import sys
from http.server import HTTPServer, BaseHTTPRequestHandler
port = int(sys.argv[1])
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/v1/health':
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.end_headers()
            self.wfile.write(b'{"status":"ok"}')
        else:
            self.send_response(404)
            self.end_headers()
    def log_message(self, *args):
        pass
HTTPServer(('127.0.0.1', port), H).serve_forever()
"#,
    )
    .unwrap();

    let python = which_python3().expect("python3 available on Linux test host");
    let cfg = ManagedRuntimeConfig {
        endpoint_url: format!("http://127.0.0.1:{port}"),
        api_prefix: "/v1".into(),
        runtime_dir: tmp.path().to_path_buf(),
        binary_override: Some(python),
        extra_args: vec![script.to_string_lossy().into_owned(), port.to_string()],
        readiness_timeout: Duration::from_secs(6),
    };
    let manager = ManagedLemonadeRuntime::new(cfg);

    // 1. Spawns child and waits for `/v1/health` readiness.
    let started = manager.ensure_started(CancellationToken::new()).await;
    assert_eq!(
        started.state,
        RuntimeLifecycleState::RunningManaged,
        "unexpected status: {started:?}"
    );
    assert!(started.state.is_ready());

    // 2. Restart cleanly replaces the managed child process.
    let restarted = manager.restart(CancellationToken::new()).await;
    assert_eq!(restarted.state, RuntimeLifecycleState::RunningManaged);

    // 3. Shutdown terminates the managed child process so port is freed.
    manager.shutdown().await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let probe = http
        .get(format!("http://127.0.0.1:{port}/v1/health"))
        .send()
        .await;
    assert!(
        probe.is_err(),
        "managed child runtime must be terminated cleanly on shutdown"
    );
}

#[tokio::test]
async fn managed_runtime_reports_not_installed_and_detects_hardware() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let tmp = tempfile::tempdir().unwrap();
    let cfg = ManagedRuntimeConfig {
        endpoint_url: format!("http://127.0.0.1:{port}"),
        api_prefix: "/v1".into(),
        runtime_dir: tmp.path().to_path_buf(),
        binary_override: Some(tmp.path().join("definitely-missing-lemond")),
        extra_args: Vec::new(),
        readiness_timeout: Duration::from_secs(2),
    };
    let manager = ManagedLemonadeRuntime::new(cfg);
    let status = manager.ensure_started(CancellationToken::new()).await;
    assert_eq!(status.state, RuntimeLifecycleState::NotInstalled);
    assert!(status.can_restart);

    let hw = detect_host_hardware_sync();
    assert!(hw.total_ram_gib > 0.0);
    assert!(!hw.recommended_backend.is_empty());
}

fn which_python3() -> Option<std::path::PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let p = dir.join("python3");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}
