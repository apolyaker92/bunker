-- Accounts, servers, channels and messages. Times are milliseconds since the Unix epoch.

CREATE TABLE users (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  username      TEXT NOT NULL UNIQUE COLLATE NOCASE,
  display_name  TEXT NOT NULL,
  password_hash TEXT NOT NULL,
  role          TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('admin', 'member')),
  -- An admin whose rights nobody can take away. Set only by CHAT_OWNERS.
  owner         INTEGER NOT NULL DEFAULT 0,
  created_at    INTEGER NOT NULL,
  disabled_at   INTEGER,
  timeout_until INTEGER,
  avatar        BLOB,
  -- Doubles as the picture's version, so apps know when to fetch a new one.
  avatar_at     INTEGER
);

-- Only a hash of each token is stored, so a copy of the database cannot be used to sign in.
CREATE TABLE sessions (
  token_hash TEXT PRIMARY KEY,
  user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
CREATE INDEX sessions_user ON sessions(user_id);

-- One-time invite codes, also stored as hashes.
CREATE TABLE invites (
  code_hash  TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  used_at    INTEGER,
  used_by    INTEGER REFERENCES users(id)
);

CREATE TABLE servers (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  name          TEXT NOT NULL,
  owner_id      INTEGER NOT NULL REFERENCES users(id),
  created_at    INTEGER NOT NULL,
  icon_data_url TEXT
);
CREATE TABLE server_members (
  server_id INTEGER NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
  user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  PRIMARY KEY (server_id, user_id)
);

-- `name` is unique everywhere; a channel in a server shows `server_channel_name` instead.
CREATE TABLE channels (
  id                  INTEGER PRIMARY KEY AUTOINCREMENT,
  name                TEXT NOT NULL UNIQUE COLLATE NOCASE,
  topic               TEXT NOT NULL DEFAULT '',
  kind                TEXT NOT NULL DEFAULT 'text' CHECK (kind IN ('text', 'voice')),
  created_at          INTEGER NOT NULL,
  -- Private: the listed people and admins. Direct message: its two people, not even admins.
  private             INTEGER NOT NULL DEFAULT 0,
  readonly            INTEGER NOT NULL DEFAULT 0,
  dm                  INTEGER NOT NULL DEFAULT 0,
  -- The one permanent channel that holds pinned messages.
  pins                INTEGER NOT NULL DEFAULT 0,
  server_id           INTEGER REFERENCES servers(id),
  server_channel_name TEXT
);
CREATE UNIQUE INDEX server_channel_names ON channels(server_id, server_channel_name COLLATE NOCASE);
CREATE TABLE channel_members (
  channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  PRIMARY KEY (channel_id, user_id)
);

-- Attachments live on disk (on_disk = 1); sticker pictures live here.
CREATE TABLE media (
  id         TEXT PRIMARY KEY,
  kind       TEXT NOT NULL CHECK (kind IN ('attachment', 'sticker')),
  mime       TEXT NOT NULL,
  size       INTEGER NOT NULL,
  data       BLOB NOT NULL,
  created_by INTEGER NOT NULL REFERENCES users(id),
  created_at INTEGER NOT NULL,
  on_disk    INTEGER NOT NULL DEFAULT 0,
  name       TEXT
);
-- A deleted sticker leaves the picker but stays in the messages that used it.
CREATE TABLE stickers (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  name       TEXT NOT NULL,
  media_id   TEXT NOT NULL REFERENCES media(id),
  created_by INTEGER NOT NULL REFERENCES users(id),
  created_at INTEGER NOT NULL,
  deleted_at INTEGER
);
CREATE INDEX stickers_by_maker ON stickers(created_by);
CREATE TABLE sticker_favorites (
  sticker_id INTEGER PRIMARY KEY REFERENCES stickers(id),
  user_id    INTEGER NOT NULL REFERENCES users(id),
  created_at INTEGER NOT NULL
);
CREATE TABLE gif_favorites (
  media_id   TEXT PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
  user_id    INTEGER NOT NULL REFERENCES users(id),
  created_at INTEGER NOT NULL
);

CREATE TABLE messages (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  channel_id    INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  user_id       INTEGER NOT NULL REFERENCES users(id),
  content       TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  edited_at     INTEGER,
  deleted_at    INTEGER,
  reply_to      INTEGER,
  sticker_id    INTEGER REFERENCES stickers(id),
  attachment_id TEXT REFERENCES media(id),
  -- A pinned copy remembers the message it was taken from.
  pinned_from   INTEGER
);
CREATE INDEX messages_channel ON messages(channel_id, id);
CREATE TABLE reactions (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  emoji      TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (message_id, user_id, emoji)
);
CREATE INDEX reactions_by_message ON reactions(message_id);
CREATE TABLE polls (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  options    TEXT NOT NULL,
  multiple   INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE poll_votes (
  message_id INTEGER NOT NULL REFERENCES polls(message_id) ON DELETE CASCADE,
  choice     INTEGER NOT NULL,
  user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  PRIMARY KEY (message_id, choice, user_id)
);
-- The newest message each person has seen in each channel, for unread counts.
CREATE TABLE read_state (
  user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  channel_id   INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
  last_read_id INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (user_id, channel_id)
);

-- Very large files need an admin's approval first.
CREATE TABLE upload_requests (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id    INTEGER NOT NULL REFERENCES users(id),
  name       TEXT NOT NULL,
  size       INTEGER NOT NULL,
  status     TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'denied', 'used')),
  created_at INTEGER NOT NULL,
  decided_by INTEGER REFERENCES users(id),
  decided_at INTEGER
);
CREATE INDEX upload_requests_by_status ON upload_requests(status);
-- Every upload, for admins to review, and the switch that stops them all after a surge.
CREATE TABLE upload_log (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id    INTEGER NOT NULL REFERENCES users(id),
  name       TEXT NOT NULL,
  size       INTEGER NOT NULL,
  -- Counts toward the surge total (not admins, not approved files).
  counted    INTEGER NOT NULL DEFAULT 1,
  approved   INTEGER NOT NULL DEFAULT 0,
  by_admin   INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE INDEX upload_log_time ON upload_log(created_at);
CREATE TABLE upload_state (
  id         INTEGER PRIMARY KEY CHECK (id = 1),
  paused     INTEGER NOT NULL DEFAULT 0,
  reason     TEXT,
  paused_at  INTEGER,
  resumed_by INTEGER REFERENCES users(id),
  resumed_at INTEGER
);
INSERT INTO upload_state (id) VALUES (1);

CREATE TABLE audit_log (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  actor_id   INTEGER REFERENCES users(id) ON DELETE SET NULL,
  action     TEXT NOT NULL,
  target_id  INTEGER REFERENCES users(id) ON DELETE SET NULL,
  detail     TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL
);
CREATE INDEX audit_log_time ON audit_log(created_at);

INSERT INTO channels (name, topic, kind, readonly, pins, created_at) VALUES
  ('general', 'Everyone is welcome', 'text', 0, 0, CAST(strftime('%s', 'now') AS INTEGER) * 1000),
  ('lounge', 'Hang out', 'voice', 0, 0, CAST(strftime('%s', 'now') AS INTEGER) * 1000),
  ('pinned', 'Messages the admins pinned. They are kept for good.', 'text', 1, 1, CAST(strftime('%s', 'now') AS INTEGER) * 1000);
