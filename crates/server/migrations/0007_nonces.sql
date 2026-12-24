-- Apps make one up for each message, so that one that is sent again after a lost answer is not there twice.
ALTER TABLE messages ADD COLUMN nonce TEXT;
CREATE UNIQUE INDEX message_nonces ON messages(channel_id, user_id, nonce) WHERE nonce IS NOT NULL;
-- Cleaning up looks for stickers that no message uses.
CREATE INDEX messages_by_sticker ON messages(sticker_id) WHERE sticker_id IS NOT NULL;
-- The primary key starts with the same column.
DROP INDEX reactions_by_message;
