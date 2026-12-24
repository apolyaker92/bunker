# Hosting for people on the internet

On your own network, the [setup](../README.md#set-up-a-server) is enough: turn on "Let other computers connect" and send
people the address from the dashboard.

Over the internet the traffic has to be encrypted, and the client insists on it. For that you need a domain, and a
reverse proxy that gets a certificate for it. These steps use [Caddy](https://caddyserver.com), which does that by
itself. `example.com` stands for your own domain.

These steps have not been tried on a public server yet.

1. Point two names at your server's public address: `chat.example.com` and `calls.example.com`. Skip the second one if
   you don't want calls.

2. Let these ports through your firewall, and forward them if the server is behind a home router:

   | Port | For |
   | --- | --- |
   | 80 and 443, TCP | The certificate, chat and the dashboard |
   | 7882, UDP | Sound and video in calls |
   | 7881, TCP | Calls from networks that block UDP |

   Leave 3001 and 7880 closed. Only the proxy needs them.

3. Put this in Caddy's `Caddyfile` and start Caddy on the same computer:

   ```
   chat.example.com {
       reverse_proxy localhost:3001
   }
   calls.example.com {
       reverse_proxy localhost:7880
   }
   ```

4. Start the chat server and set it up on `http://localhost:3001`. Turn "Let other computers connect" **off**: the proxy
   is on the same computer. If the server has no screen, open `https://chat.example.com/setup` anywhere and enter the
   code that the server printed.

5. In the dashboard, open Settings, turn calls on, and enter `wss://calls.example.com` as the address for calls from the
   internet.

6. Send people `chat.example.com` and a code from Invites.

Keep a copy of the `data` folder somewhere else. It has the accounts, messages, files and settings, including the keys,
so keep it private.

## Running it as a service

On Linux, systemd can keep the server running, also after a restart. Put `target/release/bunker-server`, and
`livekit-server` if you want calls, in a folder `bunker` in your home folder. Then save this as
`~/.config/systemd/user/bunker.service`:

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

```sh
sudo loginctl enable-linger $USER
systemctl --user daemon-reload
systemctl --user enable --now bunker
journalctl --user -u bunker
```

The last command shows the link to set the server up from another computer.

If the computer has a firewall, let people in. For a home network with addresses like 192.168.1.x and `ufw`:

```sh
sudo ufw allow from 192.168.1.0/24 to any port 3001,7880,7881 proto tcp
sudo ufw allow from 192.168.1.0/24 to any port 7882 proto udp
```

If another program already uses these ports, change the one in `CHAT_ADDR`, and add `LIVEKIT_PORT=17880` to that line.
Sound and video then use 17881 (TCP) and 17882 (UDP).
