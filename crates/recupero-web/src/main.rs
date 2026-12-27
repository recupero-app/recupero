//! `recupero-web`: the configuration UI of Recupero.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use recupero_web::Options;
use recupero_web::auth::SecureCookie;
use recupero_web::store::Retention;
use recupero_web::throttle::Cidr;

#[derive(Parser)]
#[command(name = "recupero-web", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the configuration UI
    // Boxed: its many options would make every command as large.
    Serve(Box<ServeArgs>),
    /// Ask a running UI whether it is healthy; for container health checks
    Healthcheck(AddrArgs),
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum AuthMode {
    /// Token and TOTP code
    Totp,
    /// No login: only behind something that already checks who may enter
    None,
}

#[derive(Args)]
struct AddrArgs {
    /// Address to serve the UI on
    #[arg(long, env = "RECUPERO_WEB_ADDR", default_value = "127.0.0.1:8082")]
    addr: SocketAddr,
}

#[derive(Args)]
struct ServeArgs {
    #[command(flatten)]
    addr: AddrArgs,
    /// Directory that contains instance.json and its backups (writable)
    #[arg(long, env = "RECUPERO_CONFIG_DIR", default_value = "/config")]
    config_dir: PathBuf,
    /// Directory for the UI's own state, such as a generated login
    #[arg(long, env = "RECUPERO_WEB_STATE_DIR", default_value = "/state")]
    state_dir: PathBuf,
    /// Directory with the pages, scripts and styles
    #[arg(long, env = "RECUPERO_WEB_SITE_DIR", default_value = "/site")]
    site_dir: PathBuf,
    /// The worker's internal API
    #[arg(
        long,
        env = "RECUPERO_WORKER_URL",
        default_value = "http://127.0.0.1:8081"
    )]
    worker_url: String,
    /// File with the key of the worker's internal API, which the worker
    /// makes; read-only for the UI
    #[arg(long, env = "RECUPERO_API_KEY_FILE",
          default_value = recupero_config::api_key::DEFAULT_API_KEY_FILE)]
    api_key_file: PathBuf,
    /// How to log in; `none` only behind something that checks access
    #[arg(long, env = "RECUPERO_WEB_AUTH", value_enum, default_value = "totp")]
    auth: AuthMode,
    /// File with the login token; without it one is generated
    #[arg(long, env = "RECUPERO_WEB_TOKEN_FILE")]
    token_file: Option<PathBuf>,
    /// File with the base32 TOTP secret; without it one is generated
    #[arg(long, env = "RECUPERO_WEB_TOTP_FILE")]
    totp_file: Option<PathBuf>,
    /// When to mark the session cookie `Secure`: `auto` when the request
    /// came over HTTPS, as a trusted proxy says in X-Forwarded-Proto;
    /// `true` always (the flag alone means this); `false` never
    #[arg(
        long,
        env = "RECUPERO_WEB_SECURE_COOKIE",
        value_name = "auto|true|false",
        default_value = "auto",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true"
    )]
    secure_cookie: SecureCookie,
    /// Host header values to answer to, comma-separated (`name` or
    /// `name:port`); default: `localhost`, `127.0.0.1` and `[::1]` with the
    /// port of --addr. Guards against DNS rebinding
    #[arg(long, env = "RECUPERO_WEB_ALLOWED_HOSTS", value_delimiter = ',')]
    allowed_hosts: Vec<String>,
    /// Reverse proxies (addresses or networks, comma-separated) whose
    /// X-Forwarded-For names the client and whose X-Forwarded-Proto counts
    /// for --secure-cookie=auto; without, the peer is the client
    #[arg(
        long = "trusted-proxy",
        env = "RECUPERO_WEB_TRUSTED_PROXIES",
        value_delimiter = ','
    )]
    trusted_proxies: Vec<Cidr>,
    /// File with the token for dashboard widgets (`GET /api/widget`, read
    /// only); without it that route is off
    #[arg(long, env = "RECUPERO_WEB_WIDGET_TOKEN_FILE")]
    widget_token_file: Option<PathBuf>,
    /// Whether the widget summary names the tasks of the blocks (`on` or
    /// `off`)
    #[arg(long, env = "RECUPERO_WEB_WIDGET_TITLES", default_value_t = true,
          action = clap::ArgAction::Set,
          value_parser = clap::builder::BoolishValueParser::new())]
    widget_titles: bool,
    /// Backups of instance.json to keep: `0` all, a number such as `30`
    /// the newest that many, `30d` those of the last 30 days
    #[arg(long, env = "RECUPERO_WEB_BACKUPS", default_value = "0")]
    backups: Retention,
}

