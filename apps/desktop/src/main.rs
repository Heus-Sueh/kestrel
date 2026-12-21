mod file_picker;
mod paths;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use file_picker::DesktopFilePicker;
use kestrel_core::chat_service::unix_timestamp_secs;
use kestrel_core::domain::{
    AppSettings, ModelListFilter, ProviderConfig, ProviderKind, default_assistant_profiles,
};
use kestrel_core::error::{CoreError, ProviderError, StorageError};
use kestrel_core::events::AppCommand;
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{
    AssistantRepository, ProviderRepository, SkillAndTemplateRepository,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, SettingsService};
use kestrel_core::skills::default_prompt_templates;
use kestrel_core::web_tools::WebToolProvider;
use kestrel_providers::{
    LemonadeProvider, ManagedLemonadeRuntime, ManagedRuntimeConfig, OpenAiCompatibleProvider,
    StdioMcpClient, default_lemonade_config, default_web_search_provider,
};
use kestrel_storage::{
    LocalBlobStore, LocalExportFileStore, LocalSkillStore, SqliteStore, StrictSecretStore,
    TomlSettingsStore,
};
use kestrel_tools_coding::CodingToolProvider;
use kestrel_tools_work::WorkToolProvider;
use kestrel_ui::{EguiRepaintSignal, KestrelApp, UiLaunchInfo};
use paths::AppPaths;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::EnvFilter;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const SQLITE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const KEYRING_SERVICE_NAME: &str = "kestrel";

const HELP_TEXT: &str = "\
Usage: kestrel-desktop [OPTIONS]

Options:
  --data-dir <PATH>      Override config, database, blob, and log directory
  --log-level <FILTER>   Override tracing EnvFilter (defaults to RUST_LOG or 'info')
  --measure-startup      Log startup-to-first-frame timing at INFO level
  --measure-frames       Log UI frame-time percentiles (p50/p95/p99) on exit
  -h, --help             Print this help message and exit";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CliOptions {
    data_dir: Option<PathBuf>,
    log_level: Option<String>,
    measure_startup: bool,
    measure_frames: bool,
    show_help: bool,
}

#[derive(Debug, Error, PartialEq, Eq)]
enum CliError {
    #[error("missing value for {0}")]
    MissingValue(&'static str),
    #[error("empty value for {0}")]
    EmptyValue(&'static str),
    #[error("unexpected argument: {0}")]
    UnexpectedArgument(String),
}

#[derive(Debug, Error)]
enum BootstrapError {
    #[error("failed to initialize SQLite store at {path}: {source}")]
    SqliteOpen {
        path: PathBuf,
        #[source]
        source: StorageError,
    },
    #[error("failed to seed default provider configuration: {0}")]
    ProviderSeed(#[source] StorageError),
    #[error(
        "failed to load settings from {path}: {source} (existing file was left untouched on disk)"
    )]
    SettingsLoad {
        path: PathBuf,
        #[source]
        source: CoreError,
    },
}

#[derive(Debug, Error)]
enum ShutdownError {
    #[error("shutdown timed out after {0:?}")]
    TimedOut(Duration),
    #[error("AppCore background task panicked or failed to join: {0}")]
    CoreJoin(String),
    #[error("SQLite shutdown checkpoint failed: {0}")]
    Sqlite(#[from] StorageError),
}

#[derive(Debug, Error)]
enum StartupError {
    #[error("invalid log filter directive: {0}")]
    InvalidLogFilter(String),
    #[error("failed to resolve application directories: {0}")]
    PathsInit(#[from] std::io::Error),
    #[error("failed to initialize Tokio runtime: {0}")]
    RuntimeInit(std::io::Error),
    #[error(transparent)]
    Bootstrap(#[from] BootstrapError),
    #[error("desktop UI exited with error: {0}")]
    Ui(String),
    #[error(transparent)]
    Shutdown(#[from] ShutdownError),
}

enum AppExit {
    Help,
    Cli(CliError),
    Startup(StartupError),
}

impl From<CliError> for AppExit {
    fn from(err: CliError) -> Self {
        Self::Cli(err)
    }
}

impl From<StartupError> for AppExit {
    fn from(err: StartupError) -> Self {
        Self::Startup(err)
    }
}

struct DesktopProviderFactory;

impl ProviderFactory for DesktopProviderFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        match config.kind {
            ProviderKind::Lemonade => Ok(Arc::new(LemonadeProvider::new(config.clone(), secret)?)),
            ProviderKind::OpenAiCompatible => Ok(Arc::new(OpenAiCompatibleProvider::new(
                config.clone(),
                secret,
            )?)),
        }
    }
}

struct BootstrapContext {
    sqlite: Arc<SqliteStore>,
    deps: CoreDependencies,
    initial_settings: AppSettings,
    initial_providers: Vec<ProviderConfig>,
}

fn parse_args<I>(args: I) -> Result<CliOptions, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        let Some(flag) = arg.to_str() else {
            return Err(CliError::UnexpectedArgument(
                arg.to_string_lossy().into_owned(),
            ));
        };

