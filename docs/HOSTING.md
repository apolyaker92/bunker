# Hosting

## As a service on Linux

Build with `cargo build --release -p bunker-server`. Put `target/release/bunker-server` in a folder `bunker` in your
home folder, with `livekit-server` next to it if you want calls. Save this as `~/.config/systemd/user/bunker.service`:

```ini
[Unit]
Description=Bunker chat server

[Service]
WorkingDirectory=%h/bunker
Environment=CHAT_ADDR=0.0.0.0:3001
ExecStart=%h/bunker/bunker-server
Restart=on-failure

[Install]
WantedBy=default.target
```

`0.0.0.0` lets other computers on your network connect. Behind a proxy on the same computer, as
[below](#for-people-on-the-internet), write `127.0.0.1:3001` instead.

```sh
sudo loginctl enable-linger $USER
systemctl --user daemon-reload
systemctl --user enable --now bunker
journalctl --user -u bunker
```

The last command shows the link for setting the server up.

If the computer has a firewall, let your network in. With `ufw` and addresses like 192.168.1.x:

```sh
sudo ufw allow from 192.168.1.0/24 to any port 3001,7880,7881 proto tcp
sudo ufw allow from 192.168.1.0/24 to any port 7882 proto udp
```

If another program uses these ports, change the one in `CHAT_ADDR` and add `LIVEKIT_PORT=17880` to that line. Sound and
video then use 17881 (TCP) and 17882 (UDP).

## New versions of the client

Copy the folder `updates` out of the server's Windows zip, and put it next to `bunker-server`. Installed clients on
Windows offer the new version the next time they connect, and nothing has to be restarted. They only take installers
signed by this project, so the folder can't hold your own build.

## For people on the internet

> Nobody has tried these steps on a public server yet.

The server itself doesn't encrypt anything. On the internet, put a reverse proxy with a certificate in front of it. The
client uses `https` for internet addresses, unless someone types `http://` themselves.

These steps use [Caddy](https://caddyserver.com), which gets the certificate by itself, on the same computer as Bunker.
`example.com` stands for your own domain. Leave out what is about calls if you don't want them.

1. Point `chat.example.com` and `calls.example.com` at your public address.

2. Open these ports in the firewall, and forward them if you are behind a home router. Keep 3001 and 7880 closed: only
   Caddy needs those.

   | Port | For |
   | --- | --- |
   | 80 and 443, TCP | The certificate, chat and the dashboard |
   | 7882, UDP | Sound and video in calls |
   | 7881, TCP | Calls from networks that block UDP |

3. Put this in the `Caddyfile` and start Caddy:

   ```
   chat.example.com {
       reverse_proxy localhost:3001
   }
   calls.example.com {
       reverse_proxy localhost:7880
   }
   ```

4. Make sure Bunker answers only its own computer: "Let other computers connect" is off, or `CHAT_ADDR` is
   `127.0.0.1:3001`.

5. If the server is new and has no screen, open `https://chat.example.com/setup` and enter the code from its log, the
   part after `#` in the link.

6. Under **Settings** in the dashboard, turn on calls, and enter `wss://calls.example.com` as the address for calls from
   the internet.

7. Send people `chat.example.com` and a code from **Invites**.
