//! Headless CLI library for Kestrel (`kestrel-cli`), built strictly on `kestrel-core`,
//! `kestrel-storage`, and `kestrel-providers` with zero GUI (`egui`/`eframe`) dependencies.

pub mod args;
pub mod eval;
pub mod paths;
pub mod runtime;

pub use args::{
    ChatArgs, CliCommand, CliParseError, EvalArgs, GlobalOptions, HELP_TEXT, ParsedCli,
    ResearchArgs, ToolApprovalPolicy, parse_args,
};
pub use paths::AppPaths;
pub use runtime::{CliIo, CliRunError, run_cli};
