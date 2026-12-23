# tinyflag 🏁

A tiny signalling server for [TinyPeer](https://github.com/jamsinclair/tinypeer) (A PeerJS compatible client). Inspired by [PeerJS Server](https://github.com/peers/peerjs-server) but optimised for minimal memory usage and high concurrency.

It is optimised and built only for TinyPeer. PeerJS clients are not supported.

Idle connections own no buffers. All sockets share one read buffer, and a connection only gets memory of its own while a message is incomplete. This allows us to keep a _tiny_ memory footprint.

Also see:

- [tinypeer 🍐](https://github.com/jamsinclair/tinypeer) - A tiny, modern WebRTC library for peer-to-peer data, audio and video in the browser. Compatible with PeerJS servers.
- [tinyroom 🏠](https://github.com/jamsinclair/tinyroom) - A tiny multiplayer room library built on TinyPeer. Perfect for real-time games and collaborative apps.

## Run

```sh
cargo run --release

```

Or through docker
```sh
docker run -p 127.0.0.1:8469:8469 --ulimit nofile=11200:11200 ghcr.io/jamsinclair/tinyflag:0.1
```

Then point TinyPeer's `server` option at `http://localhost:8469`.

Each connection uses a file descriptor, and Docker's default limit can be too low for 10,000 of them. `--ulimit nofile` raises it, with 1,200 spare for handshakes and the server itself. If you change `MAX_CONNECTIONS`, change it to match.

Or run it from source, with `cargo run --release` or by building the image yourself with `docker build -t tinyflag .`

It allows 10,000 connections by default, for which 128 MB of memory is plenty.

| Variable          | Default  |                                                  |
| ----------------- | -------- | ------------------------------------------------ |
| `HOST`            | `0.0.0.0` | IP address to listen on. `127.0.0.1` allows only this machine, and `::` adds IPv6 |
| `PORT`            | `8469`   |                                                  |
| `KEY`             | `peerjs` | Clients must send the same key                   |
| `MAX_CONNECTIONS` | `10000`  | Set `nofile` at least 1,200 higher, and allow 3 MB of memory per 1,000 |
| `MESSAGE_TIMEOUT` | `10`     | Seconds that one message may take to arrive, and that sent data may wait to be read |
| `LOG_INTERVAL`    | `60`     | Seconds between log lines. `0` turns them off    |

`GET /` answers 200, for health checks.

## HTTPS and proxies

There is no TLS support, so put a proxy such as Cloudflare, Caddy or nginx in front, and let only the proxy reach the port:

- On the same machine, set `HOST=127.0.0.1`.
- With Docker, leave `HOST` alone and publish the port to the host only, as above. If the proxy is a container too, share a network with it instead of publishing.
- Elsewhere, use a private network or a firewall.

The server never looks at IP addresses.If you need limits per IP, or want to allow only some `Origin`s, set them in the proxy.

## Scaling

The server is single-threaded and handles all connections within one process. It does not share state with other instances, so each server runs independently. With only 1GB of memory this process can theoretically handle 250,000+ connections, though practical limits will depend on available CPU and network resources.

This can be scaled simply by running multiple server instances. Put the server's name at the start of the host's ID. The joiner reads it to know which server to use. Each process is a server of its own, even on the same machine, with its own port or subdomain.

You would only need some small changes to your frontend code to support multiple servers.

```js
import {createPeer} from 'tinypeer'

// Fixed names. Changing a URL or removing a server breaks links to IDs on it.
const servers = {
  a: 'https://a.signal.example.com',
  b: 'https://b.signal.example.com'
}

// Host: try the servers in random order, so hosts spread out.
async function host() {
  const names = Object.keys(servers).sort(() => Math.random() - 0.5)
  for (const name of names) {
    try {
      return await createPeer({
        id: `${name}-${crypto.randomUUID()}`,
        server: servers[name]
      })
    } catch {
      // server-full or server-unavailable: try the next one
    }
  }
  throw new Error('No server available')
}

// Joiner: use the host's server.
function join(hostId) {
  const server = servers[hostId.split('-')[0]]
  if (!server) throw new Error('Unknown server')
  return createPeer({server})
}
```

- Joiners can't move to another server, so a host's whole room ends up on one. Leave room for it.
- If a server goes down, peers already connected stay connected. However if the hosts need to reconnect they would need to destroy their existing peer and host again on another server url.
- A joiner needs one peer for each server it uses.

## Trust

Anyone who knows an ID can:

- Claim it while it isn't connected, and receive what is queued for it. Offers and candidates reveal IP addresses.
- Find out whether it is connected.
- Fill its queue while it is away, so that others get an `EXPIRE`.
- Get it dropped, by sending to it faster than it reads.

So use random IDs, and share them only with those who should connect. The tinypeer client does this by default.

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

## Logs

When something happened, the server prints one line a minute with the counts since the last one:

```
clients=1204 joined=88 left=71 relayed=5120 dropped-silent=6
```

`clients` is how many are connected now, and `left` includes those dropped or replaced by a reconnect. The rest only appear when they aren't zero:

| Name                | Meaning                                                       |
| ------------------- | ------------------------------------------------------------- |
| `expired`           | Messages whose peer never came, or that didn't fit the queue  |
| `refused-full`      | `MAX_CONNECTIONS` was reached                                 |
| `refused-taken`     | The ID is in use with another token                           |
| `refused-key`       | Wrong `KEY`                                                   |
| `dropped-silent`    | No message for 90 seconds                                     |
| `dropped-stalled`   | A message took longer than `MESSAGE_TIMEOUT` to arrive        |
| `dropped-slow`      | Didn't read what we sent                                      |
| `dropped-budget`    | The 16 MB for incomplete messages and unsent data ran out     |
| `dropped-too-big`   | Sent a message over 64 KB                                     |
| `dropped-protocol`  | Sent invalid WebSocket frames                                 |
| `handshake-aborted` | Over 1,000 sockets were in the handshake. Likely a flood      |
| `accept-failed`     | Most likely out of file descriptors, so raise `nofile`        |

Logs never contain IDs, tokens, keys, messages or IP addresses.

## Test

```sh
cargo test
```