        match flag {
            "-h" | "--help" => {
                opts.show_help = true;
            }
            "--measure-startup" => {
                opts.measure_startup = true;
            }
            "--measure-frames" => {
                opts.measure_frames = true;
            }
            "--data-dir" => {
                let value = iter.next().ok_or(CliError::MissingValue("--data-dir"))?;
                if value.is_empty() {
                    return Err(CliError::EmptyValue("--data-dir"));
                }
                opts.data_dir = Some(PathBuf::from(value));
            }
            "--log-level" => {
                let value = iter.next().ok_or(CliError::MissingValue("--log-level"))?;
                let filter = value.into_string().map_err(|raw| {
                    CliError::UnexpectedArgument(raw.to_string_lossy().into_owned())
                })?;
                if filter.trim().is_empty() {
                    return Err(CliError::EmptyValue("--log-level"));
                }
                opts.log_level = Some(filter);
            }
            _ => {
                if let Some(raw_dir) = flag.strip_prefix("--data-dir=") {
                    if raw_dir.is_empty() {
                        return Err(CliError::EmptyValue("--data-dir"));
                    }
                    opts.data_dir = Some(PathBuf::from(raw_dir));
                } else if let Some(filter) = flag.strip_prefix("--log-level=") {
                    if filter.trim().is_empty() {
                        return Err(CliError::EmptyValue("--log-level"));
                    }
                    opts.log_level = Some(filter.to_owned());
                } else {
                    return Err(CliError::UnexpectedArgument(flag.to_owned()));
                }
            }
        }
    }

