use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, ChildStdout, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use tinysignaller::{Config, serve};
use tungstenite::{Message, WebSocket, client, protocol::frame::coding::CloseCode};

type Socket = WebSocket<TcpStream>;

fn start(config: Config) -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                sender.send(listener.local_addr().unwrap()).unwrap();
                serve(listener, config).await;
            });
    });
    receiver.recv().unwrap()
}

fn quick() -> Config {
    Config {
        queue_time: Duration::from_millis(200),
        ..Config::default()
    }
}

fn connect_with(server: SocketAddr, key: &str, id: &str, token: &str) -> Socket {
    let stream = TcpStream::connect(server).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let url = format!("ws://{server}/peerjs?key={key}&id={id}&token={token}");
    client(url, stream).unwrap().0
}

fn receive(socket: &mut Socket) -> String {
    socket.read().unwrap().into_text().unwrap().to_string()
}

fn join(server: SocketAddr, id: &str) -> Socket {
    let mut socket = connect_with(server, "peerjs", id, id);
    assert_eq!(receive(&mut socket), r#"{"type":"OPEN"}"#);
    socket
}

fn send(socket: &mut Socket, text: &str) {
    socket.send(Message::text(text)).unwrap();
}

#[test]
fn relays_and_sets_the_true_sender() {
    let server = start(quick());
    let (mut a, mut b) = (join(server, "a"), join(server, "b"));
    let sdp = "é\\r\\n".repeat(5000);
    send(
        &mut a,
        &format!(r#"{{"type":"OFFER","src":"fake","dst":"b","payload":{{"sdp":"{sdp}"}}}}"#),
    );
    assert_eq!(
        receive(&mut b),
        format!(r#"{{"type":"OFFER","src":"a","payload":{{"sdp":"{sdp}"}}}}"#)
    );
}

#[test]
fn relays_probes_to_their_sender() {
    let mut a = join(start(quick()), "a");
    send(&mut a, r#"{"type":"CANDIDATE","dst":"a","payload":{}}"#);
    assert_eq!(
        receive(&mut a),
        r#"{"type":"CANDIDATE","src":"a","payload":{}}"#
    );
}

#[test]
fn queues_for_late_peers_and_expires_the_rest() {
    let server = start(quick());
    let mut a = join(server, "a");
    send(&mut a, r#"{"type":"OFFER","dst":"late","payload":1}"#);
    send(&mut a, r#"{"type":"OFFER","dst":"never","payload":2}"#);
    // A probe's reply shows that both have been handled.
    send(&mut a, r#"{"type":"CANDIDATE","dst":"a"}"#);
    receive(&mut a);

    let mut late = join(server, "late");
    assert_eq!(
        receive(&mut late),
        r#"{"type":"OFFER","src":"a","payload":1}"#
    );
    assert_eq!(receive(&mut a), r#"{"type":"EXPIRE","src":"never"}"#);
}

#[test]
fn only_the_same_token_can_take_over_an_id() {
    let server = start(quick());
    let mut old = join(server, "a");
    assert!(receive(&mut connect_with(server, "peerjs", "a", "other")).contains("ID-TAKEN"));

    let mut new = join(server, "a");
    assert!(old.read().is_err());
    // The old socket's end must not remove the new one.
    thread::sleep(Duration::from_millis(50));
    send(&mut new, r#"{"type":"CANDIDATE","dst":"a"}"#);
    assert!(receive(&mut new).contains("CANDIDATE"));
}

#[test]
fn decodes_ids() {
    let server = start(quick());
    let mut a = join(server, "caf%C3%A9+%22x%22");
    send(&mut a, r#"{"type":"CANDIDATE","dst":"café \"x\""}"#);
    assert_eq!(
        receive(&mut a),
        r#"{"type":"CANDIDATE","src":"café \"x\""}"#
    );
}

#[test]
fn refuses_a_wrong_key() {
    let mut socket = connect_with(start(quick()), "wrong", "a", "a");
    assert!(receive(&mut socket).contains("Invalid key"));
    assert!(matches!(socket.read(), Ok(Message::Close(_))));
}

#[test]
fn waits_for_refused_clients_to_close() {
    let server = start(quick());
    let _a = join(server, "a");
    let mut refused = connect_with(server, "peerjs", "a", "other");
    assert!(receive(&mut refused).contains("ID-TAKEN"));
    assert!(matches!(refused.read(), Ok(Message::Close(_))));

    let stream = refused.get_ref();
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    // An Ok(0) would mean that the server hung up first.
    assert!(stream.peek(&mut [0; 1]).is_err());

    // Reading again answers the close, after which the server hangs up.
    assert!(matches!(
        refused.read(),
        Err(tungstenite::Error::ConnectionClosed)
    ));
}

#[test]
fn drops_silent_clients() {
    let server = start(Config {
        silence_limit: Duration::from_millis(400),
        ..Config::default()
    });
    let (mut quiet, mut lively) = (join(server, "quiet"), join(server, "lively"));
    for _ in 0..8 {
        send(&mut lively, r#"{"type":"HEARTBEAT"}"#);
        thread::sleep(Duration::from_millis(100));
    }
    assert!(quiet.read().is_err());
    send(&mut lively, r#"{"type":"CANDIDATE","dst":"lively"}"#);
    assert!(receive(&mut lively).contains("CANDIDATE"));
}

#[test]
fn survives_nonsense_and_answers_pings() {
    let mut a = join(start(quick()), "a");
    for text in [
        "",
        "nope",
        "[]",
        "{}",
        r#"{"type":"ODD","dst":"a"}"#,
        r#"{"type":"OFFER"}"#,
        r#"{"type":"EXPIRE","dst":"a"}"#,
    ] {
        send(&mut a, text);
    }
    a.send(Message::Ping("hi".into())).unwrap();
    assert_eq!(a.read().unwrap(), Message::Pong("hi".into()));
}

#[test]
fn delivers_everything_to_a_slow_reader() {
    let server = start(quick());
    let (mut a, mut slow) = (join(server, "a"), join(server, "slow"));
    let filler = "x".repeat(50_000);
    // Under the 1 MB limit, but likely more than the socket's own buffers.
    for i in 0..20 {
        send(
            &mut a,
            &format!(r#"{{"type":"OFFER","dst":"slow","payload":["{i}","{filler}"]}}"#),
        );
    }
    thread::sleep(Duration::from_millis(200));
    for i in 0..20 {
        assert!(receive(&mut slow).contains(&format!(r#"["{i}","#)));
    }
}

#[test]
fn says_when_it_is_full_and_frees_room() {
    let server = start(Config {
        max_connections: 1,
        ..Config::default()
    });
    let _old = join(server, "a");
    assert_eq!(
        receive(&mut connect_with(server, "peerjs", "b", "b")),
        r#"{"type":"ERROR","payload":{"code":"server-full","msg":"The server is full"}}"#
    );

    // Taking over your own ID needs no more room.
    let a = join(server, "a");
    drop(a);
    thread::sleep(Duration::from_millis(100));
    join(server, "b");
}

#[test]
fn hangs_up_when_too_many_wait_to_be_refused() {
    let server = start(Config {
        max_connections: 1,
        ..Config::default()
    });
    let mut a = join(server, "a");
    let waiting: Vec<_> = (0..100)
        .map(|_| TcpStream::connect(server).unwrap())
        .collect();
    let mut last = waiting.last().unwrap();
    last.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    assert_eq!(last.read(&mut [0; 1]).unwrap_or(0), 0);

    send(&mut a, r#"{"type":"CANDIDATE","dst":"a"}"#);
    assert!(receive(&mut a).contains("CANDIDATE"));

    drop(waiting);
    thread::sleep(Duration::from_millis(100));
    assert!(receive(&mut connect_with(server, "peerjs", "b", "b")).contains("server-full"));
}

#[test]
fn silent_sockets_take_no_place_from_clients() {
    let server = start(Config {
        max_connections: 10,
        ..Config::default()
    });
    // More than the 10 places and 100 spare, and the 1,000 handshakes.
    let _silent: Vec<_> = (0..1_200)
        .map(|_| TcpStream::connect(server).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(100));
    join(server, "a");
}

#[test]
fn answers_plain_http() {
    let server = start(quick());
    for (path, status) in [("/", "200"), ("/nope", "404"), ("/peerjs?id=a", "400")] {
        let mut stream = TcpStream::connect(server).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nhost: x\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(
            reply.starts_with(&format!("HTTP/1.1 {status}")),
            "{path}: {reply}"
        );
    }
}

/// A text frame whose mask changes nothing.
fn raw_frame(text: &str) -> Vec<u8> {
    let len = u16::try_from(text.len()).unwrap().to_be_bytes();
    [&[0x81, 0xfe, len[0], len[1], 0, 0, 0, 0], text.as_bytes()].concat()
}

#[test]
fn a_flooding_client_does_not_starve_others() {
    let server = start(quick());
    let mut a = join(server, "a");
    let mut flood = join(server, "flood").get_ref().try_clone().unwrap();
    let handle = flood.try_clone().unwrap();
    let flooding = thread::spawn(move || {
        let empty_messages = [0x81, 0x80, 0, 0, 0, 0].repeat(20_000);
        while flood.write_all(&empty_messages).is_ok() {}
    });
    thread::sleep(Duration::from_millis(300));

    let replies: Vec<_> = (0..5)
        .map(|_| {
            send(&mut a, r#"{"type":"CANDIDATE","dst":"a"}"#);
            a.read()
        })
        .take_while(Result::is_ok)
        .collect();
    let was_flooding = !flooding.is_finished();
    handle.shutdown(std::net::Shutdown::Both).unwrap();
    flooding.join().unwrap();

    assert!(was_flooding);
    assert_eq!(replies.len(), 5);
}

#[test]
fn stalled_messages_share_one_limit() {
    const LIMIT: usize = 150_000;
    let server = start(Config {
        max_buffered: LIMIT,
        ..Config::default()
    });
    let mut a = join(server, "a");
    let filler = "x".repeat(60_000);
    let message = |id: &str| {
        raw_frame(&format!(
            r#"{{"type":"CANDIDATE","dst":"{id}","payload":"{filler}"}}"#
        ))
    };

    let stalled: Vec<_> = (0..5)
        .map(|i| {
            let socket = join(server, &format!("stalled{i}"));
            let mut stream = socket.get_ref();
            let _ = stream.write_all(&message("a")[..60_000]);
            socket
        })
        .collect();
    thread::sleep(Duration::from_millis(200));

    let kept = stalled
        .iter()
        .filter(|socket| {
            let stream = socket.get_ref();
            stream.set_nonblocking(true).unwrap();
            matches!(stream.peek(&mut [0; 1]), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        })
        .count();
    assert!((1..=LIMIT / 60_000).contains(&kept), "kept {kept}");

    // Clients that hold nothing are unaffected.
    send(&mut a, r#"{"type":"CANDIDATE","dst":"a"}"#);
    assert!(receive(&mut a).contains("CANDIDATE"));

    // Memory comes back when they leave.
    drop(stalled);
    thread::sleep(Duration::from_millis(100));
    let mut b = join(server, "b");
    let (start, end) = (&message("b")[..30_000], &message("b")[30_000..]);
    b.get_ref().write_all(start).unwrap();
    thread::sleep(Duration::from_millis(50));
    b.get_ref().write_all(end).unwrap();
    assert!(receive(&mut b).contains(&filler));
}

#[test]
fn a_long_queue_does_not_disconnect_who_joins() {
    let server = start(Config::default());
    let mut a = join(server, "a");
    let filler = "x".repeat(60_000);
    for _ in 0..40 {
        send(
            &mut a,
            &format!(r#"{{"type":"OFFER","dst":"late","payload":"{filler}"}}"#),
        );
    }
    send(&mut a, r#"{"type":"CANDIDATE","dst":"a"}"#);
    let mut expired = 0;
    while receive(&mut a).contains("EXPIRE") {
        expired += 1;
    }

    let mut late = join(server, "late");
    // Lets a disconnect happen before anything is read.
    thread::sleep(Duration::from_millis(100));
    send(&mut late, r#"{"type":"CANDIDATE","dst":"late"}"#);
    let mut delivered = 0;
    while receive(&mut late).contains("OFFER") {
        delivered += 1;
    }
    assert!(delivered > 0);
    assert_eq!(delivered + expired, 40);
}

#[test]
fn says_when_a_message_is_too_big() {
    let server = start(quick());
    let mut a = join(server, "a");
    send(&mut a, &"x".repeat(1_000_000));
    let Ok(Message::Close(Some(close))) = a.read() else {
        panic!("expected a close code");
    };
    assert_eq!(close.code, CloseCode::Size);

    // Reading again answers the close, after which the server hangs up.
    assert!(matches!(
        a.read(),
        Err(tungstenite::Error::ConnectionClosed)
    ));
    join(server, "a");
}

#[test]
fn drops_clients_stuck_partway_through_a_message() {
    let server = start(Config {
        message_time: Duration::from_millis(500),
        ..Config::default()
    });
    let mut idle = join(server, "idle");
    let mut busy = join(server, "busy");
    let mut trickling = join(server, "trickling");
    let mut fragmenting = join(server, "fragmenting");

    let message = raw_frame(&format!(
        r#"{{"type":"CANDIDATE","dst":"busy","payload":"{}"}}"#,
        "x".repeat(200)
    ));
    let (start, end) = message.split_at(100);
    busy.get_ref().write_all(start).unwrap();
    trickling.get_ref().write_all(start).unwrap();
    let first_fragment = [0x01, 0x81, 0, 0, 0, 0, b'x'];
    fragmenting.get_ref().write_all(&first_fragment).unwrap();

    for _ in 0..15 {
        thread::sleep(Duration::from_millis(100));
        // Always partway through a message, but never the same one for long.
        busy.get_ref().write_all(&[end, start].concat()).unwrap();
        // Neither a few more bytes nor pings buy more time.
        let _ = trickling.get_ref().write_all(b"x");
        let _ = fragmenting.get_ref().write_all(&[0x89, 0x80, 0, 0, 0, 0]);
    }

    for _ in 0..15 {
        assert!(receive(&mut busy).contains("CANDIDATE"));
    }
    assert!(is_dropped(&mut trickling));
    assert!(is_dropped(&mut fragmenting));
    send(&mut idle, r#"{"type":"CANDIDATE","dst":"idle"}"#);
    assert!(receive(&mut idle).contains("CANDIDATE"));
}

/// Skips any pongs. A timeout means that the client is still connected.
fn is_dropped(socket: &mut Socket) -> bool {
    loop {
        match socket.read() {
            Ok(_) => {}
            Err(tungstenite::Error::Io(error)) => {
                return !matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                );
            }
            Err(_) => return true,
        }
    }
}

#[test]
fn ignores_destinations_too_long_to_have_joined() {
    let server = start(quick());
    let longest = "x".repeat(256);
    let mut a = join(server, &longest);
    send(
        &mut a,
        &format!(r#"{{"type":"OFFER","dst":"{longest}y","payload":1}}"#),
    );
    let probe = format!(r#"{{"type":"CANDIDATE","dst":"{longest}"}}"#);
    send(&mut a, &probe);
    assert!(receive(&mut a).contains("CANDIDATE"));

    // Had the offer been queued, an EXPIRE would come before this.
    thread::sleep(Duration::from_millis(400));
    send(&mut a, &probe);
    assert!(receive(&mut a).contains("CANDIDATE"));
}

/// The real server in a process of its own, so that running out of memory
/// can't take the tests down with it.
struct Process {
    child: Child,
    output: Option<BufReader<ChildStdout>>,
    address: SocketAddr,
}

impl Process {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tinysignaller"))
            .env_clear()
            .env("PORT", "0")
            .env("LOG_INTERVAL", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        output.read_line(&mut line).unwrap();
        let port = line.trim().rsplit(':').next().unwrap().parse().unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        Self {
            child,
            output: Some(output),
            address,
        }
    }

    /// Adds up the log lines until the server stops.
    fn stop_and_count(mut self) -> HashMap<String, u64> {
        // Lets the last events reach a log line.
        thread::sleep(Duration::from_millis(1_500));
        let id = self.child.id().to_string();
        Command::new("kill").arg(id).status().unwrap();

        let mut log = String::new();
        let mut output = self.output.take().unwrap();
        output.read_to_string(&mut log).unwrap();
        let summaries = log.strip_suffix("Stopping\n").expect(&log);

        let mut counts = HashMap::new();
        for pair in summaries.split_whitespace() {
            let (name, count) = pair.split_once('=').expect(&log);
            *counts.entry(name.into()).or_default() += count.parse::<u64>().expect(&log);
        }
        counts.remove("clients");
        counts
    }

    fn memory_mb(&self) -> u64 {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &self.child.id().to_string()])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse::<u64>()
            .expect("the server should still be running")
            / 1024
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn long_destinations_cost_no_memory() {
    let server = Process::start();
    let mut a = join(server.address, "a");
    let filler = "x".repeat(60_000);
    // Without a limit, each would hold about 120 KB for the queue time.
    for i in 0..3_000 {
        send(
            &mut a,
            &format!(
                r#"{{"type":"OFFER","dst":"{}{filler}","payload":1}}"#,
                i / 400
            ),
        );
    }
    send(&mut a, r#"{"type":"CANDIDATE","dst":"a"}"#);
    assert!(receive(&mut a).contains("CANDIDATE"));
    let memory = server.memory_mb();
    assert!(memory < 32, "{memory} MB");
}

#[test]
fn drops_clients_that_stop_reading() {
    let server = start(Config {
        message_time: Duration::from_millis(500),
        ..Config::default()
    });
    // A small window, so that most of what we owe it stays with the server.
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    socket.connect(&server.into()).unwrap();
    let stream = TcpStream::from(socket);
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let url = format!("ws://{server}/peerjs?key=peerjs&id=a&token=a");
    let mut stalled = client(url, stream).unwrap().0;
    assert!(receive(&mut stalled).contains("OPEN"));

    // About 900 KB of pongs: more than the kernel holds, less than 1 MB.
    let ping = [0x89, 0xfd, 0, 0, 0, 0].iter().chain(&[0; 125]).copied();
    let pings: Vec<u8> = ping.collect::<Vec<_>>().repeat(7_200);
    stalled.get_ref().write_all(&pings).unwrap();
    thread::sleep(Duration::from_millis(1_500));

    // A connected client would get every pong and then time out.
    let mut bytes = 0;
    let has_ended = loop {
        match stalled.get_mut().read(&mut [0; 65536]) {
            Ok(0) => break true,
            Ok(len) => bytes += len,
            Err(error) => {
                break !matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                );
            }
        }
    };
    assert!(has_ended, "still connected after reading {bytes} bytes");
    assert!(bytes < 7_200 * 127);
}

#[test]
fn logs_each_event_once() {
    let server = Process::start();
    let address = server.address;

    let mut a = join(address, "a");
    send(&mut a, r#"{"type":"CANDIDATE","dst":"a"}"#);
    assert!(receive(&mut a).contains("CANDIDATE"));
    assert!(receive(&mut connect_with(address, "peerjs", "a", "other")).contains("ID-TAKEN"));
    assert!(receive(&mut connect_with(address, "wrong", "b", "b")).contains("Invalid key"));
    // Replaces the first one.
    let _a = join(address, "a");
    assert!(is_dropped(&mut a));

    let mut polite = join(address, "polite");
    polite.close(None).unwrap();
    assert!(is_dropped(&mut polite));

    let mut too_big = join(address, "too-big");
    send(&mut too_big, &"x".repeat(70_000));
    assert!(is_dropped(&mut too_big));

    // Clients must mask their frames.
    let mut invalid = join(address, "invalid");
    invalid.get_ref().write_all(&[0x81, 1, b'x']).unwrap();
    assert!(is_dropped(&mut invalid));

    // A health check is not worth a mention.
    let mut check = TcpStream::connect(address).unwrap();
    check.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    check.read_to_end(&mut Vec::new()).unwrap();

    let expected = [
        ("joined", 5),
        ("left", 4),
        ("relayed", 1),
        ("refused-taken", 1),
        ("refused-key", 1),
        ("dropped-too-big", 1),
        ("dropped-protocol", 1),
    ];
    let expected = expected.map(|(name, count)| (name.to_string(), count));
    assert_eq!(server.stop_and_count(), HashMap::from(expected));
}

#[test]
fn keeps_running_when_nobody_reads_the_log() {
    let mut server = Process::start();
    server.output = None;
    let _a = join(server.address, "a");
    thread::sleep(Duration::from_millis(1_500));
    let _b = join(server.address, "b");
    thread::sleep(Duration::from_millis(1_500));
    join(server.address, "c");
}
