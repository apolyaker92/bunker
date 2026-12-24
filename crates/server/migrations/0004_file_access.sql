-- Opening a file looks up where it was posted.
CREATE INDEX messages_by_file ON messages(attachment_id) WHERE attachment_id IS NOT NULL;
CREATE INDEX reactions_by_emoji ON reactions(emoji);
