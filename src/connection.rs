use crate::{
    frame::{self, Decoder, Event, ProtocolError},
    handshake,
    hub::Hub,
    message,
};
use std::{
    cell::{Cell, RefCell},
    io::ErrorKind,
    net::Shutdown,
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, task::spawn_local, time::timeout};

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);
const CLOSE_LIMIT: Duration = Duration::from_secs(5);
/// Clients that fall further behind than this are dropped.
const MAX_UNSENT: usize = 1024 * 1024;

pub struct Client {
    pub id: Box<str>,
    pub token: Box<str>,
    pub last_seen: Cell<Instant>,
    stream: TcpStream,
    unsent: RefCell<Vec<u8>>,
    is_closing: Cell<bool>,
}

impl Client {
    pub fn send(self: &Rc<Self>, text: &str) {
        self.send_frame(frame::TEXT, text.as_bytes());
    }

    /// Starts the closing handshake, or answers the client's.
    fn close(self: &Rc<Self>) {
        if !self.is_closing.replace(true) {
            self.send_frame(frame::CLOSE, &1000_u16.to_be_bytes());
        }
    }

    pub fn hang_up(&self) {
        let _ = socket2::SockRef::from(&self.stream).shutdown(Shutdown::Both);
    }

    fn send_frame(self: &Rc<Self>, opcode: u8, body: &[u8]) {
        let bytes = frame::encode(opcode, body);
        let mut unsent = self.unsent.borrow_mut();

        if !unsent.is_empty() {
            if unsent.len() + bytes.len() > MAX_UNSENT {
                self.hang_up();
            } else {
                unsent.extend_from_slice(&bytes);
            }
            return;
        }

        // Errors also show up when reading, which ends the connection.
        let sent = self.stream.try_write(&bytes).unwrap_or(0);
        if sent < bytes.len() {
            unsent.extend_from_slice(&bytes[sent..]);
            spawn_local(flush(self.clone()));
        }
    }
}

async fn flush(client: Rc<Client>) {
    while client.stream.writable().await.is_ok() {
        let mut unsent = client.unsent.borrow_mut();
        match client.stream.try_write(&unsent) {
            Ok(sent) if sent == unsent.len() => {
                *unsent = Vec::new();
                return;
            }
            Ok(sent) => drop(unsent.drain(..sent)),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

pub fn accept(hub: &Rc<Hub>, stream: TcpStream) {
    let Some(slot) = Hub::take_slot(hub) else {
        return;
    };
    let hub = hub.clone();
    let _ = stream.set_nodelay(true);

    spawn_local(async move {
        let request = timeout(HANDSHAKE_LIMIT, handshake::upgrade(&stream)).await;
        let Ok(Some(request)) = request else {
            return;
        };

        let client = Rc::new(Client {
            id: request.id.into(),
            token: request.token.into(),
            last_seen: Cell::new(Instant::now()),
            stream,
            unsent: RefCell::default(),
            is_closing: Cell::default(),
        });

        if let Err(refusal) = hub.join(&client, &request.key) {
            client.send(refusal);
            client.close();
            // Firefox loses the refusal if we hang up before it answers.
            let _ = timeout(CLOSE_LIMIT, receive(&hub, &client, request.rest)).await;
            return;
        }

        // A task of its own, so that the handshake's larger one is freed.
        spawn_local(async move {
            let _slot = slot;
            receive(&hub, &client, request.rest).await;
            hub.leave(&client);
            client.hang_up();
        });
    });
}

async fn receive(hub: &Rc<Hub>, client: &Rc<Client>, mut early: Vec<u8>) {
    let mut decoder = Decoder::default();
    if handle(hub, client, &mut decoder, &mut early).is_err() {
        return;
    }
    drop(early);

    // Waiting needs no buffer. The shared one is only borrowed between awaits.
    while client.stream.readable().await.is_ok() {
        let mut buffer = hub.read_buffer.borrow_mut();
        let len = match client.stream.try_read(&mut buffer) {
            Ok(0) => return,
            Ok(len) => len,
            Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
            Err(_) => return,
        };

        if handle(hub, client, &mut decoder, &mut buffer[..len]).is_err() {
            return;
        }
    }
}

/// Fails when the connection should end.
fn handle(
    hub: &Rc<Hub>,
    client: &Rc<Client>,
    decoder: &mut Decoder,
    bytes: &mut [u8],
) -> Result<(), ProtocolError> {
    let mut has_ended = false;

    decoder.feed(bytes, |event| match event {
        _ if has_ended => {}
        Event::Message(_) if client.is_closing.get() => {}
        Event::Message(body) => {
            if let Some(message) = std::str::from_utf8(body)
                .ok()
                .and_then(|text| serde_json::from_str::<message::Incoming>(text).ok())
            {
                hub.receive(client, message);
            }
        }
        Event::Ping(body) => client.send_frame(frame::PONG, body),
        Event::Close => {
            client.close();
            has_ended = true;
        }
    })?;

    if has_ended {
        Err(ProtocolError)
    } else {
        Ok(())
    }
}
