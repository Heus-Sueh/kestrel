use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;

use kestrel_cli::{CliCommand, CliIo, ToolApprovalPolicy, parse_args, run_cli};
use tokio_util::sync::CancellationToken;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::EnvFilter;

fn init_tracing(log_level: Option<&str>) {
    let filter = match log_level {
        Some(directive) => EnvFilter::try_new(directive)
            .unwrap_or_else(|_| EnvFilter::new(LevelFilter::WARN.to_string())),
        None => EnvFilter::builder()
            .with_default_directive(LevelFilter::WARN.into())
            .from_env_lossy(),
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_target(false)
        .try_init();
}

fn main() -> ExitCode {
    let parsed = match parse_args(std::env::args_os().skip(1)) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("error: {err}\n\nRun `kestrel --help` for usage.");
            return ExitCode::from(2);
        }
    };

    init_tracing(parsed.global.log_level.as_deref());

    let needs_stdin = matches!(
        &parsed.command,
        CliCommand::Chat(args) if matches!(args.prompt.as_deref(), Some("-") | None)
    );
    let stdin_prompt = if needs_stdin && !io::stdin().is_terminal() {
        let mut buf = String::new();
        if io::stdin().read_to_string(&mut buf).is_ok() {
            Some(buf)
        } else {
            None
        }
    } else {
        None
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("kestrel-cli")
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let cancel = CancellationToken::new();
    let cancel_signal = cancel.clone();
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel_signal.cancel();
        }
    });

    let allow_prompt = matches!(
        &parsed.command,
        CliCommand::Chat(args) if args.tool_policy == ToolApprovalPolicy::Prompt
    );

    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let mut cli_io = CliIo {
        stdout: &mut stdout,
        stderr: &mut stderr,
        stdin_prompt,
        cancel,
        prompt_tool_approval: Box::new(move |req| {
            if !allow_prompt {
                return false;
            }
            let mut err_out = io::stderr();
            let _ = writeln!(
                err_out,
                "\n[kestrel] Model requested MCP tool '{}' on server '{}':\n{}\nApprove? [y/N]: ",
                req.tool_name, req.server_name, req.arguments_pretty
            );
            let _ = err_out.flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).is_ok() {
                matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
            } else {
                false
            }
        }),
    };

    match rt.block_on(run_cli(parsed, &mut cli_io)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr(), "error: {err}");
            ExitCode::FAILURE
        }
    }
}
