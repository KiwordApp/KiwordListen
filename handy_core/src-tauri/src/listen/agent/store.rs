// Agent chat persistence in `listen.db` (design D5).
//
// The three tables are created by the baseline schema in `storage.rs`:
// conversations, one latest native handle per (conversation, agent), and
// ordered typed message rows. Deleting a conversation cascades to both child
// tables; a startup sweep finalizes rows a crash left `streaming`.

use anyhow::{Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use specta::Type;

use super::event::{MessageBlock, MessageRole, MessageStatus};
use crate::listen::storage::StorageManager;

/// One conversation row as shown in the session list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentSession {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_agent: String,
    pub unread: bool,
}

/// One persisted message with its ordered typed blocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct StoredAgentMessage {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub turn_id: Option<String>,
    pub agent: String,
    pub role: MessageRole,
    pub blocks: Vec<MessageBlock>,
    pub status: MessageStatus,
    pub created_at: i64,
}

/// Input for appending one message row; `seq` is assigned by the store.
#[derive(Debug, Clone)]
pub struct NewAgentMessage {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub agent: String,
    pub role: MessageRole,
    pub blocks: Vec<MessageBlock>,
    pub status: MessageStatus,
    pub created_at: i64,
}

/// Latest native session handle kept for one agent in one conversation (D6).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentNativeHandle {
    pub transport: String,
    pub native_id: Option<String>,
    pub resume_cursor: Option<String>,
}

