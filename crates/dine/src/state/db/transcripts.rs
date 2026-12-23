//! Transcripts in the control plane's database (docs/design/transcripts.md):
//! a row per workspace, its metadata sealed as one value, and its logs in
//! pieces, each sealed on its own and bound to where it is kept.

use super::{Db, DbError, Result};
use rusqlite::{OptionalExtension, params};

/// A stored transcript, its metadata opened (JSON of
/// `dine_proto::transcripts::Meta`).
#[derive(Debug, Clone)]
pub struct TranscriptRow {
    pub workspace: String,
    pub owner: Option<String>,
    pub machine: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub deleted_ms: Option<u64>,
    pub meta: Vec<u8>,
    /// Each kept log's name and size.
    pub logs: Vec<(String, u64)>,
}

/// A piece of a log a machine sends (`Request::CpTranscriptLog`).
pub struct TranscriptWrite<'a> {
    pub workspace: &'a str,
    pub machine: &'a str,
    pub name: &'a str,
    pub at: u64,
    pub data: &'a [u8],
    pub replace: bool,
    pub last: bool,
    /// The most one log may hold.
    pub max_log: u64,
    /// The most one transcript's logs may hold.
    pub max_transcript: u64,
    /// The most all transcripts may hold.
    pub max_total: u64,
}

fn invalid(m: impl Into<String>) -> DbError {
    DbError::Invalid(m.into())
}

