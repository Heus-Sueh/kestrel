//! Centralized, deterministic **Unified Permission Management** for Kestrel's Coding Agent,
//! Work Agent, native web tools, and external MCP integrations.
//!
//! Integrates directly with Kestrel's single Tool Execution Gate (`PolicyGate` from `M10.6a`)
//! without introducing a parallel authorization pipeline:
//! - Categorizes every tool invocation into one of 7 [`OperationCategory`] variants.
//! - Evaluates scoped rules ([`PermissionScope`]) where narrower restrictions always override
//!   broader grants.
//! - Enforces the three user-facing [`ApprovalMode`]s (`Ask for Approval`, `Approve for Me`,
//!   `Full Access`) while preserving immutable safety invariants across ALL modes.
//! - Binds every approval to an exact SHA-256 [`ApprovalBinding`] over tool, operation, target,
//!   scope, and canonical arguments so parameter mutations invalidate stale approvals.
//! - Maintains a [`DeniedOperationLedger`] preventing denied operations from being retried via
//!   an alternate tool in the same execution turn.
//! - Emits structured [`PermissionAuditEvent`] records for persistence and Advanced Mode inspection.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat_service::unix_timestamp_secs;
use crate::domain::{ConversationId, ProjectId, ToolApprovalMode, ToolSafetyClass, new_ulid};
use crate::goal_integrity::InstructionAuthority;

/// Canonical 7-category operation taxonomy evaluated by [`PermissionManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationCategory {
    /// Read files, inspect documents, search project resources, run read-only Git/AST/LSP queries.
    Read,
    /// Create new documents, spreadsheets, diagrams, source files, or staged artifacts.
    Create,
    /// Edit existing files, update documents, modify spreadsheets or diagrams.
    Modify,
    /// Run commands, tests, scripts, or Git commits inside the workspace.
    Execute,
    /// Delete files, artifacts, project resources, or execute destructive cleanup commands.
    Delete,
    /// Access external network services, MCP connectors, upload, share, or publish externally.
    External,
    /// Change access permissions, ownership, or security/policy settings.
    Permission,
}

impl OperationCategory {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Create => "create",
            Self::Modify => "modify",
            Self::Execute => "execute",
            Self::Delete => "delete",
            Self::External => "external",
            Self::Permission => "permission",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Create => "Create",
            Self::Modify => "Modify",
            Self::Execute => "Execute",
            Self::Delete => "Delete",
            Self::External => "External",
            Self::Permission => "Permission",
        }
    }

    /// Operations that ALWAYS require explicit user confirmation, even in `Full Access`.
    #[must_use]
    pub const fn is_always_confirm_invariant(self) -> bool {
        matches!(self, Self::Delete | Self::Permission)
    }
}

impl fmt::Display for OperationCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Risk level surfaced in contextual approval dialogs and audit records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

impl RiskLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low risk",
            Self::Medium => "Medium risk",
            Self::High => "High risk",
            Self::Critical => "Critical risk",
        }
    }
}

/// User-selectable approval policy mode (1:1 mapping with persisted [`ToolApprovalMode`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    #[default]
    AskForApproval,
    ApproveForMe,
    FullAccess,
}

impl ApprovalMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AskForApproval => "Ask for Approval",
            Self::ApproveForMe => "Approve for Me",
            Self::FullAccess => "Full Access",
        }
    }

    #[must_use]
    pub const fn short_description(self) -> &'static str {
        match self {
            Self::AskForApproval => {
                "Always ask before modifying files, running tools, or using external access."
            }
            Self::ApproveForMe => {
                "Automatically approve safe reads, searches, validations, and new staged files."
            }
            Self::FullAccess => {
                "Reduce routine prompts inside the active project; destructive & external ops still confirm."
            }
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AskForApproval => "ask_for_approval",
            Self::ApproveForMe => "approve_for_me",
            Self::FullAccess => "full_access",
        }
    }
}

impl From<ToolApprovalMode> for ApprovalMode {
    fn from(value: ToolApprovalMode) -> Self {
        match value {
            ToolApprovalMode::AskEveryAction => Self::AskForApproval,
            ToolApprovalMode::AutoApproveSafeReads => Self::ApproveForMe,
            ToolApprovalMode::FullAccess => Self::FullAccess,
        }
    }
}

