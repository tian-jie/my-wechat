
CREATE TABLE IF NOT EXISTS messages(
    uid         TEXT PRIMARY KEY,
    talker      TEXT,
    talker_name TEXT,
    sender      TEXT,
    sender_name TEXT,
    is_self     INTEGER DEFAULT 0,
    ts          INTEGER,
    local_type  INTEGER,
    kind        TEXT,
    text        TEXT,
    url         TEXT,
    quoted      TEXT,
    media_path  TEXT,
    media_kind  TEXT,
    src_table   TEXT
);
CREATE INDEX IF NOT EXISTS idx_msg_ts ON messages(ts);
CREATE INDEX IF NOT EXISTS idx_msg_talker ON messages(talker, ts);

CREATE TABLE IF NOT EXISTS media(
    id     TEXT PRIMARY KEY,
    uid    TEXT,
    kind   TEXT,
    name   TEXT,
    src    TEXT,
    out    TEXT,
    size   INTEGER,
    status TEXT
);

CREATE TABLE IF NOT EXISTS sessions(
    talker    TEXT PRIMARY KEY,
    name      TEXT,
    msg_count INTEGER,
    first_ts  INTEGER,
    last_ts   INTEGER
);

CREATE TABLE IF NOT EXISTS contacts(
    username TEXT PRIMARY KEY,
    name     TEXT,
    remark   TEXT,
    nick     TEXT
);

CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT);

CREATE VIRTUAL TABLE IF NOT EXISTS msg_fts USING fts5(
    text, talker_name, uid UNINDEXED, tokenize='trigram'
);
