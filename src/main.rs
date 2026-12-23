use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use faultline::cli::{resolve_cli, Cli, CliAction};
use faultline::proxy;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli = Cli::parse();
    let action = match resolve_cli(cli) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    match action {
        CliAction::Check { path, config } => {
            let seed_display = config
                .seed
                .map(|s| s.to_string())
                .unwrap_or_else(|| "random".to_string());
            println!(
                "✓ {} is valid ({} -> {}, {} rules, seed: {})",
                path.display(),
                config.listen,
                config.upstream,
                config.rules.len(),
                seed_display
            );
            ExitCode::SUCCESS
        }
        CliAction::Run(config) => match proxy::run_proxy(config).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
    }
}