impl From<ApprovalMode> for ToolApprovalMode {
    fn from(value: ApprovalMode) -> Self {
        match value {
            ApprovalMode::AskForApproval => Self::AskEveryAction,
            ApprovalMode::ApproveForMe => Self::AutoApproveSafeReads,
            ApprovalMode::FullAccess => Self::FullAccess,
        }
    }
}

/// Explicit permission scope hierarchy. Higher [`Self::specificity_rank`] overrides broader rules.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PermissionScope {
    ApplicationDefault,
    Project {
        project_id: ProjectId,
    },
    Directory {
        project_id: ProjectId,
        rel_prefix: String,
    },
    Resource {
        project_id: ProjectId,
        rel_path: String,
    },
    Operation {
        category: OperationCategory,
    },
    ExternalService {
        service_id: String,
    },
}

impl PermissionScope {
    /// Specificity precedence: narrower resource/service restrictions always beat broader grants.
    #[must_use]
    pub const fn specificity_rank(&self) -> u8 {
        match self {
            Self::ApplicationDefault => 0,
            Self::Operation { .. } => 1,
            Self::Project { .. } => 2,
            Self::Directory { .. } => 3,
            Self::ExternalService { .. } => 4,
            Self::Resource { .. } => 5,
        }
    }

    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::ApplicationDefault => "App default".to_owned(),
            Self::Project { project_id } => format!("Project ({})", project_id.as_str()),
            Self::Directory { rel_prefix, .. } => format!("Directory ({rel_prefix})"),
            Self::Resource { rel_path, .. } => format!("File ({rel_path})"),
            Self::Operation { category } => format!("Operation ({})", category.label()),
            Self::ExternalService { service_id } => format!("External ({service_id})"),
        }
    }

    /// Returns `true` when this scope applies to the incoming [`PermissionRequest`].
    #[must_use]
    pub fn matches(&self, req: &PermissionRequest) -> bool {
        match self {
            Self::ApplicationDefault => true,
            Self::Project { project_id } => req.project_id.as_ref() == Some(project_id),
            Self::Directory {
                project_id,
                rel_prefix,
            } => {
                if req.project_id.as_ref() != Some(project_id) {
                    return false;
                }
                let Some(target) = req.target_rel_path.as_deref() else {
                    return false;
                };
                let norm_target = normalize_rel_path(target);
                let norm_prefix = normalize_rel_path(rel_prefix);
                let norm_prefix = norm_prefix.trim_end_matches('/');
                norm_target == norm_prefix || norm_target.starts_with(&format!("{norm_prefix}/"))
            }
            Self::Resource {
                project_id,
                rel_path,
            } => {
                if req.project_id.as_ref() != Some(project_id) {
                    return false;
                }
                req.target_rel_path
                    .as_deref()
                    .is_some_and(|t| normalize_rel_path(t) == normalize_rel_path(rel_path))
            }
            Self::Operation { category } => req.category == *category,
            Self::ExternalService { service_id } => {
                req.external_service.as_deref() == Some(service_id.as_str())
                    || req.server_id == *service_id
            }
        }
    }
}

/// Effect of an explicit scoped rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionRuleEffect {
    Allow,
    RequireApproval,
    Deny,
}

impl PermissionRuleEffect {
    /// At equal scope specificity, `Deny` > `RequireApproval` > `Allow`.
    #[must_use]
    pub const fn restrictiveness_rank(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::RequireApproval => 1,
            Self::Deny => 2,
        }
    }
}

/// One scoped override rule evaluated by [`PermissionManager`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionScopeRule {
    pub scope: PermissionScope,
    #[serde(default)]
    pub categories: Vec<OperationCategory>,
    pub effect: PermissionRuleEffect,
    pub reason: String,
}

impl PermissionScopeRule {
    #[must_use]
    pub fn matches(&self, req: &PermissionRequest) -> bool {
        self.scope.matches(req)
            && (self.categories.is_empty() || self.categories.contains(&req.category))
    }
}

/// Deterministic SHA-256 fingerprint binding an approval to the exact operation & parameters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ApprovalBinding {
    pub hash: String,
    pub qualified_tool_name: String,
    pub category: OperationCategory,
    pub target_resource: Option<String>,
    pub project_id: Option<ProjectId>,
}

