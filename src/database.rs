use crate::{auto_tracking, voice};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use clockify_model::{Entry, Project, State, TrackerState};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn instant(value: &Value) -> Result<String> {
    let s = value.as_str().context("A date and time are required")?;
    Ok(DateTime::parse_from_rfc3339(s)
        .context("Date and time must include a valid timezone")?
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Secs, true))
}

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let con = Connection::open(path)?;
    con.busy_timeout(Duration::from_secs(15))?;
    con.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS projects (
            id INTEGER PRIMARY KEY, name TEXT NOT NULL COLLATE NOCASE UNIQUE,
            color TEXT NOT NULL DEFAULT '#03A9F4', archived INTEGER NOT NULL DEFAULT 0,
            billable INTEGER NOT NULL DEFAULT 0, client TEXT NOT NULL DEFAULT '');
        CREATE TABLE IF NOT EXISTS entries (
            id INTEGER PRIMARY KEY, description TEXT NOT NULL DEFAULT '',
            project_id INTEGER REFERENCES projects(id) ON DELETE SET NULL,
            start_utc TEXT NOT NULL, end_utc TEXT, pending_stop_utc TEXT, billable INTEGER NOT NULL DEFAULT 0,
            created_utc TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS idx_entries_start ON entries(start_utc DESC);
        CREATE UNIQUE INDEX IF NOT EXISTS idx_one_running ON entries((1)) WHERE end_utc IS NULL;
        CREATE TABLE IF NOT EXISTS work_queue (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
            minutes INTEGER NOT NULL CHECK (minutes BETWEEN 1 AND 1440),
            entry_id INTEGER REFERENCES entries(id) ON DELETE CASCADE);
        CREATE UNIQUE INDEX IF NOT EXISTS idx_one_work_block ON work_queue((1)) WHERE entry_id IS NOT NULL;
        CREATE TABLE IF NOT EXISTS auto_tracking_groups (
            id INTEGER PRIMARY KEY, name TEXT NOT NULL,
            project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
            executables TEXT NOT NULL, paused INTEGER NOT NULL DEFAULT 0,
            website_prefixes TEXT NOT NULL DEFAULT '[]');
        CREATE TABLE IF NOT EXISTS auto_tracking_session (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            entry_id INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
            group_id INTEGER NOT NULL, last_seen_utc TEXT NOT NULL,
            website_matched INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS voice_jobs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            scope TEXT UNIQUE, entry_id INTEGER UNIQUE REFERENCES entries(id) ON DELETE CASCADE,
            audio BLOB, transcript TEXT, error TEXT,
            CHECK ((scope IS NULL) != (entry_id IS NULL)));
        CREATE TABLE IF NOT EXISTS voice_settings (
            id INTEGER PRIMARY KEY CHECK (id = 1), auto_record INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS transcription_provider (
            id INTEGER PRIMARY KEY CHECK (id = 1), config TEXT NOT NULL);",
    )?;
    {
        let tx =
            rusqlite::Transaction::new_unchecked(&con, rusqlite::TransactionBehavior::Immediate)?;
        let has_pending_stop: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('entries') WHERE name='pending_stop_utc')",
            [],
            |row| row.get(0),
        )?;
        if !has_pending_stop {
            tx.execute("ALTER TABLE entries ADD COLUMN pending_stop_utc TEXT", [])?;
        }
        let has_paused_utc: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('entries') WHERE name='paused_utc')",
            [],
            |row| row.get(0),
        )?;
        if !has_paused_utc {
            tx.execute_batch(
                "ALTER TABLE entries ADD COLUMN paused_utc TEXT;
                 ALTER TABLE entries ADD COLUMN paused_seconds INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        let has_website_prefixes: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('auto_tracking_groups') WHERE name='website_prefixes')",
            [],
            |row| row.get(0),
        )?;
        if !has_website_prefixes {
            tx.execute(
                "ALTER TABLE auto_tracking_groups ADD COLUMN website_prefixes TEXT NOT NULL DEFAULT '[]'",
                [],
            )?;
        }
        let has_website_matched: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('auto_tracking_session') WHERE name='website_matched')",
            [],
            |row| row.get(0),
        )?;
        if !has_website_matched {
            tx.execute(
                "ALTER TABLE auto_tracking_session ADD COLUMN website_matched INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        tx.commit()?;
    }
    if con.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get::<_, i64>(0))? == 0 {
        let seeds: Vec<Value> = serde_json::from_str(include_str!("../projects.seed.json"))?;
        let tx = con.unchecked_transaction()?;
        for p in seeds {
            tx.execute("INSERT OR IGNORE INTO projects(name,color,archived,billable,client) VALUES(?,?,?,?,?)",
                params![p["name"].as_str(), p["color"].as_str(), flag(&p["archived"]), flag(&p["billable"]), p["client"].as_str().unwrap_or("")])?;
        }
        tx.commit()?;
    }
    Ok(con)
}

