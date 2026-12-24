# Bunker

[![Tests](https://github.com/apolyaker92/bunker/actions/workflows/tests.yml/badge.svg)](https://github.com/apolyaker92/bunker/actions/workflows/tests.yml)

A chat app you host yourself: channels, direct messages, calls and screen sharing for a group of friends. The server
and the desktop client are both written in Rust.

![A channel](docs/shots/chat.png)

| | |
| --- | --- |
| ![A call with a shared screen](docs/shots/call.png) | ![Dark, with the list of people](docs/shots/dark.png) |

## What it does

- Channels, private servers and direct messages, with replies, reactions, mentions, polls and files of any size
- Calls with screen sharing up to 1080p, volume per person, and a noise filter that runs on your own computer
- Custom emoji, and GIFs from your computer or from Giphy
- Invite codes instead of open sign-up, and no email addresses
- On Windows the client gets new versions from your server, and only runs ones signed by this project
- A dashboard for admins, in the client and in the browser

The server can also search, pin messages and store stickers, and a poll can be made through its API. The client can't
do those yet, and has no camera. The client has only been tried on Windows, the server on Windows and Ubuntu 24.04.

## Start a server

On Windows, take `bunker-server` and `bunker-setup` from the
[releases](https://github.com/apolyaker92/bunker/releases). The first is the server, with a short README, and the
second installs the client. They are not signed, so Windows warns about them: choose "More info", then "Run anyway".

To build them yourself you need [Rust](https://rustup.rs) 1.92 or newer. The client also needs `protoc` from
[Protocol Buffers](https://protobuf.dev/installation/), and on Ubuntu or Debian the server needs `build-essential`.

```powershell
cargo run --release -p bunker-server
```

The setup page opens in your browser. The account you make there owns the server.

1. Start the client, or build it with `cargo run --release -p bunker`, and sign in to `localhost:3001`.
2. Open **Dashboard**, then **Settings**, and check that "Let other computers connect" is on.
3. For calls, turn them on there, and put the `livekit-server` program from
   [LiveKit](https://github.com/livekit/livekit/releases) in the folder it shows.
4. Send your friends the address and a code from **Invites**. They choose "I have an invite code" in the client.

![The dashboard](docs/shots/dashboard.png)

Everything is kept in the folder `data`. To back it up, stop the server and copy that folder. It has the keys and
everyone's messages in it, so keep the copy private.

## More

- [Hosting](docs/HOSTING.md): running it as a service, and letting people in from the internet
- [Configuration](docs/CONFIGURATION.md): settings from the environment, and forgotten passwords
- [Development](docs/DEVELOPMENT.md): how the code is laid out, and the tests

## License

[MIT](LICENSE). The noise filter's model has [its own license](crates/app/dpdfnet/README.md), and the fonts, Archivo and
Kode Mono, are under the [SIL Open Font License](crates/app/fonts/OFL.txt).