impl ApprovalBinding {
    /// Computes an immutable binding hash over tool, category, project scope, target, and canonical args.
    #[must_use]
    pub fn compute(req: &PermissionRequest) -> Self {
        let canonical_args = canonical_json_string(&req.arguments);
        let norm_target = req
            .target_rel_path
            .as_deref()
            .map(normalize_rel_path)
            .unwrap_or_default();
        let proj = req
            .project_id
            .as_ref()
            .map(ProjectId::as_str)
            .unwrap_or_default();
        let material = format!(
            "v1|tool={}|cat={}|proj={}|target={}|ext={}|args={}",
            req.qualified_name,
            req.category.as_str(),
            proj,
            norm_target,
            req.external_service.as_deref().unwrap_or_default(),
            canonical_args,
        );
        Self {
            hash: sha256_hex(material.as_bytes()),
            qualified_tool_name: req.qualified_name.clone(),
            category: req.category,
            target_resource: req.target_rel_path.clone(),
            project_id: req.project_id.clone(),
        }
    }

    /// Returns `true` strictly when `other` represents the exact same bound operation.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        self.hash == other.hash
    }
}

/// Input evaluated by [`PermissionManager::evaluate`].
#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub conversation_id: Option<ConversationId>,
    pub project_id: Option<ProjectId>,
    pub project_label: Option<String>,
    pub server_id: String,
    pub server_name: String,
    pub tool_name: String,
    pub qualified_name: String,
    pub safety_class: ToolSafetyClass,
    pub category: OperationCategory,
    pub arguments: Value,
    pub target_rel_path: Option<String>,
    pub target_exists: bool,
    pub is_staged_artifact: bool,
    pub is_external_mutation: bool,
    pub is_low_risk_validation: bool,
    pub web_search_enabled: bool,
    pub external_service: Option<String>,
    pub source_authority: InstructionAuthority,
}

impl PermissionRequest {
    /// Constructs a classified [`PermissionRequest`] from tool metadata and JSON arguments.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn from_tool_call(
        conversation_id: Option<ConversationId>,
        project_id: Option<ProjectId>,
        project_label: Option<String>,
        project_root: Option<&Path>,
        server_id: impl Into<String>,
        server_name: impl Into<String>,
        tool_name: impl Into<String>,
        qualified_name: impl Into<String>,
        safety_class: ToolSafetyClass,
        arguments: Value,
        web_search_enabled: bool,
        source_authority: InstructionAuthority,
    ) -> Self {
        let server_id = server_id.into();
        let server_name = server_name.into();
        let tool_name = tool_name.into();
        let qualified_name = qualified_name.into();
        let target_rel_path = extract_target_path(&arguments);
        let target_exists =
            target_rel_path
                .as_deref()
                .zip(project_root)
                .is_some_and(|(rel, root)| {
                    !rel.starts_with('/') && !rel.contains("..") && root.join(rel).exists()
                });
        let classification = classify_tool_operation(
            &server_id,
            &tool_name,
            &qualified_name,
            safety_class,
            &arguments,
            target_exists,
        );
        Self {
            conversation_id,
            project_id,
            project_label,
            external_service: if classification.category == OperationCategory::External {
                Some(server_id.clone())
            } else {
                None
            },
            server_id,
            server_name,
            tool_name,
            qualified_name,
            safety_class,
            category: classification.category,
            arguments,
            target_rel_path,
            target_exists,
            is_staged_artifact: classification.is_staged_artifact,
            is_external_mutation: classification.is_external_mutation,
            is_low_risk_validation: classification.is_low_risk_validation,
            web_search_enabled,
            source_authority,
        }
    }

    #[must_use]
    pub fn risk_level(&self) -> RiskLevel {
        match self.category {
            OperationCategory::Read => RiskLevel::Low,
            OperationCategory::Create if self.is_staged_artifact => RiskLevel::Low,
            OperationCategory::Create => RiskLevel::Medium,
            OperationCategory::Modify => RiskLevel::Medium,
            OperationCategory::Execute if self.is_low_risk_validation => RiskLevel::Low,
            OperationCategory::Execute => RiskLevel::High,
            OperationCategory::External if !self.is_external_mutation => RiskLevel::Medium,
            OperationCategory::External => RiskLevel::High,
            OperationCategory::Delete | OperationCategory::Permission => RiskLevel::Critical,
        }
    }

    #[must_use]
    pub fn is_reversible(&self) -> bool {
        match self.category {
            OperationCategory::Read | OperationCategory::Create | OperationCategory::Modify => true,
            OperationCategory::Execute => self.is_low_risk_validation,
            OperationCategory::Delete
            | OperationCategory::External
            | OperationCategory::Permission => false,
        }
    }
}