impl Db {
    /// Stores a workspace's metadata for the machine that runs it, and
    /// with `deleted` that it is gone. The first machine to store it is
    /// the only one that may write it later. Returns its kept logs.
    pub fn transcript_put(
        &self,
        workspace: &str,
        owner: Option<&str>,
        machine: &str,
        meta: &[u8],
        deleted: bool,
        now_ms: u64,
    ) -> Result<Vec<(String, u64)>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = super::write_tx(&mut conn)?;
        let have: Option<(String, Option<i64>, i64)> = tx
            .query_row(
                "SELECT machine, deleted_ms, erased FROM transcripts WHERE workspace = ?1",
                [workspace],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let sealed = self.seal(meta, &format!("transcript/{workspace}"));
        match have {
            Some((m, _, _)) if m != machine => {
                return Err(invalid(format!(
                    "the transcript of {workspace} is kept for another machine"
                )));
            }
            // Its owner deleted it: nothing more is kept of it.
            Some((_, _, erased)) if erased != 0 => return Ok(Vec::new()),
            Some((_, was_deleted, _)) => {
                let deleted_ms = was_deleted.or(deleted.then_some(now_ms as i64));
                tx.execute(
                    "UPDATE transcripts SET owner = ?2, meta = ?3, updated_ms = ?4, deleted_ms = ?5
                     WHERE workspace = ?1",
                    params![workspace, owner, sealed, now_ms as i64, deleted_ms],
                )?;
            }
            None => {
                tx.execute(
                    "INSERT INTO transcripts
                     (workspace, owner, machine, created_ms, updated_ms, deleted_ms, meta)
                     VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)",
                    params![
                        workspace,
                        owner,
                        machine,
                        now_ms as i64,
                        deleted.then_some(now_ms as i64),
                        sealed
                    ],
                )?;
            }
        }
        // A new copy of a log that never got its last piece: a capture
        // that failed. Each capture starts with this, so none piles up.
        tx.execute(
            "DELETE FROM transcript_pieces WHERE workspace = ?1 AND NOT EXISTS (
                SELECT 1 FROM transcript_logs l WHERE l.workspace = transcript_pieces.workspace
                AND l.name = transcript_pieces.name AND l.generation = transcript_pieces.generation)",
            [workspace],
        )?;
        let logs = logs_of(&tx, workspace)?;
        tx.commit()?;
        Ok(logs)
    }

    /// Stores a piece of a log: of a new copy (`replace`), kept once its
    /// `last` piece arrives; else added at the log's end.
    pub fn transcript_piece(&self, w: TranscriptWrite) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = super::write_tx(&mut conn)?;
        let machine: Option<(String, i64)> = tx
            .query_row(
                "SELECT machine, erased FROM transcripts WHERE workspace = ?1",
                [w.workspace],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match machine {
            None => return Err(invalid(format!("no transcript of {} is kept", w.workspace))),
            Some((m, _)) if m != w.machine => {
                return Err(invalid(format!(
                    "the transcript of {} is kept for another machine",
                    w.workspace
                )));
            }
            // Its owner deleted it: what comes is dropped.
            Some((_, erased)) if erased != 0 => return Ok(()),
            Some(_) => {}
        }
        let len = w.data.len() as u64;
        let end = w.at + len;
        if end > w.max_log {
            return Err(invalid(format!(
                "{} is over the {} byte limit of a log",
                w.name, w.max_log
            )));
        }
        let kept: Option<(i64, i64)> = tx
            .query_row(
                "SELECT generation, size FROM transcript_logs WHERE workspace = ?1 AND name = ?2",
                [w.workspace, w.name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (gen_kept, size_kept) = kept.map_or((0, 0), |(g, s)| (g, s as u64));
        // Every piece of its other logs counts, copies under way too.
        let others: i64 = tx.query_row(
            "SELECT COALESCE(SUM(len), 0) FROM transcript_pieces WHERE workspace = ?1 AND name != ?2",
            [w.workspace, w.name],
            |r| r.get(0),
        )?;
        if others as u64 + end.max(size_kept) > w.max_transcript {
            return Err(invalid(format!(
                "the transcript of {} is over its {} byte limit",
                w.workspace, w.max_transcript
            )));
        }
        let total: i64 = tx.query_row(
            "SELECT COALESCE(SUM(len), 0) FROM transcript_pieces",
            [],
            |r| r.get(0),
        )?;
        if total as u64 + len > w.max_total {
            return Err(invalid(format!(
                "the transcript store is full: it holds {total} bytes of its {} byte limit. \
                 Delete old transcripts or raise the limit",
                w.max_total
            )));
        }
        let generation = match w.replace {
            true => gen_kept + 1,
            false => gen_kept.max(1),
        };
        if w.replace {
            if w.at == 0 {
                // What a copy cut short left.
                tx.execute(
                    "DELETE FROM transcript_pieces WHERE workspace = ?1 AND name = ?2 AND generation = ?3",
                    params![w.workspace, w.name, generation],
                )?;
            }
            let staged: i64 = tx.query_row(
                "SELECT COALESCE(SUM(len), 0) FROM transcript_pieces
                 WHERE workspace = ?1 AND name = ?2 AND generation = ?3",
                params![w.workspace, w.name, generation],
                |r| r.get(0),
            )?;
            if staged as u64 != w.at {
                return Err(invalid(format!(
                    "{} has {staged} bytes of its new copy, not {}: send it again from 0",
                    w.name, w.at
                )));
            }
        } else if size_kept != w.at {
            return Err(invalid(format!(
                "{} holds {size_kept} bytes, not {}: send it whole",
                w.name, w.at
            )));
        }
        if len > 0 {
            let aad = format!(
                "transcript/{}/{}/{generation}/{}",
                w.workspace, w.name, w.at
            );
            tx.execute(
                "INSERT INTO transcript_pieces (workspace, name, generation, at, len, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    w.workspace,
                    w.name,
                    generation,
                    w.at as i64,
                    len as i64,
                    self.seal(w.data, &aad)
                ],
            )?;
        }
        if !w.replace || w.last {
            tx.execute(
                "INSERT INTO transcript_logs (workspace, name, generation, size) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (workspace, name) DO UPDATE SET generation = ?3, size = ?4",
                params![w.workspace, w.name, generation, end as i64],
            )?;
            tx.execute(
                "DELETE FROM transcript_pieces WHERE workspace = ?1 AND name = ?2 AND generation != ?3",
                params![w.workspace, w.name, generation],
            )?;
        }
        tx.execute(
            "UPDATE transcripts SET updated_ms = MAX(updated_ms, ?2) WHERE workspace = ?1",
            params![w.workspace, super::now_ms() as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn transcripts(&self) -> Result<Vec<TranscriptRow>> {
        let conn = self.conn.lock().unwrap();
        let ids: Vec<String> = {
            let mut st =
                conn.prepare("SELECT workspace FROM transcripts WHERE erased = 0 ORDER BY updated_ms DESC, workspace DESC")?;
            st.query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        ids.iter()
            .filter_map(|id| self.row(&conn, id).transpose())
            .collect()
    }

    pub fn transcript(&self, workspace: &str) -> Result<Option<TranscriptRow>> {
        self.row(&self.conn.lock().unwrap(), workspace)
    }

    fn row(&self, conn: &rusqlite::Connection, workspace: &str) -> Result<Option<TranscriptRow>> {
        type Raw = (Option<String>, String, i64, i64, Option<i64>, Vec<u8>);
        let raw: Option<Raw> = conn
            .query_row(
                "SELECT owner, machine, created_ms, updated_ms, deleted_ms, meta
                 FROM transcripts WHERE workspace = ?1 AND erased = 0",
                [workspace],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((owner, machine, created, updated, deleted, sealed)) = raw else {
            return Ok(None);
        };
        Ok(Some(TranscriptRow {
            workspace: workspace.to_owned(),
            owner,
            machine,
            created_ms: created as u64,
            updated_ms: updated as u64,
            deleted_ms: deleted.map(|d| d as u64),
            meta: self.open_sealed(&sealed, &format!("transcript/{workspace}"))?,
            logs: logs_of(conn, workspace)?,
        }))
    }

    /// Up to `max` bytes of a kept log from `offset`, and its size; `None`
    /// when no such log is kept.
    pub fn transcript_read(
        &self,
        workspace: &str,
        name: &str,
        offset: u64,
        max: usize,
    ) -> Result<Option<(Vec<u8>, u64)>> {
        let conn = self.conn.lock().unwrap();
        let kept: Option<(i64, i64)> = conn
            .query_row(
                "SELECT generation, size FROM transcript_logs WHERE workspace = ?1 AND name = ?2",
                [workspace, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((generation, size)) = kept else {
            return Ok(None);
        };
        let size = size as u64;
        let mut out = Vec::new();
        let mut st = conn.prepare(
            "SELECT at, data FROM transcript_pieces
             WHERE workspace = ?1 AND name = ?2 AND generation = ?3 AND at + len > ?4 AND at < ?5
             ORDER BY at",
        )?;
        let pieces = st.query_map(
            params![workspace, name, generation, offset as i64, size as i64],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, Vec<u8>>(1)?)),
        )?;
        for p in pieces {
            let (at, sealed) = p?;
            if out.len() >= max {
                break;
            }
            let aad = format!("transcript/{workspace}/{name}/{generation}/{at}");
            let plain = self.open_sealed(&sealed, &aad)?;
            let from = offset.saturating_sub(at) as usize;
            let take = (max - out.len()).min(plain.len().saturating_sub(from));
            out.extend_from_slice(&plain[from.min(plain.len())..from.min(plain.len()) + take]);
        }
        Ok(Some((out, size)))
    }

    /// Deletes a transcript's logs and what is known of it, keeping only
    /// a mark that it was deleted (with its machine), so its sandbox's
    /// later captures are dropped. Whether there was one.
    pub fn transcript_delete(&self, workspace: &str) -> Result<bool> {
        let mut conn = self.conn.lock().unwrap();
        let tx = super::write_tx(&mut conn)?;
        tx.execute(
            "DELETE FROM transcript_pieces WHERE workspace = ?1",
            [workspace],
        )?;
        tx.execute(
            "DELETE FROM transcript_logs WHERE workspace = ?1",
            [workspace],
        )?;
        let empty = self.seal(b"{}", &format!("transcript/{workspace}"));
        let n = tx.execute(
            "UPDATE transcripts SET erased = 1, meta = ?2, owner = NULL WHERE workspace = ?1 AND erased = 0",
            params![workspace, empty],
        )?;
        tx.commit()?;
        Ok(n > 0)
    }
}

fn logs_of(conn: &rusqlite::Connection, workspace: &str) -> Result<Vec<(String, u64)>> {
    let mut st =
        conn.prepare("SELECT name, size FROM transcript_logs WHERE workspace = ?1 ORDER BY name")?;
    let rows = st
        .query_map([workspace], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}
