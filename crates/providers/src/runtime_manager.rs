//! Zero-configuration local inference runtime lifecycle supervisor (`M10.5`).
//!
//! Manages the local inference server (`lemond` / `lemonade-server` bundled under
//! `<data_dir>/runtime/` or installed in `PATH`) transparently:
//! - Adopts an already-running healthy local instance (`AdoptedExternal`) without duplication.
//! - Spawns and supervises a managed child process (`RunningManaged`) when absent.
//! - Provides 1-click restart recovery and guaranteed managed child cleanup on shutdown
//!   (never killing externally owned servers).
//! - Performs lightweight pure-Rust host hardware detection for backend & starter-model sizing.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use kestrel_core::domain::{HostHardwareProfile, ManagedRuntimeStatus, RuntimeLifecycleState};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::ManagedRuntimeController;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const UNLOAD_REQUEST_TIMEOUT: Duration = Duration::from_millis(1200);
const GRACEFUL_TERM_TIMEOUT: Duration = Duration::from_millis(1500);
const DROP_TERM_TIMEOUT: Duration = Duration::from_millis(1000);
const READINESS_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Configuration governing how [`ManagedLemonadeRuntime`] discovers and supervises the local engine.
#[derive(Debug, Clone)]
pub struct ManagedRuntimeConfig {
    pub endpoint_url: String,
    pub api_prefix: String,
    pub runtime_dir: PathBuf,
    pub binary_override: Option<PathBuf>,
    pub extra_args: Vec<String>,
    pub readiness_timeout: Duration,
}

impl ManagedRuntimeConfig {
    /// Standard local Lemonade configuration rooted under `<data_dir>/runtime`.
    #[must_use]
    pub fn default_for_runtime_dir(runtime_dir: PathBuf) -> Self {
        Self {
            endpoint_url: "http://127.0.0.1:13305".to_owned(),
            api_prefix: "/v1".to_owned(),
            runtime_dir,
            binary_override: None,
            extra_args: Vec::new(),
            readiness_timeout: Duration::from_secs(15),
        }
    }

    fn health_url(&self) -> String {
        let base = self.endpoint_url.trim_end_matches('/');
        let prefix = self.api_prefix.trim_end_matches('/');
        format!("{base}{prefix}/health")
    }

    fn unload_url(&self) -> String {
        let base = self.endpoint_url.trim_end_matches('/');
        let prefix = self.api_prefix.trim_end_matches('/');
        format!("{base}{prefix}/unload")
    }

    fn port(&self) -> u16 {
        url::Url::parse(&self.endpoint_url)
            .ok()
            .and_then(|u| u.port_or_known_default())
            .unwrap_or(13305)
    }
}

struct ManagedChildGuard {
    child: Option<Child>,
    binary_path: Option<PathBuf>,
}

impl Drop for ManagedChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            terminate_process_tree_sync(&mut child, DROP_TERM_TIMEOUT);
        }
    }
}

/// Internally supervised local inference runtime implementing [`ManagedRuntimeController`].
pub struct ManagedLemonadeRuntime {
    config: ManagedRuntimeConfig,
    http: reqwest::Client,
    status: StdMutex<ManagedRuntimeStatus>,
    lifecycle_lock: AsyncMutex<ManagedChildGuard>,
}

impl ManagedLemonadeRuntime {
    /// Creates a new supervisor targeting `config`. Does not spawn any process until `ensure_started`.
    #[must_use]
    pub fn new(config: ManagedRuntimeConfig) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(HEALTH_PROBE_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let initial = ManagedRuntimeStatus {
            state: RuntimeLifecycleState::Starting,
            endpoint_url: config.endpoint_url.clone(),
            backend: detect_host_hardware_sync().recommended_backend,
            binary_path: None,
            message: "Preparing local AI engine…".to_owned(),
            can_restart: true,
        };
        Self {
            config,
            http,
            status: StdMutex::new(initial),
            lifecycle_lock: AsyncMutex::new(ManagedChildGuard {
                child: None,
                binary_path: None,
            }),
        }
    }

    fn set_status(&self, next: ManagedRuntimeStatus) -> ManagedRuntimeStatus {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = next.clone();
        next
    }

    async fn is_endpoint_healthy(&self, cancel: &CancellationToken) -> bool {
        let url = self.config.health_url();
        tokio::select! {
            biased;
            () = cancel.cancelled() => false,
            res = self.http.get(&url).send() => {
                matches!(res, Ok(resp) if resp.status().is_success())
            }
        }
    }

