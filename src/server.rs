use crate::{
    auto_tracking, database,
    desktop::{self, Bridge},
    voice, work_queue,
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tiny_http::{Header, Request, Response, Server};

// Generated WASM bindings contain no handwritten application logic.
const INDEX: &[u8] = include_bytes!("../web/index.html");
const CSS: &[u8] = include_bytes!("../web/style.css");
const CLIENT_JS: &[u8] = include_bytes!("../web/pkg/clockify_client.js");
const CLIENT_WASM: &[u8] = include_bytes!("../web/pkg/clockify_client_bg.wasm");

pub struct RunningServer {
    pub port: u16,
    listener: Arc<Server>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    #[cfg(windows)]
    tracking: Option<auto_tracking::Worker>,
    #[cfg(windows)]
    voice_worker: Option<thread::JoinHandle<()>>,
    #[cfg(windows)]
    voice_wake: std::sync::mpsc::SyncSender<()>,
    #[cfg(windows)]
    microphone: Option<Arc<voice::microphone::Microphone>>,
}

#[cfg(windows)]
impl RunningServer {
    pub(crate) fn finish_voice(&self, scope: Option<&str>) {
        if let Some(microphone) = &self.microphone {
            microphone.finish(scope);
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        let _ = self.voice_wake.try_send(());
        self.listener.unblock();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        #[cfg(windows)]
        drop(self.tracking.take());
        #[cfg(windows)]
        drop(self.microphone.take());
        #[cfg(windows)]
        if let Some(w) = self.voice_worker.take() {
            let _ = w.join();
        }
    }
}
fn header(req: &Request, name: &'static str) -> String {
    req.headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str().to_owned())
        .unwrap_or_default()
}
pub fn update_status(source: &Path) -> Value {
    let current = env!("CARGO_PKG_VERSION");
    let candidate = std::fs::read_to_string(source.join("version.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v["version"].as_str().map(str::to_owned))
        .unwrap_or(current.to_owned());
    let parts = |s: &str| {
        s.split('.')
            .map(str::parse::<u64>)
            .collect::<std::result::Result<Vec<_>, _>>()
    };
    let available = if parts(&candidate).is_ok() {
        candidate
    } else {
        current.to_owned()
    };
    json!({"version":current,"available_version":available,"update_available":parts(&available).ok()>parts(current).ok(),"source_dir":source.is_dir().then(||source.to_string_lossy().into_owned())})
}
pub fn start(
    port: u16,
    db: &Path,
    bridge: Option<Bridge>,
    source: PathBuf,
) -> Result<RunningServer> {
    let mut con = database::open(db)?;
    let listener = Arc::new(
        Server::http(("127.0.0.1", port))
            .map_err(|e| anyhow::anyhow!("Could not bind localhost port {port}: {e}"))?,
    );
    let server = Arc::clone(&listener);
    let port = server
        .server_addr()
        .to_ip()
        .context("Missing listener address")?
        .port();
    #[cfg(windows)]
    let tracking = auto_tracking::Worker::start(db)?;
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(windows)]
    let (voice_wake, voice_events) = std::sync::mpsc::sync_channel(1);
    #[cfg(windows)]
    let microphone = Arc::new(voice::microphone::Microphone::open(db, voice_wake.clone())?);
    #[cfg(windows)]
    let request_microphone = microphone.clone();
    #[cfg(windows)]
    let voice_worker = Some(voice::worker::start(
        db.to_owned(),
        stop.clone(),
        voice_events,
    )?);
    let stopping = stop.clone();
    let worker = thread::spawn(move || {
        let tick_interval = Duration::from_secs(1);
        let mut next_tick = Instant::now();
        while !stopping.load(Ordering::Relaxed) {
            if Instant::now() >= next_tick {
                if let Err(error) = work_queue::tick(&mut con) {
                    eprintln!("Could not advance the work queue: {error}");
                }
                next_tick = Instant::now() + tick_interval;
            }
            let mut req =
                match server.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
                    Ok(Some(r)) => r,
                    Ok(None) => continue,
                    Err(_) => break,
                };
            let path = req.url().split('?').next().unwrap_or("/").to_owned();
            let method = req.method().as_str().to_owned();
            let result = (|| -> Result<(u16, &str, Vec<u8>)> {
                let host = header(&req, "Host");
                if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
                    return Ok((
                        403,
                        "application/json",
                        serde_json::to_vec(&json!({"error":"Local access only"}))?,
                    ));
                }
                if method == "GET" {
                    let query = req.url().split_once('?').map_or("", |(_, query)| query);
                    let query =
                        url::form_urlencoded::parse(query.as_bytes()).collect::<BTreeMap<_, _>>();
                    let data = match path.as_str() {
                        "/api/state" => serde_json::to_value(database::state(&con)?)?,
                        "/api/tracker" => {
                            let since = query
                                .get("since")
                                .map(|value| database::instant(&json!(value)))
                                .transpose()?;
                            let older = query
                                .get("older")
                                .map(|value| value.parse::<u32>().context("Invalid history limit"))
                                .transpose()?
                                .unwrap_or(0);
                            json!(database::tracker_state(&con, since.as_deref(), older)?)
                        }
                        "/api/report-entries" => {
                            let from = query
                                .get("from")
                                .map(|value| database::instant(&json!(value)))
                                .transpose()?;
                            let before = database::instant(&json!(query.get("before")))?;
                            json!(database::report_entries(&con, from.as_deref(), &before)?)
                        }
                        "/api/auto-tracking/active" => json!(auto_tracking::active_entry(&con)?),
                        "/api/work-queue" => json!(work_queue::blocks(&con)?),
                        "/api/voice/jobs" => json!(voice::jobs(&con)?),
                        "/api/voice/provider" => json!(voice::provider(&con)?),
                        "/api/health" => {
                            json!({"ok":true,"app":"ClockR","version":env!("CARGO_PKG_VERSION")})
                        }
                        "/api/update" => update_status(&source),
                        "/api/window" => {
                            if let Some(b) = &bridge {
                                desktop::call(b, &path, json!({}))?
                            } else {
                                json!({"desktop":false,"bounds":null,"frame":null})
                            }
                        }
                        _ => {
                            let (kind, raw) = match path.as_str() {
                                "/" | "/index.html" => ("text/html; charset=utf-8", INDEX),
                                "/style.css" => ("text/css; charset=utf-8", CSS),
                                "/pkg/clockify_client.js" => {
                                    ("text/javascript; charset=utf-8", CLIENT_JS)
                                }
                                "/pkg/clockify_client_bg.wasm" => ("application/wasm", CLIENT_WASM),
                                _ => {
                                    return Ok((
                                        404,
                                        "application/json",
                                        b"{\"error\":\"Not found\"}".to_vec(),
                                    ))
                                }
                            };
                            return Ok((200, kind, raw.to_vec()));
                        }
                    };
                    return Ok((
                        200,
                        "application/json; charset=utf-8",
                        serde_json::to_vec(&data)?,
                    ));
                }
                if !["POST", "PUT", "DELETE"].contains(&method.as_str()) {
                    return Ok((
                        405,
                        "application/json",
                        b"{\"error\":\"Method not allowed\"}".to_vec(),
                    ));
                }
                let origin = header(&req, "Origin");
                if (!origin.is_empty() && origin != format!("http://{host}"))
                    || header(&req, "X-Clockify-Local") != "1"
                    || header(&req, "Content-Type").split(';').next().unwrap_or("")
                        != "application/json"
                {
                    return Ok((
                        403,
                        "application/json",
                        b"{\"error\":\"Invalid local request or cross-origin request\"}".to_vec(),
                    ));
                }
                let mut raw = Vec::new();
                req.as_reader().take(100001).read_to_end(&mut raw)?;
                if raw.len() > 100000 {
                    bail!("Request too large");
                }
                let payload: Value = serde_json::from_slice(&raw).context("Invalid JSON")?;
                if !payload.is_object() {
                    bail!("Expected an object");
                }
                let data = if method == "POST"
                    && (path == "/api/activate"
                        || path.starts_with("/api/window/")
                        || path == "/api/update/open")
                {
                    if let Some(b) = &bridge {
                        desktop::call(b, &path, payload)?
                    } else if path == "/api/activate" {
                        json!({"ok":false})
                    } else {
                        bail!("Open the desktop app to use this control")
                    }
                } else if method == "PUT" && path == "/api/voice/provider" {
                    json!(voice::save_provider(&con, payload)?)
                } else if method == "POST" && path.starts_with("/api/voice/") {
                    #[cfg(windows)]
                    {
                        voice::request(&con, &request_microphone, &path, &payload)?
                    }
                    #[cfg(not(windows))]
                    {
                        bail!("Voice recording is available on Windows");
                    }
                } else {
                    database::mutate(&mut con, &method, &path, &payload)?
                };
                Ok((
                    200,
                    "application/json; charset=utf-8",
                    serde_json::to_vec(&data)?,
                ))
            })();
            let (status, kind, raw) = result.unwrap_or_else(|e| {
                let s = if e.to_string() == "Not found" {
                    404
                } else {
                    400
                };
                (
                    s,
                    "application/json; charset=utf-8",
                    serde_json::to_vec(&json!({"error":e.to_string()})).unwrap(),
                )
            });
            let response = Response::from_data(raw)
                .with_status_code(status)
                .with_header(Header::from_bytes("Content-Type", kind).unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
                .with_header(Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap());
            let _ = req.respond(response);
        }
    });
    Ok(RunningServer {
        port,
        listener,
        stop,
        worker: Some(worker),
        #[cfg(windows)]
        tracking,
        #[cfg(windows)]
        voice_worker,
        #[cfg(windows)]
        voice_wake,
        #[cfg(windows)]
        microphone: Some(microphone),
    })
}
