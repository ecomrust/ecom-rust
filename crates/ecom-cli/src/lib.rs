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
        #[arg(help = ecom_app::plugin_sources_help())]
        source: String,
        /// Grant every still-requested capability and activate when none remain
        #[arg(long)]
        approve: bool,
    },
    /// Grant or deny one requested capability
    Capability {
        #[command(subcommand)]
        command: CapabilityCommand,
    },
    /// Grant every still-requested capability on a pending version
    Approve {
        /// Plugin id and version, as plugin@version
        plugin_version: String,
    },
    /// Reject a pending plugin version
    Reject {
        /// Plugin id and version, as plugin@version
        plugin_version: String,
    },
    /// Restore the standby plugin version
    Rollback {
        /// Plugin id
        plugin: String,
    },
    /// Disable a plugin and keep its data until purge
    Uninstall {
        /// Plugin id
        plugin: String,
    },
    /// Drop kept plugin data after uninstall
    Purge {
        /// Plugin id
        plugin: String,
    },
    /// Set a failure-policy override
    Policy {
        /// Plugin id
        plugin: String,
        /// Extension point, provider contract, or *
        point: String,
        /// fail, skip, fallback, or retry
        policy: String,
        /// Provider used when policy is fallback
        #[arg(long)]
        fallback: Option<String>,
    },
    /// Write a Rust plugin project
    New {
        /// Plugin id, as publisher.name
        id: String,
        /// Directory to create. Defaults to the plugin id.
        #[arg(long)]
        path: Option<String>,
    },
    /// Compile, checksum, and sign a plugin package
    Build {
        /// Plugin project directory
        #[arg(default_value = ".")]
        path: String,
        /// 32-byte signing key. Defaults to keys/local.sec
        #[arg(long)]
        key: Option<String>,
    },
    /// Rebuild a local plugin and install it into a development server
    Dev {
        /// Plugin project directory
        #[arg(default_value = ".")]
        path: String,
        /// Build and install once, then exit
        #[arg(long)]
        once: bool,
    },
}

#[derive(Subcommand)]
enum CapabilityCommand {
    /// Grant one requested capability
    Grant {
        /// Plugin id and version, as plugin@version
        plugin_version: String,
        kind: String,
        #[arg(default_value = "")]
        value: String,
    },
    /// Deny one requested capability
    Deny {
        /// Plugin id and version, as plugin@version
        plugin_version: String,
        kind: String,
        #[arg(default_value = "")]
        value: String,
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
            command: PluginCommand::Install { source, approve },
        }) => run_async(ecom_app::plugin_install_with(&source, approve)),
        Some(Command::Plugin {
            command:
                PluginCommand::Capability {
                    command:
                        CapabilityCommand::Grant {
                            plugin_version,
                            kind,
                            value,
                        },
                },
        }) => run_async(ecom_app::plugin_capability_grant(
            &plugin_version,
            &kind,
            &value,
        )),
        Some(Command::Plugin {
            command:
                PluginCommand::Capability {
                    command:
                        CapabilityCommand::Deny {
                            plugin_version,
                            kind,
                            value,
                        },
                },
        }) => run_async(ecom_app::plugin_capability_deny(
            &plugin_version,
            &kind,
            &value,
        )),
        Some(Command::Plugin {
            command: PluginCommand::Approve { plugin_version },
        }) => run_async(ecom_app::plugin_approve(&plugin_version)),
        Some(Command::Plugin {
            command: PluginCommand::Reject { plugin_version },
        }) => run_async(ecom_app::plugin_reject(&plugin_version)),
        Some(Command::Plugin {
            command: PluginCommand::Rollback { plugin },
        }) => run_async(ecom_app::plugin_rollback(&plugin)),
        Some(Command::Plugin {
            command: PluginCommand::Uninstall { plugin },
        }) => run_async(ecom_app::plugin_uninstall(&plugin)),
        Some(Command::Plugin {
            command: PluginCommand::Purge { plugin },
        }) => run_async(ecom_app::plugin_purge(&plugin)),
        Some(Command::Plugin {
            command:
                PluginCommand::Policy {
                    plugin,
                    point,
                    policy,
                    fallback,
                },
        }) => run_async(ecom_app::plugin_policy(
            &plugin,
            &point,
            &policy,
            fallback.as_deref(),
        )),
        Some(Command::Plugin {
            command: PluginCommand::New { id, path },
        }) => match plugin_new(&id, path.as_deref()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Plugin {
            command: PluginCommand::Build { path, key },
        }) => match plugin_build(&path, key.as_deref()) {
            Ok(out) => {
                println!("{}", out.display());
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Plugin {
            command: PluginCommand::Dev { path, once },
        }) => run_async(ecom_app::plugin_dev(&path, once)),
        None => {
            let _ = <Cli as clap::CommandFactory>::command().print_help();
            println!();
            ExitCode::SUCCESS
        }
    }
}

/// Writes a plugin project. Tests call this without parsing argv.
pub fn plugin_new(
    id: &str,
    path: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let dir = std::path::PathBuf::from(path.unwrap_or(id));
    let sdk = ecom_plugin_host::find_sdk(&std::env::current_dir()?)?;
    ecom_plugin_host::plugin_new(id, &dir, &sdk)?;
    Ok(())
}

/// Builds and signs a plugin package.
pub fn plugin_build(
    path: &str,
    key: Option<&str>,
) -> Result<std::path::PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let out = ecom_plugin_host::plugin_build(
        std::path::Path::new(path),
        key.map(std::path::Path::new),
    )?;
    Ok(out)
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
