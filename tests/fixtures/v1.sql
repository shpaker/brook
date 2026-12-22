CREATE TABLE IF NOT EXISTS statuses (
    name TEXT PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS reason_codes (
    code TEXT PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS files (
    id               TEXT    PRIMARY KEY,
    url              TEXT    NOT NULL,
    target_dir       TEXT    NOT NULL,
    filename         TEXT,
    status_id        TEXT    NOT NULL REFERENCES statuses(name)
                             CHECK (status_id IN
                                 ('pending','running','paused','retrying',
                                  'done','failed','cancelled')),
    created_at       INTEGER NOT NULL,
    last_activity_at INTEGER NOT NULL,
    total_size       INTEGER,
    piece_size       INTEGER,
    etag             TEXT,
    last_modified    TEXT,
    effective_url    TEXT,
    accepts_ranges   INTEGER
);

CREATE INDEX IF NOT EXISTS idx_files_last_activity
    ON files (last_activity_at DESC);

CREATE TABLE IF NOT EXISTS status_changes (
    id             TEXT    PRIMARY KEY,
    file_id        TEXT    NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    status_id      TEXT    NOT NULL REFERENCES statuses(name),
    reason_code_id TEXT    REFERENCES reason_codes(code),
    reason_message TEXT,
    created_at     INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_status_changes_file_time
    ON status_changes (file_id, created_at);

CREATE TABLE IF NOT EXISTS pieces (
    id          TEXT    PRIMARY KEY,
    file_id     TEXT    NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    number      INTEGER NOT NULL,
    status_id   TEXT    NOT NULL REFERENCES statuses(name)
                        CHECK (status_id IN ('pending','running','done')),
    created_at  INTEGER NOT NULL,
    finished_at INTEGER
);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_pieces_file_number
    ON pieces (file_id, number);

CREATE TABLE IF NOT EXISTS workers (
    id          TEXT    PRIMARY KEY,
    file_id     TEXT    NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    slot_index  INTEGER NOT NULL,
    status_id   TEXT    NOT NULL REFERENCES statuses(name)
                        CHECK (status_id IN
                            ('running','paused','done','failed','cancelled')),
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    error       TEXT
);

CREATE INDEX IF NOT EXISTS idx_workers_file_slot
    ON workers (file_id, slot_index);

CREATE TABLE IF NOT EXISTS piece_attempts (
    id          TEXT    PRIMARY KEY,
    piece_id    TEXT    NOT NULL REFERENCES pieces(id) ON DELETE CASCADE,
    worker_id   TEXT    NOT NULL REFERENCES workers(id),
    status_id   TEXT    NOT NULL REFERENCES statuses(name)
                        CHECK (status_id IN
                            ('running','paused','done','failed','cancelled')),
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    bytes       INTEGER NOT NULL DEFAULT 0,
    error       TEXT
);

CREATE INDEX IF NOT EXISTS idx_piece_attempts_piece_time
    ON piece_attempts (piece_id, started_at);

CREATE INDEX IF NOT EXISTS idx_piece_attempts_worker_time
    ON piece_attempts (worker_id, started_at);

CREATE TRIGGER IF NOT EXISTS trg_bump_activity_status_changes
AFTER INSERT ON status_changes
BEGIN
    UPDATE files SET last_activity_at = NEW.created_at
    WHERE id = NEW.file_id AND last_activity_at < NEW.created_at;
END;

CREATE TRIGGER IF NOT EXISTS trg_bump_activity_piece_insert
AFTER INSERT ON pieces
BEGIN
    UPDATE files SET last_activity_at = NEW.created_at
    WHERE id = NEW.file_id AND last_activity_at < NEW.created_at;
END;

CREATE TRIGGER IF NOT EXISTS trg_bump_activity_piece_finish
AFTER UPDATE OF finished_at ON pieces WHEN NEW.finished_at IS NOT NULL
BEGIN
    UPDATE files SET last_activity_at = NEW.finished_at
    WHERE id = NEW.file_id AND last_activity_at < NEW.finished_at;
END;

CREATE TRIGGER IF NOT EXISTS trg_bump_activity_attempt_insert
AFTER INSERT ON piece_attempts
BEGIN
    UPDATE files SET last_activity_at = NEW.started_at
    WHERE id = (SELECT file_id FROM pieces WHERE id = NEW.piece_id)
      AND last_activity_at < NEW.started_at;
END;

CREATE TRIGGER IF NOT EXISTS trg_bump_activity_attempt_finish
AFTER UPDATE OF finished_at ON piece_attempts WHEN NEW.finished_at IS NOT NULL
BEGIN
    UPDATE files SET last_activity_at = NEW.finished_at
    WHERE id = (SELECT file_id FROM pieces WHERE id = NEW.piece_id)
      AND last_activity_at < NEW.finished_at;
END;
