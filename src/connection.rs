use crate::{
    budget::{Budget, Share},
    frame::{self, Decoder, Event, ProtocolError},
    handshake,
    hub::Hub,
    message, stats,
};
use std::{
    cell::{Cell, RefCell},
    io::ErrorKind,
    net::Shutdown,
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    task::{spawn_local, yield_now},
    time::{sleep, timeout},
};

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(5);
const CLOSE_LIMIT: Duration = Duration::from_secs(5);

const NORMAL: u16 = 1000;
const TOO_BIG: u16 = 1009;

/// Clients that fall further behind than this are dropped.
const MAX_UNSENT: usize = 1024 * 1024;

pub struct Client {
    pub id: Box<str>,
    pub token: Box<str>,
    pub last_seen: Cell<Instant>,
    /// Set while a message is incomplete.
    pub waiting_since: Cell<Option<Instant>>,
    stream: TcpStream,
    unsent: RefCell<Vec<u8>>,
    unsent_share: Share,
    /// While data is unsent: a time no later than when the oldest of it was
    /// queued, and how many of its bytes were queued before that time.
    behind: Cell<Option<(Instant, usize)>>,
    is_closing: Cell<bool>,
    /// Why we ended the connection, if we did.
    drop_reason: Cell<Option<stats::Event>>,
}

impl Client {
    fn new(request: &handshake::Request, stream: TcpStream, budget: &Rc<Budget>) -> Rc<Self> {
        Rc::new(Self {
            id: request.id.as_str().into(),
            token: request.token.as_str().into(),
            last_seen: Cell::new(Instant::now()),
            waiting_since: Cell::default(),
            stream,
            unsent: RefCell::default(),
            unsent_share: Share::new(budget),
            behind: Cell::default(),
            is_closing: Cell::default(),
            drop_reason: Cell::default(),
        })
    }

    pub fn send(self: &Rc<Self>, text: &str) {
        self.send_frame(frame::TEXT, text.as_bytes());
    }

    /// Starts the closing handshake, or answers the client's.
    fn close(self: &Rc<Self>, code: u16) {
        if !self.is_closing.replace(true) {
            self.send_frame(frame::CLOSE, &code.to_be_bytes());
        }
    }

    /// When the oldest unsent data was queued, give or take how long the
    /// client took to read what came before it.
    pub fn behind_since(&self) -> Option<Instant> {
        self.behind.get().map(|(since, _)| since)
    }

    pub fn drop_for(&self, reason: stats::Event) {
        self.blame(reason);
        self.hang_up();
    }

    /// Only the first reason counts, as the rest tend to follow from it.
    fn blame(&self, reason: stats::Event) {
        self.drop_reason
            .set(self.drop_reason.get().or(Some(reason)));
    }

    pub fn hang_up(&self) {
        let _ = socket2::SockRef::from(&self.stream).shutdown(Shutdown::Both);
    }

    fn send_frame(self: &Rc<Self>, opcode: u8, body: &[u8]) {
        let bytes = frame::encode(opcode, body);
        let mut unsent = self.unsent.borrow_mut();

        if !unsent.is_empty() {
            self.keep_unsent(&mut unsent, &bytes);
            return;
        }

        // Errors also show up when reading, which ends the connection.
        let sent = self.stream.try_write(&bytes).unwrap_or(0);
        if sent < bytes.len() {
            self.behind.set(Some((Instant::now(), bytes.len() - sent)));
            self.keep_unsent(&mut unsent, &bytes[sent..]);
            spawn_local(flush(self.clone()));
        }
    }

    fn keep_unsent(&self, unsent: &mut Vec<u8>, bytes: &[u8]) {
        unsent.extend_from_slice(bytes);
        let reason = if unsent.len() > MAX_UNSENT {
            stats::Event::DroppedSlow
        } else if !self.unsent_share.resize(unsent.capacity()) {
            stats::Event::DroppedBudget
        } else {
            return;
        };
        self.drop_for(reason);
        self.free_unsent(unsent);
    }

    /// Once all that was queued before the mark has gone, everything still
    /// unsent is at most as old as the mark, so a new one starts now.
    fn sent_some(&self, sent: usize, still_unsent: usize) {
        if let Some((since, older)) = self.behind.get() {
            let mark = match older.checked_sub(sent) {
                Some(older) if older > 0 => (since, older),
                _ => (Instant::now(), still_unsent),
            };
            self.behind.set(Some(mark));
        }
    }