fn serve(args: ServeArgs) -> Result<(), String> {
    let options = Options {
        addr: args.addr.addr,
        config_dir: args.config_dir,
        state_dir: args.state_dir,
        site_dir: args.site_dir,
        worker_url: args.worker_url,
        api_key_file: args.api_key_file,
        login: (args.auth == AuthMode::Totp).then_some((args.token_file, args.totp_file)),
        secure_cookie: args.secure_cookie,
        allowed_hosts: args.allowed_hosts,
        trusted_proxies: args.trusted_proxies,
        widget_token_file: args.widget_token_file,
        widget_titles: args.widget_titles,
        backups: args.backups,
    };
    eprintln!(
        "recupero-web {} starting (config: {}, worker: {})",
        env!("CARGO_PKG_VERSION"),
        options.config_dir.display(),
        options.worker_url
    );
    if options.login.is_none() {
        eprintln!("warning: the UI is served without login (--auth none)");
    }
    if options.widget_token_file.is_some() {
        eprintln!("widget summary enabled at /api/widget");
    }
    let app = recupero_web::build(&options)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(options.addr)
            .await
            .map_err(|e| format!("cannot listen on {}: {e}", options.addr))?;
        eprintln!(
            "configuration UI listening on http://{}",
            listener.local_addr().map_err(|e| e.to_string())?
        );
        recupero_web::serve(listener, app)
            .await
            .map_err(|e| e.to_string())
    })?;
    eprintln!("recupero-web stopping");
    Ok(())
}

fn healthcheck(mut addr: SocketAddr) -> Result<(), String> {
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => addr.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => addr.set_ip(Ipv6Addr::LOCALHOST.into()),
        _ => {}
    }
    let timeout = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut response = String::new();
    stream
        .take(4096)
        .read_to_string(&mut response)
        .map_err(|e| e.to_string())?;
    let status = response.lines().next().unwrap_or_default();
    if status.starts_with("HTTP/1.1 200 ") {
        Ok(())
    } else {
        Err(format!("unexpected response: {status}"))
    }
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Serve(args) => serve(*args),
        Command::Healthcheck(args) => healthcheck(args.addr).map_err(|e| format!("unhealthy: {e}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secure_cookie(args: &[&str]) -> Result<SecureCookie, clap::Error> {
        let mut command_line = vec!["recupero-web", "serve"];
        command_line.extend_from_slice(args);
        match Cli::try_parse_from(command_line)?.command {
            Command::Serve(serve) => Ok(serve.secure_cookie),
            Command::Healthcheck(_) => unreachable!(),
        }
    }

    #[test]
    fn the_secure_cookie_flag_takes_auto_true_or_false() {
        assert_eq!(secure_cookie(&[]).unwrap(), SecureCookie::Auto);
        assert_eq!(
            secure_cookie(&["--secure-cookie"]).unwrap(),
            SecureCookie::Always
        );
        assert_eq!(
            secure_cookie(&["--secure-cookie=false"]).unwrap(),
            SecureCookie::Never
        );
        assert_eq!(
            secure_cookie(&["--secure-cookie=auto"]).unwrap(),
            SecureCookie::Auto
        );
        assert!(secure_cookie(&["--secure-cookie=maybe"]).is_err());
        // The bare flag does not swallow what follows.
        assert_eq!(
            secure_cookie(&["--secure-cookie", "--auth", "none"]).unwrap(),
            SecureCookie::Always
        );
    }
}