    Ok(opts)
}

fn build_env_filter(log_level: Option<&str>) -> Result<EnvFilter, StartupError> {
    match log_level {
        Some(directive) => EnvFilter::try_new(directive)
            .map_err(|err| StartupError::InvalidLogFilter(err.to_string())),
        None => EnvFilter::builder()
            .with_default_directive(LevelFilter::INFO.into())
            .from_env()
            .map_err(|err| StartupError::InvalidLogFilter(err.to_string())),
    }
}

fn init_tracing(log_level: Option<&str>) -> Result<(), StartupError> {
    let filter = build_env_filter(log_level)?;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();
    Ok(())
}

async fn bootstrap(paths: &AppPaths) -> Result<BootstrapContext, BootstrapError> {
    let sqlite = Arc::new(SqliteStore::open(paths.db_path.clone()).map_err(|source| {
        BootstrapError::SqliteOpen {
            path: paths.db_path.clone(),
            source,
        }
    })?);

    let initial_providers = match seed_default_providers_if_empty(sqlite.as_ref()).await {
        Ok(providers) => providers,
        Err(err) => {
            let _ = sqlite.shutdown().await;
            return Err(BootstrapError::ProviderSeed(err));
        }
    };

    if let Err(err) = seed_default_assistants_if_empty(sqlite.as_ref()).await {
        tracing::warn!(error = %err, "failed to seed default starter assistants");
    }
    if let Err(err) = seed_default_prompt_templates_if_empty(sqlite.as_ref()).await {
        tracing::warn!(error = %err, "failed to seed default starter prompt templates");
    }

    let settings_store = Arc::new(TomlSettingsStore::new(paths.settings_path.clone()));
    let settings_service = SettingsService::new(settings_store.clone());
    let initial_settings = match settings_service.load().await {
        Ok(settings) => settings,
        Err(source) => {
            let _ = sqlite.shutdown().await;
            return Err(BootstrapError::SettingsLoad {
                path: paths.settings_path.clone(),
                source,
            });
        }
    };

    let secret_store = Arc::new(StrictSecretStore::new(KEYRING_SERVICE_NAME));
    let deps = CoreDependencies::new(settings_store, sqlite.clone(), sqlite.clone(), secret_store)
        .with_model_settings(sqlite.clone())
        .with_assistants(sqlite.clone())
        .with_projects(sqlite.clone())
        .with_goal_contracts(sqlite.clone())
        .with_agent_events(sqlite.clone())
        .with_resources(sqlite.clone())
        .with_plans(sqlite.clone())
        .with_learn(sqlite.clone())
        .with_memory_repo(sqlite.clone())
        .with_vector_store(sqlite.clone())
        .with_working_memory(sqlite.clone())
        .with_artifact_versions(sqlite.clone())
        .with_permission_audit(sqlite.clone())
        .with_staged_edits_repo(sqlite.clone())
        .with_jobs(sqlite.clone())
        .with_research_repo(sqlite.clone())
        .with_research_pdf_exporter(Arc::new(kestrel_tools_work::WorkResearchPdfExporter::new()))
        .with_data_dir(paths.data_dir.clone())
        .with_skill_store(Arc::new(LocalSkillStore::for_user(
            paths.skills_dir.clone(),
        )))
        .with_skills_repo(sqlite.clone())
        .with_mcp_servers(sqlite.clone())
        .with_mcp_client(Arc::new(StdioMcpClient::new()))
        .with_native_tool_provider(Arc::new(CodingToolProvider::new()))
        .with_native_tool_provider(Arc::new(WorkToolProvider::new()))
        .with_default_workspaces_dir(paths.workspaces_dir.clone())
        .with_managed_runtime(Arc::new(ManagedLemonadeRuntime::new(
            ManagedRuntimeConfig::default_for_runtime_dir(paths.runtime_dir.clone()),
        )))
        .with_export_files(Arc::new(LocalExportFileStore::new()))
        .with_blobs(Arc::new(LocalBlobStore::new(paths.blobs_dir.clone())))
        .with_file_picker(Arc::new(DesktopFilePicker::new()))
        .with_provider_factory(Arc::new(DesktopProviderFactory));
    let web_slot = kestrel_core::web_tools::DynamicWebSearchProvider::new(
        default_web_search_provider()
            .ok()
            .map(|p| Arc::new(p) as Arc<dyn kestrel_core::ports::provider::WebSearchProvider>),
    );
    let web_arc: Arc<dyn kestrel_core::ports::provider::WebSearchProvider> =
        Arc::new(web_slot.clone());
    let deps = deps
        .with_web_search_provider(Arc::clone(&web_arc))
        .with_web_search_slot(web_slot)
        .with_web_search_factory(Arc::new(kestrel_providers::HttpWebSearchProviderFactory))
        .with_native_tool_provider(Arc::new(WebToolProvider::new(web_arc)));

    Ok(BootstrapContext {
        sqlite,
        deps,
        initial_settings,
        initial_providers,
    })
}

async fn seed_default_providers_if_empty(
    providers: &dyn ProviderRepository,
) -> Result<Vec<ProviderConfig>, StorageError> {
    let existing = providers.list_providers().await?;
    if existing.is_empty() {
        let default_lemonade = default_lemonade_config();
        providers.upsert_provider(default_lemonade.clone()).await?;
        tracing::info!("seeded default local Lemonade provider configuration");
        return Ok(vec![default_lemonade]);
    }
    Ok(existing)
}

async fn seed_default_assistants_if_empty(
    assistants: &dyn AssistantRepository,
) -> Result<(), StorageError> {
    let existing = assistants.list_assistants().await?;
    if existing.is_empty() {
        let now = unix_timestamp_secs();
        let presets = default_assistant_profiles(now);
        for profile in &presets {
            assistants.upsert_assistant(profile.clone()).await?;
        }
        tracing::info!(count = presets.len(), "seeded default starter assistants");
    }
    Ok(())
}

async fn seed_default_prompt_templates_if_empty(
    repo: &dyn SkillAndTemplateRepository,
) -> Result<(), StorageError> {
    let existing = repo.list_prompt_templates().await?;
    if existing.is_empty() {
        let now = unix_timestamp_secs();
        let presets = default_prompt_templates(now);
        for tpl in &presets {
            repo.upsert_prompt_template(tpl.clone()).await?;
        }
        tracing::info!(
            count = presets.len(),
            "seeded default starter prompt templates"
        );
    }
    Ok(())
}

fn enqueue_startup_provider_probes(
    command_tx: &mpsc::Sender<AppCommand>,
    providers: &[ProviderConfig],
) {
    if let Err(err) = command_tx.try_send(AppCommand::EnsureManagedRuntime) {
        tracing::warn!(error = %err, "failed to enqueue startup EnsureManagedRuntime");
    }
    for provider in providers {
        if !provider.enabled {
            continue;
        }
        if let Err(err) = command_tx.try_send(AppCommand::ProbeProvider {
            provider_id: provider.id.clone(),
        }) {
            tracing::warn!(provider_id = %provider.id, error = %err, "failed to enqueue startup ProbeProvider");
        }
        // Built-in managed Lemonade refreshes its installed catalog automatically inside
        // `EnsureManagedRuntime` once the local engine is ready, avoiding a startup race
        // `ECONNREFUSED` ErrorBanner while `lemond` is still binding its port.
        if provider.id.as_str() != "lemonade-local"
            && let Err(err) = command_tx.try_send(AppCommand::RefreshModels {
                provider_id: provider.id.clone(),
                filter: ModelListFilter::InstalledOnly,
            })
        {
            tracing::warn!(provider_id = %provider.id, error = %err, "failed to enqueue startup RefreshModels");
        }
    }
}

fn detect_lemonade_binary_in_path(path_var: Option<&OsStr>) -> bool {
    let Some(raw) = path_var else {
        return false;
    };

    #[cfg(windows)]
    const CANDIDATES: &[&str] = &["lemond.exe", "lemonade-server.exe"];
    #[cfg(not(windows))]
    const CANDIDATES: &[&str] = &["lemond", "lemonade-server"];

    std::env::split_paths(raw).any(|dir| {
        if dir.as_os_str().is_empty() {
            return false;
        }
        CANDIDATES
            .iter()
            .any(|name| is_executable_file(&dir.join(name)))
    })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

async fn shutdown_composition(
    command_sender: Option<mpsc::Sender<AppCommand>>,
    mut core_join: Option<JoinHandle<()>>,
    sqlite: &SqliteStore,
    timeout_duration: Duration,
) -> Result<(), ShutdownError> {
    let core_phase = tokio::time::timeout(timeout_duration, async {
        if let Some(tx) = command_sender {
            let _ = tx.send(AppCommand::Shutdown).await;
        }
        if let Some(handle) = core_join.as_mut() {
            handle
                .await
                .map_err(|err| ShutdownError::CoreJoin(err.to_string()))
        } else {
            Ok(())
        }
    })
    .await;

    let core_res = match core_phase {
        Ok(res) => res,
        Err(_elapsed) => {
            if let Some(handle) = core_join.take() {
                handle.abort();
                let _ = tokio::time::timeout(Duration::from_millis(50), handle).await;
            }
            tracing::warn!(
                timeout = ?timeout_duration,
                "AppCore background task timed out during shutdown; aborted task before SQLite checkpoint"
            );
            Err(ShutdownError::TimedOut(timeout_duration))
        }
    };

    let sqlite_res = match tokio::time::timeout(SQLITE_SHUTDOWN_TIMEOUT, sqlite.shutdown()).await {
        Ok(res) => res.map_err(ShutdownError::from),
        Err(_elapsed) => Err(ShutdownError::TimedOut(SQLITE_SHUTDOWN_TIMEOUT)),
    };

    match (core_res, sqlite_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(core_err), Ok(())) => Err(core_err),
        (Ok(()), Err(sqlite_err)) => Err(sqlite_err),
        (Err(core_err), Err(sqlite_err)) => {
            tracing::warn!(error = %sqlite_err, "best-effort SQLite shutdown failed after AppCore error");
            Err(core_err)
        }
    }
}

const fn folder_opener_program() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "open"
    }
    #[cfg(target_os = "windows")]
    {
        "explorer"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "xdg-open"
    }
}

