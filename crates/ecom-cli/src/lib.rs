use clap::{Parser, Subcommand};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "ecom")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Start the HTTP server
    Server,
    /// Apply database migrations as ecom_owner
    Migrate,
    /// Plugin operator commands
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
}

#[derive(Subcommand)]
enum PluginCommand {
    /// Install a plugin package
    Install {
        /// bundled:ecom.tax, bundled:ecom.payments, or a package directory
        source: String,
    },
}

pub fn run() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Server) => run_async(ecom_app::serve()),
        Some(Command::Migrate) => run_async(ecom_app::migrate()),
        Some(Command::Plugin {
            command: PluginCommand::Install { source },
        }) => run_async(ecom_app::plugin_install(&source)),
        None => {
            let _ = <Cli as clap::CommandFactory>::command().print_help();
            println!();
            ExitCode::SUCCESS
        }
    }
}

fn run_async(
    fut: impl std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>,
) -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(fut) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
