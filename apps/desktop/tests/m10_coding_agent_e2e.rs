//! M10 End-to-End Acceptance Test on a Real Local Git Repository:
//! 1. Verifies outside-`root_dir`, `.env`, and unapproved Git commits are blocked.
//! 2. Verifies Planner + Executor proposes an edit as a unified diff (`StagedEdit`) WITHOUT
//!    mutating disk until explicitly accepted & applied.
//! 3. Verifies checkpoint persistence in SQLite `background_jobs`, crash recovery via
//!    `resume_agent_run`, approval-gated `git_commit`, and objective Self-Verification.

use std::fs;
use std::process::Command;
use std::sync::{Arc, Mutex};

use futures_util::stream;
use kestrel_core::agent::{
    AgentApprovalGate, AgentRunCheckpoint, AgentRunInputs, AgentRunStatus, AgentStopReason,
    ExecutionBudget, SelfVerifier, VerificationOutcome, execute_agent_run, resume_agent_run,
};
use kestrel_core::domain::{
    CapabilitySupport, ChatRequest, ChatStreamEvent, FinishReason, ModelCapabilities, ModelId,
    ProjectId, ProjectRecord, ProviderCapabilities, ProviderId, ProviderKind, ProviderStatus,
    ToolApprovalDecision, ToolExecutionContext, ToolSafetyClass,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream};
use kestrel_core::ports::storage::{BackgroundJobRepository, ProjectRepository};
use kestrel_core::tools::ToolRegistry;
use kestrel_storage::SqliteStore;
use kestrel_tools_coding::CodingToolProvider;
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct PlanMockProvider(Mutex<Vec<String>>);

impl AiProvider for PlanMockProvider {
    fn id(&self) -> &ProviderId {
        static ID: std::sync::OnceLock<ProviderId> = std::sync::OnceLock::new();
        ID.get_or_init(|| ProviderId::new("m10-e2e-planner"))
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }
    fn display_name(&self) -> &str {
        "M10 E2E Planner"
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn health_check(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: None,
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }
    fn list_models(
        &self,
        _filter: kestrel_core::domain::ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<kestrel_core::domain::ModelInfo>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn chat_stream(
        &self,
        _request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let next = self.0.lock().unwrap().pop().unwrap_or_else(|| "{}".into());
        Box::pin(async move {
            let s: ChatEventStream = Box::pin(stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta(next)),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]));
            Ok(s)
        })
    }
}

struct InteractiveApproval(bool);
impl AgentApprovalGate for InteractiveApproval {
    fn request_approval<'a>(
        &'a self,
        _step: &'a kestrel_core::agent::PlanStep,
        _safety: ToolSafetyClass,
    ) -> BoxFuture<'a, ToolApprovalDecision> {
        let allow = self.0;
        Box::pin(async move {
            if allow {
                ToolApprovalDecision::Approve
            } else {
                ToolApprovalDecision::Deny {
                    reason: Some("User denied sensitive operation".into()),
                }
            }
        })
    }
}

struct GitRepoVerifier {
    repo_root: std::path::PathBuf,
}

impl SelfVerifier for GitRepoVerifier {
    fn verify<'a>(
        &'a self,
        _checkpoint: &'a AgentRunCheckpoint,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, VerificationOutcome> {
        let root = self.repo_root.clone();
        Box::pin(async move {
            let contents = fs::read_to_string(root.join("app.py")).unwrap_or_default();
            let check = Command::new("python3")
                .args(["-B", "-c", "import app; assert app.add(2, 3) == 5"])
                .current_dir(&root)
                .status();
            let passed = contents.contains("return a + b") && check.is_ok_and(|s| s.success());
            VerificationOutcome {
                passed,
                checks: vec!["python_unit_assertion".into()],
                failure_detail: (!passed).then(|| "app.add(2, 3) != 5".into()),
            }
        })
    }
}