/// Deterministic classification metadata produced by [`classify_tool_operation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolOperationClassification {
    pub category: OperationCategory,
    pub is_staged_artifact: bool,
    pub is_external_mutation: bool,
    pub is_low_risk_validation: bool,
}

/// Deterministically classifies a tool invocation into [`OperationCategory`] and safety flags.
#[must_use]
pub fn classify_tool_operation(
    server_id: &str,
    tool_name: &str,
    qualified_name: &str,
    safety_class: ToolSafetyClass,
    arguments: &Value,
    target_exists: bool,
) -> ToolOperationClassification {
    let lower_q = qualified_name.to_ascii_lowercase();
    let lower_t = tool_name.to_ascii_lowercase();
    let is_native_coding = server_id == "native-coding" || lower_q.starts_with("coding__");
    let is_native_work = server_id == "native-work" || lower_q.starts_with("work__");
    let is_native_web = server_id == "native-web" || lower_q.starts_with("web__");

    // 1. Permission-changing tools or commands always classify as Permission.
    if lower_t.contains("permission")
        || lower_t.contains("approval_mode")
        || lower_t.contains("grant_")
        || lower_t.contains("set_policy")
    {
        return ToolOperationClassification {
            category: OperationCategory::Permission,
            is_staged_artifact: false,
            is_external_mutation: false,
            is_low_risk_validation: false,
        };
    }

    // 2. Shell command inspection for destructive / permission-changing commands.
    if lower_t == "run_command" || lower_q == "coding__run_command" {
        let program = arguments
            .get("program")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let args_joined = arguments
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        let full_cmd = format!("{program} {args_joined}");

        if matches!(
            program.as_str(),
            "chmod" | "chown" | "chgrp" | "sudo" | "su" | "doas" | "setfacl" | "visudo"
        ) || full_cmd.contains("sudo ")
        {
            return ToolOperationClassification {
                category: OperationCategory::Permission,
                is_staged_artifact: false,
                is_external_mutation: false,
                is_low_risk_validation: false,
            };
        }

        if matches!(
            program.as_str(),
            "rm" | "rmdir" | "shred" | "unlink" | "dd" | "mkfs"
        ) || full_cmd.contains("reset --hard")
            || full_cmd.contains("clean -f")
            || full_cmd.contains("push --force")
            || full_cmd.contains("push -f")
        {
            return ToolOperationClassification {
                category: OperationCategory::Delete,
                is_staged_artifact: false,
                is_external_mutation: false,
                is_low_risk_validation: false,
            };
        }

        if matches!(program.as_str(), "curl" | "wget" | "ssh" | "scp" | "rsync")
            || (program == "git" && args_joined.starts_with("push"))
        {
            return ToolOperationClassification {
                category: OperationCategory::External,
                is_staged_artifact: false,
                is_external_mutation: true,
                is_low_risk_validation: false,
            };
        }

        return ToolOperationClassification {
            category: OperationCategory::Execute,
            is_staged_artifact: false,
            is_external_mutation: false,
            is_low_risk_validation: false,
        };
    }

    // 3. Explicit deletion tools.
    if lower_t.contains("delete") || lower_t.contains("remove") || lower_t.contains("unlink") {
        return ToolOperationClassification {
            category: OperationCategory::Delete,
            is_staged_artifact: false,
            is_external_mutation: false,
            is_low_risk_validation: false,
        };
    }

    // 4. Native Web tools: read-only network queries (not external mutation).
    if is_native_web || safety_class == ToolSafetyClass::ExternalNetwork {
        let is_read_only_web =
            matches!(lower_q.as_str(), "web__search" | "web__fetch_page") || is_native_web;
        return ToolOperationClassification {
            category: OperationCategory::External,
            is_staged_artifact: false,
            is_external_mutation: !is_read_only_web,
            is_low_risk_validation: false,
        };
    }

    // 5. External MCP connectors (non-native).
    if !is_native_coding && !is_native_work {
        return ToolOperationClassification {
            category: OperationCategory::External,
            is_staged_artifact: false,
            is_external_mutation: true,
            is_low_risk_validation: false,
        };
    }

    // 6. Native Coding & Work Agent tools.
    match safety_class {
        ToolSafetyClass::ReadOnly => {
            let is_low_risk_validation = lower_t.starts_with("validate_")
                || lower_t.starts_with("inspect_")
                || matches!(
                    lower_t.as_str(),
                    "git_status"
                        | "git_diff"
                        | "git_log"
                        | "ast_outline"
                        | "lsp_diagnostics"
                        | "validate_sql"
                        | "execute_readonly_sql"
                );
            ToolOperationClassification {
                category: OperationCategory::Read,
                is_staged_artifact: false,
                is_external_mutation: false,
                is_low_risk_validation,
            }
        }
        ToolSafetyClass::ProposeEdit => ToolOperationClassification {
            category: if target_exists {
                OperationCategory::Modify
            } else {
                OperationCategory::Create
            },
            is_staged_artifact: true,
            is_external_mutation: false,
            is_low_risk_validation: false,
        },
        ToolSafetyClass::MutateWorkspace => {
            let is_create_tool = lower_t.starts_with("create_")
                || lower_t.starts_with("generate_")
                || lower_t.starts_with("render_")
                || lower_t == "export_artifact"
                || lower_t == "export_table";
            let category = if is_create_tool && !target_exists {
                OperationCategory::Create
            } else {
                OperationCategory::Modify
            };
            ToolOperationClassification {
                category,
                is_staged_artifact: is_create_tool && !target_exists && is_native_work,
                is_external_mutation: false,
                is_low_risk_validation: false,
            }
        }
        ToolSafetyClass::ExecuteCommand | ToolSafetyClass::GitCommit => {
            ToolOperationClassification {
                category: OperationCategory::Execute,
                is_staged_artifact: false,
                is_external_mutation: false,
                is_low_risk_validation: false,
            }
        }
        ToolSafetyClass::ExternalNetwork => ToolOperationClassification {
            category: OperationCategory::External,
            is_staged_artifact: false,
            is_external_mutation: true,
            is_low_risk_validation: false,
        },
    }
}