impl StorageManager {
    /// Insert a new conversation row and return it.
    pub fn create_agent_session(
        &self,
        id: &str,
        title: &str,
        cwd: &str,
        agent: &str,
        now: i64,
    ) -> Result<AgentSession> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO agent_sessions
                (id, title, cwd, pinned, created_at, updated_at, last_agent, unread)
             VALUES (?1, ?2, ?3, 0, ?4, ?4, ?5, 0)",
            params![id, title, cwd, now, agent],
        )
        .context("insert agent session")?;
        Ok(AgentSession {
            id: id.to_string(),
            title: title.to_string(),
            cwd: cwd.to_string(),
            pinned: false,
            created_at: now,
            updated_at: now,
            last_agent: agent.to_string(),
            unread: false,
        })
    }

    /// All conversations, pinned first, then most recently updated.
    pub fn list_agent_sessions(&self) -> Result<Vec<AgentSession>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT id, title, cwd, pinned, created_at, updated_at, last_agent, unread
             FROM agent_sessions
             ORDER BY pinned DESC, updated_at DESC, created_at DESC, id ASC",
        )?;
        let rows = stmt
            .query_map([], row_to_agent_session)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// One conversation by id, or `None` when it does not exist.
    pub fn agent_session(&self, id: &str) -> Result<Option<AgentSession>> {
        let conn = self.lock_conn();
        let session = conn
            .query_row(
                "SELECT id, title, cwd, pinned, created_at, updated_at, last_agent, unread
                 FROM agent_sessions WHERE id = ?1",
                [id],
                row_to_agent_session,
            )
            .optional()?;
        Ok(session)
    }

    /// Change a conversation's title.
    pub fn rename_agent_session(&self, id: &str, title: &str) -> Result<()> {
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE agent_sessions SET title = ?1 WHERE id = ?2",
            params![title, id],
        )?;
        anyhow::ensure!(changed == 1, "agent session {id} not found");
        Ok(())
    }

    /// Pin or unpin a conversation in the session list.
    pub fn set_agent_session_pinned(&self, id: &str, pinned: bool) -> Result<()> {
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE agent_sessions SET pinned = ?1 WHERE id = ?2",
            params![pinned, id],
        )?;
        anyhow::ensure!(changed == 1, "agent session {id} not found");
        Ok(())
    }

    /// Set or clear the unread marker of a conversation.
    pub fn set_agent_session_unread(&self, id: &str, unread: bool) -> Result<()> {
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE agent_sessions SET unread = ?1 WHERE id = ?2",
            params![unread, id],
        )?;
        anyhow::ensure!(changed == 1, "agent session {id} not found");
        Ok(())
    }

    /// Delete a conversation; messages and native handles cascade.
    pub fn delete_agent_session(&self, id: &str) -> Result<()> {
        let conn = self.lock_conn();
        conn.execute("DELETE FROM agent_sessions WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Append one message row, assigning the next `seq` for its conversation
    /// and bumping the conversation's `updated_at` to the message time.
    pub fn append_agent_message(&self, msg: NewAgentMessage) -> Result<StoredAgentMessage> {
        self.transaction(|tx| insert_agent_message(tx, msg))
    }

    /// Append an agent switch boundary and record `new_agent` as the
    /// conversation's current agent in one transaction (design D6), so a crash
    /// cannot leave a half-committed switch.
    pub fn append_agent_switch(
        &self,
        msg: NewAgentMessage,
        new_agent: &str,
    ) -> Result<StoredAgentMessage> {
        let created_at = msg.created_at;
        self.transaction(|tx| {
            let stored = insert_agent_message(tx, msg)?;
            let changed = tx.execute(
                "UPDATE agent_sessions SET last_agent = ?1, updated_at = ?2 WHERE id = ?3",
                params![new_agent, created_at, stored.session_id],
            )?;
            anyhow::ensure!(changed == 1, "agent session {} not found", stored.session_id);
            Ok(stored)
        })
    }

    /// Replace the blocks and status of one message when its turn ends.
    pub fn finalize_agent_message(
        &self,
        id: i64,
        blocks: &[MessageBlock],
        status: MessageStatus,
    ) -> Result<()> {
        let blocks_json =
            serde_json::to_string(blocks).context("serialize agent message blocks")?;
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE agent_messages SET blocks_json = ?1, status = ?2 WHERE id = ?3",
            params![blocks_json, status.as_str(), id],
        )?;
        anyhow::ensure!(changed == 1, "agent message {id} not found");
        Ok(())
    }

    /// All messages of a conversation in `seq` order.
    pub fn list_agent_messages(&self, session_id: &str) -> Result<Vec<StoredAgentMessage>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, seq, turn_id, agent, role, blocks_json, status, created_at
             FROM agent_messages
             WHERE session_id = ?1
             ORDER BY seq ASC, id ASC",
        )?;
        let rows = stmt
            .query_map([session_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(
                |(id, session_id, seq, turn_id, agent, role, blocks_json, status, created_at)| {
                    let blocks: Vec<MessageBlock> = serde_json::from_str(&blocks_json)
                        .with_context(|| format!("decode blocks of agent message {id}"))?;
                    Ok(StoredAgentMessage {
                        id,
                        session_id,
                        seq,
                        turn_id,
                        agent,
                        role: MessageRole::from_db(&role),
                        blocks,
                        status: MessageStatus::from_db(&status),
                        created_at,
                    })
                },
            )
            .collect()
    }

    /// Store (or replace) the native handle of one agent in a conversation.
    pub fn upsert_agent_native_handle(
        &self,
        session_id: &str,
        agent: &str,
        transport: &str,
        native_id: Option<&str>,
        resume_cursor: Option<&str>,
        now: i64,
    ) -> Result<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO agent_session_agents
                (session_id, agent, transport, native_id, resume_cursor, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id, agent) DO UPDATE SET
                transport = excluded.transport,
                native_id = excluded.native_id,
                resume_cursor = excluded.resume_cursor,
                updated_at = excluded.updated_at",
            params![session_id, agent, transport, native_id, resume_cursor, now],
        )
        .context("upsert agent native handle")?;
        Ok(())
    }

    /// The stored native handle of one agent in a conversation, if any.
    pub fn agent_native_handle(
        &self,
        session_id: &str,
        agent: &str,
    ) -> Result<Option<AgentNativeHandle>> {
        let conn = self.lock_conn();
        let handle = conn
            .query_row(
                "SELECT transport, native_id, resume_cursor
                 FROM agent_session_agents
                 WHERE session_id = ?1 AND agent = ?2",
                params![session_id, agent],
                |row| {
                    Ok(AgentNativeHandle {
                        transport: row.get(0)?,
                        native_id: row.get(1)?,
                        resume_cursor: row.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(handle)
    }

    /// Mark rows a crash left `streaming` as failed so no transcript renders
    /// as permanently in progress (design D4); returns how many rows changed.
    pub fn finalize_orphaned_agent_messages(&self) -> Result<usize> {
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE agent_messages SET status = ?1 WHERE status = ?2",
            params![
                MessageStatus::Failed.as_str(),
                MessageStatus::Streaming.as_str()
            ],
        )?;
        Ok(changed)
    }
}

fn row_to_agent_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentSession> {
    Ok(AgentSession {
        id: row.get(0)?,
        title: row.get(1)?,
        cwd: row.get(2)?,
        pinned: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        last_agent: row.get(6)?,
        unread: row.get(7)?,
    })
}

/// Inserts one message row inside an open transaction, assigning the next
/// `seq` for its conversation and bumping the conversation's `updated_at`.
fn insert_agent_message(
    conn: &rusqlite::Connection,
    msg: NewAgentMessage,
) -> Result<StoredAgentMessage> {
    let NewAgentMessage {
        session_id,
        turn_id,
        agent,
        role,
        blocks,
        status,
        created_at,
    } = msg;
    let blocks_json = serde_json::to_string(&blocks).context("serialize agent message blocks")?;
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM agent_messages WHERE session_id = ?1",
        [&session_id],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO agent_messages
            (session_id, seq, turn_id, agent, role, blocks_json, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            session_id,
            seq,
            turn_id,
            agent,
            role.as_str(),
            blocks_json,
            status.as_str(),
            created_at,
        ],
    )?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "UPDATE agent_sessions SET updated_at = ?1 WHERE id = ?2",
        params![created_at, session_id],
    )?;
    Ok(StoredAgentMessage {
        id,
        session_id,
        seq,
        turn_id,
        agent,
        role,
        blocks,
        status,
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_temp() -> (tempfile::TempDir, StorageManager) {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        (dir, mgr)
    }

    fn text_block(text: &str) -> MessageBlock {
        MessageBlock::Text {
            text: text.to_string(),
        }
    }

    #[test]
    fn schema_is_idempotent_and_session_delete_cascades() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let mgr = StorageManager::open_at(&path).unwrap();
        mgr.create_agent_session("s1", "Hello", "/tmp", "claude", 100)
            .unwrap();
        mgr.append_agent_message(NewAgentMessage {
            session_id: "s1".into(),
            turn_id: Some("t1".into()),
            agent: "claude".into(),
            role: MessageRole::User,
            blocks: vec![text_block("Hi")],
            status: MessageStatus::Complete,
            created_at: 101,
        })
        .unwrap();
        mgr.upsert_agent_native_handle("s1", "claude", "claude-sdk", Some("native-1"), None, 101)
            .unwrap();

        // Reopening runs the baseline schema again without failing or losing
        // rows.
        drop(mgr);
        let mgr = StorageManager::open_at(&path).unwrap();
        assert_eq!(mgr.list_agent_sessions().unwrap().len(), 1);

        mgr.delete_agent_session("s1").unwrap();
        assert!(mgr.list_agent_sessions().unwrap().is_empty());
        assert!(mgr.list_agent_messages("s1").unwrap().is_empty());
        assert!(mgr.agent_native_handle("s1", "claude").unwrap().is_none());
    }

    #[test]
    fn messages_keep_order_and_orphaned_streaming_rows_finalize() {
        let (_dir, mgr) = open_temp();
        mgr.create_agent_session("s1", "Hello", "/tmp", "codex", 100)
            .unwrap();
        let user = mgr
            .append_agent_message(NewAgentMessage {
                session_id: "s1".into(),
                turn_id: Some("t1".into()),
                agent: "codex".into(),
                role: MessageRole::User,
                blocks: vec![text_block("Hi")],
                status: MessageStatus::Complete,
                created_at: 101,
            })
            .unwrap();
        let assistant = mgr
            .append_agent_message(NewAgentMessage {
                session_id: "s1".into(),
                turn_id: Some("t1".into()),
                agent: "codex".into(),
                role: MessageRole::Assistant,
                blocks: Vec::new(),
                status: MessageStatus::Streaming,
                created_at: 102,
            })
            .unwrap();
        assert_eq!((user.seq, assistant.seq), (1, 2));

        assert_eq!(mgr.finalize_orphaned_agent_messages().unwrap(), 1);
        let messages = mgr.list_agent_messages("s1").unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].blocks, vec![text_block("Hi")]);
        assert_eq!(messages[1].status, MessageStatus::Failed);

        // A streaming row finalized by its own turn keeps its blocks.
        let finalized = mgr
            .append_agent_message(NewAgentMessage {
                session_id: "s1".into(),
                turn_id: Some("t2".into()),
                agent: "codex".into(),
                role: MessageRole::Assistant,
                blocks: Vec::new(),
                status: MessageStatus::Streaming,
                created_at: 103,
            })
            .unwrap();
        mgr.finalize_agent_message(
            finalized.id,
            &[text_block("Done")],
            MessageStatus::Complete,
        )
        .unwrap();
        let last = mgr.list_agent_messages("s1").unwrap().pop().unwrap();
        assert_eq!(last.blocks, vec![text_block("Done")]);
        assert_eq!(last.status, MessageStatus::Complete);
    }

    #[test]
    fn legacy_switch_boundary_decodes_without_handoff_flag() {
        let (_dir, mgr) = open_temp();
        mgr.create_agent_session("s1", "Hello", "/tmp", "claude", 100)
            .unwrap();
        {
            let conn = mgr.lock_conn();
            conn.execute(
                "INSERT INTO agent_messages
                    (session_id, seq, turn_id, agent, role, blocks_json, status, created_at)
                 VALUES ('s1', 1, NULL, 'codex', 'assistant', ?1, 'complete', 101)",
                [r#"[{"type":"switch","fromAgent":"claude","toAgent":"codex","resumed":false}]"#],
            )
            .unwrap();
        }
        let messages = mgr.list_agent_messages("s1").unwrap();
        assert_eq!(
            messages[0].blocks,
            vec![MessageBlock::Switch {
                from_agent: Some("claude".to_string()),
                to_agent: "codex".to_string(),
                resumed: false,
                handoff: false,
            }]
        );
    }

    #[test]
    fn switch_commit_writes_boundary_and_updates_agent_atomically() {
        let (_dir, mgr) = open_temp();
        mgr.create_agent_session("s1", "Hello", "/tmp", "claude", 100)
            .unwrap();
        let stored = mgr
            .append_agent_switch(
                NewAgentMessage {
                    session_id: "s1".into(),
                    turn_id: None,
                    agent: "codex".into(),
                    role: MessageRole::Assistant,
                    blocks: vec![MessageBlock::Switch {
                        from_agent: Some("claude".to_string()),
                        to_agent: "codex".to_string(),
                        resumed: false,
                        handoff: true,
                    }],
                    status: MessageStatus::Complete,
                    created_at: 205,
                },
                "codex",
            )
            .unwrap();
        assert_eq!(stored.seq, 1);
        let session = mgr.agent_session("s1").unwrap().unwrap();
        assert_eq!(session.last_agent, "codex");
        assert_eq!(session.updated_at, 205);
        let messages = mgr.list_agent_messages("s1").unwrap();
        assert_eq!(messages.len(), 1);
        assert!(matches!(
            &messages[0].blocks[0],
            MessageBlock::Switch { handoff: true, .. }
        ));
    }

    #[test]
    fn session_list_orders_pinned_first_then_recency() {
        let (_dir, mgr) = open_temp();
        mgr.create_agent_session("older", "Older", "/tmp", "claude", 100)
            .unwrap();
        mgr.create_agent_session("newer", "Newer", "/tmp", "codex", 200)
            .unwrap();
        mgr.create_agent_session("pinned", "Pinned", "/tmp", "claude", 300)
            .unwrap();
        mgr.set_agent_session_pinned("older", true).unwrap();
        mgr.set_agent_session_unread("newer", true).unwrap();
        mgr.rename_agent_session("newer", "Renamed").unwrap();

        let listed = mgr.list_agent_sessions().unwrap();
        let ids: Vec<&str> = listed.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["older", "pinned", "newer"]);
        assert!(listed[0].pinned);
        assert!(listed[2].unread);
        assert_eq!(listed[2].title, "Renamed");
    }
}