pub fn state(con: &Connection) -> Result<State> {
    let tx = con.unchecked_transaction()?;
    let mut state = state_metadata(&tx)?;
    state.entries = query_entries(&tx, "", [])?;
    tx.commit()?;
    Ok(state)
}

pub fn tracker_state(con: &Connection, since: Option<&str>, older: u32) -> Result<TrackerState> {
    let tx = con.unchecked_transaction()?;
    let mut state = state_metadata(&tx)?;
    let running = query_entries(&tx, "WHERE e.end_utc IS NULL", [])?.pop();
    let mut has_older_entries = false;
    if let Some(since) = since {
        state.entries = query_entries(
            &tx,
            "WHERE e.start_utc >= ? AND e.pending_stop_utc IS NULL",
            [since],
        )?;
        let mut older_entries = query_entries_with_limit(
            &tx,
            "WHERE e.start_utc < ? AND e.pending_stop_utc IS NULL",
            params![since, i64::from(older) + 1],
            "LIMIT ?",
        )?;
        has_older_entries = older_entries.len() > older as usize;
        older_entries.truncate(older as usize);
        state.entries.append(&mut older_entries);
    }
    tx.commit()?;
    Ok(TrackerState {
        state,
        running,
        has_older_entries,
    })
}

pub fn report_entries(con: &Connection, from: Option<&str>, before: &str) -> Result<Vec<Entry>> {
    match from {
        Some(from) => query_entries(
            con,
            "WHERE e.start_utc >= ? AND e.start_utc < ? AND e.pending_stop_utc IS NULL",
            [from, before],
        ),
        None => query_entries(
            con,
            "WHERE e.start_utc < ? AND e.pending_stop_utc IS NULL",
            [before],
        ),
    }
}