    async fn stop_child_gracefully(&self, child: &mut Child) {
        let pid = child.id();
        let mut descendants = collect_descendant_pids(pid);

        // 1. Best-effort HTTP /unload so Lemonade cleanly shuts down child llama-server
        //    processes and releases GPU VRAM before exiting.
        let _ = self
            .http
            .post(self.config.unload_url())
            .json(&serde_json::json!({}))
            .timeout(UNLOAD_REQUEST_TIMEOUT)
            .send()
            .await;

        for dpid in collect_descendant_pids(pid) {
            if !descendants.contains(&dpid) {
                descendants.push(dpid);
            }
        }

        // 2. Ask the managed server to exit gracefully via SIGTERM (instead of immediate SIGKILL,
        //    which prevents lemond from reaping its child llama-server processes).
        send_signal_unix(pid, "-TERM");
        let deadline = Instant::now() + GRACEFUL_TERM_TIMEOUT;
        let mut exited = false;
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                exited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        if !exited {
            for dpid in collect_descendant_pids(pid) {
                if !descendants.contains(&dpid) {
                    descendants.push(dpid);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }

        // 3. Reap any surviving descendant processes spawned by our managed server (e.g. a busy
        //    llama-server that outlived lemond) so GPU VRAM is never leaked across restarts.
        reap_surviving_descendants_async(&descendants).await;
    }

    async fn start_locked(
        &self,
        guard: &mut ManagedChildGuard,
        cancel: CancellationToken,
    ) -> ManagedRuntimeStatus {
        let hw = detect_host_hardware_sync();

        // 1. If we already own a running child and the endpoint is healthy, keep it.
        if let Some(child) = guard.child.as_mut() {
            let still_alive = matches!(child.try_wait(), Ok(None));
            if still_alive && self.is_endpoint_healthy(&cancel).await {
                return self.set_status(ManagedRuntimeStatus {
                    state: RuntimeLifecycleState::RunningManaged,
                    endpoint_url: self.config.endpoint_url.clone(),
                    backend: hw.recommended_backend,
                    binary_path: guard.binary_path.as_ref().map(|p| p.display().to_string()),
                    message: "Local AI engine is running.".to_owned(),
                    can_restart: true,
                });
            }
            // Gracefully reap dead or unhealthy child and any descendants before restarting.
            if let Some(mut stale) = guard.child.take() {
                self.stop_child_gracefully(&mut stale).await;
            }
        }

        // 2. If an external healthy server is already listening on our endpoint, adopt it cleanly
        //    without ever spawning a duplicate process.
        if self.is_endpoint_healthy(&cancel).await {
            return self.set_status(ManagedRuntimeStatus {
                state: RuntimeLifecycleState::AdoptedExternal,
                endpoint_url: self.config.endpoint_url.clone(),
                backend: hw.recommended_backend,
                binary_path: None,
                message: "Connected to your running local AI engine.".to_owned(),
                can_restart: true,
            });
        }

        // 3. Locate managed or installed runtime binary.
        let Some(binary) = discover_runtime_binary(&self.config) else {
            return self.set_status(ManagedRuntimeStatus {
                state: RuntimeLifecycleState::NotInstalled,
                endpoint_url: self.config.endpoint_url.clone(),
                backend: hw.recommended_backend,
                binary_path: None,
                message: "Local AI engine not installed yet. Place Lemonade in Kestrel's runtime folder or install lemonade-server, then click Retry.".to_owned(),
                can_restart: true,
            });
        };

        self.set_status(ManagedRuntimeStatus {
            state: RuntimeLifecycleState::Starting,
            endpoint_url: self.config.endpoint_url.clone(),
            backend: hw.recommended_backend.clone(),
            binary_path: Some(binary.display().to_string()),
            message: "Starting local AI engine…".to_owned(),
            can_restart: false,
        });

        let mut cmd = Command::new(&binary);
        if self.config.binary_override.is_some() {
            cmd.args(&self.config.extra_args);
        } else {
            let port_str = self.config.port().to_string();
            let fname = binary
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if fname.contains("lemonade-server") {
                cmd.args(["serve", "--port", &port_str]);
            } else {
                cmd.args(["--port", &port_str]);
            }
            cmd.args(&self.config.extra_args);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                return self.set_status(ManagedRuntimeStatus {
                    state: RuntimeLifecycleState::Error,
                    endpoint_url: self.config.endpoint_url.clone(),
                    backend: hw.recommended_backend,
                    binary_path: Some(binary.display().to_string()),
                    message: format!("Could not start local AI engine: {err}"),
                    can_restart: true,
                });
            }
        };

        // 4. Poll readiness until healthy, exited, cancelled, or timed out.
        let deadline = Instant::now() + self.config.readiness_timeout;
        loop {
            if cancel.is_cancelled() {
                self.stop_child_gracefully(&mut child).await;
                return self.set_status(ManagedRuntimeStatus {
                    state: RuntimeLifecycleState::Error,
                    endpoint_url: self.config.endpoint_url.clone(),
                    backend: hw.recommended_backend,
                    binary_path: Some(binary.display().to_string()),
                    message: "Local AI engine startup was cancelled.".to_owned(),
                    can_restart: true,
                });
            }

            if self.is_endpoint_healthy(&cancel).await {
                guard.child = Some(child);
                guard.binary_path = Some(binary.clone());
                return self.set_status(ManagedRuntimeStatus {
                    state: RuntimeLifecycleState::RunningManaged,
                    endpoint_url: self.config.endpoint_url.clone(),
                    backend: hw.recommended_backend,
                    binary_path: Some(binary.display().to_string()),
                    message: "Local AI engine ready.".to_owned(),
                    can_restart: true,
                });
            }

            if let Ok(Some(exit)) = child.try_wait() {
                return self.set_status(ManagedRuntimeStatus {
                    state: RuntimeLifecycleState::Error,
                    endpoint_url: self.config.endpoint_url.clone(),
                    backend: hw.recommended_backend,
                    binary_path: Some(binary.display().to_string()),
                    message: format!(
                        "Local AI engine stopped unexpectedly (exit code {}). Click Restart to try again.",
                        exit.code().unwrap_or(-1)
                    ),
                    can_restart: true,
                });
            }

            if Instant::now() >= deadline {
                self.stop_child_gracefully(&mut child).await;
                return self.set_status(ManagedRuntimeStatus {
                    state: RuntimeLifecycleState::Error,
                    endpoint_url: self.config.endpoint_url.clone(),
                    backend: hw.recommended_backend,
                    binary_path: Some(binary.display().to_string()),
                    message: "Local AI engine took too long to start. Click Restart to try again."
                        .to_owned(),
                    can_restart: true,
                });
            }

            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                () = tokio::time::sleep(READINESS_POLL_INTERVAL) => {}
            }
        }
    }
}

