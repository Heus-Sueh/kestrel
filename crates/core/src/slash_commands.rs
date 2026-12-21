//! Deterministic Slash Commands (`Task 97415`).
//!
//! Pure-Rust parser and catalog for composer slash commands (`/plan`, `/status`, `/compact`,
//! `/diff`, `/code`, `/doc`, `/sql`, `/study`, `/trace`). Zero I/O, zero LLM calls, zero
//! permission bypass: commands only switch UI panels/harnesses or submit ordinary user prompts
//! through the existing runtime approval pipeline.

use serde::{Deserialize, Serialize};

use crate::harness::HarnessId;

/// Closed set of built-in deterministic slash commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlashCommand {
    Plan,
    Status,
    Compact,
    Diff,
    Code,
    Doc,
    Sql,
    Study,
    Research,
    Trace,
    Remember,
}

/// Metadata used for composer autocomplete and help rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub command: SlashCommand,
    pub trigger: &'static str,
    pub description: &'static str,
    pub target_harness: Option<HarnessId>,
    pub accepts_args: bool,
}

/// Parsed deterministic slash invocation separated from any trailing prompt text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSlashCommand {
    pub command: SlashCommand,
    pub args: String,
}

/// Ordered catalog of built-in deterministic slash commands.
pub const SLASH_COMMAND_SPECS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        command: SlashCommand::Plan,
        trigger: "/plan",
        description: "Toggle Plan Mode or create a plan for your prompt.",
        target_harness: None,
        accepts_args: true,
    },
    SlashCommandSpec {
        command: SlashCommand::Status,
        trigger: "/status",
        description: "Open live Agent Activity status panel.",
        target_harness: None,
        accepts_args: false,
    },
    SlashCommandSpec {
        command: SlashCommand::Compact,
        trigger: "/compact",
        description: "Open Context Inspector to review budget & compaction.",
        target_harness: None,
        accepts_args: false,
    },
    SlashCommandSpec {
        command: SlashCommand::Diff,
        trigger: "/diff",
        description: "Open Workspace Files & Staged Diff review.",
        target_harness: None,
        accepts_args: false,
    },
    SlashCommandSpec {
        command: SlashCommand::Code,
        trigger: "/code",
        description: "Switch session to Coding Harness.",
        target_harness: Some(HarnessId::Code),
        accepts_args: true,
    },
    SlashCommandSpec {
        command: SlashCommand::Doc,
        trigger: "/doc",
        description: "Switch session to Work / Document Harness.",
        target_harness: Some(HarnessId::Work),
        accepts_args: true,
    },
    SlashCommandSpec {
        command: SlashCommand::Sql,
        trigger: "/sql",
        description: "Switch session to Work Harness for read-only SQL analysis.",
        target_harness: Some(HarnessId::Work),
        accepts_args: true,
    },
    SlashCommandSpec {
        command: SlashCommand::Study,
        trigger: "/study",
        description: "Open Learn Mode (Study Notebooks).",
        target_harness: Some(HarnessId::Learn),
        accepts_args: false,
    },
    SlashCommandSpec {
        command: SlashCommand::Research,
        trigger: "/research",
        description: "Run verifiable web research (or switch to Research Harness when empty).",
        target_harness: Some(HarnessId::Research),
        accepts_args: true,
    },
    SlashCommandSpec {
        command: SlashCommand::Trace,
        trigger: "/trace",
        description: "Open the full Activity & execution trace page.",
        target_harness: None,
        accepts_args: false,
    },
    SlashCommandSpec {
        command: SlashCommand::Remember,
        trigger: "/remember",
        description: "Save a durable note or decision to memory (UserConfirmed).",
        target_harness: None,
        accepts_args: true,
    },
];

impl SlashCommand {
    #[must_use]
    pub const fn spec(self) -> &'static SlashCommandSpec {
        let mut i = 0;
        while i < SLASH_COMMAND_SPECS.len() {
            if SLASH_COMMAND_SPECS[i].command as u8 == self as u8 {
                return &SLASH_COMMAND_SPECS[i];
            }
            i += 1;
        }
        &SLASH_COMMAND_SPECS[0]
    }
}

/// Parses a leading deterministic slash command (e.g. `"/code fix tests"`).
///
/// Unknown `/...` inputs return `None` so ordinary user text (like URLs or file paths) is never
/// swallowed.
#[must_use]
pub fn parse_slash_command(input: &str) -> Option<ParsedSlashCommand> {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let (head, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((h, r)) => (h, r.trim()),
        None => (trimmed, ""),
    };
    let lower = head.to_ascii_lowercase();
    let spec = SLASH_COMMAND_SPECS.iter().find(|s| s.trigger == lower)?;
    Some(ParsedSlashCommand {
        command: spec.command,
        args: rest.to_owned(),
    })
}

/// Returns slash command autocomplete suggestions when the composer starts with `/token`.
#[must_use]
pub fn slash_command_suggestions(input: &str) -> Vec<&'static SlashCommandSpec> {
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') || trimmed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    SLASH_COMMAND_SPECS
        .iter()
        .filter(|s| s.trigger.starts_with(&lower))
        .collect()
}