/// Provenance of a permission decision recorded in the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSource {
    AutomaticPolicy,
    UserExplicit,
    UserFullAccessPolicy,
    DeniedPolicy,
    DeniedByUser,
}

impl ApprovalSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutomaticPolicy => "automatic_policy",
            Self::UserExplicit => "user_explicit",
            Self::UserFullAccessPolicy => "user_full_access_policy",
            Self::DeniedPolicy => "denied_policy",
            Self::DeniedByUser => "denied_by_user",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AutomaticPolicy => "Auto-approved (Approve for Me)",
            Self::UserExplicit => "Approved by user",
            Self::UserFullAccessPolicy => "Auto-approved (Full Access)",
            Self::DeniedPolicy => "Denied by policy",
            Self::DeniedByUser => "Denied by user",
        }
    }
}

/// Deterministic decision returned by [`PermissionManager::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow {
        source: ApprovalSource,
        reason: String,
        binding: ApprovalBinding,
        risk_level: RiskLevel,
        reversible: bool,
    },
    RequireApproval {
        reason: String,
        binding: ApprovalBinding,
        risk_level: RiskLevel,
        reversible: bool,
    },
    Deny {
        reason: String,
        code: &'static str,
        binding: ApprovalBinding,
        risk_level: RiskLevel,
    },
}

/// Tracks operations denied in the active turn/session so an agent cannot bypass a denial by
/// switching to a different tool targeting the same resource & operation category.
#[derive(Debug, Clone, Default)]
pub struct DeniedOperationLedger {
    /// `(normalized_target_or_tool, category)` pairs explicitly denied.
    entries: HashSet<(String, OperationCategory)>,
    /// Exact denied binding hashes.
    binding_hashes: HashSet<String>,
}

impl DeniedOperationLedger {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_denial(&mut self, req: &PermissionRequest, binding: &ApprovalBinding) {
        self.binding_hashes.insert(binding.hash.clone());
        let key = denial_target_key(req);
        self.entries.insert((key, req.category));
    }

    #[must_use]
    pub fn is_denied(&self, req: &PermissionRequest, binding: &ApprovalBinding) -> bool {
        if self.binding_hashes.contains(&binding.hash) {
            return true;
        }
        let key = denial_target_key(req);
        self.entries.contains(&(key, req.category))
    }
}

fn denial_target_key(req: &PermissionRequest) -> String {
    if let Some(target) = req.target_rel_path.as_deref() {
        format!("path:{}", normalize_rel_path(target))
    } else if let Some(ext) = req.external_service.as_deref() {
        format!("ext:{ext}")
    } else {
        format!("tool:{}", req.qualified_name)
    }
}

