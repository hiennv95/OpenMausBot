-- Fresh messages.db schema from OpenMausBot 0674580efe916bd6853dcaa52ec452f4b052f10b.

CREATE TABLE IF NOT EXISTS messages (
  thread_id TEXT NOT NULL,
  id TEXT NOT NULL,
  at INTEGER NOT NULL,
  role TEXT NOT NULL,
  kind TEXT NOT NULL,
  text TEXT,
  json TEXT NOT NULL,
  PRIMARY KEY (thread_id, id)
);
CREATE INDEX IF NOT EXISTS messages_thread ON messages(thread_id);
CREATE INDEX IF NOT EXISTS messages_thread_at ON messages(thread_id, at);
CREATE INDEX IF NOT EXISTS messages_thread_bot_text ON messages(thread_id, at) WHERE kind = 'text' AND role = 'bot' AND text IS NOT NULL;
CREATE INDEX IF NOT EXISTS messages_library_file_replies ON messages(thread_id, role) WHERE role = 'bot' AND kind = 'text'
  AND (instr(text, '](') > 0 OR instr(text, ']:') > 0 OR instr(text, '<file:') > 0 OR json_extract(json, '$.attachments') IS NOT NULL);
CREATE INDEX IF NOT EXISTS messages_thread_order ON messages(thread_id, COALESCE(json_extract(json, '$.turnCompletedAt'), at)) WHERE ((role = 'user' AND json_extract(json, '$.peerAsk') IS NULL) OR (role = 'bot' AND kind = 'text' AND (json_extract(json, '$.turnTerminal') = 1 OR json_extract(json, '$.turnId') IS NULL)));
CREATE INDEX IF NOT EXISTS messages_work_at ON messages(kind, at) WHERE kind IN ('activity', 'digest', 'options');
CREATE INDEX IF NOT EXISTS messages_cards_at ON messages(kind, at) WHERE kind IN ('secret', 'signin', 'connector');
CREATE INDEX IF NOT EXISTS messages_failed_at ON messages(at) WHERE kind = 'activity' AND instr(json, '"ok":false') > 0;
CREATE INDEX IF NOT EXISTS messages_thread_goals ON messages(thread_id, COALESCE(json_extract(json, '$.goalRun.startedAt'), at), at, id) WHERE kind = 'goal.run';
CREATE INDEX IF NOT EXISTS messages_goal_run ON messages(at) WHERE kind = 'goal.run';
CREATE INDEX IF NOT EXISTS messages_app ON messages(at) WHERE kind = 'app';
CREATE INDEX IF NOT EXISTS messages_routine_asks ON messages(at) WHERE kind = 'text' AND json_extract(json, '$.automation.needsYou') IS NOT NULL AND json_extract(json, '$.automation.copyOf') IS NULL;
CREATE INDEX IF NOT EXISTS messages_open_rescue ON messages(at) WHERE kind = 'activity' AND json_extract(json, '$.tool.rescue') IS NOT NULL AND json_extract(json, '$.tool.rescue.settled') IS NULL AND json_extract(json, '$.tool.rescue.over') IS NULL;
CREATE TABLE IF NOT EXISTS thread_state (
  thread_id TEXT PRIMARY KEY,
  active_leaf_id TEXT
);
CREATE TABLE IF NOT EXISTS chat_followups (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  send_id TEXT,
  status TEXT NOT NULL,
  payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS chat_followups_receipt ON chat_followups(kind, owner_id, thread_id, send_id);
CREATE TABLE IF NOT EXISTS command_receipts (
  kind TEXT NOT NULL,
  key TEXT NOT NULL,
  at INTEGER NOT NULL,
  result TEXT NOT NULL,
  PRIMARY KEY (kind, key)
);

CREATE TABLE IF NOT EXISTS notification_log (
  id TEXT PRIMARY KEY,
  at INTEGER NOT NULL,
  kind TEXT NOT NULL,
  bot_id TEXT NOT NULL,
  bot_name TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  group_id TEXT,
  title TEXT NOT NULL,
  body TEXT NOT NULL,
  avatar_url TEXT,
  read INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS notification_log_at ON notification_log(at);
ALTER TABLE notification_log ADD COLUMN for_person TEXT;
ALTER TABLE notification_log ADD COLUMN read_by TEXT;
ALTER TABLE notification_log ADD COLUMN cleared_by TEXT;

CREATE TABLE IF NOT EXISTS thread_purges (
  thread_id TEXT PRIMARY KEY,
  requested_at INTEGER NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0
);

ALTER TABLE messages ADD COLUMN search_text TEXT;
CREATE VIEW IF NOT EXISTS messages_search AS SELECT rowid AS rid, coalesce(search_text, text) AS text FROM messages;
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
  text, content='messages_search', content_rowid='rid', tokenize='unicode61'
);
CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, text) VALUES (new.rowid, coalesce(new.search_text, new.text));
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', old.rowid, coalesce(old.search_text, old.text));
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages
WHEN old.rowid IS NOT new.rowid OR coalesce(old.search_text, old.text) IS NOT coalesce(new.search_text, new.text) BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, text) VALUES ('delete', old.rowid, coalesce(old.search_text, old.text));
  INSERT INTO messages_fts(rowid, text) VALUES (new.rowid, coalesce(new.search_text, new.text));
END;
INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');

CREATE TABLE IF NOT EXISTS memory_files (
  bot_id TEXT NOT NULL,
  path TEXT NOT NULL,
  text TEXT NOT NULL,
  mtime_ms INTEGER NOT NULL,
  bytes INTEGER NOT NULL,
  PRIMARY KEY (bot_id, path)
);

ALTER TABLE memory_files ADD COLUMN search_text TEXT;
CREATE VIEW IF NOT EXISTS memory_search AS SELECT rowid AS rid, coalesce(search_text, text) AS text FROM memory_files;
CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
  text, content='memory_search', content_rowid='rid', tokenize='unicode61'
);
CREATE TRIGGER IF NOT EXISTS memory_fts_ai AFTER INSERT ON memory_files BEGIN
  INSERT INTO memory_fts(rowid, text) VALUES (new.rowid, coalesce(new.search_text, new.text));
END;
CREATE TRIGGER IF NOT EXISTS memory_fts_ad AFTER DELETE ON memory_files BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, text) VALUES ('delete', old.rowid, coalesce(old.search_text, old.text));
END;
CREATE TRIGGER memory_fts_au AFTER UPDATE ON memory_files
WHEN old.rowid IS NOT new.rowid OR coalesce(old.search_text, old.text) IS NOT coalesce(new.search_text, new.text) BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, text) VALUES ('delete', old.rowid, coalesce(old.search_text, old.text));
  INSERT INTO memory_fts(rowid, text) VALUES (new.rowid, coalesce(new.search_text, new.text));
END;
INSERT INTO memory_fts(memory_fts) VALUES ('rebuild');
