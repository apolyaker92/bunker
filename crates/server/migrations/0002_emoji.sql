-- Emoji people made. In a message one is written as `:name:`. The picture is kept in `media` like a sticker's,
-- and stays when the emoji is deleted, for the reactions that used it.
CREATE TABLE emojis (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  name       TEXT NOT NULL,
  media_id   TEXT NOT NULL REFERENCES media(id),
  created_by INTEGER NOT NULL REFERENCES users(id),
  created_at INTEGER NOT NULL,
  deleted_at INTEGER
);
CREATE UNIQUE INDEX emoji_names ON emojis(name) WHERE deleted_at IS NULL;
CREATE INDEX emojis_by_picture ON emojis(media_id);
