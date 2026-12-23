use crate::{
    Config,
    budget::Budget,
    connection::Client,
    message::{self, Incoming, Outgoing},
    stats::{Event, Stats},
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    io::Write,
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::{
    task::{AbortHandle, spawn_local},
    time::sleep,
};

/// Clients take turns after each read, so less is fairer when some flood us
/// with tiny messages. But messages that don't fit use up the budget.
const READ_SIZE: usize = 16 * 1024;
const MAX_QUEUED_BYTES: usize = 16 * 1024 * 1024;
/// Less than what a client may have unsent, as it gets all of this on joining.
const MAX_QUEUED_BYTES_PER_PEER: usize = 256 * 1024;
/// Sockets allowed beyond the limit, so that we can say why we refuse them.
const SPARE_CONNECTIONS: usize = 100;
/// Sockets still in the handshake. They take no connection's place.
const MAX_HANDSHAKES: usize = 1000;
/// Rough cost of a queued message besides its text, including its copies
/// of `src` and `dst`.
const QUEUED_OVERHEAD: usize = 512 + 3 * message::MAX_ID;

struct Queued {
    number: u64,
    text: String,
}

pub struct Hub {
    config: Config,
    pub read_buffer: RefCell<Box<[u8]>>,
    pub budget: Rc<Budget>,
    pub stats: Stats,
    clients: RefCell<HashMap<Box<str>, Rc<Client>>>,
    queues: RefCell<HashMap<Box<str>, Vec<Queued>>>,
    queued_bytes: Cell<usize>,
    next_number: Cell<u64>,
    connections: Cell<usize>,
    handshakes: RefCell<VecDeque<AbortHandle>>,
}

/// Counts as an open socket until dropped.
pub struct Slot(Rc<Hub>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.connections.update(|count| count - 1);
    }
}

fn cost(text: &str) -> usize {
    text.len() + QUEUED_OVERHEAD
}

impl Hub {
    pub fn new(config: Config) -> Self {
        Self {
            budget: Budget::new(config.max_buffered),
            config,
            stats: Stats::default(),
            read_buffer: RefCell::new(vec![0; READ_SIZE].into()),
            clients: RefCell::default(),
            queues: RefCell::default(),
            queued_bytes: Cell::default(),
            next_number: Cell::default(),
            connections: Cell::default(),
            handshakes: RefCell::default(),
        }
    }

    pub fn take_slot(hub: &Rc<Self>) -> Option<Slot> {
        let limit = hub.config.max_connections.saturating_add(SPARE_CONNECTIONS);
        let has_room = hub.connections.get() < limit;
        has_room.then(|| {
            hub.connections.update(|count| count + 1);
            Slot(hub.clone())
        })
    }

    /// When there are too many, ends the oldest. Honest clients take moments,
    /// so silent sockets can't keep them out.
    pub fn add_handshake(&self, task: AbortHandle) {
        let mut handshakes = self.handshakes.borrow_mut();
        if handshakes.len() >= MAX_HANDSHAKES {
            handshakes.retain(|task| !task.is_finished());
        }
        if handshakes.len() >= MAX_HANDSHAKES
            && let Some(oldest) = handshakes.pop_front()
        {
            oldest.abort();
            self.stats.count(Event::HandshakeAborted);
        }
        handshakes.push_back(task);
    }

    /// Fails with the message to send before closing.
    pub fn join(&self, client: &Rc<Client>, key: &str) -> Result<(), &'static str> {
        if key != self.config.key {
            self.stats.count(Event::RefusedKey);
            return Err(message::INVALID_KEY);
        }

        let previous = self.find(&client.id);
        if let Some(previous) = previous {
            if previous.token != client.token {
                self.stats.count(Event::RefusedTaken);
                return Err(message::ID_TAKEN);
            }
            previous.hang_up();
        } else if self.clients.borrow().len() >= self.config.max_connections {
            self.stats.count(Event::RefusedFull);
            return Err(message::SERVER_FULL);
        }

        self.clients
            .borrow_mut()
            .insert(client.id.clone(), client.clone());
        self.stats.count(Event::Joined);
        client.send(message::OPEN);

