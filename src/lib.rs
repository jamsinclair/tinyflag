mod budget;
mod connection;
mod frame;
mod handshake;
mod hub;
mod message;

use std::{rc::Rc, time::Duration};
use tokio::{
    net::TcpListener,
    task::{LocalSet, spawn_local},
    time::sleep,
};

pub struct Config {
    pub key: String,
    /// Clients beyond this are told that the server is full.
    pub max_connections: usize,
    /// Clients are dropped after this long without a message.
    pub silence_limit: Duration,
    /// Clients are dropped when a message takes longer than this to arrive.
    pub message_time: Duration,
    /// How long messages wait for a peer that isn't here.
    pub queue_time: Duration,
    /// Bytes that all clients together may hold in incomplete messages and
    /// unsent data. Clients that need more are dropped.
    pub max_buffered: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            key: "peerjs".into(),
            max_connections: 100_000,
            silence_limit: Duration::from_secs(90),
            message_time: Duration::from_secs(10),
            queue_time: Duration::from_secs(5),
            max_buffered: 16 * 1024 * 1024,
        }
    }
}

/// Runs until cancelled. Needs a current-thread runtime, as all connections
/// share one read buffer.
pub async fn serve(listener: TcpListener, config: Config) {
    let hub = Rc::new(hub::Hub::new(config));

    LocalSet::new()
        .run_until(async move {
            spawn_local(hub::sweep(hub.clone()));

            loop {
                match listener.accept().await {
                    Ok((stream, _)) => connection::accept(&hub, stream),
                    // Most likely out of file descriptors, so let some close.
                    Err(_) => sleep(Duration::from_millis(100)).await,
                }
            }
        })
        .await;
}
