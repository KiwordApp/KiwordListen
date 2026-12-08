CREATE TABLE meeting_speakers (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    cluster_key TEXT NOT NULL,
    side TEXT NOT NULL CHECK (side IN ('near', 'far')),
    display_index INTEGER NOT NULL CHECK (display_index > 0),
    speaker_id INTEGER REFERENCES speakers(id) ON DELETE SET NULL,
    name_source TEXT CHECK (name_source IN ('manual')),
    merged_into TEXT,
    PRIMARY KEY (meeting_id, cluster_key),
    UNIQUE (meeting_id, display_index),
    FOREIGN KEY (meeting_id, merged_into) REFERENCES meeting_speakers(meeting_id, cluster_key)
);
ALTER TABLE segments ADD COLUMN cluster_key TEXT;
CREATE INDEX idx_segments_cluster ON segments(meeting_id, cluster_key);
CREATE INDEX idx_segments_speaker ON segments(speaker_id);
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
