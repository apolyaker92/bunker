# Bunker

A chat app you host yourself: channels, direct messages, calls and screen sharing for a group of friends. The
server and the desktop client are both written in Rust.

![A channel](docs/shots/chat.png)

It is early. The server is complete for what it does; the client is new and catching up with it. It is free to
use, change and share, under the [MIT License](LICENSE).

## Set up a server

You need [Rust](https://rustup.rs) 1.92 or newer, and `protoc` from [Protocol Buffers](https://protobuf.dev/installation/)
for the client. On Ubuntu or Debian the server also needs `sudo apt install build-essential`. The first build takes
several minutes.

```powershell
cargo run --release -p bunker-server
```

A new server opens its setup page in your browser. If it can't, open the address it prints. Choose a name and make
your account. That account is the owner.

Everything else is in the dashboard. Admins find it under "Dashboard" in the client, and in a browser at
`http://localhost:3001/admin`:

- **Invites**: the address and a code to send to people
- **People**: admins, time-outs, forgotten passwords
- **Channels**: make, rename and delete them
- **Settings**: who can connect, calls, GIF search, limits for files and messages

Then start the client, choose "I have an invite code", and enter the address and a code from the dashboard:

```powershell
cargo run --release -p bunker
```

Everything is kept in the folder `data`. Stop the server and copy that folder to make a backup.

**On a Linux computer without a screen**, see [Running it as a service](docs/HOSTING.md#running-it-as-a-service).

**[For people on the internet](docs/HOSTING.md)** you also need a domain and a certificate.

**Calls** use [LiveKit](https://github.com/livekit/livekit/releases). Turn calls on in the dashboard and put the
`livekit-server` program in the folder it shows. The server makes the keys and runs it.

**Searching GIFs** needs a free key from [Giphy](https://developers.giphy.com/dashboard/). Paste it in the dashboard.
Custom emoji, and GIFs that people upload, need nothing.

**An admin who forgot their password** gets a new one with `cargo run --release -p bunker-server -- reset-password <username>`,
on the server's computer.

## Settings from the environment

You don't need these. They are for people who set servers up with scripts. A variable wins over the dashboard, which
then shows that setting as fixed.

| Name | What it does | Without it |
| --- | --- | --- |
| `CHAT_DATA_DIR` | Where the database and files are kept | `data` |
| `CHAT_NAME` | What your community is called | Bunker |
| `CHAT_INVITE_CODE` | The code for everyone, 12 characters or more | A random one |
| `CHAT_ADDR` | Address and port to answer on | `127.0.0.1:3001` |
| `CHAT_OWNERS` | Usernames that are owners too | Whoever set the server up |
| `CHAT_RETENTION_DAYS` | Delete messages and files after this many days | Kept for good |
| `CHAT_MAX_UPLOAD_MB` | Biggest file | No limit |
| `CHAT_APPROVAL_GB` | Files above this need an admin's approval | 10 |
| `CHAT_UPLOAD_BURST_GB`, `CHAT_UPLOAD_BURST_MINUTES` | Stop all uploads when this much arrives in this time | 10 in 60 |
| `CHAT_TRUST_PROXY` | `1` when a reverse proxy on another computer sets `X-Forwarded-For` | Only one on this computer is believed |
| `CHAT_NO_BROWSER` | Any value: don't open the setup page | It opens when started in a terminal |
| `LIVEKIT_KEYS` | `key: secret` of a LiveKit server you run yourself | Set in the dashboard |
| `LIVEKIT_PUBLIC_URL`, `LIVEKIT_PORT` | Where clients find LiveKit | The server's own address, port 7880. Sound and video use the next two ports |
| `GIPHY_API_KEY` | Turns on GIF search | Off |

## What works

| | Server | Client |
| --- | --- | --- |
| Accounts with invite codes, profile pictures | Yes | Yes |
| Channels, private servers, direct messages, unread counts | Yes | Yes |
| Writing, history, live updates | Yes | Yes |
| Replies, edits, deleting, reactions, polls, stickers | Yes | Yes; making polls and sending stickers, not yet |
| Pictures and files | Yes | Yes; asking an admin to approve a very big file, not yet |
| Calls and screen sharing | Yes | Yes, up to 1080p at 30 frames a second |
| Noise filter for the microphone ([DPDFNet](crates/app/dpdfnet/README.md)) | Not needed | Yes, with a switch in calls |
| Staying signed in, for 30 days at a time (the key is in the system's password store) | Yes | Yes |
| Sounds for calls, new messages and the start, made for Bunker | Not needed | Yes |
| Mentions with suggestions, and calling someone in a direct message | Yes | Yes |
| Choosing the microphone and speakers, volume per person | Not needed | Yes |
| Camera, sound from a shared screen | Yes | Not yet |
| Custom emoji and GIFs, with search | Yes | Yes |
| Setup and an admin dashboard | Yes, in the browser | The dashboard |
| Search, pins | Yes | Not yet |

The client has only been built and tried on Windows, the server on Windows and Ubuntu 24.04.

## Working on it

- `crates/server` is the server. `src/lib.rs` lists every route.
- `crates/app` is the client, made with [iced](https://iced.rs). `net.rs` talks to the server, `voice.rs` has calls
  and screen capture, `sound.rs` the microphone and speakers, `denoise.rs` the noise filter, `options.rs` the settings, `video.rs` the video surface, `art.rs` and `glyphs.rs` everything that is drawn, and `main.rs`
  the app itself.
- `cargo test --workspace` needs nothing else running. The client's tests start a real server and use the real
  interface.
- `cargo test --workspace -- --ignored --test-threads=1` makes real calls. It needs
  `livekit-server --config deploy/livekit.dev.yaml` (its key is public, so never use that file for real), and opens the microphone for a moment, alone in a room.
- Use `--workspace` when building both. Building one at a time makes Cargo rebuild the libraries they share.
- `bunker --shot <view> <file>` saves a picture of a view, and `bunker --guest <seconds> share` is someone to
  have a call with. The top of `main.rs` explains both.

Bunker is under the [MIT License](LICENSE). The noise filter's model has [its own licence](crates/app/dpdfnet/README.md).
The fonts are Archivo and Kode Mono, under the [SIL Open Font License](crates/app/fonts/OFL.txt).
