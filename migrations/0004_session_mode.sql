ALTER TABLE sessions
    ADD COLUMN mode TEXT NOT NULL DEFAULT 'listen'
    CHECK (mode IN ('listen', 'on-demand', 'send-only'));
