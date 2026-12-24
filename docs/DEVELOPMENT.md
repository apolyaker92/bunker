# Development

`crates/server` is the server, made with axum and SQLite. Start at `lib.rs`, which has every route.

`crates/app` is the client, made with [iced](https://iced.rs):

| Where | What |
| --- | --- |
| `main.rs`, `state.rs`, `message.rs` | The app, everything it knows, and everything that can happen |
| `update.rs`, `update/` | What happens then |
| `view.rs`, `view/`, `desk/` | What it looks like, and the dashboard |
| `net.rs` | The chat server. Knows nothing about the interface |
| `voice.rs`, `sound.rs`, `denoise.rs` | Calls, the microphone and speakers, the noise filter |
| `renew.rs` | Getting a new version of itself from the server |
| `art.rs`, `glyphs.rs`, `video.rs` | Everything drawn by hand, and shared screens |

`crates/update` signs new versions of the client and checks the signatures.

Use `--workspace` when you build or test. Building one crate at a time makes Cargo rebuild the libraries they share.

## Tests

```powershell
cargo test --workspace
```

This needs nothing else. The client's tests start a real server and use the real interface. GitHub runs them
for every push to `main` and every pull request.

Real calls need LiveKit. Start it with `livekit-server --config deploy/livekit.dev.yaml`, whose key is public, so never
use that file for a real server. The tests open the microphone for a moment, alone in a room.

```powershell
cargo test --workspace -- --ignored --test-threads=1 voice::tests a_real_call nobody_stays
```

The other ignored tests ask Giphy for a GIF, or draw the interface to files. For those, set `CHAT_LOOK` to a folder and
`ICED_TEST_BACKEND` to `tiny-skia`.

## Trying things alone

`bunker --shot <view> <file>` saves a picture of a view, and `bunker --guest <seconds> share` joins a call as somebody
to talk to. The top of `main.rs` explains both.

## Windows downloads

```powershell
powershell -ExecutionPolicy Bypass -File deploy/windows/package.ps1
```

This needs [NSIS](https://nsis.sourceforge.io) 3 and puts the client's installer, the server as a zip, and their
checksums in `target/package`. The version comes from `crates/app/Cargo.toml`. If `makensis` is not in the `PATH`,
say where it is with `-Nsis`.

The version has to be higher each time, or clients don't take it. The installer is signed with the secret key in
`.bunker/update.key` in your home folder, or wherever `-Key` says. Never put that key in the repository, and keep a
copy: installed clients trust no other. For a fork, make your own, and build your clients with it:

```powershell
cargo run -p bunker-update -- new $HOME\.bunker\update.key
```

It shows the public key, which goes into `crates/update/public.key`.