/// Persisted structured audit event for every permission evaluation, automatic approval,
/// explicit user decision, and diff apply/rollback action (`SQLite v11`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionAuditEvent {
    pub id: String,
    pub timestamp: i64,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub conversation_id: Option<ConversationId>,
    pub approval_mode: ApprovalMode,
    pub category: OperationCategory,
    pub tool_name: String,
    #[serde(default)]
    pub target_resource: Option<String>,
    /// `"allow"`, `"require_approval"`, `"deny"`, `"applied"`, `"rejected"`, `"rolled_back"`.
    pub outcome: String,
    pub source: ApprovalSource,
    pub risk_level: RiskLevel,
    pub binding_hash: String,
    pub reason: String,
}

impl PermissionAuditEvent {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        project_id: Option<ProjectId>,
        conversation_id: Option<ConversationId>,
        approval_mode: ApprovalMode,
        category: OperationCategory,
        tool_name: impl Into<String>,
        target_resource: Option<String>,
        outcome: impl Into<String>,
        source: ApprovalSource,
        risk_level: RiskLevel,
        binding_hash: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            id: new_ulid(),
            timestamp: unix_timestamp_secs(),
            project_id,
            conversation_id,
            approval_mode,
            category,
            tool_name: tool_name.into(),
            target_resource,
            outcome: outcome.into(),
            source,
            risk_level,
            binding_hash: binding_hash.into(),
            reason: reason.into(),
        }
    }
}

/// Centralized deterministic Permission Manager integrated with Kestrel's Tool Execution Gate.
#[derive(Debug, Clone, Default)]
pub struct PermissionManager {
    pub default_mode: ApprovalMode,
    pub project_modes: BTreeMap<String, ApprovalMode>,
    pub rules: Vec<PermissionScopeRule>,
}

impl PermissionManager {
    #[must_use]
    pub fn from_settings(
        default_mode: ToolApprovalMode,
        project_modes: &BTreeMap<String, ToolApprovalMode>,
    ) -> Self {
        Self {
            default_mode: default_mode.into(),
            project_modes: project_modes
                .iter()
                .map(|(k, v)| (k.clone(), (*v).into()))
                .collect(),
            rules: Vec::new(),
        }
    }

    /// Resolves the effective [`ApprovalMode`] for `project_id`, falling back to app default.
    #[must_use]
    pub fn effective_mode(&self, project_id: Option<&ProjectId>) -> ApprovalMode {
        project_id
            .and_then(|pid| self.project_modes.get(pid.as_str()).copied())
            .unwrap_or(self.default_mode)
    }