        let queue = self.queues.borrow_mut().remove(&client.id);
        for Queued { text, .. } in queue.unwrap_or_default() {
            self.queued_bytes.update(|bytes| bytes - cost(&text));
            self.stats.count(Event::Relayed);
            client.send(&text);
        }
        Ok(())
    }

    pub fn leave(&self, client: &Rc<Client>) {
        let mut clients = self.clients.borrow_mut();
        // The client may have reconnected already.
        if clients
            .get(&client.id)
            .is_some_and(|current| Rc::ptr_eq(current, client))
        {
            clients.remove(&client.id);
        }
    }

    pub fn receive(self: &Rc<Self>, client: &Rc<Client>, message: Incoming) {
        client.last_seen.set(Instant::now());

        // Long IDs can't have joined, and would cost more than we count.
        let Some(dst) = message
            .dst
            .filter(|dst| message::is_relayed(&message.kind) && dst.len() <= message::MAX_ID)
        else {
            return;
        };
        // The sender can't choose `src`, so peers can't pose as each other.
        let text = Outgoing {
            kind: &message.kind,
            src: &client.id,
            payload: message.payload,
        }
        .to_json();

        if let Some(receiver) = self.find(&dst) {
            self.stats.count(Event::Relayed);
            receiver.send(&text);
        } else {
            self.queue(&client.id, &dst, text);
        }
    }

    fn find(&self, id: &str) -> Option<Rc<Client>> {
        self.clients.borrow().get(id).cloned()
    }

    fn queue(self: &Rc<Self>, src: &str, dst: &str, text: String) {
        let queued_for_dst: usize = self.queues.borrow().get(dst).map_or(0, |queue| {
            queue.iter().map(|queued| cost(&queued.text)).sum()
        });
        if self.queued_bytes.get() + cost(&text) > MAX_QUEUED_BYTES
            || queued_for_dst + cost(&text) > MAX_QUEUED_BYTES_PER_PEER
        {
            self.expire(src, dst);
            return;
        }

        let number = self.next_number.replace(self.next_number.get() + 1);
        self.queued_bytes.update(|bytes| bytes + cost(&text));
        self.queues
            .borrow_mut()
            .entry(dst.into())
            .or_default()
            .push(Queued { number, text });

        let hub = self.clone();
        let (src, dst) = (Box::<str>::from(src), Box::<str>::from(dst));
        spawn_local(async move {
            sleep(hub.config.queue_time).await;
            if hub.unqueue(&dst, number) {
                hub.expire(&src, &dst);
            }
        });
    }

    /// Returns false if the message was delivered.
    fn unqueue(&self, dst: &str, number: u64) -> bool {
        let mut queues = self.queues.borrow_mut();
        let Some(queue) = queues.get_mut(dst) else {
            return false;
        };
        let Some(index) = queue.iter().position(|queued| queued.number == number) else {
            return false;
        };

        let queued = queue.remove(index);
        self.queued_bytes.update(|bytes| bytes - cost(&queued.text));
        if queue.is_empty() {
            queues.remove(dst);
        }
        true
    }

    /// Tells the sender that `dst` never came.
    fn expire(&self, src: &str, dst: &str) {
        self.stats.count(Event::Expired);
        if let Some(sender) = self.find(src) {
            let notice = Outgoing {
                kind: "EXPIRE",
                src: dst,
                payload: None,
            };
            sender.send(&notice.to_json());
        }
    }
}

/// Drops clients that went silent, are stuck partway through a message, or
/// stopped reading what we send.
pub async fn sweep(hub: Rc<Hub>) {
    let silence_limit = hub.config.silence_limit;
    let message_time = hub.config.message_time;
    loop {
        sleep(silence_limit.min(message_time) / 9).await;
        for client in hub.clients.borrow().values() {
            let is_stuck =
                |since: Option<Instant>| since.is_some_and(|since| since.elapsed() > message_time);
            if client.last_seen.get().elapsed() > silence_limit {
                client.drop_for(Event::DroppedSilent);
            } else if is_stuck(client.waiting_since.get()) {
                client.drop_for(Event::DroppedStalled);
            } else if is_stuck(client.behind_since()) {
                client.drop_for(Event::DroppedSlow);
            }
        }
    }
}

/// Prints what happened, as one line at most, so that a flood can't fill a
/// disk or slow us down.
pub async fn log(hub: Rc<Hub>, interval: Duration) {
    loop {
        sleep(interval).await;
        let clients = hub.clients.borrow().len();
        if let Some(line) = hub.stats.take_summary(clients) {
            // `println!` would panic once nobody reads our output.
            let _ = std::io::stdout().write_all(line.as_bytes());
        }
    }
}