    fn free_unsent(&self, unsent: &mut Vec<u8>) {
        *unsent = Vec::new();
        let _ = self.unsent_share.resize(0);
        self.behind.set(None);
    }
}

async fn flush(client: Rc<Client>) {
    while client.stream.writable().await.is_ok() {
        let mut unsent = client.unsent.borrow_mut();
        match client.stream.try_write(&unsent) {
            Ok(sent) if sent == unsent.len() => {
                client.free_unsent(&mut unsent);
                return;
            }
            Ok(sent) => {
                unsent.drain(..sent);
                client.sent_some(sent, unsent.len());
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

pub fn accept(hub: &Rc<Hub>, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let task = spawn_local(handshake_and_join(hub.clone(), stream));
    hub.add_handshake(task.abort_handle());
}

async fn handshake_and_join(hub: Rc<Hub>, stream: TcpStream) {
    let request = timeout(HANDSHAKE_LIMIT, handshake::upgrade(&stream, &hub.budget)).await;
    let Ok(Some(request)) = request else {
        return;
    };
    let Some(slot) = Hub::take_slot(&hub) else {
        hub.stats.count(stats::Event::RefusedFull);
        return;
    };

    let client = Client::new(&request, stream, &hub.budget);

    if let Err(refusal) = hub.join(&client, &request.key) {
        client.send(refusal);
        client.close(NORMAL);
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
        hub.stats.count(stats::Event::Left);
        if let Some(reason) = client.drop_reason.get() {
            hub.stats.count(reason);
        }
    });
}

async fn receive(hub: &Rc<Hub>, client: &Rc<Client>, mut early: Vec<u8>) {
    let mut decoder = Decoder::default();
    let share = Share::new(&hub.budget);
    if handle(hub, client, &mut decoder, &share, &mut early).is_err() {
        return;
    }
    drop(early);

    // Waiting needs no buffer. The shared one is only borrowed between awaits.
    while client.stream.readable().await.is_ok() {
        {
            let mut buffer = hub.read_buffer.borrow_mut();
            let len = match client.stream.try_read(&mut buffer) {
                Ok(0) => return,
                Ok(len) => len,
                Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
                Err(_) => return,
            };

            if handle(hub, client, &mut decoder, &share, &mut buffer[..len]).is_err() {
                return;
            }
        }

        // `readable` returns at once while there is more, so a busy client
        // would otherwise keep everyone else waiting.
        yield_now().await;
    }
}

/// Fails when the connection should end.
fn handle(
    hub: &Rc<Hub>,
    client: &Rc<Client>,
    decoder: &mut Decoder,
    share: &Share,
    bytes: &mut [u8],
) -> Result<(), ProtocolError> {
    let mut has_ended = false;

    let result = decoder.feed(bytes, |event| match event {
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
            client.close(NORMAL);
            has_ended = true;
        }
        Event::TooBig if client.is_closing.get() => {}
        Event::TooBig => {
            client.blame(stats::Event::DroppedTooBig);
            hub.leave(client);
            client.close(TOO_BIG);
            // Hanging up now could lose the code, so let the client answer.
            let client = client.clone();
            spawn_local(async move {
                sleep(CLOSE_LIMIT).await;
                client.hang_up();
            });
        }
    });
    // What follows a close doesn't matter.
    if result.is_err() && !has_ended {
        client.blame(stats::Event::DroppedProtocol);
    }
    result?;
    client.waiting_since.set(decoder.waiting_since());

    if has_ended {
        Err(ProtocolError)
    } else if !share.resize(decoder.held()) {
        client.blame(stats::Event::DroppedBudget);
        Err(ProtocolError)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{net::TcpListener, task::LocalSet};

    #[tokio::test]
    async fn unsent_data_stays_within_the_budget() {
        const LIMIT: usize = 100_000;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _never_reads = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        stream.writable().await.unwrap();

        let budget = Budget::new(LIMIT);
        let request = handshake::Request {
            key: String::new(),
            id: "a".into(),
            token: "a".into(),
            rest: vec![],
        };
        let client = Client::new(&request, stream, &budget);

        LocalSet::new()
            .run_until(async {
                let text = "x".repeat(10_000);
                let mut most = 0;
                // Far more than the socket's own buffers take.
                for _ in 0..5_000 {
                    client.send(&text);
                    let used = budget.used();
                    assert_eq!(used, client.unsent.borrow().capacity());
                    if used < most {
                        break;
                    }
                    most = used;
                }
                assert!(most > 0 && most <= LIMIT, "held {most}");
                assert_eq!(budget.used(), 0, "dropping the client frees its data");
            })
            .await;
    }
}
