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
docker run -p 127.0.0.1:8469:8469 --memory 64m --ulimit nofile=11200:11200 tinysignaller
```

Then point TinyPeer's `server` option at `http://localhost:8469`.

| Variable          | Default  |                                                  |
| ----------------- | -------- | ------------------------------------------------ |
| `HOST`            | `0.0.0.0` | IP address to listen on. `127.0.0.1` allows only this machine, and `::` adds IPv6 |
| `PORT`            | `8469`   |                                                  |
| `KEY`             | `peerjs` | Clients must send the same key                   |
| `MAX_CONNECTIONS` | `10000`  | Set `nofile` at least 1,200 higher, and allow 3 MB of memory per 1,000 |
| `MESSAGE_TIMEOUT` | `10`     | Seconds that one message may take to arrive, and that sent data may wait to be read |

`GET /` answers 200, for health checks.

## Behind a proxy

There is no TLS, so put a proxy such as Cloudflare, Caddy or nginx in front, and let only the proxy reach the port:

- On the same machine, set `HOST=127.0.0.1`.
- With Docker, leave `HOST` alone and publish the port to the host only, as above. If the proxy is a container too, share a network with it instead of publishing.
- Elsewhere, use a private network or a firewall.

The server never looks at IP addresses, as many users can share one. If you need limits per IP, or want to allow only some `Origin`s, set them in the proxy. Keep per-IP limits generous.

## Trust

Anyone who knows an ID can:

- Claim it while it isn't connected, and receive what is queued for it. Offers and candidates reveal IP addresses.
- Find out whether it is connected.
- Fill its queue while it is away, so that others get an `EXPIRE`.
- Get it dropped, by sending to it faster than it reads.

So use random IDs, and share them only with those who should connect.

## Memory

Measured in Docker with 10,000 connections, before and after each sent and received a 10 KB message:

|                | Startup | Idle  | After messages |
| -------------- | ------- | ----- | -------------- |
| Process memory | 0.5 MB  | 14 MB | 14 MB          |

The kernel uses about 16 MB more for the sockets, so each client takes about 3 KB in all. A 32 MB container held them while idle but ran out of memory during the messages; 40 MB was enough.

Incomplete messages and unsent data can add up to 16 MB, and so can queued messages. The default limit of 10,000 clients leaves room for both in 64 MB. With 3,000 more clients each stalling partway through a 64 KB message, process memory reached 28 MB and a 64 MB container kept running.

## Limits

- Messages: 64 KB. Clients that send more are closed with code 1009.
- IDs, keys and tokens: 256 bytes. Messages to longer IDs are ignored.
- Unsent data per client: 1 MB, after which the client is dropped.
- Incomplete messages and unsent data: 16 MB for all clients together. Clients that would exceed it are dropped.
- Messages waiting for absent peers: 5 seconds, 256 KB per peer and 16 MB in total. The sender gets an `EXPIRE` for the rest.
- Clients are dropped after 90 seconds without a message, when a single message takes over 10 seconds to arrive, or when what we send them goes unread for over 10 seconds.
- When full, new clients get an `ERROR` with the code `server-full`, which TinyPeer reports. Up to 100 sockets beyond the limit are kept for this. Past that, the server just hangs up.
- Sockets still in the handshake: 5 seconds, and at most 1,000, which take no client's place. Past that, the oldest is dropped.
- One CPU core, as everything runs on one thread.

## Test

```sh
cargo test
```