fn open_folder_in_os(path: &Path) -> Result<(), String> {
    let program = folder_opener_program();
    std::process::Command::new(program)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| {
            tracing::warn!(
                program,
                path = %path.display(),
                error = %err,
                "failed to launch OS folder opener"
            );
            format!(
                "Could not open folder '{}' with '{program}': {err}. Open the path manually in your file manager.",
                path.display()
            )
        })
}

fn run(startup_origin: Instant) -> Result<(), AppExit> {
    let cli = parse_args(std::env::args_os().skip(1))?;
    if cli.show_help {
        println!("{HELP_TEXT}");
        return Err(AppExit::Help);
    }

    init_tracing(cli.log_level.as_deref())?;
    let paths = AppPaths::resolve(cli.data_dir).map_err(StartupError::PathsInit)?;
    tracing::info!(
        data_dir = %paths.data_dir.display(),
        settings_path = %paths.settings_path.display(),
        "resolved application paths"
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("kestrel-tokio-worker")
        .build()
        .map_err(StartupError::RuntimeInit)?;

    let bootstrap_res = runtime.block_on(bootstrap(&paths));
    let ctx = match bootstrap_res {
        Ok(ctx) => ctx,
        Err(err) => {
            runtime.shutdown_timeout(SHUTDOWN_TIMEOUT);
            return Err(StartupError::Bootstrap(err).into());
        }
    };

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id("kestrel")
            .with_title("Kestrel")
            .with_drag_and_drop(true)
            .with_inner_size(ctx.initial_settings.window_size)
            .with_min_inner_size([320.0, 240.0]),
        ..Default::default()
    };

    let mut command_sender_slot: Option<mpsc::Sender<AppCommand>> = None;
    let mut core_join_slot: Option<JoinHandle<()>> = None;
    let sender_slot_ref = &mut command_sender_slot;
    let join_slot_ref = &mut core_join_slot;
    let rt_handle = runtime.handle().clone();
    let deps_for_ui = ctx.deps.clone();
    let initial_providers_for_ui = ctx.initial_providers.clone();
    let lemonade_binary_detected =
        detect_lemonade_binary_in_path(std::env::var_os("PATH").as_deref());
    let launch_info = UiLaunchInfo {
        data_dir: paths.data_dir.clone(),
        config_path: paths.settings_path.clone(),
        measure_startup_origin: cli.measure_startup.then_some(startup_origin),
        measure_frames: cli.measure_frames,
        lemonade_binary_detected,
        on_open_folder: Box::new(open_folder_in_os),
    };

    // Initialize platform colour emoji off the UI thread before opening the native window.
    fastframe_emoji::EmojiSetup::default().install();
    std::thread::spawn(fastframe_emoji::warm_up);

    let ui_result = eframe::run_native(
        "Kestrel",
        native_options,
        Box::new(move |cc| {
            let _tokio_guard = rt_handle.enter();
            let repaint = Arc::new(EguiRepaintSignal::new(cc.egui_ctx.clone()));
            let (core_handle, join_handle) = AppCore::spawn(deps_for_ui, repaint);
            let cmd_tx = core_handle.command_sender();
            *sender_slot_ref = Some(cmd_tx.clone());
            *join_slot_ref = Some(join_handle);
            let app = KestrelApp::new(cc, core_handle, launch_info);
            enqueue_startup_provider_probes(&cmd_tx, &initial_providers_for_ui);
            Ok(Box::new(app))
        }),
    );

    let shutdown_result = runtime.block_on(shutdown_composition(
        command_sender_slot,
        core_join_slot,
        &ctx.sqlite,
        SHUTDOWN_TIMEOUT,
    ));
    drop(ctx);
    runtime.shutdown_timeout(SHUTDOWN_TIMEOUT);

    if let Err(err) = ui_result {
        if let Err(shutdown_err) = shutdown_result {
            tracing::warn!(error = %shutdown_err, "additional error during post-UI shutdown");
        }
        return Err(StartupError::Ui(err.to_string()).into());
    }

    shutdown_result.map_err(StartupError::Shutdown)?;
    tracing::info!("kestrel-desktop shut down cleanly");
    Ok(())
}