impl ManagedRuntimeController for ManagedLemonadeRuntime {
    fn detect_hardware(&self) -> BoxFuture<'_, HostHardwareProfile> {
        Box::pin(async { detect_host_hardware_sync() })
    }

    fn status(&self) -> ManagedRuntimeStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn ensure_started(&self, cancel: CancellationToken) -> BoxFuture<'_, ManagedRuntimeStatus> {
        Box::pin(async move {
            let mut guard = self.lifecycle_lock.lock().await;
            self.start_locked(&mut guard, cancel).await
        })
    }

    fn restart(&self, cancel: CancellationToken) -> BoxFuture<'_, ManagedRuntimeStatus> {
        Box::pin(async move {
            let mut guard = self.lifecycle_lock.lock().await;
            if let Some(mut child) = guard.child.take() {
                self.stop_child_gracefully(&mut child).await;
            }
            self.set_status(ManagedRuntimeStatus {
                state: RuntimeLifecycleState::Restarting,
                endpoint_url: self.config.endpoint_url.clone(),
                backend: detect_host_hardware_sync().recommended_backend,
                binary_path: guard.binary_path.as_ref().map(|p| p.display().to_string()),
                message: "Restarting local AI engine…".to_owned(),
                can_restart: false,
            });
            self.start_locked(&mut guard, cancel).await
        })
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut guard = self.lifecycle_lock.lock().await;
            if let Some(mut child) = guard.child.take() {
                self.stop_child_gracefully(&mut child).await;
            }
        })
    }
}

