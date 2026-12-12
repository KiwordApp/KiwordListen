-- v3 -> v4: automatic naming of voice clusters.
--
-- * `meeting_speakers.name_source` learns the sources the design already names
--   ('uia' now; 'profile' and 'retro' are reserved for voice profiles) and the
--   evidence score of an automatic binding. SQLite cannot widen a CHECK in place,
--   so the table is rebuilt. Nothing references it except itself, and the view
--   over it is dropped and recreated around the swap.
-- * `meeting_mic_spans` keeps who had an open microphone and when, so the naming
--   candidates of a finished meeting can be recomputed from the database alone.
-- * `speaker_aliases` remembers UIA names that now belong to a person (the person
--   was renamed, or the user mapped a UIA name to them), so the next meeting that
--   shows the old UIA name still lands on the same person.
DROP VIEW resolved_listen_segments;

CREATE TABLE meeting_speakers_v4 (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    cluster_key TEXT NOT NULL,
    side TEXT NOT NULL CHECK (side IN ('near', 'far')),
    display_index INTEGER NOT NULL CHECK (display_index > 0),
    speaker_id INTEGER REFERENCES speakers(id) ON DELETE SET NULL,
    name_source TEXT CHECK (name_source IN ('manual', 'uia', 'profile', 'retro')),
    bound_score REAL,
    merged_into TEXT,
    PRIMARY KEY (meeting_id, cluster_key),
    UNIQUE (meeting_id, display_index),
    FOREIGN KEY (meeting_id, merged_into) REFERENCES meeting_speakers_v4(meeting_id, cluster_key)
);
INSERT INTO meeting_speakers_v4
    (meeting_id, cluster_key, side, display_index, speaker_id, name_source, merged_into)
SELECT meeting_id, cluster_key, side, display_index, speaker_id, name_source, merged_into
FROM meeting_speakers;
DROP TABLE meeting_speakers;
ALTER TABLE meeting_speakers_v4 RENAME TO meeting_speakers;
CREATE INDEX idx_meeting_speakers_person ON meeting_speakers(speaker_id);

CREATE VIEW resolved_listen_segments AS
SELECT s.id, s.meeting_id, s.start_ms, s.end_ms, s.text, s.chapter_title, s.is_overlapping,
       CASE WHEN c.cluster_key IS NULL THEN u.name
            ELSE COALESCE(p.name, 'Speaker ' || c.display_index) END AS speaker_name,
       CASE WHEN c.cluster_key IS NULL THEN s.speaker_label END AS legacy_label
FROM segments s
LEFT JOIN meeting_speakers c ON c.meeting_id = s.meeting_id AND c.cluster_key = s.cluster_key
LEFT JOIN speakers p ON p.id = c.speaker_id
LEFT JOIN speakers u ON u.id = s.speaker_id;

CREATE TABLE meeting_mic_spans (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    is_self INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_meeting_mic_spans_meeting ON meeting_mic_spans(meeting_id);

CREATE TABLE speaker_aliases (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    speaker_id INTEGER NOT NULL REFERENCES speakers(id) ON DELETE CASCADE,
    alias TEXT NOT NULL COLLATE NOCASE UNIQUE,
    source TEXT NOT NULL CHECK (source IN ('manual', 'uia')),
    first_seen INTEGER NOT NULL
);
CREATE INDEX idx_speaker_aliases_person ON speaker_aliases(speaker_id);
