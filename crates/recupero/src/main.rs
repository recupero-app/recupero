//! Recupero: a self-hosted calendar assistant.

mod account;
mod api;
mod api_key;
mod blocks;
#[cfg(test)]
mod caldav_stub;
mod calendars;
mod health;
mod http;
mod ntfy;
#[cfg(test)]
mod plan_tests;
mod redact;
mod schedule;
mod sync;
#[cfg(test)]
mod sync_tests;
mod tasks;
mod text;
mod travel;
mod units;
mod watchdog;
mod worker;
#[cfg(test)]
mod worker_tests;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::redact::log;

#[derive(Parser)]
#[command(name = "recupero", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the worker: load the configuration, keep it up to date, read the
    /// task sources and calendars, plan the tasks into free time and report
    /// the state in status.json
    Worker(WorkerArgs),
    /// Ask a running worker whether it is healthy; for container health checks
    Healthcheck(HealthArgs),
    /// Print a JSON Schema
    Schema {
        #[arg(value_enum)]
        document: SchemaDocument,
    },
}

#[derive(Args)]
struct WorkerArgs {
    /// Directory that contains instance.json (read-only for the worker)
    #[arg(long, env = "RECUPERO_CONFIG_DIR", default_value = "/config")]
    config_dir: PathBuf,
    /// Directory for the worker's own state
    #[arg(long, env = "RECUPERO_DATA_DIR", default_value = "/data")]
    data_dir: PathBuf,
    /// Directory the worker writes status.json to
    #[arg(long, env = "RECUPERO_STATUS_DIR", default_value = "/status")]
    status_dir: PathBuf,
    /// Directory that contains the secret files the configuration refers to
    #[arg(long, env = "RECUPERO_SECRETS_DIR", default_value = "/run/secrets")]
    secrets_dir: PathBuf,
    /// Seconds between checks of instance.json when no file event arrives
    #[arg(long, env = "RECUPERO_POLL_INTERVAL", default_value_t = 30,
          value_parser = clap::value_parser!(u64).range(1..=3600))]
    poll_interval: u64,
    /// Address of the internal API for the configuration UI, or `off`.
    /// Never publish it: only the UI needs it
    #[arg(long, env = "RECUPERO_API_ADDR", default_value = "127.0.0.1:8081",
          value_parser = parse_api_addr)]
    // Spelled out so clap takes the value as a whole, not as an optional
    // `SocketAddr`: the parser itself yields the `Option`.
    api_addr: std::option::Option<SocketAddr>,
    /// File with the key every request to the internal API must carry;
    /// made at the first start if it is missing. The UI reads the same file
    #[arg(long, env = "RECUPERO_API_KEY_FILE",
          default_value = recupero_config::api_key::DEFAULT_API_KEY_FILE)]
    api_key_file: PathBuf,
    #[command(flatten)]
    health: HealthArgs,
}

#[derive(Args)]
struct HealthArgs {
    /// Address of the health check endpoint
    #[arg(long, env = "RECUPERO_HEALTH_ADDR", default_value = "0.0.0.0:8080")]
    health_addr: SocketAddr,
}

#[derive(Clone, Copy, ValueEnum)]
enum SchemaDocument {
    Instance,
    Status,
}

fn parse_api_addr(value: &str) -> Result<Option<SocketAddr>, String> {
    if value == "off" {
        Ok(None)
    } else {
        value.parse().map(Some).map_err(|e| format!("{e}"))
    }
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Worker(args) => {
            let options = worker::Options {
                config_dir: args.config_dir,
                data_dir: args.data_dir,
                status_dir: args.status_dir,
                secrets_dir: args.secrets_dir,
                poll_interval: Duration::from_secs(args.poll_interval),
                health_addr: args.health.health_addr,
                api_addr: args.api_addr,
                api_key_file: args.api_key_file,
            };
            match worker::run(&options) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    log!("error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Healthcheck(args) => match health::check(args.health_addr) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                log!("unhealthy: {error}");
                ExitCode::FAILURE
            }
        },
        Command::Schema { document } => {
            print!(
                "{}",
                match document {
                    SchemaDocument::Instance => recupero_config::instance_schema(),
                    SchemaDocument::Status => recupero_config::status_schema(),
                }
            );
            ExitCode::SUCCESS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    fn api_addr(args: &[&str]) -> Option<SocketAddr> {
        let cli = Cli::try_parse_from([&["recupero", "worker"], args].concat()).unwrap();
        let Command::Worker(worker) = cli.command else {
            panic!("not the worker");
        };
        worker.api_addr
    }

    #[test]
    fn reads_the_api_address_or_off() {
        // The environment may set it; the flag wins over it.
        assert_eq!(
            api_addr(&["--api-addr", "127.0.0.1:8081"]),
            Some("127.0.0.1:8081".parse().unwrap())
        );
        assert_eq!(
            api_addr(&["--api-addr", "0.0.0.0:9000"]),
            Some("0.0.0.0:9000".parse().unwrap())
        );
        assert_eq!(api_addr(&["--api-addr", "off"]), None);
        assert!(Cli::try_parse_from(["recupero", "worker", "--api-addr", "nonsense"]).is_err());
    }
}
