# tinysignaller

A tiny signalling server for [TinyPeer](https://github.com/jamsinclair/tinypeer). Work in progress, including the name.

It is built only for TinyPeer. PeerJS clients are not supported.

Idle connections own no buffers. All sockets share one read buffer, and a connection only gets memory of its own while a message is incomplete.

## Run

```sh
cargo run --release
```

```sh
docker build -t tinysignaller .
docker run -p 9000:9000 --memory 64m --ulimit nofile=101000:101000 tinysignaller
```

Then point TinyPeer's `server` option at `http://localhost:9000`.

| Variable          | Default  |                                                  |
| ----------------- | -------- | ------------------------------------------------ |
| `PORT`            | `9000`   |                                                  |
| `KEY`             | `peerjs` | Clients must send the same key                   |
| `MAX_CONNECTIONS` | `100000` | Set `nofile` at least 200 higher                 |
| `MESSAGE_TIMEOUT` | `10`     | Seconds that one message may take to arrive      |

`GET /` answers 200, for health checks. There is no TLS, so put a proxy in front.

## Memory

Measured in Docker with 10,000 connections, before and after each sent and received a 10 KB message:

|                | Startup | Idle  | After messages |
| -------------- | ------- | ----- | -------------- |
| Process memory | 0.5 MB  | 14 MB | 14 MB          |

The kernel uses about 16 MB more for the sockets. A 32 MB container held them while idle but ran out of memory during the messages; 40 MB was enough.

Incomplete messages and unsent data can add up to 16 MB, and so can queued messages. With 3,000 more clients each stalling partway through a 64 KB message, process memory reached 28 MB and a 64 MB container kept running.

## Limits

- Messages: 64 KB. Clients that send more are closed with code 1009.
- Unsent data per client: 1 MB, after which the client is dropped.
- Incomplete messages and unsent data: 16 MB for all clients together. Clients that would exceed it are dropped.
- Messages waiting for absent peers: 5 seconds, 256 KB per peer and 16 MB in total. The sender gets an `EXPIRE` for the rest.
- Clients are dropped after 90 seconds without a message, or when a single message takes over 10 seconds to arrive.
- When full, new clients get an `ERROR` with the code `server-full`, which TinyPeer reports. Up to 100 sockets beyond the limit are kept for this. Past that, the server just hangs up.
- One CPU core, as everything runs on one thread.

## Test

```sh
cargo test
```
