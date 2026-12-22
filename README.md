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

`GET /` answers 200, for health checks. There is no TLS, so put a proxy in front.

## Memory

Measured in Docker with 10,000 connections, before and after each sent and received a 10 KB message:

|                | Startup | Idle  | After messages |
| -------------- | ------- | ----- | -------------- |
| Process memory | 0.5 MB  | 14 MB | 14 MB          |

The kernel uses about 16 MB more for the sockets. A 32 MB container held them while idle but ran out of memory during the messages; 40 MB was enough.

## Limits

- Messages: 64 KB.
- Unsent data per client: 1 MB, after which the client is dropped.
- Messages waiting for absent peers: 5 seconds and 16 MB in total.
- Clients are dropped after 90 seconds without a message.
- When full, new clients get an `ERROR` with the code `server-full`, which TinyPeer reports. Up to 100 sockets beyond the limit are kept for this. Past that, the server just hangs up.
- One CPU core, as everything runs on one thread.

## Test

```sh
cargo test
```
