-- What the setup page and the dashboard change. The names are in src/settings.rs. An environment variable
-- with the same meaning wins over what is here.
CREATE TABLE settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
-- Whoever set the server up stays its owner, whatever their name becomes.
ALTER TABLE users ADD COLUMN founder INTEGER NOT NULL DEFAULT 0;
