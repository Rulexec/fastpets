//! fastpets — the binary: CLI (`run`, `token`, `pets`), config load/save,
//! logging, and thread wiring for the whole workspace.

mod config;
mod headless;
mod logging;
mod pet;
mod pets_cmd;
mod service_logs;
mod windowed;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use fastpets_pet::LoadedPet;

#[derive(Parser)]
#[command(
    name = "fastpets",
    version,
    about = "Desktop pet driven over a TCP API (fastpets-remote v1)"
)]
struct Cli {
    /// Path to the config file [default: <config dir>/fastpets/config.toml]
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the pet: window + TCP server (default when no subcommand is given)
    Run {
        /// Run the TCP server + state machine with a ticker, no window
        #[arg(long)]
        headless: bool,
        /// Pet id override for this run only
        #[arg(long, value_name = "ID")]
        pet: Option<String>,
        /// Port override for this run only
        #[arg(long, value_name = "N")]
        port: Option<u16>,
        /// Bind address override for this run only
        #[arg(long, value_name = "ADDR")]
        bind: Option<String>,
        /// Sprite scale override for this run only (0.35|0.5|0.75|1.0|1.25)
        #[arg(long, value_name = "F")]
        scale: Option<f32>,
    },
    /// Print the configured API token, or generate and save a new one
    Token {
        /// Generate a new token (creates the config file if missing)
        #[arg(long)]
        generate: bool,
    },
    /// List discovered pet ids and their source (own/openpets/builtin)
    Pets,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let config_path = cli.config.or_else(config::default_path);
    match cli.command {
        Some(Command::Token { generate }) => cmd_token(generate, config_path),
        Some(Command::Pets) => cmd_pets(),
        Some(Command::Run {
            headless,
            port,
            bind,
            pet,
            scale,
        }) => cmd_run(headless, port, bind, pet, scale, config_path),
        None => cmd_run(false, None, None, None, None, config_path),
    }
}

/// `fastpets run` (and bare `fastpets`): headless mode (TCP server, no
/// window) or the windowed mode (window + TCP server). `--scale` is
/// validated once here; both run paths share it.
fn cmd_run(
    headless: bool,
    port: Option<u16>,
    bind: Option<String>,
    pet: Option<String>,
    scale: Option<f32>,
    config_path: Option<PathBuf>,
) -> ExitCode {
    let scale = match scale {
        Some(value) => match config::Scale::try_from(value) {
            Ok(scale) => Some(scale),
            Err(err) => {
                eprintln!("fastpets run: {err}");
                return ExitCode::from(1);
            }
        },
        None => None,
    };
    if headless {
        return crate::headless::run(config_path, port, bind, pet, scale);
    }
    crate::windowed::run(config_path, port, bind, pet, scale)
}

/// The bin's wall-clock adapter (both run paths): milliseconds since the
/// Unix epoch. `fastpets-state` is time-free by design; the render crate
/// reads time itself.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The plan-07 startup line (one `info!`): version, mode, resolved pet
/// id + source, actual bind address, scale, reduced motion, and (plan
/// 10, windowed only) the caffeinate toggle. NEVER the token.
pub(crate) fn log_startup(
    mode: &str,
    pet: &LoadedPet,
    bind: SocketAddr,
    config: &config::Config,
    caffeinate: bool,
) {
    tracing::info!(
        "fastpets {} starting ({mode}): pet={} source={} bind={} scale={} reduced_motion={} caffeinate={}",
        env!("CARGO_PKG_VERSION"),
        pet.metadata.id,
        pet.source,
        bind,
        config.pet.scale.get(),
        config.pet.reduced_motion,
        caffeinate
    );
}

/// A bind failure is fatal (exit 1): log it through the subscriber so it
/// reaches BOTH the stderr mirror and the log file, naming the likely
/// culprits (plan 07).
pub(crate) fn log_bind_failure(addr: SocketAddr, err: &std::io::Error) {
    tracing::error!(
        "cannot listen on {addr}: {err} — the port is already in use \
         (another fastpets instance, or the openpets app's remote listener \
         on the same port)"
    );
}

fn cmd_token(generate: bool, path: Option<PathBuf>) -> ExitCode {
    let Some(path) = path else {
        eprintln!(
            "fastpets token: cannot locate the platform config directory; \
             pass --config <PATH>"
        );
        return ExitCode::from(1);
    };

    let loaded = match config::load(&path) {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("fastpets token: {err}");
            return ExitCode::from(1);
        }
    };
    for warning in &loaded.warnings {
        eprintln!("warning: {warning}");
    }

    if generate {
        if loaded.created {
            eprintln!("created default config at {}", path.display());
        }
        let mut new_config = loaded.config;
        let token = match config::generate_token(&path) {
            Ok(token) => token,
            Err(err) => {
                eprintln!("fastpets token: {err}");
                return ExitCode::from(1);
            }
        };
        new_config.token = Some(token.clone());
        if let Err(err) = config::save(&path, &new_config) {
            eprintln!("fastpets token: {err}");
            return ExitCode::from(1);
        }
        println!("{token}");
        ExitCode::SUCCESS
    } else {
        match loaded.config.token {
            Some(token) => {
                println!("{token}");
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("fastpets token: no token configured — run with --generate");
                ExitCode::from(1)
            }
        }
    }
}

/// `fastpets pets`: list discovered pets (own dir → openpets dir → builtin).
fn cmd_pets() -> ExitCode {
    crate::pets_cmd::run()
}

/// Smoke test: crate identity is stable.
#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "fastpets");
    }
}
