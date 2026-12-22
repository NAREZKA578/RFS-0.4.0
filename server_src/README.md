# server_src — выделенный сервер

The dedicated server: the `server` binary (package `rfs_server`) and the
crates it is built from. Build and run from this directory:

    cargo run -p rfs_server --bin server

## Authentication dialect

The shipped `server_config.json` (at the repository root) runs the
**unsigned** dialect
(`allow_unsigned: true`, blank token): every datagram is accepted on
framing alone. A fresh clone starts and connects with no setup — the
client needs neither a config nor a token (`RFS_TOKEN` unset).

The **keyed** dialect verifies an HMAC tag on every datagram (wire auth,
bug №700). To run it:

1. Generate your own 32-byte secret (64 hex characters) — for example
   `openssl rand -hex 32`, or in PowerShell:
   `$b = New-Object byte[] 32; [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); -join ($b | ForEach-Object { $_.ToString('x2') })`
2. Copy the repository's `server_config.json` to `server_config.local.json`
   (gitignored) and put the secret into `auth_token`. There is no
   `server_config.example.json`; the shipped file is the template.
3. Start the server with that file:
   `cargo run -- --config server_config.local.json`
4. Give every client the same secret through the `RFS_TOKEN`
   environment variable.

Rotating the wire secret: write the new one into
`server_config.local.json` and restart the server. Never commit the
secret: the shipped config stays unsigned, and operator secrets live
only in gitignored files.

### RSW-1 (RFS Secure Wire)

The block above authenticates every datagram (HMAC-SHA256, truncated) and
binds it to a sequence number; it does not make the payload unreadable.
**RSW-1** is the project's own answer to that: ChaCha20 (our own
implementation, checked against the RFC 8439 vectors in
`crates/net/src/cipher.rs`) followed by the same HMAC, in encrypt-then-MAC
order, keyed from the connection root the handshake agrees on. The sealing
and the key derivation live in `crates/net/src/auth.rs`.

It is **enabled for the keyed dialect**: when both sides hold the secret,
every datagram is encrypted before its MAC is computed and decrypted only
after the MAC verified. Verified on a live keyed server/client pair: the
world is accepted and the client runs with zero Vulkan validation errors.
The unsigned dialect (no secret) is unaffected.

The connect handshake does perform a key exchange (bug №1057): each side
generates an ephemeral X25519 pair, the shared secret is mixed with both
handshake nonces into a connection root, and the per-direction handshake and
session keys are derived from it. The pre-shared secret authenticates that
transcript; it is still distributed by hand on the server (`auth_token`) and
to each client through `RFS_TOKEN`, and rotating it means restarting both
sides with the new value. The server has no identity of its own yet, so a
match participant impersonating the server stays outside the threat model
(see the header of `crates/net/src/auth.rs`).

## Wire protocol notes (NET-12)

Two packet types look "unauthenticated" at a glance; both are intentional and
must not be patched as if they were missing a check:

- **`EventAck`** is a delivery receipt for `Event` ids. It carries no session
  because it is a report of what the client already received, not a command:
  the server treats it as a no-op (`net/src/connection.rs`), so there is no
  state it could mutate under a forged echo. Its comments say so at the
  definition (`core/src/packet.rs`).
- **`Fragment`** is pure framing and carries no session of its own. The
  reassembled message keeps its original type and is put through the same
  session gate **again** with the nested echo before dispatch
  (`net/src/server.rs`). The outer fragment is not the authenticated unit; the
  nested message is.

Neither exemption is a hole, and neither should gain a second auth scheme: the
check belongs exactly where the bytes it authenticates are.

## Control channel

The control channel is **not HTTP**. It is a TCP listener on
`127.0.0.1:<control.port>` speaking **newline-delimited JSON over a raw TCP
socket**: one JSON object per line, one line per message, UTF-8, `\n`
terminated. The listener is loopback-only by construction — there is no bind
address knob, and the door does not exist when `control.enabled` is `false`.

It has its own token, separate from the wire `auth_token`:
`control_token.json` is generated on first start with 32 bytes of OS CSPRNG
entropy (64 hex characters), written `0600` (directories this creates are
`0700` on Unix), atomically, and honoured — not regenerated — while the file
exists. The token is never logged, never echoed in a reply and never sent on
the status port; `ctl` reads it from the file.

The protocol is a hello followed by commands:

```text
→ {"hello":{"token":"<64 hex>","proto":1}}
← {"hello":"ok","control_proto":1}

→ {"id":1,"cmd":"status"}
← {"id":1,"ok":true,"data":{...}}

→ {"id":2,"cmd":"ban","args":{"target":"...","reason":"..."}}
← {"id":2,"ok":true,"data":{...}}

← {"id":3,"ok":false,"error":{"code":"bad_arguments","text":"..."}}
```

Every command carries an `id` (an unsigned integer); the answer repeats it,
so a client can match replies on a stream. Unknown fields are ignored;
unknown commands are refused with `unknown_command` and the accepted set.
The remote address is the peer's TCP address, not an HTTP header.

Caps (all from `match.control`, all validated at load):

- `max_connections` — simultaneous connections; the excess is answered busy
  and closed.
- `max_line_bytes` — one line's byte cap; longer input is refused and closed.
- `commands_per_second` — per-connection token bucket; a burst may spend the
  allowance, the average does not exceed it.
- `max_bad_tokens`, `bad_token_cooldown_s` — consecutive wrong tokens before
  authentication pauses, counted across connections.
- `hello_timeout_s` — a connection that sends no hello in time loses its
  permit and is closed (`timeout`).
- `max_watchers` — `watch` feeds one connection may keep open at once;
  further watches are refused with `rate_limited`.

Rotating the token **without a restart**: send `{"id":N,"cmd":"rotate_token"}`.
The door writes the new value to `control_token.json` first and swaps the
live secret only after the file is safely on disk, so a failed write leaves
the old token valid. A hello after a successful rotation is refused with
`unauthorized` for the old value; the new value opens fresh connections. The
answer reports only that rotation happened — read the new secret from the
file. Rotating by hand (stop the server, delete the file, start again) still
works; the live command exists so a leaked token does not require downtime.