#[tokio::test]
async fn m10_e2e_coding_agent_planner_diff_review_git_commit_verification_and_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("demo-repo");
    fs::create_dir_all(&repo_root).unwrap();
    fs::write(tmp.path().join("outside_secret.txt"), "do-not-read").unwrap();

    let git = |args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(&repo_root)
            .status()
            .expect("git installed");
        assert!(st.success(), "git {:?} failed", args);
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "agent@kestrel.local"]);
    git(&["config", "user.name", "Kestrel Agent"]);
    fs::write(
        repo_root.join("app.py"),
        "def add(a, b):\n    return a - b\n",
    )
    .unwrap();
    fs::write(repo_root.join(".env"), "SECRET=123").unwrap();
    git(&["add", "app.py"]);
    git(&["commit", "-q", "-m", "chore: initial buggy app"]);

    let sqlite = SqliteStore::open(tmp.path().join("kestrel.db")).unwrap();
    let project_id = ProjectId::new("proj-git");
    sqlite
        .upsert_project(ProjectRecord {
            id: project_id.clone(),
            name: "Demo Git Repo".into(),
            goal: "Verify M10 coding agent".into(),
            instructions: String::new(),
            root_dir: Some(repo_root.to_string_lossy().into_owned()),
            default_provider_id: None,
            default_model_id: None,
            archived: false,
            created_at: 1,
            updated_at: 1,
        })
        .await
        .unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(CodingToolProvider::new()));
    let tool_ctx = ToolExecutionContext {
        project_id: Some(project_id),
        project_root: Some(repo_root.clone()),
        conversation_id: None,
    };

    // 1. Direct workspace policy checks: outside root & `.env` are rejected.
    let outside_res = registry
        .call_native(
            &tool_ctx,
            "c1".into(),
            "coding__read_file",
            json!({"path": "../outside_secret.txt"}),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(outside_res.result.is_error);
    let env_res = registry
        .call_native(
            &tool_ctx,
            "c2".into(),
            "coding__read_file",
            json!({"path": ".env"}),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(env_res.result.is_error);

    // 2. Planner + Executor stages an edit (`coding__propose_edit`) WITHOUT touching disk.
    let plan_json = json!({
        "goal": "Fix add(a, b) bug in app.py",
        "steps": [
            { "id": "s1", "title": "Read app.py", "tool_name": "coding__read_file", "arguments": {"path": "app.py"}, "depends_on": [], "read_only": true },
            { "id": "s2", "title": "AST outline app.py", "tool_name": "coding__ast_outline", "arguments": {"path": "app.py"}, "depends_on": [], "read_only": true },
            { "id": "s3", "title": "Propose fix diff", "tool_name": "coding__propose_edit", "arguments": {
                "path": "app.py",
                "proposed_content": "def add(a, b):\n    return a + b\n",
                "description": "Use addition instead of subtraction"
            }, "depends_on": ["s1", "s2"], "read_only": false }
        ]
    });
    let planner = PlanMockProvider(Mutex::new(vec![plan_json.to_string()]));
    let model = ModelId::new("gemma-4");
    let gate = InteractiveApproval(true);
    let verifier = GitRepoVerifier {
        repo_root: repo_root.clone(),
    };

    // Because `propose_edit` intentionally does NOT mutate disk yet, self-verification before
    // user acceptance fails — proving disk is untouched until explicit Accept & Apply!
    let first_out = execute_agent_run(
        "Fix add(a, b) bug in app.py",
        AgentRunInputs {
            provider: &planner,
            model_id: &model,
            capabilities: ModelCapabilities {
                supports_structured_output: CapabilitySupport::Supported,
                ..Default::default()
            },
            registry: &registry,
            tool_ctx: &tool_ctx,
            jobs: &sqlite,
            approval_gate: &gate,
            verifier: &verifier,
            budget: ExecutionBudget::default(),
            cancel: CancellationToken::new(),
        },
    )
    .await;

    assert_eq!(first_out.staged_edits.len(), 1);
    let edit = &first_out.staged_edits[0];
    assert!(edit.unified_diff.contains("-    return a - b"));
    assert!(edit.unified_diff.contains("+    return a + b"));
    assert_eq!(
        fs::read_to_string(repo_root.join("app.py")).unwrap(),
        "def add(a, b):\n    return a - b\n",
        "file on disk must remain untouched until user explicitly accepts and applies staged diff"
    );

    // 3. User accepts & applies the staged edit -> disk updated atomically.
    registry.apply_staged_edit(&tool_ctx, edit).await.unwrap();
    assert_eq!(
        fs::read_to_string(repo_root.join("app.py")).unwrap(),
        "def add(a, b):\n    return a + b\n"
    );

    // 4. Reload persisted checkpoint from SQLite `background_jobs`, append approval-gated commit
    //    step, verify Deny blocks commit, then resume with Approve -> passes Self-Verification!
    let persisted_jobs = sqlite.list_jobs(10).await.unwrap();
    assert_eq!(persisted_jobs.len(), 1);
    let mut recovered_cp: AgentRunCheckpoint =
        serde_json::from_value(persisted_jobs[0].checkpoint_json.clone()).unwrap();
    recovered_cp.plan.steps.push(kestrel_core::agent::PlanStep {
        id: "s4".into(),
        title: "Commit verified fix".into(),
        tool_name: "coding__git_commit".into(),
        arguments: json!({"message": "fix: return a + b in app.py", "paths": ["app.py"]}),
        depends_on: vec!["s3".into()],
        read_only: false,
        status: kestrel_core::agent::PlanStepStatus::Pending,
        output_summary: None,
        error: None,
    });

    // 4a. Deny blocks `git_commit`.
    let deny_gate = InteractiveApproval(false);
    let denied = resume_agent_run(
        recovered_cp.clone(),
        AgentRunInputs {
            provider: &planner,
            model_id: &model,
            capabilities: ModelCapabilities::default(),
            registry: &registry,
            tool_ctx: &tool_ctx,
            jobs: &sqlite,
            approval_gate: &deny_gate,
            verifier: &verifier,
            budget: ExecutionBudget::default(),
            cancel: CancellationToken::new(),
        },
    )
    .await;
    assert!(matches!(
        denied.checkpoint.stop_reason,
        Some(AgentStopReason::ApprovalDenied { .. })
    ));

    // 4b. Approve allows `git_commit` and passes objective `python3` Self-Verification!
    let completed = resume_agent_run(
        recovered_cp,
        AgentRunInputs {
            provider: &planner,
            model_id: &model,
            capabilities: ModelCapabilities::default(),
            registry: &registry,
            tool_ctx: &tool_ctx,
            jobs: &sqlite,
            approval_gate: &gate,
            verifier: &verifier,
            budget: ExecutionBudget::default(),
            cancel: CancellationToken::new(),
        },
    )
    .await;
    assert_eq!(completed.checkpoint.status, AgentRunStatus::Completed);
    assert_eq!(
        completed.checkpoint.stop_reason,
        Some(AgentStopReason::GoalVerified)
    );

    // Confirm real Git commit landed in repository log.
    let log_out = Command::new("git")
        .args(["log", "-n", "2", "--oneline"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    let log_str = String::from_utf8_lossy(&log_out.stdout);
    assert!(log_str.contains("fix: return a + b in app.py"));

    sqlite.shutdown().await.unwrap();
}