fn state_metadata(con: &Connection) -> Result<State> {
    // Read queue state before descriptions so a concurrent completion triggers another refresh.
    let voice_jobs = voice::jobs(con)?;
    let projects = con.prepare("SELECT id,name,color,archived,billable,client FROM projects ORDER BY archived,name COLLATE NOCASE")?
        .query_map([], |r| Ok(Project { id:r.get(0)?, name:r.get(1)?, color:r.get(2)?, archived:r.get(3)?, billable:r.get(4)?, client:r.get(5)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(State {
        projects,
        entries: Vec::new(),
        now: now(),
        auto_tracking_groups: auto_tracking::groups(con)?,
        active_auto_entry: auto_tracking::active_entry(con)?,
        auto_tracking_supported: cfg!(windows),
        voice_supported: cfg!(windows),
        voice_auto_record: voice::auto_record(con)?,
        voice_jobs,
        work_queue: crate::work_queue::blocks(con)?,
    })
}

fn query_entries(
    con: &Connection,
    filter: &str,
    parameters: impl rusqlite::Params,
) -> Result<Vec<Entry>> {
    query_entries_with_limit(con, filter, parameters, "")
}

fn query_entries_with_limit(
    con: &Connection,
    filter: &str,
    parameters: impl rusqlite::Params,
    limit: &str,
) -> Result<Vec<Entry>> {
    let sql = format!(
        "SELECT e.id,e.description,e.project_id,e.start_utc,e.end_utc,e.billable,e.created_utc,
                p.name,p.color,e.pending_stop_utc,e.paused_utc,e.paused_seconds
         FROM entries e LEFT JOIN projects p ON p.id=e.project_id
         {filter} ORDER BY e.start_utc DESC,e.id DESC {limit}"
    );
    let mut statement = con.prepare(&sql)?;
    let rows = statement.query_map(parameters, |r| {
        Ok(Entry {
            id: r.get(0)?,
            description: r.get(1)?,
            project_id: r.get(2)?,
            start_utc: r.get(3)?,
            end_utc: r.get(4)?,
            billable: r.get(5)?,
            created_utc: r.get(6)?,
            project_name: r.get(7)?,
            project_color: r.get(8)?,
            pending_stop_utc: r.get(9)?,
            paused_utc: r.get(10)?,
            paused_seconds: r.get(11)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn flag(v: &Value) -> i64 {
    i64::from(v.as_bool().unwrap_or_else(|| v.as_i64().unwrap_or(0) != 0))
}
fn text(v: &Value, max: usize, trim: bool) -> Result<String> {
    let s = v.as_str().context("Expected text")?;
    Ok(if trim { s.trim() } else { s }.chars().take(max).collect())
}
fn description(p: &Value) -> Result<String> {
    text(p.get("description").unwrap_or(&json!("")), 500, true)
}
fn project_id(con: &Connection, v: &Value) -> Result<Option<i64>> {
    if v.is_null() || v == "" || v == 0 {
        return Ok(None);
    }
    let id = v
        .as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .context("Invalid project")?;
    if !con.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        bail!("Project not found");
    }
    Ok(Some(id))
}
fn color(v: &Value) -> Result<String> {
    let c = v.as_str().context("Invalid project color")?;
    if c.len() != 7 || !c.starts_with('#') || !c.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit) {
        bail!("Invalid project color");
    }
    Ok(c.to_owned())
}

pub fn mutate(con: &mut Connection, method: &str, path: &str, p: &Value) -> Result<Value> {
    crate::work_queue::tick(con)?;
    let tx = con.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let result = match (method, path) {
        ("POST", "/api/work-queue") => {
            let project = project_id(&tx, &p["project_id"])?.context("Choose a project")?;
            let minutes = p["minutes"]
                .as_u64()
                .context("Enter a duration in whole minutes")?;
            json!({"id":crate::work_queue::add(&tx, project, minutes)?})
        }
        ("POST", "/api/work-queue/start") => {
            let id = p["id"].as_i64().context("Invalid work block")?;
            crate::work_queue::start(&tx, id, &now())?;
            json!({"ok":true})
        }
        ("POST", "/api/work-queue/stop") => {
            let entry = p["id"].as_i64().context("Invalid work block")?;
            crate::work_queue::stop(&tx, entry, &now())?;
            json!({"ok":true})
        }
        ("DELETE", "/api/work-queue") => {
            let id = p["id"].as_i64().context("Invalid work block")?;
            crate::work_queue::remove(&tx, id)?;
            json!({"ok":true})
        }
        ("POST", "/api/timer/start") => {
            let desc = description(p)?;
            let pid = project_id(&tx, &p["project_id"])?;
            let time = now();
            if let Some(id) = auto_tracking::active_entry(&tx)? {
                auto_tracking::pause(&tx, id, &time)?;
            }
            let running: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM entries WHERE end_utc IS NULL)",
                [],
                |row| row.get(0),
            )?;
            if running {
                bail!("Finish the current timer before starting another");
            }
            tx.execute("INSERT INTO entries(description,project_id,start_utc,billable,created_utc) VALUES(?,?,?,?,?)", params![desc,pid,time,flag(&p["billable"]),time])?;
            json!({"id":tx.last_insert_rowid()})
        }
        ("POST", "/api/timer/pause" | "/api/timer/resume") => {
            let id = p["id"].as_i64().context("Invalid timer")?;
            if auto_tracking::active_entry(&tx)? == Some(id) {
                bail!("Use Stop auto tracking for this timer");
            }
            let changed = if path == "/api/timer/pause" {
                tx.execute(
                    "UPDATE entries SET paused_utc=MAX(start_utc,?)
                     WHERE id=? AND end_utc IS NULL AND pending_stop_utc IS NULL AND paused_utc IS NULL",
                    params![now(), id],
                )?
            } else {
                tx.execute(
                    "UPDATE entries SET paused_seconds=paused_seconds+MAX(0,unixepoch(?)-unixepoch(paused_utc)),
                                        paused_utc=NULL
                     WHERE id=? AND end_utc IS NULL AND pending_stop_utc IS NULL AND paused_utc IS NOT NULL",
                    params![now(), id],
                )?
            };
            if changed == 0 {
                bail!("The timer state has changed");
            }
            json!({"ok":true})
        }
        ("POST", "/api/timer/prepare-stop" | "/api/timer/stop") => {
            struct ActiveTimer {
                id: i64,
                description: String,
                project_id: Option<i64>,
                pending_stop: Option<String>,
                paused: Option<String>,
            }
            let active = tx.query_row(
                "SELECT id,description,project_id,pending_stop_utc,paused_utc FROM entries WHERE end_utc IS NULL",
                [],
                |row| Ok(ActiveTimer {
                    id: row.get(0)?,
                    description: row.get(1)?,
                    project_id: row.get(2)?,
                    pending_stop: row.get(3)?,
                    paused: row.get(4)?,
                }),
            ).optional()?.context("This timer is no longer active")?;
            if p.get("id").is_some_and(|id| id.as_i64() != Some(active.id)) {
                bail!("This timer is no longer active");
            }
            if auto_tracking::active_entry(&tx)? == Some(active.id) {
                bail!("Use Stop auto tracking for this timer");
            }
            if crate::work_queue::active(&tx)? == Some(active.id) {
                bail!("Use Stop work block for this timer");
            }
            let desc = if p.get("description").is_some() {
                description(p)?
            } else {
                active.description
            };
            let pid = match p.get("project_id") {
                Some(value) => project_id(&tx, value)?,
                None => active.project_id,
            };
            let end = active.pending_stop.or(active.paused).unwrap_or_else(now);
            if path == "/api/timer/prepare-stop" {
                tx.execute(
                    "UPDATE entries SET pending_stop_utc=?,paused_utc=NULL,description=?,project_id=? WHERE id=? AND pending_stop_utc IS NULL",
                    params![end, desc, pid, active.id],
                )?;
            } else {
                let pid = pid.context("Choose a project before saving the timer")?;
                tx.execute(
                    "UPDATE entries SET end_utc=?,pending_stop_utc=NULL,paused_utc=NULL,description=?,project_id=? WHERE id=?",
                    params![end, desc, pid, active.id],
                )?;
                voice::attach(&tx, p, &voice::scope(Some(active.id)), active.id)?;
                voice::discard(&tx, &voice::scope(Some(active.id)))?;
            }
            json!({"ok":true})
        }
        ("POST", "/api/entries") => {
            let start = instant(&p["start"])?;
            let end = instant(&p["end"])?;
            if end <= start {
                bail!("End must be after start");
            }
            tx.execute("INSERT INTO entries(description,project_id,start_utc,end_utc,billable,created_utc) VALUES(?,?,?,?,?,?)", params![description(p)?,project_id(&tx,&p["project_id"])?,start,end,flag(&p["billable"]),now()])?;
            let id = tx.last_insert_rowid();
            voice::attach(&tx, p, &voice::scope(None), id)?;
            json!({"id":id})
        }
        ("POST", "/api/auto-tracking/stop") => {
            let id = p["id"].as_i64().context("Invalid timer")?;
            auto_tracking::pause(&tx, id, &now())?;
            json!({"ok":true})
        }
        ("POST", "/api/auto-tracking/groups") => {
            let pid = project_id(&tx, &p["project_id"])?.context("Choose a project")?;
            json!({"id": auto_tracking::save_group(&tx, None, pid, p)?})
        }
        ("PUT" | "DELETE", _) if path.starts_with("/api/auto-tracking/groups/") => {
            let id = path
                .trim_start_matches("/api/auto-tracking/groups/")
                .parse::<i64>()
                .context("Invalid auto-tracking group")?;
            if method == "DELETE" {
                auto_tracking::delete_group(&tx, id, &now())?;
            } else {
                let pid = project_id(&tx, &p["project_id"])?.context("Choose a project")?;
                auto_tracking::save_group(&tx, Some(id), pid, p)?;
            }
            json!({"ok":true})
        }
        ("POST", "/api/projects") => {
            let name = text(&p["name"], 120, true)?;
            if name.is_empty() {
                bail!("Project name is required");
            }
            tx.execute(
                "INSERT INTO projects(name,color,client,billable,archived) VALUES(?,?,?,?,?)",
                params![
                    name,
                    color(p.get("color").unwrap_or(&json!("#03A9F4")))?,
                    text(p.get("client").unwrap_or(&json!("")), 120, false)?,
                    flag(&p["billable"]),
                    flag(&p["archived"])
                ],
            )?;
            json!({"id":tx.last_insert_rowid()})
        }
        ("PUT" | "DELETE", _) if path.starts_with("/api/entries/") => {
            let id: i64 = path
                .trim_start_matches("/api/entries/")
                .parse()
                .context("Invalid entry")?;
            if auto_tracking::active_entry(&tx)? == Some(id) {
                bail!("Stop auto tracking before editing this entry");
            }
            if crate::work_queue::active(&tx)? == Some(id) {
                bail!("Stop the work block before editing this entry");
            }
            let old=tx.query_row("SELECT description,project_id,start_utc,end_utc,billable,pending_stop_utc FROM entries WHERE id=?",[id],|r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,i64>(4)?,r.get::<_,Option<String>>(5)?))).optional()?.context("Entry not found")?;
            if method == "DELETE" {
                voice::discard(&tx, &voice::scope(Some(id)))?;
                tx.execute("DELETE FROM entries WHERE id=?", [id])?;
            } else {
                if old.5.is_some() {
                    bail!("Use the timer's Save time dialog to finish this entry");
                }
                let was_running = old.3.is_none();
                let start = if let Some(v) = p.get("start") {
                    instant(v)?
                } else {
                    old.2
                };
                let end = if let Some(v) = p.get("end").filter(|v| !v.is_null()) {
                    Some(instant(v)?)
                } else {
                    old.3
                };
                if end.as_ref().is_some_and(|e| e <= &start) {
                    bail!("End must be after start");
                }
                let desc = if p.get("description").is_some() {
                    description(p)?
                } else {
                    old.0
                };
                let pid = if let Some(v) = p.get("project_id") {
                    project_id(&tx, v)?
                } else {
                    old.1
                };
                if was_running && end.is_some() && pid.is_none() {
                    bail!("Choose a project before saving the timer");
                }
                let bill = p.get("billable").map(flag).unwrap_or(old.4);
                let replace_duration = p["replace_duration"].as_bool().unwrap_or(false);
                tx.execute(
                    "UPDATE entries SET description=?1,project_id=?2,start_utc=?3,end_utc=?4,billable=?5,
                         paused_seconds=CASE
                             WHEN ?4 IS NULL THEN paused_seconds
                             WHEN ?6 THEN 0
                             ELSE paused_seconds+COALESCE(MAX(0,unixepoch(?4)-unixepoch(paused_utc)),0)
                         END,
                         paused_utc=CASE WHEN ?4 IS NULL THEN paused_utc END
                     WHERE id=?7",
                    params![desc, pid, start, end, bill, replace_duration, id],
                )?;
            }
            json!({"ok":true})
        }
        ("PUT", _) if path.starts_with("/api/projects/") => {
            let id: i64 = path
                .trim_start_matches("/api/projects/")
                .parse()
                .context("Invalid project")?;
            let old = state_metadata(&tx)?
                .projects
                .into_iter()
                .find(|x| x.id == id)
                .context("Project not found")?;
            let name = if let Some(v) = p.get("name") {
                text(v, 120, true)?
            } else {
                old.name
            };
            if name.is_empty() {
                bail!("Project name is required");
            }
            let c = if let Some(v) = p.get("color") {
                color(v)?
            } else {
                old.color
            };
            let client = if let Some(v) = p.get("client") {
                text(v, 120, false)?
            } else {
                old.client
            };
            let archived = p.get("archived").map(flag).unwrap_or(old.archived);
            tx.execute(
                "UPDATE projects SET name=?,color=?,archived=?,billable=?,client=? WHERE id=?",
                params![
                    name,
                    c,
                    archived,
                    p.get("billable").map(flag).unwrap_or(old.billable),
                    client,
                    id
                ],
            )?;
            if archived != 0 {
                tx.execute(
                    "DELETE FROM work_queue WHERE project_id=? AND entry_id IS NULL",
                    [id],
                )?;
            }
            json!({"ok":true})
        }
        _ => bail!("Not found"),
    };
    tx.commit()?;
    Ok(result)
}
