# tinyflag 🏁

A tiny signalling server for [TinyPeer](https://github.com/jamsinclair/tinypeer) (A PeerJS compatible client). Inspired by [PeerJS Server](https://github.com/peers/peerjs-server) but optimised for minimal memory usage and high concurrency.

It is optimised and built only for TinyPeer. PeerJS clients are not supported.

Idle connections own no buffers. All sockets share one read buffer, and a connection only gets memory of its own while a message is incomplete. This allows us to keep a _tiny_ memory footprint.

Also see:

- [tinypeer 🍐](https://github.com/jamsinclair/tinypeer) - A tiny, modern WebRTC library for peer-to-peer data, audio and video in the browser. Compatible with PeerJS servers.
- [tinyroom 🏠](https://github.com/jamsinclair/tinyroom) - A tiny multiplayer room library built on TinyPeer. Perfect for real-time games and collaborative apps.

## Try it

A public instance runs at `https://tinyflag.fly.dev`. Point TinyPeer at it:

```js
import {createPeer} from 'tinypeer'

const peer = await createPeer({server: 'https://tinyflag.fly.dev'})
```

It's a small shared server for demos and development, with no uptime guarantee. For production, [run your own](#run).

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

It allows 10,000 connections by default, for which 256 MB of memory is plenty. You will usually run out of file descriptors before memory, so [check that limit first](#file-descriptors).

| Variable          | Default  |                                                  |
| ----------------- | -------- | ------------------------------------------------ |
| `HOST`            | `0.0.0.0` | IP address to listen on. `127.0.0.1` allows only this machine, and `::` adds IPv6 |
| `PORT`            | `8469`   |                                                  |
| `KEY`             | `peerjs` | Clients must send the same key                   |
| `MAX_CONNECTIONS` | `10000`  | Set `nofile` at least 1,200 higher, and allow 5 MB of memory per 1,000 |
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

The server is single-threaded and handles all connections within one process. It does not share state with other instances, so each server runs independently. With only 1GB of memory this process can theoretically handle over 150,000 connections, though practical limits will depend on file descriptors, CPU and network resources.

Many clients only need the server briefly, so it can support far more users than its connection limit suggests. By default, TinyPeer clients that only connect to others leave the server about 5 seconds after they're connected, and return if they need it again. Their peer-to-peer connections stay open. Hosts stay on the server so that others can find them, so plan `MAX_CONNECTIONS` mostly around how many hosts are online at once, with room for bursts of joiners.

To go further, scale simply by running multiple server instances. Put the server's name at the start of the host's ID. The joiner reads it to know which server to use. Each process is a server of its own, even on the same machine, with its own port or subdomain.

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

## File descriptors

The limit on open files (`nofile`) tends to matter more than memory, as every connection needs one. In a load test on a tiny 256 MB Fly.io machine, new clients could no longer connect at about 10,230, as Fly.io allows 10,240 open files. With a higher limit more clients should be able to connect.

Past the limit, new clients time out instead of getting `server-full`, and health checks fail. So keep `MAX_CONNECTIONS` at least 1,200 below it, such as 9,000 on Fly.io. The server raises its own limit as far as the host allows, and prints a warning on startup if that isn't enough.

## Memory

When choosing a server, allow for:

- **Each client:** about 5 KB. Roughly 1.5 KB of that is tinyflag itself, and the rest is mostly the kernel's memory for the socket.
- **Messages:** 32 MB. Incomplete messages and unsent data can take up to 16 MB, and so can queued messages.
- **The system:** whatever the operating system and other processes use, often 50 MB or more.

So 10,000 clients need about 130 MB in all, and a server with 256 MB has room for about 20,000, if its [file descriptor limit](#file-descriptors) allows it.

These come from a load test on a small virtual machine (256 MB, on Fly.io), with mostly idle clients relaying about 50 messages a second between them. Memory used is for the whole machine, not only tinyflag:

| Clients | Memory used | Added per client |
| ------- | ----------- | ---------------- |
| 1       | 54 MB       |                  |
| 2,000   | 65 MB       | 5.3 KB           |
| 5,000   | 79 MB       | 4.9 KB           |
| 9,900   | 101 MB      | 4.7 KB           |

tinyflag's own share is an estimate, but matches the 14 MB measured for its process in Docker with 10,000 clients. Container limits may count less than a whole machine uses: in Docker, each client took about 3 KB in all.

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
