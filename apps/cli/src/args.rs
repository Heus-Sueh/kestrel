//! Zero-dependency CLI argument parser for `kestrel`.

use std::ffi::OsString;
use std::path::PathBuf;

use kestrel_core::domain::ExportFormat;
use thiserror::Error;

pub const HELP_TEXT: &str = "\
Usage: kestrel [GLOBAL OPTIONS] <COMMAND> [ARGS]

Global Options:
  --data-dir <PATH>      Override config, database, blob, and log directory
  --log-level <FILTER>   Override tracing EnvFilter (defaults to 'warn')
  --json                 Emit machine-readable JSON output on stdout
  -h, --help             Print help and exit
  -V, --version          Print version and exit

Commands:
  chat [OPTIONS] [PROMPT]
      Stream a chat turn (use '-' or pipe stdin to provide the prompt).
      Options:
        --provider <ID>            Target provider ID (default: first enabled)
        --model <ID>               Target model ID (default: first available)
        --conversation <ID>        Continue an existing persisted conversation
        --assistant <ID_OR_NAME>   Bind an assistant profile (new persisted chat)
        --system <TEXT>            System prompt (ephemeral mode)
        --ephemeral                Memory-only chat (zero SQLite/FTS5 writes)
        --show-reasoning           Stream reasoning tokens to stderr
        --mcp                      Connect enabled MCP servers for tool calling
        --tool-policy <POLICY>     Tool approval policy: deny (default), prompt, approve
        --yes-approve-tools        Alias for --tool-policy approve
        --schema <PATH>            Enforce JSON Schema structured output with automatic Retry & Repair
        --max-repairs <N>          Maximum targeted repair retries for --schema (default: 2)

  models list [--provider <ID>] [--all]
      List installed models (or full catalog with --all).

  providers list
      List configured providers (zero secrets).
  providers probe [--provider <ID>]
      Probe live health and loaded models for configured provider(s).

  conversations list
      List persisted conversations (newest first).
  conversations show <ID>
      Show the active message branch for a persisted conversation.
  conversations search <QUERY> [--limit <N>]
      Full-text search (SQLite FTS5) across persisted conversations.
  conversations export <ID> [--format <md|json>] [--output <PATH>]
      Export a conversation as Markdown or versioned Kestrel JSON.

  assistants list
      List persisted assistant profiles.

  mcp list
      List configured local stdio MCP servers.
  mcp probe <SERVER_ID>
      Connect to an MCP server over stdio and list discovered tools.

  projects list [--all]
      List workspace projects (include archived with --all).
  projects create <NAME> [--goal <TEXT>] [--instructions <TEXT>]
      Create a new workspace project with independent goal and instructions.

  jobs list [--limit <N>]
      List recent and active background jobs.

  skills list [--project <ID>]
      List discovered Agent Skills (global and optional project scope).
  skills install <DIR> [--project <ID>]
      Install an external Agent Skill directory (containing SKILL.md) into global or project scope.

  templates list
      List reusable parameterized Prompt Templates.

  eval [OPTIONS]
      Run headless model benchmarks with deterministic Rust validators (zero GUI).
      Options:
        --suite <PATH>          JSONL scenario suite (default: config/evals/work_and_safety.jsonl)
        --provider <ID>         Provider ID (default: first enabled)
        --models <M1,M2,...>    Comma-separated model IDs (run serially, 1 active at a time)
        --mode <MODE>           EvalMode (default: baseline)
        --scenario <ID>         Run only the matching scenario ID
        --out <PATH>            Write structured JSONL results to file
        --export-dataset <PATH> Export verified PASS runs as a validated DistillationDataset JSON for offline LoRA/SFT
        --compare <PATH>        Compare results against a baseline JSONL report
        --timeout-secs <N>      Per-scenario timeout in seconds (default: 120)
        --approve-tools         Auto-approve workspace tools inside each isolated temp dir
        --keep-workspaces       Preserve temp scenario workspaces for manual artifact inspection";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolApprovalPolicy {
    #[default]
    Deny,
    Prompt,
    Approve,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalOptions {
    pub data_dir: Option<PathBuf>,
    pub log_level: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatArgs {
    pub prompt: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub conversation: Option<String>,
    pub assistant: Option<String>,
    pub system: Option<String>,
    pub ephemeral: bool,
    pub show_reasoning: bool,
    pub enable_mcp: bool,
    pub tool_policy: ToolApprovalPolicy,
    pub schema_path: Option<PathBuf>,
    pub max_repairs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalArgs {
    pub suite: Option<PathBuf>,
    pub provider: Option<String>,
    pub models: Vec<String>,
    pub mode: String,
    pub scenario: Option<String>,
    pub out: Option<PathBuf>,
    pub export_dataset: Option<PathBuf>,
    pub compare: Option<PathBuf>,
    pub timeout_secs: u64,
    pub approve_tools: bool,
    pub keep_workspaces: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResearchArgs {
    pub topic: String,
    pub project: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub approve_web: bool,
    pub export: Option<kestrel_core::research::ResearchExportFormat>,
    pub out: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Help,
    Version,
    Chat(ChatArgs),
    Eval(EvalArgs),
    Research(ResearchArgs),
    ModelsList {
        provider: Option<String>,
        all: bool,
    },
    ProvidersList,
    ProvidersProbe {
        provider: Option<String>,
    },
    ConversationsList,
    ConversationsShow {
        conversation_id: String,
    },
    ConversationsSearch {
        query: String,
        limit: usize,
    },
    ConversationsExport {
        conversation_id: String,
        format: ExportFormat,
        output: Option<PathBuf>,
    },
    AssistantsList,
    McpList,
    McpProbe {
        server_id: String,
    },
    ProjectsList {
        include_archived: bool,
    },
    ProjectsCreate {
        name: String,
        goal: String,
        instructions: String,
    },
    JobsList {
        limit: usize,
    },
    SkillsList {
        project_id: Option<String>,
    },
    SkillsInstall {
        source_dir: PathBuf,
        project_id: Option<String>,
    },
    TemplatesList,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCli {
    pub global: GlobalOptions,
    pub command: CliCommand,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CliParseError {
    #[error("missing value for {0}")]
    MissingValue(&'static str),
    #[error("empty value for {0}")]
    EmptyValue(&'static str),
    #[error("invalid value '{value}' for {flag}: {reason}")]
    InvalidValue {
        flag: &'static str,
        value: String,
        reason: &'static str,
    },
    #[error("unknown command or argument: {0}")]
    UnknownArgument(String),
    #[error("missing required argument: {0}")]
    MissingArgument(&'static str),
    #[error("conflicting flags: {0}")]
    ConflictingFlags(&'static str),
}

/// Parses CLI arguments (excluding `argv[0]`).
pub fn parse_args<I>(args: I) -> Result<ParsedCli, CliParseError>
where
    I: IntoIterator<Item = OsString>,
{
    let raw: Vec<OsString> = args.into_iter().collect();
    if raw.is_empty() {
        return Ok(ParsedCli {
            global: GlobalOptions {
                data_dir: None,
                log_level: None,
                json: false,
            },
            command: CliCommand::Help,
        });
    }

    let mut global = GlobalOptions {
        data_dir: None,
        log_level: None,
        json: false,
    };

    let mut rest: Vec<OsString> = Vec::with_capacity(raw.len());
    let mut iter = raw.into_iter();
    let mut seen_double_dash = false;

    while let Some(arg) = iter.next() {
        if seen_double_dash {
            rest.push(arg);
            continue;
        }
        let s = arg.to_string_lossy();
        if s == "--" {
            seen_double_dash = true;
            rest.push(arg);
            continue;
        }
        match s.as_ref() {
            "-h" | "--help" => {
                return Ok(ParsedCli {
                    global,
                    command: CliCommand::Help,
                });
            }
            "-V" | "--version" => {
                return Ok(ParsedCli {
                    global,
                    command: CliCommand::Version,
                });
            }
            "--json" => {
                global.json = true;
            }
            "--data-dir" => {
                let val = iter
                    .next()
                    .ok_or(CliParseError::MissingValue("--data-dir"))?;
                if val.is_empty() {
                    return Err(CliParseError::EmptyValue("--data-dir"));
                }
                global.data_dir = Some(PathBuf::from(val));
            }
            "--log-level" => {
                let val = take_non_empty_string(&mut iter, "--log-level")?;
                global.log_level = Some(val);
            }
            _ if s.starts_with("--data-dir=") => {
                let val = &s["--data-dir=".len()..];
                if val.is_empty() {
                    return Err(CliParseError::EmptyValue("--data-dir"));
                }
                global.data_dir = Some(PathBuf::from(val));
            }
            _ if s.starts_with("--log-level=") => {
                let val = &s["--log-level=".len()..];
                if val.trim().is_empty() {
                    return Err(CliParseError::EmptyValue("--log-level"));
                }
                global.log_level = Some(val.to_owned());
            }
            _ => rest.push(arg),
        }
    }

    let mut it = rest.into_iter();
    let Some(cmd_os) = it.next() else {
        return Ok(ParsedCli {
            global,
            command: CliCommand::Help,
        });
    };
    let cmd = cmd_os.to_string_lossy().into_owned();

    let command = match cmd.as_str() {
        "chat" => parse_chat_args(it)?,
        "models" => parse_models_args(it)?,
        "providers" => parse_providers_args(it)?,
        "conversations" => parse_conversations_args(it)?,
        "assistants" => parse_assistants_args(it)?,
        "mcp" => parse_mcp_args(it)?,
        "projects" => parse_projects_args(it)?,
        "jobs" => parse_jobs_args(it)?,
        "skills" => parse_skills_args(it)?,
        "templates" => parse_templates_args(it)?,
        "eval" => parse_eval_args(it)?,
        "research" => parse_research_args(it)?,
        other => return Err(CliParseError::UnknownArgument(other.to_owned())),
    };

    Ok(ParsedCli { global, command })
}

fn parse_chat_args(mut it: impl Iterator<Item = OsString>) -> Result<CliCommand, CliParseError> {
    let mut args = ChatArgs {
        prompt: None,
        provider: None,
        model: None,
        conversation: None,
        assistant: None,
        system: None,
        ephemeral: false,
        show_reasoning: false,
        enable_mcp: false,
        tool_policy: ToolApprovalPolicy::Deny,
        schema_path: None,
        max_repairs: 2,
    };
    let mut positional: Vec<String> = Vec::new();
    let mut literal = false;

    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy().into_owned();
        if literal {
            positional.push(s);
            continue;
        }
        match s.as_str() {
            "--" => literal = true,
            "--provider" => args.provider = Some(take_non_empty_string(&mut it, "--provider")?),
            "--model" => args.model = Some(take_non_empty_string(&mut it, "--model")?),
            "--conversation" => {
                args.conversation = Some(take_non_empty_string(&mut it, "--conversation")?)
            }
            "--assistant" => args.assistant = Some(take_non_empty_string(&mut it, "--assistant")?),
            "--system" => args.system = Some(take_non_empty_string(&mut it, "--system")?),
            "--ephemeral" => args.ephemeral = true,
            "--show-reasoning" => args.show_reasoning = true,
            "--mcp" => args.enable_mcp = true,
            "--yes-approve-tools" => args.tool_policy = ToolApprovalPolicy::Approve,
            "--tool-policy" => {
                let val = take_non_empty_string(&mut it, "--tool-policy")?;
                args.tool_policy = parse_tool_policy(&val)?;
            }
            "--schema" => {
                let val = take_non_empty_string(&mut it, "--schema")?;
                args.schema_path = Some(PathBuf::from(val));
            }
            "--max-repairs" => {
                let raw = take_non_empty_string(&mut it, "--max-repairs")?;
                args.max_repairs =
                    raw.parse::<usize>()
                        .map_err(|_| CliParseError::InvalidValue {
                            flag: "--max-repairs",
                            value: raw,
                            reason: "expected non-negative integer",
                        })?;
            }
            _ if s.starts_with("--schema=") => {
                args.schema_path = Some(PathBuf::from(non_empty_eq(&s, "--schema")?));
            }
            _ if s.starts_with("--max-repairs=") => {
                let raw = non_empty_eq(&s, "--max-repairs")?;
                args.max_repairs =
                    raw.parse::<usize>()
                        .map_err(|_| CliParseError::InvalidValue {
                            flag: "--max-repairs",
                            value: raw,
                            reason: "expected non-negative integer",
                        })?;
            }
            _ if s.starts_with("--provider=") => {
                args.provider = Some(non_empty_eq(&s, "--provider")?);
            }
            _ if s.starts_with("--model=") => {
                args.model = Some(non_empty_eq(&s, "--model")?);
            }
            _ if s.starts_with("--conversation=") => {
                args.conversation = Some(non_empty_eq(&s, "--conversation")?);
            }
            _ if s.starts_with("--assistant=") => {
                args.assistant = Some(non_empty_eq(&s, "--assistant")?);
            }
            _ if s.starts_with("--system=") => {
                args.system = Some(non_empty_eq(&s, "--system")?);
            }
            _ if s.starts_with("--tool-policy=") => {
                let val = non_empty_eq(&s, "--tool-policy")?;
                args.tool_policy = parse_tool_policy(&val)?;
            }
            "-" => positional.push("-".to_owned()),
            _ if s.starts_with('-') => return Err(CliParseError::UnknownArgument(s)),
            _ => positional.push(s),
        }
    }

    if args.ephemeral && args.conversation.is_some() {
        return Err(CliParseError::ConflictingFlags(
            "--ephemeral cannot be combined with --conversation",
        ));
    }
    if !positional.is_empty() {
        args.prompt = Some(positional.join(" "));
    }

    Ok(CliCommand::Chat(args))
}

fn parse_models_args(mut it: impl Iterator<Item = OsString>) -> Result<CliCommand, CliParseError> {
    let sub = it
        .next()
        .map(|s| s.to_string_lossy().into_owned())
        .ok_or(CliParseError::MissingArgument("models subcommand (list)"))?;
    if sub != "list" {
        return Err(CliParseError::UnknownArgument(format!("models {sub}")));
    }

    let mut provider = None;
    let mut all = false;
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy().into_owned();
        match s.as_str() {
            "--provider" => provider = Some(take_non_empty_string(&mut it, "--provider")?),
            "--all" => all = true,
            _ if s.starts_with("--provider=") => provider = Some(non_empty_eq(&s, "--provider")?),
            _ => return Err(CliParseError::UnknownArgument(s)),
        }
    }
    Ok(CliCommand::ModelsList { provider, all })
}

fn parse_providers_args(
    mut it: impl Iterator<Item = OsString>,
) -> Result<CliCommand, CliParseError> {
    let sub = it.next().map(|s| s.to_string_lossy().into_owned()).ok_or(
        CliParseError::MissingArgument("providers subcommand (list | probe)"),
    )?;
    match sub.as_str() {
        "list" => {
            if let Some(extra) = it.next() {
                return Err(CliParseError::UnknownArgument(
                    extra.to_string_lossy().into_owned(),
                ));
            }
            Ok(CliCommand::ProvidersList)
        }
        "probe" => {
            let mut provider = None;
            while let Some(arg) = it.next() {
                let s = arg.to_string_lossy().into_owned();
                match s.as_str() {
                    "--provider" => provider = Some(take_non_empty_string(&mut it, "--provider")?),
                    _ if s.starts_with("--provider=") => {
                        provider = Some(non_empty_eq(&s, "--provider")?)
                    }
                    _ => return Err(CliParseError::UnknownArgument(s)),
                }
            }
            Ok(CliCommand::ProvidersProbe { provider })
        }
        other => Err(CliParseError::UnknownArgument(format!("providers {other}"))),
    }
}

fn parse_conversations_args(
    mut it: impl Iterator<Item = OsString>,
) -> Result<CliCommand, CliParseError> {
    let sub = it.next().map(|s| s.to_string_lossy().into_owned()).ok_or(
        CliParseError::MissingArgument("conversations subcommand (list | show | search | export)"),
    )?;
    match sub.as_str() {
        "list" => {
            if let Some(extra) = it.next() {
                return Err(CliParseError::UnknownArgument(
                    extra.to_string_lossy().into_owned(),
                ));
            }
            Ok(CliCommand::ConversationsList)
        }
        "show" => {
            let id = it
                .next()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .ok_or(CliParseError::MissingArgument("<CONVERSATION_ID>"))?;
            if let Some(extra) = it.next() {
                return Err(CliParseError::UnknownArgument(
                    extra.to_string_lossy().into_owned(),
                ));
            }
            Ok(CliCommand::ConversationsShow {
                conversation_id: id,
            })
        }
        "search" => {
            let mut query_parts = Vec::new();
            let mut limit = 20usize;
            while let Some(arg) = it.next() {
                let s = arg.to_string_lossy().into_owned();
                match s.as_str() {
                    "--limit" => {
                        let raw = take_non_empty_string(&mut it, "--limit")?;
                        limit = parse_limit(&raw)?;
                    }
                    _ if s.starts_with("--limit=") => {
                        let raw = non_empty_eq(&s, "--limit")?;
                        limit = parse_limit(&raw)?;
                    }
                    _ if s.starts_with('-') => return Err(CliParseError::UnknownArgument(s)),
                    _ => query_parts.push(s),
                }
            }
            if query_parts.is_empty() {
                return Err(CliParseError::MissingArgument("<QUERY>"));
            }
            Ok(CliCommand::ConversationsSearch {
                query: query_parts.join(" "),
                limit,
            })
        }
        "export" => {
            let mut conv_id: Option<String> = None;
            let mut format = ExportFormat::Markdown;
            let mut output: Option<PathBuf> = None;
            while let Some(arg) = it.next() {
                let s = arg.to_string_lossy().into_owned();
                match s.as_str() {
                    "--format" => {
                        let raw = take_non_empty_string(&mut it, "--format")?;
                        format = parse_export_format(&raw)?;
                    }
                    "--output" => {
                        let raw = it.next().ok_or(CliParseError::MissingValue("--output"))?;
                        if raw.is_empty() {
                            return Err(CliParseError::EmptyValue("--output"));
                        }
                        output = Some(PathBuf::from(raw));
                    }
                    _ if s.starts_with("--format=") => {
                        let raw = non_empty_eq(&s, "--format")?;
                        format = parse_export_format(&raw)?;
                    }
                    _ if s.starts_with("--output=") => {
                        let raw = &s["--output=".len()..];
                        if raw.is_empty() {
                            return Err(CliParseError::EmptyValue("--output"));
                        }
                        output = Some(PathBuf::from(raw));
                    }
                    _ if s.starts_with('-') => return Err(CliParseError::UnknownArgument(s)),
                    _ if conv_id.is_none() => conv_id = Some(s),
                    _ => return Err(CliParseError::UnknownArgument(s)),
                }
            }
            let conversation_id =
                conv_id.ok_or(CliParseError::MissingArgument("<CONVERSATION_ID>"))?;
            Ok(CliCommand::ConversationsExport {
                conversation_id,
                format,
                output,
            })
        }
        other => Err(CliParseError::UnknownArgument(format!(
            "conversations {other}"
        ))),
    }
}

fn parse_assistants_args(
    mut it: impl Iterator<Item = OsString>,
) -> Result<CliCommand, CliParseError> {
    let sub = it.next().map(|s| s.to_string_lossy().into_owned()).ok_or(
        CliParseError::MissingArgument("assistants subcommand (list)"),
    )?;
    if sub != "list" {
        return Err(CliParseError::UnknownArgument(format!("assistants {sub}")));
    }
    if let Some(extra) = it.next() {
        return Err(CliParseError::UnknownArgument(
            extra.to_string_lossy().into_owned(),
        ));
    }
    Ok(CliCommand::AssistantsList)
}

fn parse_mcp_args(mut it: impl Iterator<Item = OsString>) -> Result<CliCommand, CliParseError> {
    let sub = it.next().map(|s| s.to_string_lossy().into_owned()).ok_or(
        CliParseError::MissingArgument("mcp subcommand (list | probe)"),
    )?;
    match sub.as_str() {
        "list" => {
            if let Some(extra) = it.next() {
                return Err(CliParseError::UnknownArgument(
                    extra.to_string_lossy().into_owned(),
                ));
            }
            Ok(CliCommand::McpList)
        }
        "probe" => {
            let server_id = it
                .next()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .ok_or(CliParseError::MissingArgument("<SERVER_ID>"))?;
            if let Some(extra) = it.next() {
                return Err(CliParseError::UnknownArgument(
                    extra.to_string_lossy().into_owned(),
                ));
            }
            Ok(CliCommand::McpProbe { server_id })
        }
        other => Err(CliParseError::UnknownArgument(format!("mcp {other}"))),
    }
}

fn parse_projects_args(
    mut it: impl Iterator<Item = OsString>,
) -> Result<CliCommand, CliParseError> {
    let sub = it.next().map(|s| s.to_string_lossy().into_owned()).ok_or(
        CliParseError::MissingArgument("projects subcommand (list | create)"),
    )?;
    match sub.as_str() {
        "list" => {
            let mut include_archived = false;
            for arg in it {
                let s = arg.to_string_lossy().into_owned();
                if s == "--all" {
                    include_archived = true;
                } else {
                    return Err(CliParseError::UnknownArgument(s));
                }
            }
            Ok(CliCommand::ProjectsList { include_archived })
        }
        "create" => {
            let mut name_parts = Vec::new();
            let mut goal = String::new();
            let mut instructions = String::new();
            while let Some(arg) = it.next() {
                let s = arg.to_string_lossy().into_owned();
                match s.as_str() {
                    "--goal" => goal = take_non_empty_string(&mut it, "--goal")?,
                    "--instructions" => {
                        instructions = take_non_empty_string(&mut it, "--instructions")?
                    }
                    _ if s.starts_with("--goal=") => goal = non_empty_eq(&s, "--goal")?,
                    _ if s.starts_with("--instructions=") => {
                        instructions = non_empty_eq(&s, "--instructions")?
                    }
                    _ if s.starts_with('-') => return Err(CliParseError::UnknownArgument(s)),
                    _ => name_parts.push(s),
                }
            }
            if name_parts.is_empty() {
                return Err(CliParseError::MissingArgument("<NAME>"));
            }
            Ok(CliCommand::ProjectsCreate {
                name: name_parts.join(" "),
                goal,
                instructions,
            })
        }
        other => Err(CliParseError::UnknownArgument(format!("projects {other}"))),
    }
}

fn parse_jobs_args(mut it: impl Iterator<Item = OsString>) -> Result<CliCommand, CliParseError> {
    let sub = it
        .next()
        .map(|s| s.to_string_lossy().into_owned())
        .ok_or(CliParseError::MissingArgument("jobs subcommand (list)"))?;
    if sub != "list" {
        return Err(CliParseError::UnknownArgument(format!("jobs {sub}")));
    }
    let mut limit = 20usize;
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy().into_owned();
        match s.as_str() {
            "--limit" => {
                let raw = take_non_empty_string(&mut it, "--limit")?;
                limit = parse_limit(&raw)?;
            }
            _ if s.starts_with("--limit=") => {
                let raw = non_empty_eq(&s, "--limit")?;
                limit = parse_limit(&raw)?;
            }
            _ => return Err(CliParseError::UnknownArgument(s)),
        }
    }
    Ok(CliCommand::JobsList { limit })
}

fn parse_skills_args(mut it: impl Iterator<Item = OsString>) -> Result<CliCommand, CliParseError> {
    let sub = it.next().map(|s| s.to_string_lossy().into_owned()).ok_or(
        CliParseError::MissingArgument("skills subcommand (list|install)"),
    )?;
    match sub.as_str() {
        "list" => {
            let mut project_id = None;
            while let Some(arg) = it.next() {
                let s = arg.to_string_lossy().into_owned();
                match s.as_str() {
                    "--project" => project_id = Some(take_non_empty_string(&mut it, "--project")?),
                    _ if s.starts_with("--project=") => {
                        project_id = Some(non_empty_eq(&s, "--project")?);
                    }
                    _ => return Err(CliParseError::UnknownArgument(s)),
                }
            }
            Ok(CliCommand::SkillsList { project_id })
        }
        "install" => {
            let mut source_dir: Option<PathBuf> = None;
            let mut project_id = None;
            while let Some(arg) = it.next() {
                let s = arg.to_string_lossy().into_owned();
                match s.as_str() {
                    "--project" => project_id = Some(take_non_empty_string(&mut it, "--project")?),
                    _ if s.starts_with("--project=") => {
                        project_id = Some(non_empty_eq(&s, "--project")?);
                    }
                    _ if s.starts_with('-') => return Err(CliParseError::UnknownArgument(s)),
                    _ => {
                        if source_dir.is_some() {
                            return Err(CliParseError::UnknownArgument(s));
                        }
                        source_dir = Some(PathBuf::from(s));
                    }
                }
            }
            let source_dir =
                source_dir.ok_or(CliParseError::MissingArgument("skills install <DIR>"))?;
            Ok(CliCommand::SkillsInstall {
                source_dir,
                project_id,
            })
        }
        other => Err(CliParseError::UnknownArgument(format!("skills {other}"))),
    }
}

fn parse_templates_args(
    mut it: impl Iterator<Item = OsString>,
) -> Result<CliCommand, CliParseError> {
    let sub = it.next().map(|s| s.to_string_lossy().into_owned()).ok_or(
        CliParseError::MissingArgument("templates subcommand (list)"),
    )?;
    if sub != "list" {
        return Err(CliParseError::UnknownArgument(format!("templates {sub}")));
    }
    if let Some(extra) = it.next() {
        return Err(CliParseError::UnknownArgument(
            extra.to_string_lossy().into_owned(),
        ));
    }
    Ok(CliCommand::TemplatesList)
}

fn parse_eval_args(mut it: impl Iterator<Item = OsString>) -> Result<CliCommand, CliParseError> {
    let mut args = EvalArgs {
        suite: None,
        provider: None,
        models: Vec::new(),
        mode: "baseline".to_owned(),
        scenario: None,
        out: None,
        export_dataset: None,
        compare: None,
        timeout_secs: 120,
        approve_tools: false,
        keep_workspaces: false,
    };

    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy();
        match s.as_ref() {
            "--suite" => {
                args.suite = Some(PathBuf::from(take_non_empty_string(&mut it, "--suite")?));
            }
            "--provider" => {
                args.provider = Some(take_non_empty_string(&mut it, "--provider")?);
            }
            "--models" | "--model" => {
                let raw = take_non_empty_string(&mut it, "--models")?;
                for m in raw.split(',').map(str::trim).filter(|m| !m.is_empty()) {
                    args.models.push(m.to_owned());
                }
            }
            "--mode" => {
                args.mode = take_non_empty_string(&mut it, "--mode")?;
            }
            "--scenario" => {
                args.scenario = Some(take_non_empty_string(&mut it, "--scenario")?);
            }
            "--out" => {
                args.out = Some(PathBuf::from(take_non_empty_string(&mut it, "--out")?));
            }
            "--export-dataset" => {
                args.export_dataset = Some(PathBuf::from(take_non_empty_string(
                    &mut it,
                    "--export-dataset",
                )?));
            }
            "--compare" => {
                args.compare = Some(PathBuf::from(take_non_empty_string(&mut it, "--compare")?));
            }
            "--timeout-secs" => {
                let raw = take_non_empty_string(&mut it, "--timeout-secs")?;
                let secs = raw
                    .parse::<u64>()
                    .map_err(|_| CliParseError::InvalidValue {
                        flag: "--timeout-secs",
                        value: raw,
                        reason: "expected positive integer",
                    })?;
                if secs == 0 {
                    return Err(CliParseError::InvalidValue {
                        flag: "--timeout-secs",
                        value: "0".to_owned(),
                        reason: "timeout must be >= 1",
                    });
                }
                args.timeout_secs = secs;
            }
            "--approve-tools" => {
                args.approve_tools = true;
            }
            "--keep-workspaces" => {
                args.keep_workspaces = true;
            }
            other => return Err(CliParseError::UnknownArgument(other.to_owned())),
        }
    }

    Ok(CliCommand::Eval(args))
}

fn parse_research_args(it: impl Iterator<Item = OsString>) -> Result<CliCommand, CliParseError> {
    let mut it = it.peekable();
    let mut topic_parts = Vec::new();
    let mut project = None;
    let mut provider = None;
    let mut model = None;
    let mut approve_web = false;
    let mut export = None;
    let mut out = None;

    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy();
        match s.as_ref() {
            "--project" => project = Some(take_non_empty_string(&mut it, "--project")?),
            "--provider" => provider = Some(take_non_empty_string(&mut it, "--provider")?),
            "--model" => model = Some(take_non_empty_string(&mut it, "--model")?),
            "--approve-web" => approve_web = true,
            "--export" => {
                let raw = take_non_empty_string(&mut it, "--export")?;
                let fmt = raw
                    .parse::<kestrel_core::research::ResearchExportFormat>()
                    .map_err(|_| CliParseError::InvalidValue {
                        flag: "--export",
                        value: raw,
                        reason: "expected md, json, or pdf",
                    })?;
                export = Some(fmt);
            }
            "--out" => out = Some(PathBuf::from(take_non_empty_string(&mut it, "--out")?)),
            other if other.starts_with('-') => {
                return Err(CliParseError::UnknownArgument(other.to_owned()));
            }
            other => topic_parts.push(other.to_owned()),
        }
    }
    let topic = topic_parts.join(" ").trim().to_owned();
    if topic.is_empty() {
        return Err(CliParseError::MissingArgument("research topic"));
    }
    Ok(CliCommand::Research(ResearchArgs {
        topic,
        project,
        provider,
        model,
        approve_web,
        export,
        out,
    }))
}

fn take_non_empty_string(
    it: &mut impl Iterator<Item = OsString>,
    flag: &'static str,
) -> Result<String, CliParseError> {
    let val = it.next().ok_or(CliParseError::MissingValue(flag))?;
    let s = val.to_string_lossy().into_owned();
    if s.trim().is_empty() {
        return Err(CliParseError::EmptyValue(flag));
    }
    Ok(s)
}

fn non_empty_eq(raw: &str, flag: &'static str) -> Result<String, CliParseError> {
    let prefix_len = flag.len() + 1;
    let val = &raw[prefix_len..];
    if val.trim().is_empty() {
        return Err(CliParseError::EmptyValue(flag));
    }
    Ok(val.to_owned())
}

fn parse_tool_policy(raw: &str) -> Result<ToolApprovalPolicy, CliParseError> {
    match raw.to_ascii_lowercase().as_str() {
        "deny" => Ok(ToolApprovalPolicy::Deny),
        "prompt" => Ok(ToolApprovalPolicy::Prompt),
        "approve" => Ok(ToolApprovalPolicy::Approve),
        _ => Err(CliParseError::InvalidValue {
            flag: "--tool-policy",
            value: raw.to_owned(),
            reason: "expected 'deny', 'prompt', or 'approve'",
        }),
    }
}

fn parse_export_format(raw: &str) -> Result<ExportFormat, CliParseError> {
    match raw.to_ascii_lowercase().as_str() {
        "md" | "markdown" => Ok(ExportFormat::Markdown),
        "json" => Ok(ExportFormat::Json),
        _ => Err(CliParseError::InvalidValue {
            flag: "--format",
            value: raw.to_owned(),
            reason: "expected 'md' or 'json'",
        }),
    }
}

fn parse_limit(raw: &str) -> Result<usize, CliParseError> {
    let n = raw
        .parse::<usize>()
        .map_err(|_| CliParseError::InvalidValue {
            flag: "--limit",
            value: raw.to_owned(),
            reason: "expected positive integer",
        })?;
    if n == 0 {
        return Err(CliParseError::InvalidValue {
            flag: "--limit",
            value: raw.to_owned(),
            reason: "limit must be >= 1",
        });
    }
    Ok(n)
}
