use std::{
    env,
    io::Write,
    net::{IpAddr, Ipv4Addr},
    num::NonZeroU32,
    str::FromStr,
    time::Duration,
};
use tinysignaller::{Config, serve};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};

/// Not assigned to anything else. Spells TINY on a phone's keypad.
const DEFAULT_PORT: u16 = 8469;
const DEFAULT_LOG_SECONDS: u32 = 60;
/// Files needed besides one per client: sockets in the handshake or waiting to
/// be refused, and a few of our own.
const SPARE_FILES: u64 = 1200;

fn setting<T: FromStr>(name: &str, default: T) -> T {
    match env::var(name) {
        Ok(value) => value
            .parse()
            .unwrap_or_else(|_| panic!("{name} is not valid: {value}")),
        Err(_) => default,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let defaults = Config::default();
    let default_seconds = NonZeroU32::new(defaults.message_time.as_secs() as u32).unwrap();
    let message_seconds = setting("MESSAGE_TIMEOUT", default_seconds);
    let log_seconds = setting("LOG_INTERVAL", DEFAULT_LOG_SECONDS);
    let config = Config {
        key: setting("KEY", defaults.key),
        max_connections: setting("MAX_CONNECTIONS", defaults.max_connections),
        message_time: Duration::from_secs(message_seconds.get().into()),
        log_interval: (log_seconds > 0).then(|| Duration::from_secs(log_seconds.into())),
        ..defaults
    };

    // Each connection needs a file descriptor.
    let files =
        rlimit::increase_nofile_limit(u64::MAX).or_else(|_| rlimit::Resource::NOFILE.get_soft());
    let max_connections = config.max_connections;
    let needed = (max_connections as u64).saturating_add(SPARE_FILES);

    let host = setting("HOST", IpAddr::from(Ipv4Addr::UNSPECIFIED));
    let listener = TcpListener::bind((host, setting("PORT", DEFAULT_PORT))).await?;
    // Unlike `println!`, this doesn't panic when nobody reads our output.
    let _ = writeln!(
        std::io::stdout(),
        "tinysignaller {}, up to {max_connections} clients, listening on {}",
        env!("CARGO_PKG_VERSION"),
        listener.local_addr()?
    );
    if let Ok(files) = files
        && files < needed
    {
        let _ = writeln!(
            std::io::stdout(),
            "Warning: nofile is {files}, but {max_connections} connections need {needed}"
        );
    }

    // As PID 1 in a container, we would otherwise ignore `docker stop`.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    tokio::select! {
        _ = serve(listener, config) => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }

    let _ = writeln!(std::io::stdout(), "Stopping");
    Ok(())
}
