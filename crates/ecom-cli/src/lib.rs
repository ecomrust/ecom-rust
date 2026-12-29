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
    /// First-run setup commands
    Setup {
        #[command(subcommand)]
        command: SetupCommand,
    },
    /// API key operator commands
    ApiKeys {
        #[command(subcommand)]
        command: ApiKeyCommand,
    },
    /// Plugin operator commands
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
}

#[derive(Subcommand)]
enum SetupCommand {
    /// Rotate the setup token and print the setup URL
    Token,
}

#[derive(Subcommand)]
enum ApiKeyCommand {
    /// Create an API key and print its token
    Create {
        #[arg(long)]
        name: String,
        #[arg(long, value_enum)]
        kind: Kind,
        /// Comma-separated permission keys for a secret key
        #[arg(long, value_delimiter = ',')]
        scopes: Vec<String>,
        /// Channel code for a publishable key
        #[arg(long)]
        channel: Option<String>,
        /// Mark a publishable key as held by a storefront server
        #[arg(long)]
        server_side: bool,
        /// Store id; required when several stores exist
        #[arg(long)]
        store: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Kind {
    Publishable,
    Secret,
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
        Some(Command::Setup {
            command: SetupCommand::Token,
        }) => run_async(ecom_app::operator::setup_token()),
        Some(Command::ApiKeys {
            command:
                ApiKeyCommand::Create {
                    name,
                    kind,
                    scopes,
                    channel,
                    server_side,
                    store,
                },
        }) => run_async(ecom_app::operator::create_api_key(
            ecom_app::operator::NewApiKey {
                name,
                kind: match kind {
                    Kind::Publishable => ecom_app::operator::KeyKind::Publishable,
                    Kind::Secret => ecom_app::operator::KeyKind::Secret,
                },
                scopes,
                channel,
                server_side,
                store,
            },
        )),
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