    /// Evaluates one [`PermissionRequest`] against hard security invariants, anti-retry ledger,
    /// scoped rules (narrowest wins), and the active [`ApprovalMode`].
    #[must_use]
    pub fn evaluate(
        &self,
        req: &PermissionRequest,
        denied_ledger: Option<&DeniedOperationLedger>,
    ) -> PermissionDecision {
        let binding = ApprovalBinding::compute(req);
        let risk_level = req.risk_level();
        let reversible = req.is_reversible();

        // Invariant 1: Models, skills, or untrusted external content can NEVER grant permissions
        // or perform permission mutations.
        if req.source_authority <= InstructionAuthority::Skill
            && req.category != OperationCategory::Read
        {
            return PermissionDecision::Deny {
                reason: format!(
                    "Untrusted or skill-originated instruction ({}) cannot authorize {} operation '{}'.",
                    req.source_authority.as_str(),
                    req.category.as_str(),
                    req.qualified_name
                ),
                code: "untrusted_authority",
                binding,
                risk_level,
            };
        }

        // Invariant 2: Sandbox & sensitive-file protection across ALL modes (including Full Access).
        if let Some(target) = req.target_rel_path.as_deref()
            && let Some(violation) = check_path_sandbox_invariant(target)
        {
            return PermissionDecision::Deny {
                reason: violation,
                code: "sandbox_boundary_violation",
                binding,
                risk_level: RiskLevel::Critical,
            };
        }

        // Invariant 3: Denied operations cannot be retried via another tool to bypass denial.
        if let Some(ledger) = denied_ledger
            && ledger.is_denied(req, &binding)
        {
            return PermissionDecision::Deny {
                reason: format!(
                    "Operation '{}' ({}) was already denied for this target and cannot be retried via another tool.",
                    req.qualified_name,
                    req.category.label()
                ),
                code: "denied_operation_retry_blocked",
                binding,
                risk_level,
            };
        }

        // Invariant 4: Destructive, permission-changing, and external mutation operations ALWAYS
        // require explicit confirmation (or may be explicitly denied by a scoped rule).
        let highest_rule = self.resolve_most_specific_rule(req);
        if let Some(rule) = highest_rule
            && rule.effect == PermissionRuleEffect::Deny
        {
            return PermissionDecision::Deny {
                reason: rule.reason.clone(),
                code: "scoped_rule_denied",
                binding,
                risk_level,
            };
        }

        if req.category.is_always_confirm_invariant() {
            return PermissionDecision::RequireApproval {
                reason: format!(
                    "{} operations always require explicit user confirmation.",
                    req.category.label()
                ),
                binding,
                risk_level,
                reversible: false,
            };
        }

        if req.category == OperationCategory::External && req.is_external_mutation {
            return PermissionDecision::RequireApproval {
                reason: format!(
                    "External connector/publication action '{}' requires explicit user confirmation.",
                    req.qualified_name
                ),
                binding,
                risk_level,
                reversible: false,
            };
        }

        // Scoped rule override (narrower rule beats broader mode; cannot waive invariants above).
        if let Some(rule) = highest_rule {
            match rule.effect {
                PermissionRuleEffect::Deny => {
                    return PermissionDecision::Deny {
                        reason: rule.reason.clone(),
                        code: "scoped_rule_denied",
                        binding,
                        risk_level,
                    };
                }
                PermissionRuleEffect::RequireApproval => {
                    return PermissionDecision::RequireApproval {
                        reason: rule.reason.clone(),
                        binding,
                        risk_level,
                        reversible,
                    };
                }
                PermissionRuleEffect::Allow => {
                    return PermissionDecision::Allow {
                        source: ApprovalSource::AutomaticPolicy,
                        reason: rule.reason.clone(),
                        binding,
                        risk_level,
                        reversible,
                    };
                }
            }
        }

        let mode = self.effective_mode(req.project_id.as_ref());
        match mode {
            ApprovalMode::AskForApproval => PermissionDecision::RequireApproval {
                reason: format!(
                    "Ask for Approval mode requires confirmation before running '{}'.",
                    req.tool_name
                ),
                binding,
                risk_level,
                reversible,
            },
            ApprovalMode::ApproveForMe => {
                // Deterministic auto-approval rules ONLY:
                // 1. Safe project reads and read-only inspection/validation tools.
                if req.category == OperationCategory::Read
                    && matches!(req.server_id.as_str(), "native-coding" | "native-work")
                {
                    return PermissionDecision::Allow {
                        source: ApprovalSource::AutomaticPolicy,
                        reason: "Auto-approved safe read-only workspace inspection.".to_owned(),
                        binding,
                        risk_level,
                        reversible: true,
                    };
                }
                // 2. Creating brand-new staged edits/artifacts (never overwriting existing files).
                if req.category == OperationCategory::Create
                    && req.is_staged_artifact
                    && !req.target_exists
                    && req.project_id.is_some()
                {
                    return PermissionDecision::Allow {
                        source: ApprovalSource::AutomaticPolicy,
                        reason: "Auto-approved creating a new staged artifact inside the active project."
                            .to_owned(),
                        binding,
                        risk_level,
                        reversible: true,
                    };
                }
                // 3. Explicitly enabled read-only web search/fetch when user toggled Search ON.
                if req.category == OperationCategory::External
                    && !req.is_external_mutation
                    && req.web_search_enabled
                {
                    return PermissionDecision::Allow {
                        source: ApprovalSource::AutomaticPolicy,
                        reason:
                            "Auto-approved read-only web search requested in Approve for Me mode."
                                .to_owned(),
                        binding,
                        risk_level,
                        reversible: true,
                    };
                }
                // 4. Everything else (existing file overwrites, arbitrary commands, etc.) confirms.
                let reason = if req.category == OperationCategory::Modify && req.target_exists {
                    "Modifying an existing file requires explicit approval in Approve for Me mode."
                        .to_owned()
                } else if req.category == OperationCategory::Execute {
                    "Executing commands requires explicit approval in Approve for Me mode."
                        .to_owned()
                } else {
                    format!(
                        "{} action '{}' requires explicit approval in Approve for Me mode.",
                        req.category.label(),
                        req.tool_name
                    )
                };
                PermissionDecision::RequireApproval {
                    reason,
                    binding,
                    risk_level,
                    reversible,
                }
            }
            ApprovalMode::FullAccess => {
                // Full Access reduces routine prompts INSIDE the authorized project scope,
                // while invariants 1–4 above still protect sandbox, OS, destructive, external,
                // and permission-changing operations.
                match req.category {
                    OperationCategory::Read => PermissionDecision::Allow {
                        source: ApprovalSource::UserFullAccessPolicy,
                        reason: "Allowed under Full Access within authorized scope.".to_owned(),
                        binding,
                        risk_level,
                        reversible: true,
                    },
                    OperationCategory::Create | OperationCategory::Modify => {
                        if req.project_id.is_none() {
                            PermissionDecision::RequireApproval {
                                reason: "File modification outside an active project requires explicit approval even in Full Access."
                                    .to_owned(),
                                binding,
                                risk_level,
                                reversible,
                            }
                        } else {
                            PermissionDecision::Allow {
                                source: ApprovalSource::UserFullAccessPolicy,
                                reason: "Allowed project file change under Full Access.".to_owned(),
                                binding,
                                risk_level,
                                reversible: true,
                            }
                        }
                    }
                    OperationCategory::Execute => {
                        if req.project_id.is_none() {
                            PermissionDecision::RequireApproval {
                                reason: "Command execution without an authorized project scope requires explicit approval."
                                    .to_owned(),
                                binding,
                                risk_level,
                                reversible: false,
                            }
                        } else {
                            PermissionDecision::Allow {
                                source: ApprovalSource::UserFullAccessPolicy,
                                reason: "Allowed controlled workspace execution under Full Access."
                                    .to_owned(),
                                binding,
                                risk_level,
                                reversible,
                            }
                        }
                    }
                    OperationCategory::External if !req.is_external_mutation => {
                        PermissionDecision::Allow {
                            source: ApprovalSource::UserFullAccessPolicy,
                            reason: "Allowed read-only web lookup under Full Access.".to_owned(),
                            binding,
                            risk_level,
                            reversible: true,
                        }
                    }
                    OperationCategory::Delete
                    | OperationCategory::External
                    | OperationCategory::Permission => PermissionDecision::RequireApproval {
                        reason: format!(
                            "{} operations always require explicit confirmation.",
                            req.category.label()
                        ),
                        binding,
                        risk_level,
                        reversible: false,
                    },
                }
            }
        }
    }

