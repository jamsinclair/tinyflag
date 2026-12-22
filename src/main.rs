use std::{env, num::NonZeroU32, str::FromStr, time::Duration};
use tinysignaller::{Config, serve};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};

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
    let config = Config {
        key: setting("KEY", defaults.key),
        max_connections: setting("MAX_CONNECTIONS", defaults.max_connections),
        message_time: Duration::from_secs(message_seconds.get().into()),
        ..defaults
    };

    // Each connection needs a file descriptor.
    let _ = rlimit::increase_nofile_limit(u64::MAX);

    let listener = TcpListener::bind(("0.0.0.0", setting("PORT", 9000))).await?;
    println!("Listening on {}", listener.local_addr()?);

    // As PID 1 in a container, we would otherwise ignore `docker stop`.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    tokio::select! {
        _ = serve(listener, config) => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }

    Ok(())
}