fn terminate_process_tree_sync(child: &mut Child, grace: Duration) {
    let pid = child.id();
    let mut descendants = collect_descendant_pids(pid);
    send_signal_unix(pid, "-TERM");

    let deadline = Instant::now() + grace;
    let mut exited = false;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    if !exited {
        for dpid in collect_descendant_pids(pid) {
            if !descendants.contains(&dpid) {
                descendants.push(dpid);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    let alive: Vec<u32> = descendants
        .into_iter()
        .filter(|&dpid| is_pid_alive(dpid))
        .collect();
    if alive.is_empty() {
        return;
    }
    for &dpid in &alive {
        send_signal_unix(dpid, "-TERM");
    }
    let desc_deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < desc_deadline {
        if alive.iter().all(|&dpid| !is_pid_alive(dpid)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    for &dpid in &alive {
        if is_pid_alive(dpid) {
            send_signal_unix(dpid, "-KILL");
        }
    }
}

async fn reap_surviving_descendants_async(descendants: &[u32]) {
    if descendants.is_empty() {
        return;
    }
    // Brief grace in case lemond already signalled its children during exit.
    tokio::time::sleep(Duration::from_millis(80)).await;
    let alive: Vec<u32> = descendants
        .iter()
        .copied()
        .filter(|&dpid| is_pid_alive(dpid))
        .collect();
    if alive.is_empty() {
        return;
    }
    for &dpid in &alive {
        send_signal_unix(dpid, "-TERM");
    }
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        if alive.iter().all(|&dpid| !is_pid_alive(dpid)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    for &dpid in &alive {
        if is_pid_alive(dpid) {
            send_signal_unix(dpid, "-KILL");
        }
    }
}

#[cfg(unix)]
fn send_signal_unix(pid: u32, signal_flag: &str) {
    let _ = Command::new("kill")
        .args([signal_flag, &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn send_signal_unix(_pid: u32, _signal_flag: &str) {}

#[cfg(target_os = "linux")]
fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    let mut visited = Vec::new();
    let mut stack = vec![root_pid];
    while let Some(pid) = stack.pop() {
        let task_dir = format!("/proc/{pid}/task");
        let Ok(entries) = std::fs::read_dir(&task_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let children_path = entry.path().join("children");
            let Ok(raw) = std::fs::read_to_string(children_path) else {
                continue;
            };
            for tok in raw.split_whitespace() {
                if let Ok(child_pid) = tok.parse::<u32>()
                    && child_pid != root_pid
                    && !visited.contains(&child_pid)
                {
                    visited.push(child_pid);
                    stack.push(child_pid);
                }
            }
        }
    }
    visited
}

#[cfg(not(target_os = "linux"))]
fn collect_descendant_pids(_root_pid: u32) -> Vec<u32> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn is_pid_alive(pid: u32) -> bool {
    let stat_path = format!("/proc/{pid}/stat");
    let Ok(raw) = std::fs::read_to_string(stat_path) else {
        return false;
    };
    // Exclude zombie ('Z') processes waiting only for parent reap.
    if let Some(after_comm) = raw.rsplit_once(')') {
        let state = after_comm.1.split_whitespace().next().unwrap_or("");
        return state != "Z";
    }
    true
}

#[cfg(not(target_os = "linux"))]
fn is_pid_alive(_pid: u32) -> bool {
    false
}

/// Discovers a local runtime binary in priority order:
/// explicit override -> `<data_dir>/runtime/{lemond,lemonade-server}` -> `PATH`.
#[must_use]
pub fn discover_runtime_binary(config: &ManagedRuntimeConfig) -> Option<PathBuf> {
    if let Some(ref ov) = config.binary_override {
        return ov.is_file().then(|| ov.clone());
    }

    let names: &[&str] = if cfg!(windows) {
        &["lemond.exe", "lemonade-server.exe"]
    } else {
        &["lemond", "lemonade-server"]
    };

    for name in names {
        let bundled = config.runtime_dir.join(name);
        if bundled.is_file() {
            return Some(bundled);
        }
    }

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Lightweight, pure-Rust host hardware detector used for starter-model sizing and automatic
/// backend selection without external FFI or heavy dependencies.
#[must_use]
pub fn detect_host_hardware_sync() -> HostHardwareProfile {
    let total_ram_gib = detect_total_ram_gib().unwrap_or(8.0);
    let (gpu_name, recommended_backend) = detect_accelerator();
    HostHardwareProfile {
        total_ram_gib,
        gpu_name,
        vram_gib: None,
        recommended_backend,
    }
}

fn detect_total_ram_gib() -> Option<f32> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/meminfo").ok()?;
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some((kb as f32) / (1024.0 * 1024.0));
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn detect_accelerator() -> (Option<String>, String) {
    #[cfg(target_os = "macos")]
    {
        (Some("Apple Metal GPU".to_owned()), "metal".to_owned())
    }
    #[cfg(target_os = "linux")]
    {
        if Path::new("/dev/nvidia0").exists() {
            (Some("NVIDIA GPU".to_owned()), "cuda".to_owned())
        } else if Path::new("/dev/kfd").exists() {
            (
                Some("AMD ROCm / Vulkan GPU".to_owned()),
                "vulkan".to_owned(),
            )
        } else if Path::new("/dev/dri/renderD128").exists() {
            (Some("Vulkan GPU".to_owned()), "vulkan".to_owned())
        } else {
            (None, "cpu".to_owned())
        }
    }
    #[cfg(all(not(target_os = "linux"), not(target_os = "macos")))]
    {
        (None, "vulkan".to_owned())
    }
}