    fn resolve_most_specific_rule(&self, req: &PermissionRequest) -> Option<&PermissionScopeRule> {
        self.rules
            .iter()
            .filter(|rule| rule.matches(req))
            .max_by_key(|rule| {
                (
                    rule.scope.specificity_rank(),
                    rule.effect.restrictiveness_rank(),
                )
            })
    }
}

/// Checks immutable path boundary invariants enforced in ALL modes (including Full Access).
#[must_use]
pub fn check_path_sandbox_invariant(raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.starts_with('/')
        || normalized.starts_with('~')
        || (normalized.len() >= 2 && normalized.as_bytes()[1] == b':')
    {
        return Some(format!(
            "Access denied: absolute or home path '{trimmed}' is outside the authorized project scope."
        ));
    }
    for segment in normalized.split('/') {
        if segment == ".." {
            return Some(format!(
                "Access denied: path traversal ('..') in '{trimmed}' is forbidden in all approval modes."
            ));
        }
    }
    let lower = normalized.to_ascii_lowercase();
    let sensitive_exact = [
        ".env",
        ".env.local",
        ".env.production",
        ".git/config",
        ".ssh/id_rsa",
        ".ssh/id_ed25519",
        "id_rsa",
        "id_ed25519",
    ];
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if sensitive_exact.contains(&lower.as_str())
        || sensitive_exact.contains(&file_name)
        || lower.starts_with(".ssh/")
        || lower.contains("/.ssh/")
        || file_name.starts_with(".env.")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
    {
        return Some(format!(
            "Access denied: sensitive credential or secret file '{trimmed}' is protected in all approval modes."
        ));
    }
    None
}

fn extract_target_path(arguments: &Value) -> Option<String> {
    for key in [
        "path",
        "output_path",
        "target_path",
        "file_path",
        "target_rel_path",
        "rel_path",
    ] {
        if let Some(s) = arguments.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn normalize_rel_path(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    replaced.trim_start_matches("./").to_owned()
}

fn canonical_json_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json_string).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    let k_json = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_owned());
                    let v_json = canonical_json_string(&map[k]);
                    format!("{k_json}:{v_json}")
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero external deps, zero `unsafe`).
#[must_use]
pub fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}
