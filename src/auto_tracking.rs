use anyhow::{bail, Context, Result};
use clockify_model::AutoTrackingGroup;
#[cfg(any(windows, test))]
use rusqlite::TransactionBehavior;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::HashSet;
#[cfg(windows)]
use std::{path::Path, sync::mpsc, thread, time::Instant};

#[cfg(windows)]
mod browser;
mod website;
#[cfg(any(windows, test))]
use website::{WebsiteActivity, WebsitePrefix};

#[cfg(windows)]
const INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

const WAIT_FOR_ALL_RULES: i64 = 1;
const WAIT_FOR_APPS: i64 = 2;

fn rules(con: &Connection, only_active_projects: bool) -> Result<Vec<(AutoTrackingGroup, i64)>> {
    let mut stmt = con.prepare(
        "SELECT g.id,g.name,g.project_id,g.executables,g.paused,g.website_prefixes FROM auto_tracking_groups g
         JOIN projects p ON p.id=g.project_id WHERE NOT ? OR p.archived=0 ORDER BY g.id",
    )?;
    let rows = stmt.query_map([only_active_projects], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get::<_, String>(3)?,
            row.get(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;
    rows.map(|row| {
        let (id, name, project_id, executables, paused, website_prefixes) = row?;
        Ok((
            AutoTrackingGroup {
                id,
                name,
                project_id,
                executables: serde_json::from_str(&executables)?,
                website_prefixes: serde_json::from_str(&website_prefixes)?,
            },
            paused,
        ))
    })
    .collect()
}

pub(crate) fn groups(con: &Connection) -> Result<Vec<AutoTrackingGroup>> {
    Ok(rules(con, false)?
        .into_iter()
        .map(|(group, _)| group)
        .collect())
}

fn executable_names(value: &Value) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for value in value
        .as_array()
        .context("Enter executable names ending in .exe")?
    {
        let name = value
            .as_str()
            .context("Expected an executable name")?
            .trim()
            .trim_matches('"')
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default();
        let key = name.to_lowercase();
        if key.len() <= 4
            || !key.ends_with(".exe")
            || name.encode_utf16().count() > 255
            || name.contains(['"', '<', '>', ':', '|', '?', '*'])
            || name.chars().any(char::is_control)
        {
            bail!("Enter a Windows executable name ending in .exe");
        }
        if seen.insert(key) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

pub(crate) fn save_group(
    con: &Connection,
    id: Option<i64>,
    project_id: i64,
    payload: &Value,
) -> Result<i64> {
    let name = payload["name"].as_str().unwrap_or_default().trim();
    if name.is_empty() || name.chars().count() > 120 {
        bail!("Enter a group name of up to 120 characters");
    }
    if con.query_row(
        "SELECT archived FROM projects WHERE id=?",
        [project_id],
        |row| row.get::<_, i64>(0),
    )? != 0
    {
        bail!("Choose an active project");
    }
    let previous = id
        .map(|id| {
            con.query_row(
                "SELECT executables,website_prefixes FROM auto_tracking_groups WHERE id=?",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .context("Auto-tracking group not found")
        })
        .transpose()?;
    let executables = match payload.get("executables") {
        Some(value) => executable_names(value)?,
        None => previous
            .as_ref()
            .map(|(names, _)| serde_json::from_str(names))
            .transpose()?
            .unwrap_or_default(),
    };
    let websites = match payload.get("website_prefixes") {
        Some(value) => website::prefixes(value)?,
        None => previous
            .as_ref()
            .map(|(_, websites)| serde_json::from_str(websites))
            .transpose()?
            .unwrap_or_default(),
    };
    if executables.is_empty() && websites.is_empty() {
        bail!("Add at least one executable or website prefix");
    }
    let names = serde_json::to_string(&executables)?;
    let websites = serde_json::to_string(&websites)?;
    if let Some(id) = id {
        con.execute(
            "UPDATE auto_tracking_groups SET name=?,project_id=?,executables=?,website_prefixes=?,
             paused=CASE WHEN executables=? AND website_prefixes=? THEN paused ELSE 0 END WHERE id=?",
            params![name, project_id, names, websites, names, websites, id],
        )?;
        con.execute(
            "UPDATE entries SET description=? WHERE project_id=? AND id=(
               SELECT entry_id FROM auto_tracking_session WHERE group_id=?)",
            params![name, project_id, id],
        )?;
        Ok(id)
    } else {
        con.execute(
            "INSERT INTO auto_tracking_groups(name,project_id,executables,website_prefixes) VALUES(?,?,?,?)",
            params![name, project_id, names, websites],
        )?;
        Ok(con.last_insert_rowid())
    }
}

struct Session {
    entry_id: i64,
    group_id: i64,
    last_seen: String,
    website_matched: bool,
}

fn session(con: &Connection) -> Result<Option<Session>> {
    Ok(con
        .query_row(
            "SELECT entry_id,group_id,last_seen_utc,website_matched FROM auto_tracking_session WHERE id=1",
            [],
            |row| {
                Ok(Session {
                    entry_id: row.get(0)?,
                    group_id: row.get(1)?,
                    last_seen: row.get(2)?,
                    website_matched: row.get(3)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn active_entry(con: &Connection) -> Result<Option<i64>> {
    Ok(con
        .query_row(
            "SELECT entry_id FROM auto_tracking_session WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

fn finish(con: &Connection, session: &Session, end: &str) -> Result<()> {
    con.execute(
        "UPDATE entries SET end_utc=MAX(start_utc,?) WHERE id=? AND end_utc IS NULL",
        params![end, session.entry_id],
    )?;
    con.execute("DELETE FROM auto_tracking_session WHERE id=1", [])?;
    Ok(())
}

pub(crate) fn pause(con: &Connection, id: i64, end: &str) -> Result<()> {
    let running = session(con)?
        .filter(|s| s.entry_id == id)
        .context("This timer is no longer active")?;
    con.execute(
        "UPDATE auto_tracking_groups SET paused=? WHERE id=?",
        params![
            if running.website_matched {
                WAIT_FOR_ALL_RULES
            } else {
                WAIT_FOR_APPS
            },
            running.group_id
        ],
    )?;
    finish(con, &running, end)
}

pub(crate) fn delete_group(con: &Connection, id: i64, end: &str) -> Result<()> {
    if con.execute("DELETE FROM auto_tracking_groups WHERE id=?", [id])? == 0 {
        bail!("Auto-tracking group not found");
    }
    if let Some(running) = session(con)?.filter(|s| s.group_id == id) {
        finish(con, &running, end)?;
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(crate) fn finish_on_exit(con: &mut Connection, end: Option<&str>) -> Result<()> {
    let tx = con.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(running) = session(&tx)? {
        finish(&tx, &running, end.unwrap_or(&running.last_seen))?;
    }
    Ok(tx.commit()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{mutate, open, state};
    use serde_json::json;

    fn add_group(con: &mut Connection, name: &str, project_id: i64, executables: &[&str]) -> i64 {
        mutate(
            con,
            "POST",
            "/api/auto-tracking/groups",
            &json!({
                "name": name, "project_id": project_id, "executables": executables,
            }),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap()
    }

    fn at(second: u32) -> String {
        format!("2026-11-15T09:{:02}:{:02}Z", second / 60, second % 60)
    }

    fn tick(con: &mut Connection, second: u32, running: &[&str]) {
        reconcile(con, &at(second), &WebsiteActivity::Unobserved, |wanted| {
            Ok(running
                .iter()
                .map(|name| name.to_lowercase())
                .filter(|name| wanted.contains(name))
                .collect())
        })
        .unwrap();
    }

    #[test]
    fn website_prefixes_track_only_matching_hosts_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let mut con = open(&dir.path().join("clockify.sqlite3")).unwrap();
        let project = state(&con).unwrap().projects[0].id;
        let group = mutate(
            &mut con,
            "POST",
            "/api/auto-tracking/groups",
            &json!({
                "name": "Website work",
                "project_id": project,
                "website_prefixes": ["Example.com/projects/", " example.com/projects/ "],
            }),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        let saved = &state(&con).unwrap().auto_tracking_groups[0];
        assert!(saved.executables.is_empty());
        assert_eq!(saved.website_prefixes, ["example.com/projects/"]);

        let sample = |con: &mut Connection, second, url: &str| {
            let website = WebsiteActivity::document(url);
            reconcile(con, &at(second), &website, |_| {
                unreachable!("website-only group")
            })
            .unwrap();
            active_entry(con).unwrap()
        };
        assert_eq!(
            sample(&mut con, 0, "https://example.com.evil/projects/1"),
            None
        );
        assert_eq!(sample(&mut con, 10, "https://example.com/Projects/1"), None);
        let first = sample(&mut con, 20, "https://example.com/projects/1").unwrap();
        assert_eq!(
            sample(
                &mut con,
                30,
                "https://example.com/projects/2?view=weekly#summary"
            ),
            Some(first)
        );
        mutate(
            &mut con,
            "POST",
            "/api/auto-tracking/stop",
            &json!({"id": first}),
        )
        .unwrap();
        tick(&mut con, 40, &[]);
        assert_eq!(sample(&mut con, 50, "https://example.com/projects/2"), None);
        assert_eq!(sample(&mut con, 60, "https://example.com/home"), None);
        assert!(sample(&mut con, 70, "http://example.com/projects/3").is_some());

        mutate(
            &mut con,
            "PUT",
            &format!("/api/auto-tracking/groups/{group}"),
            &json!({"name": "Mixed rules", "project_id": project, "executables": ["Code.exe"]}),
        )
        .unwrap();
        assert_eq!(
            state(&con).unwrap().auto_tracking_groups[0].website_prefixes,
            ["example.com/projects/"],
        );
        tick(&mut con, 80, &["Code.exe"]);
        assert!(active_entry(&con).unwrap().is_some());
    }

    #[test]
    fn a_website_timer_survives_brief_missed_checks_and_expires_at_its_last_match() {
        let dir = tempfile::tempdir().unwrap();
        let mut con = open(&dir.path().join("clockify.sqlite3")).unwrap();
        let project = state(&con).unwrap().projects[0].id;
        mutate(
            &mut con,
            "POST",
            "/api/auto-tracking/groups",
            &json!({
                "name": "Website work",
                "project_id": project,
                "website_prefixes": ["example.com/projects/"],
            }),
        )
        .unwrap();
        let sample = |con: &mut Connection, second, url: &str| {
            reconcile(con, &at(second), &WebsiteActivity::document(url), |_| {
                unreachable!("website-only group")
            })
            .unwrap();
            active_entry(con).unwrap()
        };

        tick(&mut con, 0, &[]);
        assert_eq!(active_entry(&con).unwrap(), None);
        let first = sample(&mut con, 10, "https://example.com/projects/1").unwrap();
        tick(&mut con, 20, &[]);
        assert_eq!(active_entry(&con).unwrap(), Some(first));
        assert_eq!(sample(&mut con, 30, "URL unavailable"), Some(first));
        assert_eq!(
            sample(&mut con, 40, "https://example.com/projects/2"),
            Some(first)
        );
        assert_eq!(state(&con).unwrap().entries.len(), 1);

        for second in [50, 60, 70] {
            tick(&mut con, second, &[]);
        }
        assert_eq!(active_entry(&con).unwrap(), None);
        assert_eq!(state(&con).unwrap().entries[0].end_utc, Some(at(40)));

        let next = sample(&mut con, 80, "https://example.com/projects/3").unwrap();
        assert_ne!(first, next);
        assert_eq!(sample(&mut con, 90, "opera://settings/"), None);
        assert_eq!(state(&con).unwrap().entries[0].end_utc, Some(at(90)));
    }

    #[test]
    fn opening_a_pre_website_database_preserves_executable_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clockify.sqlite3");
        let mut con = open(&path).unwrap();
        let project = state(&con).unwrap().projects[0].id;
        let id = add_group(&mut con, "Legacy group", project, &["Code.exe"]);
        con.execute_batch(
            "ALTER TABLE auto_tracking_groups DROP COLUMN website_prefixes;
             ALTER TABLE auto_tracking_session DROP COLUMN website_matched;",
        )
        .unwrap();
        drop(con);

        let mut con = open(&path).unwrap();
        let group = &groups(&con).unwrap()[0];
        assert_eq!(group.id, id);
        assert_eq!(group.executables, ["Code.exe"]);
        assert!(group.website_prefixes.is_empty());
        tick(&mut con, 0, &["Code.exe"]);
        assert!(active_entry(&con).unwrap().is_some());
    }

    #[test]
    fn case_insensitive_groups_keep_the_current_project_until_all_apps_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut con = open(&dir.path().join("clockify.sqlite3")).unwrap();
        let study_project = state(&con).unwrap().projects[0].id;
        let programming_project = mutate(
            &mut con,
            "POST",
            "/api/projects",
            &json!({"name": "Programming"}),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        add_group(
            &mut con,
            "Study",
            study_project,
            &[r#""C:\Apps\Anki.exe""#, "ANKI.EXE"],
        );
        add_group(
            &mut con,
            "Programming",
            programming_project,
            &["Codex.exe", "Code.exe"],
        );
        assert_eq!(groups(&con).unwrap()[0].executables, ["Anki.exe"]);

        tick(&mut con, 0, &["cOdEx.exe"]);
        let programming = active_entry(&con).unwrap().unwrap();
        tick(&mut con, 10, &["ANKI.exe", "CODE.EXE"]);
        tick(&mut con, 20, &["anki.exe", "codex.exe", "code.exe"]);
        assert_eq!(active_entry(&con).unwrap(), Some(programming));
        assert_eq!(state(&con).unwrap().entries.len(), 1);

        tick(&mut con, 30, &["anki.exe"]);
        let study = active_entry(&con).unwrap().unwrap();
        tick(&mut con, 40, &[]);
        let result = state(&con).unwrap();
        assert!(result.active_auto_entry.is_none());
        assert_eq!(result.entries.len(), 2);
        assert_eq!(result.entries[0].id, study);
        assert_eq!(result.entries[0].project_id, Some(study_project));
        assert_eq!(result.entries[0].end_utc, Some(at(40)));
        assert_eq!(result.entries[1].project_id, Some(programming_project));
        assert_eq!(result.entries[1].end_utc, Some(at(30)));
    }

    #[test]
    fn a_mixed_group_stops_and_rearms_after_its_exact_executable_exits() {
        let dir = tempfile::tempdir().unwrap();
        let mut con = open(&dir.path().join("clockify.sqlite3")).unwrap();
        let project = state(&con).unwrap().projects[0].id;
        let group = mutate(
            &mut con,
            "POST",
            "/api/auto-tracking/groups",
            &json!({"name": "Drawing", "project_id": project,
                "executables": ["paint.exe"], "website_prefixes": ["example.com"]}),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();

        tick(&mut con, 0, &["paint-helper.exe"]);
        assert_eq!(active_entry(&con).unwrap(), None);
        tick(&mut con, 10, &["PAINT.EXE"]);
        let entry = state(&con).unwrap().entries.remove(0);
        assert_eq!(entry.description, "Drawing");
        assert_eq!(entry.project_id, Some(project));
        mutate(
            &mut con,
            "PUT",
            &format!("/api/auto-tracking/groups/{group}"),
            &json!({"name": "Sketching", "project_id": project}),
        )
        .unwrap();
        tick(&mut con, 20, &["paint-helper.exe"]);
        let finished = state(&con).unwrap().entries.remove(0);
        assert_eq!(finished.id, entry.id);
        assert_eq!(finished.description, "Sketching");
        assert_eq!(finished.end_utc, Some(at(20)));
        assert_eq!(active_entry(&con).unwrap(), None);

        tick(&mut con, 30, &["paint.exe"]);
        let entry = active_entry(&con).unwrap().unwrap();
        mutate(
            &mut con,
            "POST",
            "/api/auto-tracking/stop",
            &json!({"id": entry}),
        )
        .unwrap();
        tick(&mut con, 40, &["paint.exe"]);
        assert_eq!(active_entry(&con).unwrap(), None);
        tick(&mut con, 50, &[]);
        tick(&mut con, 60, &["paint.exe"]);
        assert!(active_entry(&con).unwrap().is_some());
    }

    #[test]
    fn manual_timers_take_priority_and_stopped_groups_wait_for_apps_to_close() {
        let dir = tempfile::tempdir().unwrap();
        let mut con = open(&dir.path().join("clockify.sqlite3")).unwrap();
        let project = state(&con).unwrap().projects[0].id;
        let group = add_group(&mut con, "Study", project, &["Anki.exe"]);
        let manual = mutate(
            &mut con,
            "POST",
            "/api/timer/start",
            &json!({"project_id": project}),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        mutate(
            &mut con,
            "POST",
            "/api/timer/prepare-stop",
            &json!({"id": manual}),
        )
        .unwrap();
        tick(&mut con, 0, &["anki.exe"]);
        assert_eq!(active_entry(&con).unwrap(), None);
        assert!(state(&con).unwrap().entries[0].pending_stop_utc.is_some());
        mutate(&mut con, "POST", "/api/timer/stop", &json!({"id": manual})).unwrap();
        tick(&mut con, 10, &["anki.exe"]);
        let auto = active_entry(&con).unwrap().unwrap();
        mutate(
            &mut con,
            "POST",
            "/api/auto-tracking/stop",
            &json!({"id": auto}),
        )
        .unwrap();
        tick(&mut con, 20, &["anki.exe"]);
        assert_eq!(active_entry(&con).unwrap(), None);
        tick(&mut con, 30, &[]);
        tick(&mut con, 40, &["anki.exe"]);
        assert!(active_entry(&con).unwrap().is_some());
        let newest_manual = mutate(
            &mut con,
            "POST",
            "/api/timer/start",
            &json!({"description": "Manual takeover"}),
        )
        .unwrap();
        tick(&mut con, 50, &["anki.exe"]);
        assert_eq!(active_entry(&con).unwrap(), None);
        assert!(
            state(&con)
                .unwrap()
                .entries
                .iter()
                .any(|entry| Some(entry.id) == newest_manual["id"].as_i64()
                    && entry.end_utc.is_none())
        );
        mutate(
            &mut con,
            "DELETE",
            &format!("/api/auto-tracking/groups/{group}"),
            &json!({}),
        )
        .unwrap();
        assert!(groups(&con).unwrap().is_empty());
    }

    #[test]
    fn recovery_excludes_time_when_the_tracker_was_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clockify.sqlite3");
        let mut con = open(&path).unwrap();
        let project = state(&con).unwrap().projects[0].id;
        add_group(&mut con, "Study", project, &["Anki.exe"]);
        tick(&mut con, 0, &["anki.exe"]);
        tick(&mut con, 10, &["anki.exe"]);
        drop(con);

        let mut con = open(&path).unwrap();
        finish_on_exit(&mut con, None).unwrap();
        tick(&mut con, 300, &["anki.exe"]);
        finish_on_exit(&mut con, Some(&at(305))).unwrap();
        let result = state(&con).unwrap();
        assert_eq!(result.entries.len(), 2);
        assert_eq!(result.entries[0].end_utc, Some(at(305)));
        assert_eq!(result.entries[1].end_utc, Some(at(10)));
        assert_eq!(result.active_auto_entry, None);
    }
}

#[cfg(any(windows, test))]
fn reconcile(
    con: &mut Connection,
    time: &str,
    website: &WebsiteActivity,
    running_executables: impl FnOnce(&HashSet<String>) -> Result<HashSet<String>>,
) -> Result<()> {
    let tx = con.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let groups = rules(&tx, true)?;
    let wanted = groups
        .iter()
        .flat_map(|(g, _)| g.executables.iter().map(|name| name.to_lowercase()))
        .collect::<HashSet<_>>();
    let detected = if wanted.is_empty() {
        HashSet::new()
    } else {
        running_executables(&wanted)?
    };
    let active = session(&tx)?;
    let mut matching = Vec::new();
    let mut unobserved_project = None;
    for (group, paused) in groups {
        let app_running = group
            .executables
            .iter()
            .any(|name| detected.contains(&name.to_lowercase()));
        let website_running = match website {
            WebsiteActivity::Tab(Some(url)) => group
                .website_prefixes
                .iter()
                .filter_map(|value| WebsitePrefix::parse(value).ok())
                .any(|prefix| prefix.matches(url)),
            _ => false,
        };
        let running = app_running || website_running;
        let website_unknown =
            !group.website_prefixes.is_empty() && matches!(website, WebsiteActivity::Unobserved);
        if paused != 0 && !running && (!website_unknown || paused == WAIT_FOR_APPS) {
            tx.execute(
                "UPDATE auto_tracking_groups SET paused=0 WHERE id=?",
                [group.id],
            )?;
        }
        if paused == 0 {
            if running {
                matching.push((group, website_running));
            } else if website_unknown
                && active
                    .as_ref()
                    .is_some_and(|s| s.group_id == group.id && s.website_matched)
            {
                unobserved_project = Some(group.project_id);
            }
        }
    }

    if let Some(active) = active {
        let project: Option<i64> = tx.query_row(
            "SELECT project_id FROM entries WHERE id=?",
            [active.entry_id],
            |row| row.get(0),
        )?;
        let still_matches = matching
            .iter()
            .find(|(group, _)| group.id == active.group_id && Some(group.project_id) == project);
        let gap = chrono::DateTime::parse_from_rfc3339(time)?
            - chrono::DateTime::parse_from_rfc3339(&active.last_seen)?;
        let website_unobserved = unobserved_project.is_some() && unobserved_project == project;
        // A suspended or stalled app cannot observe activity during the gap.
        let missed_checks = gap.num_seconds() > 30;
        if let Some((_, website_matched)) = still_matches.filter(|_| !missed_checks) {
            tx.execute(
                "UPDATE auto_tracking_session SET last_seen_utc=?,website_matched=? WHERE id=1",
                params![time, website_matched],
            )?;
            return Ok(tx.commit()?);
        }
        // Allow brief loads and focus changes without advancing the last confirmed match.
        if website_unobserved && gap.num_seconds() < 30 {
            return Ok(tx.commit()?);
        }
        finish(
            &tx,
            &active,
            if missed_checks || website_unobserved {
                &active.last_seen
            } else {
                time
            },
        )?;
    }

    if let Some((group, website_matched)) = matching.first() {
        let started = tx.execute(
            "INSERT INTO entries(description,project_id,start_utc,created_utc)
             SELECT ?,?,?,? WHERE NOT EXISTS(SELECT 1 FROM entries WHERE end_utc IS NULL)",
            params![group.name, group.project_id, time, time],
        )?;
        if started > 0 {
            tx.execute(
                "INSERT INTO auto_tracking_session(id,entry_id,group_id,last_seen_utc,website_matched)
                 VALUES(1,?,?,?,?)",
                params![tx.last_insert_rowid(), group.id, time, website_matched],
            )?;
        }
    }
    Ok(tx.commit()?)
}

#[cfg(windows)]
pub(crate) struct Worker {
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl Worker {
    pub(crate) fn start(db: &Path) -> Result<Option<Self>> {
        let mut lock_path = db.as_os_str().to_owned();
        lock_path.push(".auto-tracking.lock");
        let Some(lock) = crate::desktop::file_lock(Path::new(&lock_path))? else {
            return Ok(None);
        };
        let mut con = crate::database::open(db)?;
        finish_on_exit(&mut con, None)?;

        let (stop, stopping) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("auto-tracking".into())
            .spawn(move || {
                let _lock = lock;
                let mut browser = None;
                loop {
                    let next_check = Instant::now() + INTERVAL;
                    if let Err(error) = poll(&mut con, &mut browser) {
                        eprintln!("Auto tracking check failed: {error:#}");
                    }
                    if stopping.recv_timeout(next_check.saturating_duration_since(Instant::now()))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
                if let Err(error) = finish_on_exit(&mut con, Some(&crate::database::now())) {
                    eprintln!("Could not finish auto tracking on exit: {error:#}");
                }
            })?;
        Ok(Some(Self {
            stop,
            thread: Some(thread),
        }))
    }
}

#[cfg(windows)]
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
fn poll(con: &mut Connection, browser: &mut Option<browser::Probe>) -> Result<()> {
    let has_websites: bool = con.query_row(
        "SELECT EXISTS(SELECT 1 FROM auto_tracking_groups g JOIN projects p ON p.id=g.project_id
         WHERE p.archived=0 AND g.website_prefixes<>'[]')",
        [],
        |row| row.get(0),
    )?;
    let website = if has_websites {
        if browser.is_none() {
            *browser = browser::Probe::start()
                .inspect_err(|error| eprintln!("Could not start website tracking: {error}"))
                .ok();
        }
        browser
            .as_ref()
            .map_or(WebsiteActivity::Unobserved, browser::Probe::sample)
    } else {
        *browser = None;
        WebsiteActivity::Unobserved
    };
    reconcile(
        con,
        &crate::database::now(),
        &website,
        windows::running_executables,
    )
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::io;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            RemoteDesktop::ProcessIdToSessionId,
        },
    };

    struct Snapshot(HANDLE);
    impl Drop for Snapshot {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub(super) fn running_executables(wanted: &HashSet<String>) -> Result<HashSet<String>> {
        let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error()).context("Could not list running apps");
        }
        let snapshot = Snapshot(handle);
        let mut session = 0;
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
            return Err(io::Error::last_os_error())
                .context("Could not identify the current Windows session");
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut running = HashSet::new();
        let mut found = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        while found != 0 {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase();
            if wanted.contains(&name) {
                let mut process_session = 0;
                if unsafe { ProcessIdToSessionId(entry.th32ProcessID, &mut process_session) } != 0
                    && process_session == session
                {
                    running.insert(name);
                    if running.len() == wanted.len() {
                        return Ok(running);
                    }
                }
            }
            found = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(error).context("Could not finish listing running apps");
        }
        Ok(running)
    }
}
