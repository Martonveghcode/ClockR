use crate::{auto_tracking, database};
use anyhow::{bail, Context, Result};
use clockify_model::WorkBlock;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

pub(crate) fn blocks(con: &Connection) -> Result<Vec<WorkBlock>> {
    let mut statement =
        con.prepare("SELECT id,project_id,minutes,entry_id FROM work_queue ORDER BY id")?;
    let rows = statement.query_map([], |row| {
        Ok(WorkBlock {
            id: row.get(0)?,
            project_id: row.get(1)?,
            minutes: row.get(2)?,
            entry_id: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn active(con: &Connection) -> Result<Option<i64>> {
    Ok(con
        .query_row(
            "SELECT entry_id FROM work_queue WHERE entry_id IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn add(con: &Connection, project: i64, minutes: u64) -> Result<i64> {
    if !(1..=1440).contains(&minutes) {
        bail!("Enter a duration between 1 and 1440 minutes");
    }
    let added = con.execute(
        "INSERT INTO work_queue(project_id,minutes)
         SELECT id,? FROM projects WHERE id=? AND archived=0",
        params![minutes, project],
    )?;
    if added == 0 {
        bail!("Choose an active project");
    }
    Ok(con.last_insert_rowid())
}

pub(crate) fn remove(con: &Connection, id: i64) -> Result<()> {
    if con.execute(
        "DELETE FROM work_queue WHERE id=? AND entry_id IS NULL",
        [id],
    )? == 0
    {
        bail!("This block is no longer waiting");
    }
    Ok(())
}

pub(crate) fn start(con: &Connection, first: i64, now: &str) -> Result<()> {
    if let Some(id) = auto_tracking::active_entry(con)? {
        auto_tracking::pause(con, id, now)?;
    }
    if con.query_row(
        "SELECT EXISTS(SELECT 1 FROM entries WHERE end_utc IS NULL)",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        bail!("Finish the current timer before starting the queue");
    }
    if next_id(con)? != Some(first) {
        bail!("The queue has changed");
    }
    start_next(con, now)
}

fn next_id(con: &Connection) -> Result<Option<i64>> {
    Ok(con
        .query_row("SELECT id FROM work_queue ORDER BY id LIMIT 1", [], |row| {
            row.get(0)
        })
        .optional()?)
}

fn start_next(con: &Connection, now: &str) -> Result<()> {
    let started = con.execute(
        "INSERT INTO entries(project_id,start_utc,created_utc)
         SELECT project_id,?1,?1 FROM work_queue ORDER BY id LIMIT 1",
        [now],
    )?;
    if started != 0 {
        con.execute(
            "UPDATE work_queue SET entry_id=? WHERE id=(SELECT MIN(id) FROM work_queue)",
            [con.last_insert_rowid()],
        )?;
    }
    Ok(())
}

fn finish(con: &Connection, entry: i64, end: &str, now: &str) -> Result<()> {
    let changed = con.execute(
        "UPDATE entries SET end_utc=MAX(start_utc,MIN(COALESCE(paused_utc,?1),?1)),paused_utc=NULL
         WHERE id=?2 AND end_utc IS NULL
         AND EXISTS(SELECT 1 FROM work_queue WHERE entry_id=?2)",
        params![end, entry],
    )?;
    if changed == 0 {
        bail!("This work block is no longer running");
    }
    con.execute("DELETE FROM work_queue WHERE entry_id=?", [entry])?;
    start_next(con, now)
}

pub(crate) fn stop(con: &Connection, entry: i64, now: &str) -> Result<()> {
    finish(con, entry, now, now)
}

fn due(con: &Connection, now: &str) -> Result<Option<(i64, String)>> {
    Ok(con
        .query_row(
            "SELECT e.id,strftime('%Y-%m-%dT%H:%M:%SZ',unixepoch(e.start_utc)+e.paused_seconds+q.minutes*60,'unixepoch')
             FROM work_queue q JOIN entries e ON e.id=q.entry_id
             WHERE e.end_utc IS NULL AND e.paused_utc IS NULL
             AND unixepoch(e.start_utc)+e.paused_seconds+q.minutes*60<=unixepoch(?)",
            [now],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

pub(crate) fn tick(con: &mut Connection) -> Result<()> {
    let now = database::now();
    if due(con, &now)?.is_none() {
        return Ok(());
    }
    let tx = con
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .context("Could not advance the work queue")?;
    if let Some((entry, end)) = due(&tx, &now)? {
        finish(&tx, entry, &end, &now)?;
    }
    Ok(tx.commit()?)
}
