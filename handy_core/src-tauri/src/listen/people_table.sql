-- v4 -> v5: a human is one row. `speakers` becomes `people`; ALTER TABLE ... RENAME
-- rewrites every REFERENCES and view that points at the old name, so no data moves.
-- `kind` tells a real person from a shared account (a meeting-room device or a dial-in
-- line whose mic is open behind several people); `is_self` marks the local user, at most
-- one row.
ALTER TABLE speakers RENAME TO people;
ALTER TABLE people ADD COLUMN kind TEXT NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'shared'));
ALTER TABLE people ADD COLUMN is_self INTEGER NOT NULL DEFAULT 0 CHECK (is_self IN (0, 1));
CREATE UNIQUE INDEX idx_people_self ON people(is_self) WHERE is_self = 1;
