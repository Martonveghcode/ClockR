use clockify_local::{
    database,
    desktop::{self, Bounds, Monitor},
    server,
};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::Path,
    time::Duration,
};

fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("work")
        .join("tests");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn call(port: u16, method: &str, path: &str, p: Value, extra: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let raw = p.to_string();
    write!(stream,"{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Clockify-Local: 1\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{raw}",raw.len()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap())
}
fn db(path: &Path) -> rusqlite::Connection {
    database::open(path).unwrap()
}

#[cfg(windows)]
#[test]
fn automatic_voice_recording_defaults_on_and_persists_opt_out() {
    let dir = scratch();
    let path = dir.path().join("db.sqlite3");
    let app = server::start(0, &path, None, dir.path().to_owned()).unwrap();
    assert_eq!(
        call(app.port, "GET", "/api/state", json!({}), "").1["voice_auto_record"],
        true
    );
    let (status, settings) = call(
        app.port,
        "POST",
        "/api/voice/auto-record",
        json!({"enabled":false}),
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(settings["recording"], false);
    assert_eq!(settings["auto_record"], false);
    drop(app);
    assert!(!database::state(&db(&path)).unwrap().voice_auto_record);
}

#[test]
fn transcription_provider_validates_paths_and_persists_preferences() {
    let dir = scratch();
    let path = dir.path().join("db.sqlite3");
    let model = dir.path().join("local model.bin");
    let ffmpeg = dir.path().join("ffmpeg.exe");
    std::fs::write(&model, []).unwrap();
    std::fs::write(&ffmpeg, []).unwrap();
    let source = dir.path().to_owned();
    let app = server::start(0, &path, None, source.clone()).unwrap();
    let route = "/api/voice/provider";
    let (_, defaults) = call(app.port, "GET", route, json!({}), "");
    assert_eq!(defaults["language"], "automatic");
    assert_eq!(defaults["model_path"], "");
    let configured = json!({
        "ffmpeg_path":ffmpeg,
        "model_path":model,
        "compute":"cpu",
        "language":"spanish"
    });
    assert_eq!(
        call(app.port, "PUT", route, configured.clone(), ""),
        (200, configured.clone())
    );
    assert_eq!(
        call(
            app.port,
            "PUT",
            route,
            json!({"model_path":"missing.bin"}),
            ""
        )
        .0,
        400
    );
    drop(app);
    let app = server::start(0, &path, None, source).unwrap();
    assert_eq!(
        call(app.port, "GET", route, json!({}), ""),
        (200, configured)
    );
}

#[test]
fn timer_lifecycle_is_atomic_and_validated() {
    let dir = scratch();
    let mut con = db(&dir.path().join("db.sqlite3"));
    let initial = database::state(&con).unwrap();
    assert_eq!(initial.projects.len(), 1);
    assert_eq!(initial.projects[0].name, "General");
    assert!(initial.entries.is_empty());
    let pid = initial.projects[0].id;
    let first = database::mutate(
        &mut con,
        "POST",
        "/api/timer/start",
        &json!({"description":" Study "}),
    )
    .unwrap()["id"]
        .as_i64()
        .unwrap();
    assert!(database::mutate(
        &mut con,
        "POST",
        "/api/timer/start",
        &json!({"project_id":99999})
    )
    .is_err());
    assert_eq!(
        database::state(&con)
            .unwrap()
            .entries
            .iter()
            .filter(|e| e.end_utc.is_none())
            .count(),
        1
    );
    database::mutate(
        &mut con,
        "PUT",
        &format!("/api/entries/{first}"),
        &json!({"description":"Study maths"}),
    )
    .unwrap();
    assert!(database::mutate(&mut con, "POST", "/api/timer/stop", &json!({"id":first}),).is_err());
    database::mutate(
        &mut con,
        "POST",
        "/api/timer/prepare-stop",
        &json!({"id":first}),
    )
    .unwrap();
    let pending = database::state(&con).unwrap().entries.remove(0);
    assert!(pending.end_utc.is_none());
    let stopped_at = pending.pending_stop_utc.unwrap();
    drop(con);
    let mut con = db(&dir.path().join("db.sqlite3"));
    database::mutate(
        &mut con,
        "POST",
        "/api/timer/prepare-stop",
        &json!({"id":first}),
    )
    .unwrap();
    assert!(database::mutate(&mut con, "POST", "/api/timer/start", &json!({})).is_err());
    for payload in [
        json!({"id":first, "project_id":null}),
        json!({"id":first, "project_id":99999}),
        json!({"id":first + 1, "project_id":pid}),
    ] {
        assert!(database::mutate(&mut con, "POST", "/api/timer/stop", &payload).is_err());
    }
    database::mutate(
        &mut con,
        "POST",
        "/api/timer/stop",
        &json!({"id":first, "project_id":pid, "description":""}),
    )
    .unwrap();
    let saved = database::state(&con).unwrap().entries.remove(0);
    assert_eq!(saved.end_utc.as_deref(), Some(stopped_at.as_str()));
    assert!(saved.pending_stop_utc.is_none());
    assert_eq!(saved.project_id, Some(pid));
    assert!(saved.description.is_empty());
}

#[test]
fn paused_timer_survives_reopen_and_saves_only_active_time() {
    let dir = scratch();
    let path = dir.path().join("db.sqlite3");
    let mut con = db(&path);
    let project = database::state(&con).unwrap().projects[0].id;
    let id = database::mutate(&mut con, "POST", "/api/timer/start", &json!({})).unwrap()["id"]
        .as_i64()
        .unwrap();
    let payload = json!({"id": id});
    let change = |con: &mut rusqlite::Connection, action| {
        database::mutate(con, "POST", &format!("/api/timer/{action}"), &payload)
    };
    change(&mut con, "pause").unwrap();
    assert!(change(&mut con, "pause").is_err());
    assert!(change(&mut con, "start").is_err());
    let paused = database::tracker_state(&con, None, 0)
        .unwrap()
        .running
        .unwrap();
    assert_eq!(paused.id, id);
    assert!(paused.paused_utc.is_some());
    assert!(paused.pending_stop_utc.is_none());
    assert_eq!(paused.paused_seconds, 0);

    // Simulate an hour of work followed by a ten-minute pause.
    con.execute(
        "UPDATE entries SET start_utc=strftime('%Y-%m-%dT%H:%M:%SZ','now','-70 minutes'),
                            paused_utc=strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 minutes')
         WHERE id=?",
        [id],
    )
    .unwrap();
    drop(con);
    let mut con = db(&path);
    assert!(database::state(&con).unwrap().entries[0]
        .paused_utc
        .is_some());
    change(&mut con, "resume").unwrap();
    assert!(change(&mut con, "resume").is_err());
    let resumed = database::state(&con).unwrap().entries.remove(0);
    assert_eq!(resumed.id, id);
    assert!(resumed.paused_utc.is_none());
    assert!(resumed.paused_seconds >= 600);

    change(&mut con, "pause").unwrap();
    let paused = database::state(&con).unwrap().entries.remove(0);
    change(&mut con, "prepare-stop").unwrap();
    assert!(change(&mut con, "resume").is_err());
    database::mutate(
        &mut con,
        "POST",
        "/api/timer/stop",
        &json!({"id": id, "description": "Finished task", "project_id": project}),
    )
    .unwrap();
    let entries = database::state(&con).unwrap().entries;
    assert_eq!(entries.len(), 1);
    let saved = &entries[0];
    assert_eq!(saved.id, id);
    assert_eq!(saved.description, "Finished task");
    assert_eq!(saved.end_utc, paused.paused_utc);
    assert_eq!(saved.paused_seconds, resumed.paused_seconds);
    assert!(saved.paused_utc.is_none());
    assert!(saved.pending_stop_utc.is_none());
}

#[test]
fn legacy_data_and_hidden_billing_survive_edits() {
    let dir = scratch();
    let path = dir.path().join("legacy.sqlite3");
    // The original Python schema and SQLite values, including a live timer.
    let con = rusqlite::Connection::open(&path).unwrap();
    con.execute_batch("CREATE TABLE projects(id INTEGER PRIMARY KEY,name TEXT NOT NULL COLLATE NOCASE UNIQUE,color TEXT NOT NULL DEFAULT '#03A9F4',archived INTEGER NOT NULL DEFAULT 0,billable INTEGER NOT NULL DEFAULT 0,client TEXT NOT NULL DEFAULT '');CREATE TABLE entries(id INTEGER PRIMARY KEY,description TEXT NOT NULL DEFAULT '',project_id INTEGER REFERENCES projects(id) ON DELETE SET NULL,start_utc TEXT NOT NULL,end_utc TEXT,billable INTEGER NOT NULL DEFAULT 0,created_utc TEXT NOT NULL);INSERT INTO projects VALUES(42,'Original','#c8215a',0,1,'Client');INSERT INTO entries VALUES(77,'Existing timer',42,'2026-10-27T12:00:00Z',NULL,1,'2026-10-27T12:00:00Z');").unwrap();
    drop(con);
    let mut con = db(&path);
    let state = database::state(&con).unwrap();
    assert_eq!(state.projects.len(), 1);
    assert_eq!(state.projects[0].id, 42);
    assert_eq!(state.entries[0].id, 77);
    assert!(state.entries[0].end_utc.is_none());
    assert!(state.entries[0].pending_stop_utc.is_none());
    assert!(state.entries[0].paused_utc.is_none());
    assert_eq!(state.entries[0].paused_seconds, 0);
    database::mutate(
        &mut con,
        "PUT",
        "/api/entries/77",
        &json!({"description":"Updated"}),
    )
    .unwrap();
    database::mutate(
        &mut con,
        "PUT",
        "/api/projects/42",
        &json!({"name":"Renamed","archived":true}),
    )
    .unwrap();
    let state = database::state(&con).unwrap();
    assert_eq!(state.entries[0].billable, 1);
    assert_eq!(state.projects[0].billable, 1);
    assert_eq!(state.projects[0].color, "#c8215a");
    assert_eq!(state.projects[0].client, "Client");
    drop(con);
    let state = database::state(&db(&path)).unwrap();
    assert_eq!(state.entries[0].description, "Updated");
    assert_eq!(state.projects.len(), 1);
}

#[test]
fn manual_entries_projects_validation_and_complete_history() {
    let dir = scratch();
    let mut con = db(&dir.path().join("data.sqlite3"));
    for p in [
        json!({"start":"2026-10-27T12:00:00Z","end":"2026-10-27T11:00:00Z"}),
        json!({"start":"2026-10-27T12:00:00","end":"2026-10-27T13:00:00Z"}),
        json!({"start":42,"end":null}),
    ] {
        assert!(database::mutate(&mut con, "POST", "/api/entries", &p).is_err());
    }
    let p = json!({"description":"Physics","start":"2026-10-27T12:00:00+01:00","end":"2026-10-27T13:00:00+01:00"});
    let id = database::mutate(&mut con, "POST", "/api/entries", &p).unwrap()["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        database::state(&con).unwrap().entries[0].start_utc,
        "2026-10-27T11:00:00Z"
    );
    database::mutate(
        &mut con,
        "DELETE",
        &format!("/api/entries/{id}"),
        &json!({}),
    )
    .unwrap();
    assert!(database::state(&con).unwrap().entries.is_empty());
    let id = database::mutate(
        &mut con,
        "POST",
        "/api/projects",
        &json!({"name":"New project","color":"#123ABC"}),
    )
    .unwrap()["id"]
        .as_i64()
        .unwrap();
    assert!(database::mutate(
        &mut con,
        "POST",
        "/api/projects",
        &json!({"name":"new PROJECT"})
    )
    .is_err());
    assert!(database::mutate(
        &mut con,
        "PUT",
        &format!("/api/projects/{id}"),
        &json!({"color":"red;display:none"})
    )
    .is_err());
    for _ in 0..501 {
        database::mutate(&mut con, "POST", "/api/entries", &p).unwrap();
    }
    assert_eq!(database::state(&con).unwrap().entries.len(), 501);
}

#[test]
fn tracker_loads_recent_and_requested_history_without_limiting_reports_or_timers() {
    let dir = scratch();
    let path = dir.path().join("data.sqlite3");
    let con = db(&path);
    con.execute_batch(
        "INSERT INTO entries(id,start_utc,end_utc,created_utc) VALUES
         (1,'2026-10-26T23:00:00Z','2026-10-27T00:00:00Z','2026-10-27T00:00:00Z'),
         (2,'2026-10-27T08:00:00Z','2026-10-27T09:00:00Z','2026-10-27T08:00:00Z');
         INSERT INTO entries(id,start_utc,created_utc)
         VALUES(3,'2026-10-01T12:00:00Z','2026-10-01T12:00:00Z');
         WITH RECURSIVE history(id) AS (
             SELECT 4 UNION ALL SELECT id+1 FROM history WHERE id<27
         )
         INSERT INTO entries(id,start_utc,end_utc,created_utc)
         SELECT id,'2026-10-26T20:00:00Z','2026-10-26T21:00:00Z','2026-10-26T20:00:00Z'
         FROM history;",
    )
    .unwrap();
    let app = server::start(0, &path, None, dir.path().into()).unwrap();
    let tracker = |older| {
        let (status, body) = call(
            app.port,
            "GET",
            &format!("/api/tracker?since=2026-10-27T00:00:00%2B01:00&older={older}"),
            json!({}),
            "",
        );
        assert_eq!(status, 200);
        serde_json::from_value::<clockify_model::TrackerState>(body).unwrap()
    };
    let ids = |snapshot: &clockify_model::TrackerState| {
        snapshot
            .state
            .entries
            .iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>()
    };

    let initial = tracker(0);
    assert_eq!(ids(&initial), [2, 1]);
    assert!(initial.has_older_entries);
    assert_eq!(initial.running.unwrap().id, 3);

    let next = tracker(20);
    assert_eq!(
        ids(&next),
        [2, 1].into_iter().chain((8..=27).rev()).collect::<Vec<_>>()
    );
    assert!(next.has_older_entries);

    let last = tracker(40);
    assert_eq!(last.state.entries.len(), 27);
    assert_eq!(last.state.entries.last().unwrap().id, 3);
    assert!(!last.has_older_entries);

    let (_, report) = call(
        app.port,
        "GET",
        "/api/report-entries?from=2026-10-01T00:00:00Z&before=2026-10-26T23:00:00Z",
        json!({}),
        "",
    );
    let report = report.as_array().unwrap();
    assert_eq!(report.len(), 25);
    assert_eq!(report.last().unwrap()["id"], 3);

    con.execute(
        "UPDATE entries SET pending_stop_utc='2026-10-27T09:00:00Z' WHERE id=3",
        [],
    )
    .unwrap();
    let pending = tracker(40);
    assert_eq!(pending.state.entries.len(), 26);
    assert!(pending.running.unwrap().pending_stop_utc.is_some());
}

#[test]
fn http_contract_and_origin_guards() {
    let dir = scratch();
    let s = server::start(0, &dir.path().join("data.sqlite3"), None, dir.path().into()).unwrap();
    assert_eq!(
        call(s.port, "GET", "/api/state", json!({}), "").1["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(s.port, "GET", "/api/health", json!({}), "").1["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        call(
            s.port,
            "POST",
            "/api/projects",
            json!({"name":"blocked"}),
            "Origin: https://evil.example\r\n"
        )
        .0,
        403
    );
    assert_eq!(call(s.port, "POST", "/api/entries", json!([]), "").0, 400);
    assert_eq!(
        call(
            s.port,
            "POST",
            "/api/projects",
            json!({"name":"x".repeat(100001)}),
            ""
        )
        .0,
        400
    );
    assert_eq!(
        call(s.port, "GET", "/api/window", json!({}), "").1["desktop"],
        false
    );
    assert_eq!(
        call(s.port, "POST", "/api/window/close", json!({}), "").0,
        400
    );
    assert_eq!(call(s.port, "GET", "/not-found", json!({}), "").0, 404);
    let mut joins = vec![];
    for i in 0..8 {
        let port = s.port;
        joins.push(std::thread::spawn(move || {
            call(
                port,
                "POST",
                "/api/timer/start",
                json!({"description":format!("Concurrent {i}")}),
                "",
            )
            .0
        }));
    }
    let mut statuses: Vec<_> = joins
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 400, 400, 400, 400, 400, 400, 400]);
    let state = call(s.port, "GET", "/api/state", json!({}), "").1;
    assert_eq!(
        state["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["end_utc"].is_null())
            .count(),
        1
    );
}

#[test]
fn launch_geometry_and_exclusive_instance_lock() {
    assert!(Bounds::parse(&json!({"x":i32::MIN,"y":0,"width":400,"height":620})).is_err());
    let screens = [
        Monitor {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1400,
            primary: true,
        },
        Monitor {
            left: 2560,
            top: -662,
            right: 3640,
            bottom: 1218,
            primary: false,
        },
    ];
    assert_eq!(
        desktop::launch_bounds(&screens, true),
        Bounds {
            x: 2566,
            y: 582,
            width: 400,
            height: 620
        }
    );
    let b = Bounds {
        x: 2566,
        y: 582,
        width: 400,
        height: 620,
    };
    let r = desktop::resized_bounds(b, 500, 500, "nw").unwrap();
    assert_eq!((r.width, r.height), (320, 380));
    assert_eq!(
        (r.x + r.width, r.y + r.height),
        (b.x + b.width, b.y + b.height)
    );
    assert!(desktop::resized_bounds(b, 1, 1, "bad").is_err());
    let screen = Monitor {
        left: -800,
        top: 0,
        right: 0,
        bottom: 560,
        primary: true,
    };
    for compact in [true, false] {
        let r = desktop::launch_bounds(&[screen], compact);
        assert!(
            r.x >= screen.left
                && r.y >= screen.top
                && r.x + r.width <= screen.right
                && r.y + r.height <= screen.bottom
        );
    }
    let dir = scratch();
    let first = desktop::instance_lock(dir.path()).unwrap().unwrap();
    assert!(desktop::instance_lock(dir.path()).unwrap().is_none());
    drop(first);
    assert!(desktop::instance_lock(dir.path()).unwrap().is_some());
}
