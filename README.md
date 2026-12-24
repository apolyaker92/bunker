# Lounge (working name)

A chat app you host yourself: channels, direct messages, calls and screen sharing for a group of friends. The
server and the desktop client are both written in Rust.

![A channel](docs/shots/chat.png)

It is early. The server is complete for what it does; the client is new and catching up with it. The name is a
placeholder, and there is no licence yet, so for now all rights are reserved.

## Try it on one computer

You need [Rust](https://rustup.rs) 1.88 or newer, and `protoc` from [Protocol Buffers](https://protobuf.dev/installation/).
The first build takes several minutes.

Start the server. The invite code is what people need to make an account, and the first account is the admin:

```powershell
$env:CHAT_INVITE_CODE = "pick-something-long"
cargo run --release -p chat-server
```

Start the client in another window, choose "I have an invite code", and use `localhost:3001` as the server:

```powershell
cargo run --release -p chat-app
```

For calls, download [LiveKit](https://github.com/livekit/livekit/releases) 1.13 as well. Start it, and give the
server the same key before starting that:

```powershell
livekit-server --config deploy/livekit.dev.yaml
$env:LIVEKIT_KEYS = "dev: only-for-trying-things-out-on-one-computer"
```

That key is public. Before anyone else can reach your call server, make a new one with `livekit-server generate-keys`.

## Server settings

All of them are environment variables. Only the invite code is required.

| Name | What it does | Without it |
| --- | --- | --- |
| `CHAT_INVITE_CODE` | The code for making an account, 12 characters or more | The server does not start |
| `CHAT_NAME` | What your community is called | Chat |
| `CHAT_ADDR` | Address and port to answer on | `127.0.0.1:3001` |
| `CHAT_DATA_DIR` | Where the database and files are kept | `data` |
| `CHAT_OWNERS` | Usernames that are always admins | Nobody |
| `CHAT_RETENTION_DAYS` | Delete messages and files after this many days | Kept for good |
| `CHAT_MAX_UPLOAD_MB` | Biggest file | No limit |
| `CHAT_APPROVAL_GB` | Files above this need an admin's approval | 10 |
| `CHAT_UPLOAD_BURST_GB`, `CHAT_UPLOAD_BURST_MINUTES` | Stop all uploads when this much arrives in this time | 10 in 60 |
| `CHAT_TRUST_PROXY` | `1` when a reverse proxy that sets `X-Forwarded-For` is in front | Off |
| `LIVEKIT_KEYS` | `key: secret` of your LiveKit server | Calls are off |
| `LIVEKIT_PUBLIC_URL`, `LIVEKIT_PORT` | Where clients find LiveKit | The server's own address, port 7880 |
| `GIPHY_API_KEY` | Turns on GIF search | Off |

The server speaks plain HTTP. On anything but your own network, put a reverse proxy with a certificate in front of
it. The client uses `https` for every address that is not on a private network.

## What works

| | Server | Client |
| --- | --- | --- |
| Accounts with invite codes, profile pictures | Yes | Sign in, sign up, shows pictures |
| Channels, private servers, direct messages, unread counts | Yes | Yes |
| Writing, history, live updates | Yes | Yes |
| Replies, edits, deleting, reactions, polls, stickers | Yes | Yes; making polls and sending stickers, not yet |
| Pictures and files | Yes | Yes; asking an admin to approve a very big file, not yet |
| Calls and screen sharing | Yes | Yes, up to 1080p at 30 frames a second |
| Camera, sound from a shared screen, choosing devices, volume per person | Yes | Not yet |
| Search, GIFs, pins, admin tools | Yes | Not yet |

It has only been built and tried on Windows.

## Working on it

- `crates/server` is the server. `src/lib.rs` lists every route.
- `crates/app` is the client, made with [iced](https://iced.rs). `net.rs` talks to the server, `voice.rs` has calls
  and screen capture, `video.rs` the video surface, `art.rs` and `glyphs.rs` everything that is drawn, and `main.rs`
  the app itself.
- `cargo test --workspace` needs nothing else running. The client's tests start a real server and use the real
  interface.
- `cargo test --workspace -- --ignored --test-threads=1` makes real calls. It needs the LiveKit server above, and
  opens the microphone for a moment, alone in a room.
- Use `--workspace` when building both. Building one at a time makes Cargo rebuild the libraries they share.
- `chat-app --shot <view> <file>` saves a picture of a view, and `chat-app --guest <seconds> share` is someone to
  have a call with. The top of `main.rs` explains both.

The fonts are Archivo and Kode Mono, under the [SIL Open Font License](crates/app/fonts/OFL.txt).