fn main() -> ExitCode {
    let startup_origin = Instant::now();
    match run(startup_origin) {
        Ok(()) | Err(AppExit::Help) => ExitCode::SUCCESS,
        Err(AppExit::Cli(err)) => {
            eprintln!("error: {err}\n\n{HELP_TEXT}");
            ExitCode::from(2)
        }
        Err(AppExit::Startup(err)) => {
            tracing::error!(error = %err, "kestrel-desktop startup/exit failure");
            eprintln!("kestrel-desktop error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use kestrel_core::domain::{
        AppSettings, ConversationId, ConversationRecord, ProviderConfig, ProviderId, ProviderKind,
        SamplingParams, ThemePreference,
    };
    use kestrel_core::error::{CoreError, StorageError};
    use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
    use kestrel_core::ports::storage::ConversationRepository;
    use kestrel_core::runtime::AppCore;

    use super::{
        BootstrapError, CliError, CliOptions, DesktopProviderFactory, StartupError, bootstrap,
        build_env_filter, detect_lemonade_binary_in_path, enqueue_startup_provider_probes,
        parse_args, shutdown_composition,
    };
    use crate::paths::AppPaths;

    struct NoopRepaint;

    impl RepaintSignal for NoopRepaint {
        fn request_repaint(&self) {}
    }

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    fn build_test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .unwrap()
    }

    #[test]
    fn parse_args_defaults_when_empty() {
        let parsed = parse_args(Vec::<OsString>::new()).unwrap();
        assert_eq!(parsed, CliOptions::default());
    }

    #[test]
    fn parse_args_supports_space_and_equals_forms() {
        let parsed = parse_args(os_args(&[
            "--data-dir",
            "/tmp/kestrel-a",
            "--log-level=debug",
            "--measure-startup",
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            CliOptions {
                data_dir: Some(PathBuf::from("/tmp/kestrel-a")),
                log_level: Some("debug".to_owned()),
                measure_startup: true,
                measure_frames: false,
                show_help: false,
            }
        );

        let parsed_eq = parse_args(os_args(&[
            "--data-dir=/tmp/kestrel-b",
            "--log-level",
            "kestrel_core=trace",
        ]))
        .unwrap();
        assert_eq!(
            parsed_eq,
            CliOptions {
                data_dir: Some(PathBuf::from("/tmp/kestrel-b")),
                log_level: Some("kestrel_core=trace".to_owned()),
                measure_startup: false,
                measure_frames: false,
                show_help: false,
            }
        );
    }

    #[test]
    fn parse_args_recognizes_help_flags() {
        assert!(parse_args(os_args(&["--help"])).unwrap().show_help);
        assert!(parse_args(os_args(&["-h"])).unwrap().show_help);
    }

    #[test]
    fn parse_args_recognizes_measure_frames_and_bootstrap_wires_model_settings() {
        let parsed = parse_args(os_args(&["--measure-frames"])).unwrap();
        assert!(parsed.measure_frames);

        let rt = build_test_runtime();
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        rt.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            let pid = ProviderId::new("lemonade-local");
            let mid = kestrel_core::domain::ModelId::new("gemma-4");
            let saved = kestrel_core::domain::ModelUserSettings {
                provider_id: pid.clone(),
                model_id: mid.clone(),
                sampling_params: SamplingParams {
                    temperature: Some(0.45),
                    ..Default::default()
                },
                capability_overrides: Default::default(),
                context_length_override: Some(8192),
                updated_at: 42,
            };
            ctx.deps
                .model_settings
                .upsert_model_settings(saved.clone())
                .await
                .unwrap();
            let loaded = ctx
                .deps
                .model_settings
                .get_model_settings(&pid, &mid)
                .await
                .unwrap();
            assert_eq!(loaded, Some(saved));
            ctx.sqlite.shutdown().await.unwrap();
        });
    }

    #[test]
    fn parse_args_rejects_missing_empty_and_unknown_flags() {
        assert_eq!(
            parse_args(os_args(&["--data-dir"])),
            Err(CliError::MissingValue("--data-dir"))
        );
        assert_eq!(
            parse_args(os_args(&["--log-level"])),
            Err(CliError::MissingValue("--log-level"))
        );
        assert_eq!(
            parse_args(os_args(&["--data-dir="])),
            Err(CliError::EmptyValue("--data-dir"))
        );
        assert_eq!(
            parse_args(os_args(&["--log-level", ""])),
            Err(CliError::EmptyValue("--log-level"))
        );
        assert_eq!(
            parse_args(os_args(&["--unknown"])),
            Err(CliError::UnexpectedArgument("--unknown".to_owned()))
        );
    }

    #[test]
    fn env_filter_accepts_explicit_directive_and_rejects_invalid_syntax() {
        let filter = build_env_filter(Some("kestrel_desktop=debug,warn")).unwrap();
        assert_eq!(filter.to_string(), "kestrel_desktop=debug,warn");

        let err = build_env_filter(Some("kestrel_desktop=[invalid")).unwrap_err();
        assert!(matches!(err, StartupError::InvalidLogFilter(_)));
    }

    #[test]
    fn bootstrap_seeds_default_lemonade_once_and_shuts_down_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        let runtime = build_test_runtime();

        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            assert_eq!(ctx.initial_settings, AppSettings::default());

            let providers = ctx.deps.providers.list_providers().await.unwrap();
            assert_eq!(providers.len(), 1);
            assert_eq!(providers[0].id.as_str(), "lemonade-local");

            let repaint = Arc::new(NoopRepaint);
            let (mut core_handle, join_handle) = AppCore::spawn(ctx.deps.clone(), repaint);
            let cmd_tx = core_handle.command_sender();

            core_handle
                .send_command(AppCommand::LoadInitialState)
                .unwrap();
            let loaded = core_handle.recv_control().await.unwrap();
            assert!(matches!(
                loaded,
                ControlEvent::InitialStateLoaded {
                    ref settings,
                    ref conversations,
                    ..
                } if settings == &AppSettings::default() && conversations.is_empty()
            ));
            let assistants_evt = core_handle.recv_control().await.unwrap();
            assert!(matches!(
                assistants_evt,
                ControlEvent::AssistantsUpdated(ref presets) if presets.len() == 5
            ));
            let templates = loop {
                match core_handle.recv_control().await.unwrap() {
                    ControlEvent::PromptTemplatesUpdated(presets) => break presets,
                    // User-installed skills are optional and may be emitted before templates.
                    ControlEvent::SkillsUpdated(_) => {}
                    other => panic!("unexpected startup event before templates: {other:?}"),
                }
            };
            assert_eq!(templates.len(), 3);

            let updated = AppSettings {
                theme: ThemePreference::Dark,
                window_size: [1440.0, 900.0],
                ..AppSettings::default()
            };
            core_handle
                .send_command(AppCommand::UpdateSettings(updated.clone()))
                .unwrap();
            let saved_evt = core_handle.recv_control().await.unwrap();
            assert_eq!(saved_evt, ControlEvent::SettingsUpdated(updated.clone()));

            drop(core_handle);
            shutdown_composition(
                Some(cmd_tx),
                Some(join_handle),
                &ctx.sqlite,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        });

        assert!(paths.db_path.is_file());
        assert!(paths.settings_path.is_file());

        // Second launch must load persisted settings and NOT duplicate or overwrite providers.
        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            assert_eq!(ctx.initial_settings.theme, ThemePreference::Dark);
            assert_eq!(ctx.initial_settings.window_size, [1440.0, 900.0]);
            let providers = ctx.deps.providers.list_providers().await.unwrap();
            assert_eq!(providers.len(), 1);

            // Replace lemonade-local with a custom provider; third launch must not re-seed lemonade-local.
            ctx.deps
                .providers
                .delete_provider(&ProviderId::new("lemonade-local"))
                .await
                .unwrap();
            ctx.deps
                .providers
                .upsert_provider(ProviderConfig {
                    id: ProviderId::new("custom-openai"),
                    kind: ProviderKind::OpenAiCompatible,
                    display_name: "Custom".to_owned(),
                    base_url: "https://api.example.com".to_owned(),
                    api_prefix: "/v1".to_owned(),
                    enabled: true,
                    api_key_ref: None,
                    allow_insecure_http: false,
                    custom_headers: BTreeMap::new(),
                    custom_models: Vec::new(),
                    request_timeout_secs: None,
                    created_at: 1,
                    updated_at: 1,
                })
                .await
                .unwrap();

            shutdown_composition(None, None, &ctx.sqlite, Duration::from_secs(3))
                .await
                .unwrap();
        });

        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            let providers = ctx.deps.providers.list_providers().await.unwrap();
            assert_eq!(providers.len(), 1);
            assert_eq!(providers[0].id.as_str(), "custom-openai");

            shutdown_composition(None, None, &ctx.sqlite, Duration::from_secs(3))
                .await
                .unwrap();
        });

        runtime.shutdown_timeout(Duration::from_secs(3));
    }

    #[test]
    fn shutdown_composition_drains_queued_update_after_ui_drop_and_checkpoints_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        let runtime = build_test_runtime();

        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            let repaint = Arc::new(NoopRepaint);
            let (core_handle, join_handle) = AppCore::spawn(ctx.deps.clone(), repaint);
            let cmd_tx = core_handle.command_sender();

            // Simulate KestrelApp::on_exit enqueuing resized window dimensions right before
            // eframe drops KestrelApp (and CoreHandle / control_rx) and main sends Shutdown.
            let resized = AppSettings {
                window_size: [1600.0, 960.0],
                ..AppSettings::default()
            };
            core_handle
                .send_command(AppCommand::UpdateSettings(resized))
                .unwrap();
            drop(core_handle);

            shutdown_composition(
                Some(cmd_tx),
                Some(join_handle),
                &ctx.sqlite,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        });

        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            assert_eq!(ctx.initial_settings.window_size, [1600.0, 960.0]);
            shutdown_composition(None, None, &ctx.sqlite, Duration::from_secs(3))
                .await
                .unwrap();
        });

        runtime.shutdown_timeout(Duration::from_secs(3));
    }

    #[test]
    fn shutdown_composition_enforces_bounded_timeout_on_stalled_task() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        let wal_path = PathBuf::from(format!("{}-wal", paths.db_path.display()));
        let runtime = build_test_runtime();

        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            ctx.sqlite
                .create_conversation(ConversationRecord {
                    id: ConversationId::new("conv-stalled-shutdown"),
                    title: "Persisted Before Stalled Core".to_owned(),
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

            let stalled_deps = ctx.deps.clone();
            let stalled_handle = tokio::spawn(async move {
                let _held = stalled_deps;
                tokio::time::sleep(Duration::from_secs(10)).await;
            });

            let err = shutdown_composition(
                None,
                Some(stalled_handle),
                &ctx.sqlite,
                Duration::from_millis(50),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, super::ShutdownError::TimedOut(_)));

            // Stalled Core task must have been aborted (dropping its CoreDependencies Arc clones)
            // and SqliteStore must already be shut down and WAL-checkpointed without manual cleanup.
            // Remaining 21 refs: ctx.sqlite + ctx.deps.{conversations, providers, model_settings, assistants, projects, goal_contracts, agent_events, resources, plans, learn, memory_repo, vector_store, working_memory, artifact_versions, permission_audit, staged_edits_repo, jobs, research_repo, skills_repo, mcp_servers}.
            assert_eq!(Arc::strong_count(&ctx.sqlite), 21);
            assert!(matches!(
                ctx.sqlite.list_conversations().await,
                Err(StorageError::WorkerUnavailable)
            ));
            assert!(
                !wal_path.exists(),
                "expected WAL file {} to be checkpointed and removed on shutdown",
                wal_path.display()
            );
        });

        runtime.block_on(async {
            let reopened = bootstrap(&paths).await.unwrap();
            let conversations = reopened.sqlite.list_conversations().await.unwrap();
            assert_eq!(conversations.len(), 1);
            assert_eq!(conversations[0].id.as_str(), "conv-stalled-shutdown");
            shutdown_composition(None, None, &reopened.sqlite, Duration::from_secs(3))
                .await
                .unwrap();
        });

        runtime.shutdown_timeout(Duration::from_secs(1));
    }

    #[test]
    fn bootstrap_does_not_clobber_corrupt_or_unsupported_settings_toml() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        let runtime = build_test_runtime();

        let corrupt_toml = "schema_version = 1\nfont_scale = \"not-a-float\"\n";
        std::fs::write(&paths.settings_path, corrupt_toml).unwrap();

        runtime.block_on(async {
            let err = match bootstrap(&paths).await {
                Ok(_) => panic!("corrupt settings.toml must fail bootstrap"),
                Err(err) => err,
            };
            assert!(matches!(
                err,
                BootstrapError::SettingsLoad {
                    source: CoreError::Storage(StorageError::InvalidConfig(_)),
                    ..
                }
            ));
        });
        assert_eq!(
            std::fs::read_to_string(&paths.settings_path).unwrap(),
            corrupt_toml
        );

        let future_toml = "schema_version = 999\n";
        std::fs::write(&paths.settings_path, future_toml).unwrap();

        runtime.block_on(async {
            let err = match bootstrap(&paths).await {
                Ok(_) => panic!("unsupported schema version must fail bootstrap"),
                Err(err) => err,
            };
            assert!(matches!(
                err,
                BootstrapError::SettingsLoad {
                    source: CoreError::Storage(StorageError::UnsupportedSchemaVersion {
                        found: 999,
                        supported: 1
                    }),
                    ..
                }
            ));
        });
        assert_eq!(
            std::fs::read_to_string(&paths.settings_path).unwrap(),
            future_toml
        );

        runtime.shutdown_timeout(Duration::from_secs(3));
    }

    #[test]
    fn desktop_provider_factory_builds_lemonade_provider_and_registers_on_bootstrap() {
        use kestrel_core::ports::provider::ProviderFactory;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        let runtime = build_test_runtime();

        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            assert_eq!(ctx.initial_providers.len(), 1);
            let lemonade_cfg = &ctx.initial_providers[0];
            assert_eq!(lemonade_cfg.id.as_str(), "lemonade-local");
            assert_eq!(lemonade_cfg.base_url, "http://127.0.0.1:13305");
            assert_eq!(lemonade_cfg.api_prefix, "/v1");

            let built = DesktopProviderFactory.build(lemonade_cfg, None).unwrap();
            assert_eq!(built.id().as_str(), "lemonade-local");
            assert_eq!(built.kind(), ProviderKind::Lemonade);
            assert!(built.as_model_lifecycle().is_some());
            assert!(built.as_hardware_telemetry().is_some());

            let openai_cfg = ProviderConfig {
                id: ProviderId::new("openai-remote"),
                kind: ProviderKind::OpenAiCompatible,
                display_name: "OpenAI".to_owned(),
                base_url: "https://api.openai.com".to_owned(),
                api_prefix: "/v1".to_owned(),
                enabled: true,
                api_key_ref: None,
                allow_insecure_http: false,
                custom_headers: BTreeMap::new(),
                custom_models: Vec::new(),
                request_timeout_secs: None,
                created_at: 1,
                updated_at: 1,
            };
            let built_openai = DesktopProviderFactory
                .build(&openai_cfg, Some("sk-test".into()))
                .unwrap();
            assert_eq!(built_openai.id().as_str(), "openai-remote");
            assert_eq!(built_openai.kind(), ProviderKind::OpenAiCompatible);
            assert!(built_openai.as_model_lifecycle().is_none());

            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            enqueue_startup_provider_probes(&tx, &[lemonade_cfg.clone(), openai_cfg]);
            let mut probed_ids = Vec::new();
            while let Ok(cmd) = rx.try_recv() {
                if let AppCommand::ProbeProvider { provider_id } = cmd {
                    probed_ids.push(provider_id.into_inner());
                }
            }
            assert_eq!(probed_ids, vec!["lemonade-local", "openai-remote"]);

            let built_from_deps = ctx.deps.provider_factory.build(lemonade_cfg, None).unwrap();
            assert_eq!(built_from_deps.id().as_str(), "lemonade-local");

            shutdown_composition(None, None, &ctx.sqlite, Duration::from_secs(3))
                .await
                .unwrap();
        });

        runtime.shutdown_timeout(Duration::from_secs(3));
    }

    #[test]
    fn detect_lemonade_binary_in_path_finds_executable_and_ignores_missing_or_directories() {
        let dir = tempfile::tempdir().unwrap();
        let empty_dir = dir.path().join("empty");
        let dir_with_subdir = dir.path().join("subdir_case");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&empty_dir).unwrap();
        std::fs::create_dir_all(dir_with_subdir.join("lemond")).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        assert!(!detect_lemonade_binary_in_path(None));
        assert!(!detect_lemonade_binary_in_path(Some(empty_dir.as_os_str())));
        assert!(!detect_lemonade_binary_in_path(Some(
            dir_with_subdir.as_os_str()
        )));

        #[cfg(windows)]
        let binary_path = bin_dir.join("lemond.exe");
        #[cfg(not(windows))]
        let binary_path = bin_dir.join("lemond");

        std::fs::write(&binary_path, b"#!/bin/sh\nexit 0\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&binary_path).unwrap().permissions();
            perms.set_mode(0o644);
            std::fs::set_permissions(&binary_path, perms).unwrap();
            assert!(
                !detect_lemonade_binary_in_path(Some(bin_dir.as_os_str())),
                "non-executable file named lemond must not count as an executable binary"
            );

            let mut exec_perms = std::fs::metadata(&binary_path).unwrap().permissions();
            exec_perms.set_mode(0o755);
            std::fs::set_permissions(&binary_path, exec_perms).unwrap();
        }

        let joined = std::env::join_paths([&empty_dir, &dir_with_subdir, &bin_dir]).unwrap();
        assert!(detect_lemonade_binary_in_path(Some(joined.as_os_str())));
    }

    #[test]
    fn startup_non_blocking_probe_dispatches_and_shuts_down_cleanly_when_offline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        let runtime = build_test_runtime();

        runtime.block_on(async {
            let ctx = bootstrap(&paths).await.unwrap();
            let mut offline_cfg = ctx.initial_providers[0].clone();
            offline_cfg.base_url = format!("http://127.0.0.1:{closed_port}");
            ctx.deps
                .providers
                .upsert_provider(offline_cfg.clone())
                .await
                .unwrap();

            let repaint = Arc::new(NoopRepaint);
            let (mut core_handle, join_handle) = AppCore::spawn(ctx.deps.clone(), repaint);
            let cmd_tx = core_handle.command_sender();

            core_handle
                .send_command(AppCommand::LoadInitialState)
                .unwrap();
            enqueue_startup_provider_probes(&cmd_tx, &[offline_cfg.clone()]);

            let mut saw_initial = false;
            let mut saw_offline_health = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline && !(saw_initial && saw_offline_health) {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let event = tokio::time::timeout(remaining, core_handle.recv_control())
                    .await
                    .expect("timed out waiting for startup probe events")
                    .expect("control channel closed unexpectedly");
                match event {
                    ControlEvent::InitialStateLoaded { providers, .. } => {
                        assert_eq!(providers.len(), 1);
                        saw_initial = true;
                    }
                    ControlEvent::ProviderHealthUpdated {
                        provider_id,
                        status,
                        unreachable_hint,
                    } => {
                        assert_eq!(provider_id, offline_cfg.id);
                        assert!(status.is_err());
                        assert!(
                            unreachable_hint.is_some(),
                            "unreachable Lemonade probe must supply unreachable_hint"
                        );
                        saw_offline_health = true;
                    }
                    _ => {}
                }
            }

            assert!(saw_initial, "expected InitialStateLoaded event");
            assert!(
                saw_offline_health,
                "expected ProviderHealthUpdated(Err) with unreachable_hint"
            );

            drop(core_handle);
            shutdown_composition(
                Some(cmd_tx),
                Some(join_handle),
                &ctx.sqlite,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        });

        runtime.shutdown_timeout(Duration::from_secs(3));
    }
}
