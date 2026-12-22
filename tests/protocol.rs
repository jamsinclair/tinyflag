use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::mpsc,
    thread,
    time::Duration,
};
use tinysignaller::{Config, serve};
use tungstenite::{Message, WebSocket, client};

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
