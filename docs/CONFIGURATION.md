# Configuration

The dashboard has all the usual settings. The environment is for people who set servers up with scripts. A variable wins
over the dashboard, which then shows that setting as fixed.

| Name | What it does | Without it |
| --- | --- | --- |
| `CHAT_DATA_DIR` | Where the database and files are kept | `data` |
| `CHAT_ADDR` | Address and port to answer on. `0.0.0.0:3001` lets other computers connect | `127.0.0.1:3001` |
| `CHAT_NAME` | What your community is called | Bunker |
| `CHAT_INVITE_CODE` | The code for everyone, 12 characters or more | A random one |
| `CHAT_OWNERS` | Usernames that are owners too. Make those accounts first: nobody can take these names afterwards. Only owners can demote or disable other admins | Whoever set the server up |
| `CHAT_RETENTION_DAYS` | Delete messages and files after this many days | Kept for good |
| `CHAT_MAX_UPLOAD_MB` | Biggest file | No limit |
| `CHAT_UPLOAD_BURST_GB`, `CHAT_UPLOAD_BURST_MINUTES` | Stop all uploads when this much arrives in this time | 10 in 60 |
| `CHAT_TRUST_PROXY` | `1` when a reverse proxy on another computer sets `X-Forwarded-For` | Only one on this computer is believed |
| `CHAT_NO_BROWSER` | Any value: don't open the setup page | It opens when started in a terminal |
| `LIVEKIT_KEYS` | `key: secret` of a LiveKit server you run yourself | Set in the dashboard |
| `LIVEKIT_PUBLIC_URL` | Where clients find LiveKit | The server's own address |
| `LIVEKIT_PORT` | LiveKit's port. Sound and video use the next two | 7880 |
| `GIPHY_API_KEY` | Turns on GIF search, with a free key from [Giphy](https://developers.giphy.com/dashboard/) | Off |

## Forgotten passwords

Admins can set a new password for someone under **People** in the dashboard. For an admin who forgot their own, run this
on the server's computer, in the folder it runs in:

```sh
./bunker-server reset-password <username>
```

If you start the server with Cargo, that is `cargo run --release -p bunker-server -- reset-password <username>`.
