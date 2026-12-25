use clockify_model::{csv_cell, escape as esc, hm, hms, Entry, Project, State, TrackerState};
use gloo_net::http::RequestBuilder;
use js_sys::{Array, Date};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};
use wasm_bindgen::{prelude::*, JsCast};
use wasm_bindgen_futures::spawn_local;
use web_sys::{
    Element, Event, HtmlAnchorElement, HtmlButtonElement, HtmlDialogElement, HtmlElement,
    HtmlInputElement, HtmlSelectElement, PointerEvent,
};

mod auto_tracking;
mod settings;
mod voice;
mod work_queue;

const OLDER_ENTRIES_PER_LOAD: u32 = 20;

#[derive(Default)]
struct Ui {
    state: State,
    running: Option<Entry>,
    week_completed_seconds: i64,
    week_includes_running: bool,
    older_entries: u32,
    has_older_entries: bool,
    tracker_revision: u64,
    report_entries: Vec<Entry>,
    report_request: u64,
    page: String,
    entry: Option<i64>,
    entry_description: String,
    finish: Option<i64>,
    project: Option<i64>,
    auto_group: Option<i64>,
    timer_draft: Option<(String, Option<i64>)>,
    toast: u64,
    edit: u64,
    desktop: bool,
    manual_entry_window: bool,
    resize: Option<Gesture>,
    entry_drag: Option<EntryDrag>,
}

struct EntryDrag {
    pointer_id: i32,
    offset_x: f64,
    offset_y: f64,
}
#[derive(Clone)]
struct Gesture {
    id: i32,
    x: i32,
    y: i32,
    scale: f64,
    edge: String,
    start: Value,
    dx: i32,
    dy: i32,
    pending: bool,
    queued: bool,
    finished: bool,
}
thread_local! { static UI:RefCell<Ui>=RefCell::new(Ui::default()); }
fn win() -> web_sys::Window {
    web_sys::window().unwrap()
}
fn doc() -> web_sys::Document {
    win().document().unwrap()
}
fn el(id: &str) -> Element {
    doc()
        .get_element_by_id(id)
        .unwrap_or_else(|| panic!("Missing element {id}"))
}
fn text(id: &str, s: &str) {
    el(id).set_text_content(Some(s));
}
fn html(id: &str, s: &str) {
    el(id).set_inner_html(s);
}
fn val(id: &str) -> String {
    let e = el(id);
    if let Some(i) = e.dyn_ref::<HtmlInputElement>() {
        i.value()
    } else {
        e.unchecked_ref::<HtmlSelectElement>().value()
    }
}
fn set_val(id: &str, s: &str) {
    let e = el(id);
    if let Some(i) = e.dyn_ref::<HtmlInputElement>() {
        i.set_value(s)
    } else {
        e.unchecked_ref::<HtmlSelectElement>().set_value(s)
    }
}
fn checked(id: &str) -> bool {
    el(id).unchecked_ref::<HtmlInputElement>().checked()
}
fn set_checked(id: &str, b: bool) {
    el(id).unchecked_ref::<HtmlInputElement>().set_checked(b)
}
fn class(e: &Element, name: &str, on: bool) {
    let _ = if on {
        e.class_list().add_1(name)
    } else {
        e.class_list().remove_1(name)
    };
}
fn disabled(id: &str, on: bool) {
    el(id).unchecked_ref::<HtmlButtonElement>().set_disabled(on)
}
fn dialog(id: &str, open: bool) {
    let d = el(id);
    let d = d.unchecked_ref::<HtmlDialogElement>();
    if open {
        let _ = d.show_modal();
    } else {
        d.close();
    }
}
fn each(selector: &str, mut f: impl FnMut(Element)) {
    if let Ok(nodes) = doc().query_selector_all(selector) {
        for i in 0..nodes.length() {
            if let Some(n) = nodes.item(i) {
                if let Ok(e) = n.dyn_into::<Element>() {
                    f(e)
                }
            }
        }
    }
}
fn date(s: &str) -> Date {
    Date::new(&JsValue::from_str(s))
}
fn local_key(d: &Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date()
    )
}
fn local_input(d: &Date) -> String {
    format!(
        "{}T{:02}:{:02}",
        local_key(d),
        d.get_hours(),
        d.get_minutes()
    )
}
fn time(s: &str) -> String {
    let d = date(s);
    format!("{:02}:{:02}", d.get_hours(), d.get_minutes())
}
fn short_date(s: &str) -> String {
    let d = date(&format!("{s}T12:00:00"));
    format!(
        "{} {}",
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
            [d.get_month() as usize],
        d.get_date()
    )
}
fn long_date(s: &str) -> String {
    let today = Date::new_0();
    let yesterday = Date::new(&JsValue::from_f64(today.get_time() - 86400000.0));
    if s == local_key(&today) {
        "Today".into()
    } else if s == local_key(&yesterday) {
        "Yesterday".into()
    } else {
        let d = date(&format!("{s}T12:00:00"));
        format!(
            "{}, {}",
            [
                "Sunday",
                "Monday",
                "Tuesday",
                "Wednesday",
                "Thursday",
                "Friday",
                "Saturday"
            ][d.get_day() as usize],
            short_date(s)
        )
    }
}
fn seconds(e: &Entry) -> i64 {
    let elapsed = ((e
        .end_utc
        .as_deref()
        .or(e.pending_stop_utc.as_deref())
        .or(e.paused_utc.as_deref())
        .map(|s| date(s).get_time())
        .unwrap_or_else(Date::now)
        - date(&e.start_utc).get_time())
        / 1000.0)
        .round() as i64;
    (elapsed - e.paused_seconds).max(0)
}
fn project(state: &State, id: Option<i64>) -> Option<&Project> {
    state.projects.iter().find(|p| Some(p.id) == id)
}
fn pid(id: &str) -> Value {
    let s = val(id);
    if s.is_empty() {
        Value::Null
    } else {
        json!(s)
    }
}

async fn api(path: &str, method: &str, body: Option<Value>) -> Result<Value, String> {
    let req = RequestBuilder::new(path)
        .method(method.parse().map_err(|_| "Invalid method")?)
        .header("X-Clockify-Local", "1");
    let response = if let Some(body) = body {
        req.header("Content-Type", "application/json")
            .body(body.to_string())
            .map_err(|e| e.to_string())?
            .send()
            .await
    } else {
        req.send().await
    }
    .map_err(|e| e.to_string())?;
    let data: Value = response.json().await.map_err(|e| e.to_string())?;
    if !response.ok() {
        Err(data["error"]
            .as_str()
            .unwrap_or("Request failed")
            .to_owned())
    } else {
        Ok(data)
    }
}
fn toast(s: &str) {
    text("toast", s);
    class(&el("toast"), "show", true);
    let token = UI.with_borrow_mut(|u| {
        u.toast += 1;
        u.toast
    });
    spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(3500).await;
        if UI.with_borrow(|u| u.toast) == token {
            class(&el("toast"), "show", false);
        }
    });
}
async fn refresh() -> Result<(), String> {
    refresh_tracker(0).await
}

async fn refresh_tracker(add_older: u32) -> Result<(), String> {
    let requested_older = UI.with_borrow(|u| u.older_entries.saturating_add(add_older));
    loop {
        let (older, revision) =
            UI.with_borrow(|u| (requested_older.max(u.older_entries), u.tracker_revision));
        let now = Date::new_0();
        let since = Date::new_with_year_month_day(
            now.get_full_year(),
            now.get_month() as i32,
            now.get_date() as i32 - 6,
        );
        let data = api(
            &format!("/api/tracker?since={}&older={older}", since.to_iso_string()),
            "GET",
            None,
        )
        .await?;
        let snapshot: TrackerState = serde_json::from_value(data).map_err(|e| e.to_string())?;
        // Retry if another refresh applied while this request was in flight.
        if UI.with_borrow(|u| u.tracker_revision) == revision {
            apply_tracker(snapshot, older);
            render();
            if UI.with_borrow(|u| u.page == "reports") {
                request_report(false);
            }
            return Ok(());
        }
    }
}

fn apply_tracker(snapshot: TrackerState, older: u32) {
    let TrackerState {
        state,
        running,
        has_older_entries,
    } = snapshot;
    UI.with_borrow_mut(|u| {
        let managed = state.active_auto_entry.is_some() || work_queue::active(&state).is_some();
        let was_managed =
            u.state.active_auto_entry.is_some() || work_queue::active(&u.state).is_some();
        if managed && !was_managed {
            u.timer_draft = Some((val("timer-description"), val("timer-project").parse().ok()));
        } else if !managed && was_managed {
            if let Some((description, project)) = u.timer_draft.take() {
                if running.is_none() {
                    set_val("timer-description", &description);
                    set_project_options("timer-project", &state, project, "＋ Project", false);
                }
            }
        }
        if let Some(entry) = &running {
            let previous = u.running.as_ref();
            if state.active_auto_entry == Some(entry.id)
                || previous.is_none_or(|old| {
                    old.id != entry.id
                        || old.start_utc != entry.start_utc
                        || old.pending_stop_utc != entry.pending_stop_utc
                })
            {
                set_val("timer-description", &entry.description);
                set_project_options(
                    "timer-project",
                    &state,
                    entry.project_id,
                    "＋ Project",
                    false,
                );
            }
        }
        if let Some(entry) = state.entries.iter().find(|entry| Some(entry.id) == u.entry) {
            if el("entry-dialog")
                .unchecked_ref::<HtmlDialogElement>()
                .open()
                && val("entry-description") == u.entry_description
            {
                set_val("entry-description", &entry.description);
                u.entry_description.clone_from(&entry.description);
            }
        }
        u.state = state;
        u.running = running;
        u.older_entries = older;
        u.has_older_entries = has_older_entries;
        u.tracker_revision += 1;
    });
}
async fn save(path: &str, method: &str, p: Value) -> Result<(), String> {
    api(path, method, Some(p)).await?;
    refresh().await
}
async fn load_older_entries() -> Result<(), String> {
    let button = el("load-older-entries");
    if button.has_attribute("aria-disabled") || !UI.with_borrow(|u| u.has_older_entries) {
        return Ok(());
    }
    let oldest = UI.with_borrow(|u| {
        u.state
            .entries
            .last()
            .map(|entry| (entry.start_utc.clone(), entry.id))
    });
    let _ = button.set_attribute("aria-disabled", "true");
    text("load-older-entries", "Loading…");
    let result = refresh_tracker(OLDER_ENTRIES_PER_LOAD).await;
    let _ = button.remove_attribute("aria-disabled");
    text("load-older-entries", "Load more");
    if result.is_ok() {
        let has_older = UI.with_borrow(|u| u.has_older_entries);
        if doc().active_element().as_ref() == Some(&button) {
            let first_added = UI.with_borrow(|u| {
                u.state
                    .entries
                    .iter()
                    .find(|entry| {
                        oldest
                            .as_ref()
                            .is_none_or(|(start, id)| (&entry.start_utc, entry.id) < (start, *id))
                    })
                    .map(|entry| entry.id)
            });
            if let Some(row) =
                first_added.and_then(|id| doc().get_element_by_id(&format!("entry-{id}")))
            {
                let _ = row.unchecked_ref::<HtmlElement>().focus();
            } else if !has_older {
                let _ = el("tracker-history").unchecked_ref::<HtmlElement>().focus();
            }
        }
        class(&button, "hidden", !has_older);
    }
    result
}

fn set_project_options(id: &str, s: &State, current: Option<i64>, label: &str, required: bool) {
    let disabled = if required { " disabled" } else { "" };
    let mut out = format!("<option value=\"\"{disabled}>{}</option>", esc(label));
    for p in &s.projects {
        if p.archived == 0 || Some(p.id) == current {
            out += &format!("<option value=\"{}\">{}</option>", p.id, esc(&p.name));
        }
    }
    let element = el(id);
    if element.get_attribute("data-options").as_deref() != Some(&out) {
        element.set_inner_html(&out);
        let _ = element.set_attribute("data-options", &out);
    }
    let select = element.unchecked_ref::<HtmlSelectElement>();
    let value = current.map(|n| n.to_string()).unwrap_or_default();
    if select.value() != value {
        select.set_value(&value);
    }
}
fn render_selectors(s: &State) {
    set_project_options(
        "timer-project",
        s,
        val("timer-project").parse().ok(),
        "＋ Project",
        false,
    );
}
fn update_timer_controls() {
    UI.with_borrow(|u| {
        let running = u.running.as_ref();
        let pending = running.is_some_and(|entry| entry.pending_stop_utc.is_some());
        let automatic = u.state.active_auto_entry.is_some();
        let scheduled = work_queue::active(&u.state).is_some();
        let b = el("timer-button");
        let pause = el("timer-pause");
        let paused = running.is_some_and(|entry| entry.paused_utc.is_some());
        let pause_label = if paused {
            "Resume timer"
        } else {
            "Pause timer"
        };
        class(&pause, "hidden", running.is_none() || pending || automatic);
        class(&pause, "paused", paused);
        let _ = pause.set_attribute("aria-label", pause_label);
        let _ = pause.set_attribute("title", pause_label);
        let (caption, label) = match (running.is_some(), pending) {
            (_, true) => ("SAVE", "Finish saving timer"),
            (true, false) if automatic => ("STOP", "Stop auto tracking"),
            (true, false) if scheduled => ("STOP", "Stop work block"),
            (true, false) => ("STOP", "Stop timer"),
            (false, false) => ("START", "Start timer"),
        };
        text("timer-button", caption);
        class(&b, "running", running.is_some() && !pending);
        class(&b, "pending", pending);
        class(&el("auto-timer-indicator"), "hidden", !automatic);
        let _ = b.set_attribute("aria-label", label);
        let _ = b.set_attribute("title", label);
        el("timer-description")
            .unchecked_ref::<HtmlInputElement>()
            .set_disabled(pending || automatic || scheduled);
        el("timer-project")
            .unchecked_ref::<HtmlSelectElement>()
            .set_disabled(pending || automatic || scheduled);
    });
}

fn update_week_total() {
    let now = Date::new_0();
    // Calendar arithmetic preserves local midnight across DST and month boundaries.
    let monday = Date::new_with_year_month_day(
        now.get_full_year(),
        now.get_month() as i32,
        now.get_date() as i32 - ((now.get_day() + 6) % 7) as i32,
    );
    let monday = monday.get_time();
    UI.with_borrow_mut(|u| {
        u.week_completed_seconds = 0;
        u.week_includes_running = false;
        for entry in u
            .state
            .entries
            .iter()
            .take_while(|entry| date(&entry.start_utc).get_time() >= monday)
        {
            if entry.end_utc.is_some() {
                u.week_completed_seconds += seconds(entry);
            } else {
                u.week_includes_running = true;
            }
        }
    });
}

fn update_elapsed_timer() {
    UI.with_borrow(|u| {
        let block = work_queue::active(&u.state);
        let elapsed = u.running.as_ref().map_or(0, seconds);
        let elapsed = block.map_or(elapsed, |block| elapsed.min(i64::from(block.minutes) * 60));
        let timer = block.map_or(elapsed, |block| i64::from(block.minutes) * 60 - elapsed);
        text("timer-display", &hms(timer));
        if u.running.is_some() {
            let display = hms(elapsed);
            each("[data-running-id]", |node| {
                node.set_text_content(Some(&display))
            });
        }
        text(
            "week-total",
            &hms(u.week_completed_seconds + if u.week_includes_running { elapsed } else { 0 }),
        );
    });
}
fn render_entries(s: &State, has_older: bool) {
    let scroller = el("tracker-history");
    let scroll_top = scroller.scroll_top();
    let load_more = el("load-older-entries");
    if !load_more.has_attribute("aria-disabled") {
        class(&load_more, "hidden", !has_older);
    }
    if s.entries.is_empty() {
        html(
            "entries",
            if has_older {
                "<div class=\"empty\">No entries in the last 7 days.</div>"
            } else {
                "<div class=\"empty\">No time tracked yet. Start the timer or add time manually.</div>"
            },
        );
        return;
    }
    let mut groups: Vec<(String, Vec<&Entry>)> = Vec::new();
    for e in &s.entries {
        let k = local_key(&date(&e.start_utc));
        if let Some((_, rows)) = groups.last_mut().filter(|(d, _)| d == &k) {
            rows.push(e)
        } else {
            groups.push((k, vec![e]));
        }
    }
    let mut out = String::new();
    let voice_jobs: BTreeMap<_, _> = s
        .voice_jobs
        .iter()
        .filter_map(|job| job.entry_id.map(|id| (id, job)))
        .collect();
    for (day, rows) in groups {
        out += &format!(
            "<div class=\"date-row\"><span>{}</span><span>{}</span></div>",
            esc(&long_date(&day)),
            hm(rows.iter().map(|e| seconds(e)).sum())
        );
        for e in rows {
            let p = project(s, e.project_id);
            let chip = p
                .map(|p| {
                    format!(
                        "<i class=\"project-dot\" style=\"background:{}\"></i>{}",
                        esc(&p.color),
                        esc(&p.name)
                    )
                })
                .unwrap_or_else(|| "<span class=\"muted\">No project</span>".into());
            let voice_status = voice_jobs
                .get(&e.id)
                .map(|job| voice::entry_status(job))
                .unwrap_or_default();
            let description = if e.description.is_empty() && voice_status.is_empty() {
                "No description"
            } else {
                &e.description
            };
            let _ = write!(
                out,
                r#"<div class="entry-row" id="entry-{id}" tabindex="-1">
                    <div class="entry-description {description_class}" title="{title}">{description}{voice_status}</div>
                    <div class="project-chip">{chip}</div>
                    <div class="entry-time">{start} – {end}</div>
                    <div class="entry-duration" {running}>{duration}</div>
                    <div class="entry-actions">
                        <button class="icon-button" data-action="continue" data-id="{id}" aria-label="Continue" title="Continue">▶</button>
                        <button class="icon-button" data-action="edit-entry" data-id="{id}" aria-label="Edit" title="Edit">⋯</button>
                    </div>
                </div>"#,
                id = e.id,
                description_class = if e.description.is_empty() {
                    "muted"
                } else {
                    ""
                },
                title = esc(&e.description),
                description = esc(description),
                start = time(&e.start_utc),
                end = e
                    .end_utc
                    .as_deref()
                    .map(time)
                    .unwrap_or_else(|| if e.paused_utc.is_some() {
                        "Paused"
                    } else {
                        "Now"
                    }
                    .into()),
                running = if e.end_utc.is_none() {
                    "data-running-id"
                } else {
                    ""
                },
                duration = hms(seconds(e)),
            );
        }
    }
    html("entries", &out);
    scroller.set_scroll_top(scroll_top);
}

fn request_report(reset: bool) {
    let from = val("report-from");
    let to = val("report-to");
    let request_id = UI.with_borrow_mut(|u| {
        u.report_request += 1;
        if reset {
            u.report_entries.clear();
            render_reports(&u.state, &u.report_entries);
        }
        u.report_request
    });
    let before = date(&format!("{to}T00:00:00"));
    if before.get_time().is_nan() || from > to {
        disabled("export-button", false);
        return;
    }
    before.set_date(before.get_date() + 1);
    let mut path = format!("/api/report-entries?before={}", before.to_iso_string());
    if !from.is_empty() {
        let start = date(&format!("{from}T00:00:00"));
        let _ = write!(path, "&from={}", start.to_iso_string());
    }
    disabled("export-button", true);
    if reset {
        html(
            "report-entries",
            "<div class=\"empty\" role=\"status\">Loading entries…</div>",
        );
    }
    task(async move {
        let data = api(&path, "GET", None).await;
        if UI.with_borrow(|u| u.report_request) != request_id {
            return Ok(());
        }
        let rows = data.and_then(|value| serde_json::from_value(value).map_err(|e| e.to_string()));
        match rows {
            Ok(rows) => {
                UI.with_borrow_mut(|u| {
                    u.report_entries = rows;
                    render_reports(&u.state, &u.report_entries);
                });
                disabled("export-button", false);
                Ok(())
            }
            Err(error) => {
                html(
                    "report-entries",
                    "<div class=\"empty\" role=\"status\">Could not load entries.</div>",
                );
                Err(error)
            }
        }
    });
}

fn render_reports(s: &State, rows: &[Entry]) {
    let total: i64 = rows.iter().map(seconds).sum();
    let from = val("report-from");
    let to = val("report-to");
    let start = date(&format!("{from}T12:00:00"));
    let end = date(&format!("{to}T12:00:00"));
    let days = ((end.get_time() - start.get_time()) / 86400000.0)
        .round()
        .max(0.0) as i64
        + 1;
    text("stat-total", &hm(total));
    text("stat-average", &hm(total / days));
    text("stat-entries", &rows.len().to_string());
    text(
        "stat-projects",
        &rows
            .iter()
            .filter_map(|e| e.project_id)
            .collect::<BTreeSet<_>>()
            .len()
            .to_string(),
    );
    text("report-entry-count", &format!("{} entries", rows.len()));
    let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_project: BTreeMap<Option<i64>, i64> = BTreeMap::new();
    for e in rows {
        *by_day.entry(local_key(&date(&e.start_utc))).or_default() += seconds(e);
        *by_project.entry(e.project_id).or_default() += seconds(e);
    }
    let mut keys = Vec::new();
    let d = start;
    for _ in 0..366 {
        if d.get_time() > end.get_time() || d.get_time().is_nan() {
            break;
        }
        keys.push(local_key(&d));
        d.set_date(d.get_date() + 1);
    }
    let step = keys.len().div_ceil(31).max(1);
    let visible: Vec<_> = keys.iter().step_by(step).collect();
    let max = visible
        .iter()
        .filter_map(|k| by_day.get(*k))
        .copied()
        .max()
        .unwrap_or(0)
        .max(3600);
    let chart=visible.iter().map(|k|{let n=by_day.get(*k).copied().unwrap_or(0);format!("<div class=\"day-bar-wrap\" title=\"{}: {}\"><div class=\"day-bar\" style=\"height:{}px\"></div><span class=\"day-label\">{}</span></div>",short_date(k),hm(n),(n as f64/max as f64*175.0).round().max(2.0),short_date(k))}).collect::<String>();
    html(
        "daily-chart",
        if chart.is_empty() {
            "<div class=\"empty\">Choose a date range.</div>"
        } else {
            &chart
        },
    );
    let mut sorted: Vec<_> = by_project.into_iter().collect();
    sorted.sort_by_key(|(_, n)| -n);
    let chart=sorted.iter().map(|(id,n)|{let p=project(s,*id);format!("<div class=\"project-report-row\"><div class=\"project-report-label\"><span>{}</span><strong>{}</strong></div><div class=\"progress-track\"><div class=\"progress-bar\" style=\"width:{}%;background:{}\"></div></div></div>",esc(p.map(|p|p.name.as_str()).unwrap_or("No project")),hm(*n),if total>0{n*100/total}else{0},esc(p.map(|p|p.color.as_str()).unwrap_or("#aeb8c0")))}).collect::<String>();
    html(
        "project-chart",
        if chart.is_empty() {
            "<div class=\"empty\">No time tracked in this range.</div>"
        } else {
            &chart
        },
    );
    let detail=rows.iter().map(|e|format!("<div class=\"detail-row\"><span>{}</span><span>{}</span><span>{} · {}</span><span>{}</span></div>",esc(if e.description.is_empty(){"No description"}else{&e.description}),esc(project(s,e.project_id).map(|p|p.name.as_str()).unwrap_or("No project")),short_date(&local_key(&date(&e.start_utc))),time(&e.start_utc),hm(seconds(e)))).collect::<String>();
    html(
        "report-entries",
        if detail.is_empty() {
            "<div class=\"empty\">No entries in this range.</div>"
        } else {
            &detail
        },
    );
}
fn render_projects(s: &State) {
    let query = val("project-search").to_lowercase();
    let archived = checked("show-archived");
    let rows: Vec<_> = s
        .projects
        .iter()
        .filter(|p| (archived || p.archived == 0) && p.name.to_lowercase().contains(&query))
        .collect();
    text("project-count", &format!("{} projects", rows.len()));
    let out=rows.iter().map(|p|format!("<div class=\"project-row\"><div class=\"project-name\"><i class=\"project-dot\" style=\"background:{}\"></i>{}</div><div class=\"client\">{}</div><div class=\"status-pill {}\">{}</div><button class=\"icon-button\" data-action=\"edit-project\" data-id=\"{}\" title=\"Edit\">⋯</button></div>",esc(&p.color),esc(&p.name),esc(if p.client.is_empty(){"—"}else{&p.client}),if p.archived!=0{"archived"}else{""},if p.archived!=0{"Archived"}else{"Active"},p.id)).collect::<String>();
    html(
        "projects-list",
        if out.is_empty() {
            "<div class=\"empty\">No projects found.</div>"
        } else {
            &out
        },
    );
}
fn render() {
    UI.with_borrow(|u| {
        render_selectors(&u.state);
        render_entries(&u.state, u.has_older_entries);
        render_projects(&u.state);
        auto_tracking::render(&u.state);
        work_queue::render(&u.state, u.running.as_ref());
    });
    update_timer_controls();
    update_week_total();
    update_elapsed_timer();
    voice::render();
}

fn navigate(page: &str) {
    UI.with_borrow_mut(|u| {
        if u.page == "reports" && page != "reports" {
            u.report_entries = Vec::new();
            u.report_request += 1;
            html("report-entries", "");
        }
        u.page = page.into();
    });
    each(".page", |e| {
        class(&e, "hidden", e.id() != format!("{page}-page"))
    });
    each(".nav-item", |e| {
        let active = e.get_attribute("data-page").as_deref() == Some(page);
        class(&e, "selected", active);
        let _ = e.set_attribute("aria-current", if active { "page" } else { "false" });
    });
    if page == "reports" {
        request_report(true);
    } else if page == "settings" {
        settings::open();
    }
}
fn open_entry(entry: Option<Entry>) {
    let description = entry.as_ref().map(|e| e.description.as_str()).unwrap_or("");
    UI.with_borrow_mut(|u| {
        u.entry = entry.as_ref().map(|e| e.id);
        u.entry_description = description.to_owned();
    });
    text(
        "entry-dialog-title",
        if entry.is_some() {
            "Edit time entry"
        } else {
            "Add time manually"
        },
    );
    set_val("entry-description", description);
    let id = entry.as_ref().and_then(|e| e.project_id);
    UI.with_borrow(|u| set_project_options("entry-project", &u.state, id, "No project", false));
    let now = Date::new_0();
    set_val(
        "entry-start",
        &local_input(
            &entry
                .as_ref()
                .map(|e| date(&e.start_utc))
                .unwrap_or_else(|| Date::new(&JsValue::from_f64(now.get_time() - 3600000.0))),
        ),
    );
    set_val(
        "entry-end",
        &entry
            .as_ref()
            .map(|e| {
                e.end_utc
                    .as_deref()
                    .map(|s| local_input(&date(s)))
                    .unwrap_or_default()
            })
            .unwrap_or_else(|| local_input(&now)),
    );
    set_val("entry-duration", "");
    el("entry-end")
        .unchecked_ref::<HtmlInputElement>()
        .set_required(entry.as_ref().is_none_or(|e| e.end_utc.is_some()));
    class(&el("delete-entry"), "hidden", entry.is_none());
    disabled("entry-save", false);
    text("entry-error", "");
    dialog("entry-dialog", true);
    keep_entry_dialog_on_screen();
    voice::prepare(voice::Form::Entry);
}

fn start_from_duration(minutes: &str, end: &Date) -> Option<Date> {
    let minutes = minutes.parse::<f64>().ok()?;
    if minutes < 1.0 || minutes.fract() != 0.0 {
        return None;
    }
    let start = Date::new(&JsValue::from_f64(end.get_time() - minutes * 60_000.0));
    (1..=9999).contains(&start.get_full_year()).then_some(start)
}

fn update_entry_start() {
    let end = date(&val("entry-end"));
    if let Some(start) = start_from_duration(&val("entry-duration"), &end) {
        set_val("entry-start", &local_input(&start));
    }
}

async fn close_manual_entry_window() -> Result<(), String> {
    api("/api/window/manual-entry/close", "POST", Some(json!({})))
        .await
        .map(|_| ())
}

fn cancel_entry_form() {
    if el("entry-save")
        .unchecked_ref::<HtmlButtonElement>()
        .disabled()
    {
        return;
    }
    spawn_local(async {
        let result = async {
            voice::cancel_entry().await?;
            if UI.with_borrow(|u| u.manual_entry_window) {
                return close_manual_entry_window().await;
            }
            dialog("entry-dialog", false);
            Ok(())
        }
        .await;
        if let Err(error) = result {
            text("entry-error", &error);
        }
    });
}

async fn save_entry_form() -> Result<(), String> {
    let editing = UI.with_borrow(|u| u.entry);
    let end_value = val("entry-end");
    let end = (!end_value.is_empty()).then(|| date(&end_value));
    let minutes = val("entry-duration");
    let start = if minutes.is_empty() {
        date(&val("entry-start"))
    } else {
        end.as_ref()
            .and_then(|end| start_from_duration(&minutes, end))
            .ok_or("Enter a valid duration and end time")?
    };
    if start.get_time().is_nan()
        || (editing.is_none() && end.is_none())
        || end
            .as_ref()
            .is_some_and(|d| d.get_time().is_nan() || d.get_time() <= start.get_time())
    {
        return Err("Choose valid start and end times".to_owned());
    }
    let description = val("entry-description");
    let mut payload = json!({
        "project_id":pid("entry-project"),
        "start":String::from(start.to_iso_string()),
        "end":end.map(|d| String::from(d.to_iso_string()))
    });
    if editing.is_none() || UI.with_borrow(|u| u.entry_description != description) {
        payload["description"] = json!(description);
    }
    if editing.is_some() && !minutes.is_empty() {
        payload["replace_duration"] = json!(true);
    }
    if let Some(id) = voice::clip_for_save(voice::Form::Entry).await? {
        payload["voice_id"] = json!(id);
    }
    if UI.with_borrow(|u| u.manual_entry_window) {
        api("/api/entries", "POST", Some(payload)).await?;
        if let Err(error) = close_manual_entry_window().await {
            text("entry-error", &format!("Time entry saved. {error}"));
        }
        return Ok(());
    }

    let path = editing
        .map(|id| format!("/api/entries/{id}"))
        .unwrap_or_else(|| "/api/entries".into());
    save(
        &path,
        if editing.is_some() { "PUT" } else { "POST" },
        payload,
    )
    .await?;
    UI.with_borrow(|u| {
        if let Some(entry) = u.running.as_ref().filter(|entry| Some(entry.id) == editing) {
            set_val("timer-description", &entry.description);
            set_project_options(
                "timer-project",
                &u.state,
                entry.project_id,
                "＋ Project",
                false,
            );
        }
    });
    dialog("entry-dialog", false);
    toast("Time entry saved");
    Ok(())
}

fn submit_entry_form() {
    if el("entry-save")
        .unchecked_ref::<HtmlButtonElement>()
        .disabled()
    {
        return;
    }
    voice::set_saving(voice::Form::Entry, true);
    text("entry-error", "");
    spawn_local(async {
        if let Err(error) = save_entry_form().await {
            text("entry-error", &error);
            voice::set_saving(voice::Form::Entry, false);
        }
    });
}

fn position_entry_dialog(left: f64, top: f64) {
    let dialog = el("entry-dialog");
    let rect = dialog.get_bounding_client_rect();
    let width = win().inner_width().unwrap().as_f64().unwrap();
    let height = win().inner_height().unwrap().as_f64().unwrap();
    let style = dialog.unchecked_ref::<web_sys::HtmlElement>().style();
    let left = left.clamp(0.0, (width - rect.width()).max(0.0));
    let top = top.clamp(0.0, (height - rect.height()).max(0.0));
    let _ = style.set_property("left", &format!("{left}px"));
    let _ = style.set_property("top", &format!("{top}px"));
    class(&dialog, "moved", true);
}

fn keep_entry_dialog_on_screen() {
    let dialog = el("entry-dialog");
    if dialog.unchecked_ref::<HtmlDialogElement>().open() && dialog.class_list().contains("moved") {
        let rect = dialog.get_bounding_client_rect();
        position_entry_dialog(rect.left(), rect.top());
    }
}

fn drag_entry_dialog(event: Event) {
    let event = event.unchecked_into::<PointerEvent>();
    if event.type_() == "pointerdown" {
        if !event.is_primary()
            || event.button() != 0
            || event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .and_then(|target| target.closest("button").ok().flatten())
                .is_some()
        {
            return;
        }
        let rect = el("entry-dialog").get_bounding_client_rect();
        UI.with_borrow_mut(|u| {
            u.entry_drag = Some(EntryDrag {
                pointer_id: event.pointer_id(),
                offset_x: f64::from(event.client_x()) - rect.left(),
                offset_y: f64::from(event.client_y()) - rect.top(),
            });
        });
        let _ = el("entry-drag-handle").set_pointer_capture(event.pointer_id());
        event.prevent_default();
    } else if event.type_() == "lostpointercapture" {
        UI.with_borrow_mut(|u| u.entry_drag = None);
    } else {
        UI.with_borrow(|u| {
            if let Some(drag) = u
                .entry_drag
                .as_ref()
                .filter(|d| d.pointer_id == event.pointer_id())
            {
                position_entry_dialog(
                    f64::from(event.client_x()) - drag.offset_x,
                    f64::from(event.client_y()) - drag.offset_y,
                );
            }
        });
    }
}
fn open_project(p: Option<Project>) {
    UI.with_borrow_mut(|u| u.project = p.as_ref().map(|p| p.id));
    text(
        "project-dialog-title",
        if p.is_some() {
            "Edit project"
        } else {
            "New project"
        },
    );
    set_val(
        "project-name",
        p.as_ref().map(|p| p.name.as_str()).unwrap_or(""),
    );
    set_val(
        "project-client",
        p.as_ref().map(|p| p.client.as_str()).unwrap_or(""),
    );
    set_val(
        "project-color",
        p.as_ref().map(|p| p.color.as_str()).unwrap_or("#344b5c"),
    );
    set_checked(
        "project-archived",
        p.as_ref().is_some_and(|p| p.archived != 0),
    );
    class(&el("archive-label"), "hidden", p.is_none());
    text("project-error", "");
    dialog("project-dialog", true);
}
fn set_range(kind: &str) {
    let now = Date::new_0();
    let start = if kind == "week" {
        Date::new_with_year_month_day_hr(
            now.get_full_year(),
            now.get_month() as i32,
            now.get_date() as i32 - ((now.get_day() + 6) % 7) as i32,
            12,
        )
    } else {
        date(&format!(
            "{:04}-{:02}-01T12:00:00",
            now.get_full_year(),
            now.get_month() + 1
        ))
    };
    set_val("report-from", &local_key(&start));
    set_val("report-to", &local_key(&now));
    if UI.with_borrow(|u| u.page == "reports") {
        request_report(true);
    }
}
fn export_csv() -> Result<(), JsValue> {
    let csv = UI.with_borrow(|u| {
        let mut rows = vec![vec![
            "Description".into(),
            "Project".into(),
            "Start".into(),
            "End".into(),
            "Duration (hours)".into(),
        ]];
        for e in &u.report_entries {
            rows.push(vec![
                e.description.clone(),
                project(&u.state, e.project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
                local_input(&date(&e.start_utc)),
                e.end_utc
                    .as_deref()
                    .map(|s| local_input(&date(s)))
                    .unwrap_or_else(|| {
                        if e.paused_utc.is_some() {
                            "Paused"
                        } else {
                            "Running"
                        }
                        .into()
                    }),
                format!("{:.3}", seconds(e) as f64 / 3600.0),
            ]);
        }
        format!(
            "\u{feff}{}",
            rows.iter()
                .map(|r| r.iter().map(|v| csv_cell(v)).collect::<Vec<_>>().join(","))
                .collect::<Vec<_>>()
                .join("\r\n")
        )
    });
    let parts = Array::new();
    parts.push(&JsValue::from_str(&csv));
    let props = web_sys::BlobPropertyBag::new();
    props.set_type("text/csv;charset=utf-8");
    let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &props)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)?;
    let a = doc().create_element("a")?.dyn_into::<HtmlAnchorElement>()?;
    a.set_href(&url);
    a.set_download(&format!(
        "ClockR-{}-to-{}.csv",
        val("report-from"),
        val("report-to")
    ));
    a.click();
    spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(1000).await;
        let _ = web_sys::Url::revoke_object_url(&url);
    });
    Ok(())
}
fn window_mode() {
    let compact = win()
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(400.0)
        <= 600.0;
    let label = if compact {
        "Expand window"
    } else {
        "Compact window"
    };
    let b = el("window-mode");
    let _ = b.set_attribute("title", label);
    let _ = b.set_attribute("aria-label", label);
    let _ = b.set_attribute("data-mode", if compact { "compact" } else { "expanded" });
    if compact && UI.with_borrow(|u| u.page == "settings") {
        navigate("tracker");
    }
}
fn listen(target: &web_sys::EventTarget, name: &str, f: impl FnMut(Event) + 'static) {
    let c = Closure::<dyn FnMut(Event)>::new(f);
    target
        .add_event_listener_with_callback(name, c.as_ref().unchecked_ref())
        .unwrap();
    c.forget();
}
fn task(f: impl std::future::Future<Output = Result<(), String>> + 'static) {
    spawn_local(async move {
        if let Err(e) = f.await {
            toast(&e);
        }
    });
}
async fn running_details() -> Result<(), String> {
    let id = UI.with_borrow(|u| {
        u.running
            .as_ref()
            .filter(|entry| {
                entry.pending_stop_utc.is_none()
                    && u.state.active_auto_entry != Some(entry.id)
                    && work_queue::active(&u.state).is_none()
            })
            .map(|e| e.id)
    });
    if let Some(id) = id.filter(|_| {
        !el("timer-button")
            .unchecked_ref::<HtmlButtonElement>()
            .disabled()
    }) {
        let result = api(&format!("/api/entries/{id}"), "PUT", Some(timer_details())).await;
        if !el("timer-button")
            .unchecked_ref::<HtmlButtonElement>()
            .disabled()
        {
            result?;
        }
    }
    Ok(())
}

fn timer_details() -> Value {
    json!({"description":val("timer-description"),"project_id":pid("timer-project")})
}

fn open_finish_timer() {
    if el("finish-dialog")
        .unchecked_ref::<HtmlDialogElement>()
        .open()
    {
        return;
    }
    UI.with_borrow_mut(|u| {
        let Some(entry) = u
            .running
            .as_ref()
            .filter(|entry| entry.pending_stop_utc.is_some())
        else {
            return;
        };
        u.finish = Some(entry.id);
        set_val("finish-description", &entry.description);
        set_project_options(
            "finish-project",
            &u.state,
            entry.project_id,
            "Choose a project",
            true,
        );
        let project_available = u
            .state
            .projects
            .iter()
            .any(|p| p.archived == 0 || Some(p.id) == entry.project_id);
        text(
            "finish-error",
            if project_available {
                ""
            } else {
                "Create a project on the Projects page first."
            },
        );
        show_finish_delete_confirmation(false);
        dialog("finish-dialog", true);
    });
    if el("finish-dialog")
        .unchecked_ref::<HtmlDialogElement>()
        .open()
    {
        voice::prepare(voice::Form::Finish);
    }
}

fn show_finish_delete_confirmation(show: bool) {
    class(&el("finish-form"), "hidden", show);
    class(&el("finish-delete-form"), "hidden", !show);
    let dialog = el("finish-dialog");
    let title = if show {
        "finish-delete-title"
    } else {
        "finish-dialog-title"
    };
    let _ = dialog.set_attribute("aria-labelledby", title);
    if dialog.unchecked_ref::<HtmlDialogElement>().open() {
        let button = if show {
            "finish-delete-cancel"
        } else {
            "finish-delete"
        };
        let _ = el(button).unchecked_ref::<HtmlElement>().focus();
    }
}

fn close_finish_form() {
    if !el("finish-save")
        .unchecked_ref::<HtmlButtonElement>()
        .disabled()
    {
        if el("finish-form").class_list().contains("hidden") {
            show_finish_delete_confirmation(false);
        } else {
            voice::leave(voice::Form::Finish);
            dialog("finish-dialog", false);
        }
    }
}

fn timer_clicked() {
    let (running, automatic, scheduled) = UI.with_borrow(|u| {
        (
            u.running.clone(),
            u.state.active_auto_entry.is_some(),
            work_queue::active(&u.state).is_some(),
        )
    });
    if running
        .as_ref()
        .is_some_and(|entry| entry.pending_stop_utc.is_some())
    {
        open_finish_timer();
        return;
    }
    let mut details = timer_details();
    UI.with_borrow_mut(|u| u.edit += 1);
    disable_timer_buttons(true);
    task(async move {
        let path = if let Some(entry) = &running {
            details["id"] = json!(entry.id);
            if automatic {
                "/api/auto-tracking/stop"
            } else if scheduled {
                "/api/work-queue/stop"
            } else {
                "/api/timer/prepare-stop"
            }
        } else {
            "/api/timer/start"
        };
        let result = save(path, "POST", details).await;
        disable_timer_buttons(false);
        if result.is_err() {
            let _ = refresh().await;
        } else if running.is_some() && !automatic && !scheduled {
            open_finish_timer();
        }
        result
    });
}

fn disable_timer_buttons(disable: bool) {
    disabled("timer-button", disable);
    disabled("timer-pause", disable);
}

fn toggle_timer_pause() {
    let running = UI.with_borrow(|u| {
        u.running
            .as_ref()
            .filter(|entry| {
                entry.pending_stop_utc.is_none() && u.state.active_auto_entry != Some(entry.id)
            })
            .map(|entry| (entry.id, entry.paused_utc.is_some()))
    });
    let Some((id, paused)) = running else { return };
    let path = if paused {
        "/api/timer/resume"
    } else {
        "/api/timer/pause"
    };
    disable_timer_buttons(true);
    task(async move {
        let result = save(path, "POST", json!({"id": id})).await;
        disable_timer_buttons(false);
        if result.is_err() {
            let _ = refresh().await;
        }
        result
    });
}

fn submit_finished_timer() {
    if el("finish-save")
        .unchecked_ref::<HtmlButtonElement>()
        .disabled()
    {
        return;
    }
    let id = UI.with_borrow(|u| u.finish);
    let description = val("finish-description");
    let project_id = pid("finish-project");
    voice::set_saving(voice::Form::Finish, true);
    task(async move {
        let result = async {
            let voice_id = voice::clip_for_save(voice::Form::Finish).await?;
            api(
                "/api/timer/stop",
                "POST",
                Some(json!({
                    "id":id, "description":description, "project_id":project_id, "voice_id":voice_id
                })),
            )
            .await
        }
        .await;
        voice::set_saving(voice::Form::Finish, false);
        if let Err(error) = result {
            text("finish-error", &error);
            return Ok(());
        }
        dialog("finish-dialog", false);
        set_val("timer-description", &description);
        set_val("timer-project", project_id.as_str().unwrap_or_default());
        refresh().await
    });
}

fn delete_finished_timer() {
    let Some(id) = UI.with_borrow(|u| u.finish) else {
        return;
    };
    if el("finish-save")
        .unchecked_ref::<HtmlButtonElement>()
        .disabled()
    {
        return;
    }
    text("finish-delete-error", "");
    voice::set_saving(voice::Form::Finish, true);
    task(async move {
        let result = async {
            voice::discard_finish().await?;
            api(&format!("/api/entries/{id}"), "DELETE", Some(json!({}))).await
        }
        .await;
        voice::set_saving(voice::Form::Finish, false);
        if let Err(error) = result {
            text("finish-delete-error", &error);
            let _ = el("finish-delete-confirm")
                .unchecked_ref::<HtmlElement>()
                .focus();
            return Ok(());
        }
        dialog("finish-dialog", false);
        refresh().await?;
        toast("Time entry deleted");
        Ok(())
    });
}

fn click(event: Event) {
    let Some(target) = event.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
        return;
    };
    let Some(button) = target.closest("button,a").ok().flatten() else {
        return;
    };
    if let Some(page) = button.get_attribute("data-page") {
        navigate(&page);
        return;
    }
    if button.class_list().contains("close-dialog") {
        if let Ok(Some(d)) = button.closest("dialog") {
            if d.id() == "entry-dialog" {
                cancel_entry_form();
            } else if d.id() == "finish-dialog" {
                close_finish_form();
            } else {
                d.unchecked_ref::<HtmlDialogElement>().close();
            }
        }
        return;
    }
    let id = button.id();
    match id.as_str() {
        "timer-button" => timer_clicked(),
        "timer-pause" => toggle_timer_pause(),
        "schedule-button" | "compact-schedule" => work_queue::open(),
        "start-work-queue" => work_queue::start(),
        "finish-delete" => {
            text("finish-delete-error", "");
            show_finish_delete_confirmation(true);
        }
        "load-older-entries" => task(load_older_entries()),
        "entry-mic" => voice::toggle(voice::Form::Entry),
        "finish-mic" => voice::toggle(voice::Form::Finish),
        "entry-voice-discard" => voice::discard(voice::Form::Entry),
        "finish-voice-discard" => voice::discard(voice::Form::Finish),
        "manual-button" | "compact-manual" if UI.with_borrow(|u| u.desktop) => task(async {
            api("/api/window/manual-entry/open", "POST", Some(json!({})))
                .await
                .map(|_| ())
        }),
        "manual-button" | "compact-manual" => open_entry(None),
        "new-project-button" => open_project(None),
        "new-auto-group" => auto_tracking::open_group(None),
        "delete-auto-group" => auto_tracking::delete_group(),
        "this-week" => set_range("week"),
        "this-month" => set_range("month"),
        "export-button" => {
            if export_csv().is_err() {
                toast("Could not export CSV");
            }
        }
        "delete-entry" => {
            let id = UI.with_borrow(|u| u.entry);
            if let Some(id) = id {
                if win()
                    .confirm_with_message("Delete this time entry?")
                    .unwrap_or(false)
                {
                    task(async move {
                        save(&format!("/api/entries/{id}"), "DELETE", json!({})).await?;
                        dialog("entry-dialog", false);
                        toast("Time entry deleted");
                        Ok(())
                    });
                }
            }
        }
        "window-mode" => task(async {
            disabled("window-mode", true);
            let result = api("/api/window/toggle", "POST", Some(json!({}))).await;
            disabled("window-mode", false);
            window_mode();
            result.map(|_| ())
        }),
        "window-close" => task(async {
            let _ = running_details().await;
            api("/api/window/close", "POST", Some(json!({})))
                .await
                .map(|_| ())
        }),
        "window-minimize" => task(async {
            api("/api/window/minimize", "POST", Some(json!({})))
                .await
                .map(|_| ())
        }),
        "browser-link" if UI.with_borrow(|u| u.desktop) => {
            event.prevent_default(); // Wry opens target=_blank in the system browser.
            let _ = win().open_with_url_and_target("/", "_blank");
        }
        _ => {
            if let Some(action) = button.get_attribute("data-action") {
                let id = button
                    .get_attribute("data-id")
                    .and_then(|s| s.parse::<i64>().ok());
                if action == "retry-voice" {
                    if let Some(id) = id {
                        voice::retry(id);
                    }
                } else if action == "remove-work-block" {
                    if let Some(id) = id {
                        work_queue::remove(id);
                    }
                } else if action == "edit-auto-group" {
                    auto_tracking::open_group(id);
                } else if action == "edit-project" {
                    open_project(UI.with_borrow(|u| {
                        u.state.projects.iter().find(|p| Some(p.id) == id).cloned()
                    }));
                } else if let Some(e) =
                    UI.with_borrow(|u| u.state.entries.iter().find(|e| Some(e.id) == id).cloned())
                {
                    if action == "edit-entry" {
                        if UI.with_borrow(|u| u.state.active_auto_entry == Some(e.id)) {
                            toast("Stop auto tracking before editing this entry");
                        } else if UI.with_borrow(|u| {
                            work_queue::active(&u.state).and_then(|block| block.entry_id)
                                == Some(e.id)
                        }) {
                            toast("Stop the work block before editing this entry");
                        } else {
                            open_entry(Some(e));
                        }
                    } else if action == "continue" {
                        if UI.with_borrow(|u| {
                            u.running
                                .as_ref()
                                .is_some_and(|entry| entry.pending_stop_utc.is_some())
                        }) {
                            open_finish_timer();
                            return;
                        }
                        task(async move {
                            save(
                                "/api/timer/start",
                                "POST",
                                json!({"description":e.description,"project_id":e.project_id}),
                            )
                            .await
                        });
                    }
                }
            }
        }
    }
}
fn submit(event: Event) {
    let id = event
        .target()
        .and_then(|t| t.dyn_into::<Element>().ok())
        .map(|e| e.id())
        .unwrap_or_default();
    if id == "finish-form" {
        event.prevent_default();
        submit_finished_timer();
        return;
    }
    if id == "finish-delete-form" {
        event.prevent_default();
        delete_finished_timer();
        return;
    }
    if id == "entry-form" {
        event.prevent_default();
        submit_entry_form();
        return;
    }
    if id == "work-block-form" {
        event.prevent_default();
        work_queue::add();
        return;
    }
    if id == "auto-group-form" {
        event.prevent_default();
        auto_tracking::submit_group();
        return;
    }
    if id == "transcription-form" {
        event.prevent_default();
        settings::save();
        return;
    }
    if id != "project-form" {
        return;
    }
    event.prevent_default();
    spawn_local(async move {
        let editing = UI.with_borrow(|u| u.project);
        let payload = json!({
            "name":val("project-name"),"client":val("project-client"),
            "color":val("project-color"),"archived":checked("project-archived")
        });
        let path = editing
            .map(|id| format!("/api/projects/{id}"))
            .unwrap_or_else(|| "/api/projects".into());
        match save(
            &path,
            if editing.is_some() { "PUT" } else { "POST" },
            payload,
        )
        .await
        {
            Ok(()) => {
                dialog("project-dialog", false);
                toast("Project saved");
            }
            Err(error) => text("project-error", &error),
        }
    });
}
fn flush_resize() {
    let should = UI.with_borrow_mut(|u| {
        if let Some(g) = &mut u.resize {
            if !g.pending && !g.start.is_null() && g.queued {
                g.pending = true;
                return true;
            }
        }
        false
    });
    if !should {
        return;
    }
    spawn_local(async {
        loop {
            let payload = UI.with_borrow_mut(|u| {
                let g = u.resize.as_mut()?;
                if !g.queued {
                    return None;
                }
                g.queued = false;
                Some(json!({"start":g.start,"dx":g.dx,"dy":g.dy,"edge":g.edge}))
            });
            let Some(p) = payload else {
                break;
            };
            if api("/api/window/resize", "POST", Some(p)).await.is_err() {
                toast("Could not resize the window");
                break;
            }
        }
        UI.with_borrow_mut(|u| {
            if let Some(g) = &mut u.resize {
                g.pending = false;
                if g.finished {
                    u.resize = None;
                }
            }
        });
    });
}
fn pointer(event: Event) {
    let Ok(p) = event.clone().dyn_into::<PointerEvent>() else {
        return;
    };
    let target = p.target().and_then(|t| t.dyn_into::<Element>().ok());
    if event.type_() == "pointerdown" {
        if p.button() != 0 || !UI.with_borrow(|u| u.desktop) {
            return;
        }
        let Some(target) = target else {
            return;
        };
        if target.class_list().contains("window-drag") {
            event.prevent_default();
            task(async {
                api("/api/window/drag", "POST", Some(json!({})))
                    .await
                    .map(|_| ())
            });
            return;
        }
        if !target.class_list().contains("window-edge") {
            return;
        }
        event.prevent_default();
        let _ = target.set_pointer_capture(p.pointer_id());
        let g = Gesture {
            id: p.pointer_id(),
            x: p.screen_x(),
            y: p.screen_y(),
            scale: win().device_pixel_ratio(),
            edge: target.get_attribute("data-edge").unwrap_or_default(),
            start: Value::Null,
            dx: 0,
            dy: 0,
            pending: false,
            queued: false,
            finished: false,
        };
        let id = g.id;
        UI.with_borrow_mut(|u| u.resize = Some(g));
        task(async move {
            let data = api("/api/window", "GET", None).await?;
            UI.with_borrow_mut(|u| {
                if let Some(g) = &mut u.resize {
                    if g.id == id {
                        g.start = data["bounds"].clone();
                    }
                }
            });
            flush_resize();
            Ok(())
        });
    } else {
        let kind = event.type_();
        let mut active = false;
        UI.with_borrow_mut(|u| {
            if let Some(g) = &mut u.resize {
                if g.id == p.pointer_id() {
                    g.dx = ((p.screen_x() - g.x) as f64 * g.scale).round() as i32;
                    g.dy = ((p.screen_y() - g.y) as f64 * g.scale).round() as i32;
                    g.queued = true;
                    g.finished = kind == "pointerup" || kind == "pointercancel";
                    active = true;
                }
            }
        });
        if active {
            flush_resize();
            if kind == "pointerup" {
                if let Some(t) = target {
                    let _ = t.release_pointer_capture(p.pointer_id());
                }
            }
        }
    }
}

#[wasm_bindgen(start)]
pub fn start() {
    listen(doc().as_ref(), "click", click);
    listen(doc().as_ref(), "submit", submit);
    for id in ["entry-duration", "entry-end"] {
        listen(el(id).as_ref(), "input", |_| update_entry_start());
    }
    listen(el("entry-start").as_ref(), "input", |_| {
        set_val("entry-duration", "");
    });
    voice::bind();
    listen(el("entry-dialog").as_ref(), "cancel", |event| {
        event.prevent_default();
        cancel_entry_form();
    });
    listen(el("finish-dialog").as_ref(), "cancel", |event| {
        event.prevent_default();
        close_finish_form();
    });
    // Wry provides window.ipc only in the native WebView.
    let desktop = js_sys::Reflect::has(win().as_ref(), &JsValue::from_str("ipc")).unwrap_or(false);
    if desktop && win().location().search().as_deref() == Ok("?manual-entry") {
        UI.with_borrow_mut(|u| u.manual_entry_window = true);
        class(doc().body().unwrap().as_ref(), "manual-entry-window", true);
        task(async {
            let data = api("/api/tracker", "GET", None).await?;
            let snapshot: TrackerState = serde_json::from_value(data).map_err(|e| e.to_string())?;
            UI.with_borrow_mut(|u| u.state = snapshot.state);
            open_entry(None);
            voice::watch();
            Ok(())
        });
        return;
    }

    UI.with_borrow_mut(|u| {
        u.page = "tracker".into();
        u.desktop = desktop;
    });
    listen(doc().as_ref(), "input", |e| {
        let id = e
            .target()
            .and_then(|t| t.dyn_into::<Element>().ok())
            .map(|e| e.id())
            .unwrap_or_default();
        match id.as_str() {
            "project-search" => UI.with_borrow(|u| render_projects(&u.state)),
            "timer-description" => {
                let token = UI.with_borrow_mut(|u| {
                    u.edit += 1;
                    u.edit
                });
                task(async move {
                    gloo_timers::future::TimeoutFuture::new(700).await;
                    if UI.with_borrow(|u| u.edit) == token {
                        running_details().await?;
                    }
                    Ok(())
                });
            }
            _ => {}
        }
    });
    listen(doc().as_ref(), "change", |e| {
        let id = e
            .target()
            .and_then(|t| t.dyn_into::<Element>().ok())
            .map(|e| e.id())
            .unwrap_or_default();
        match id.as_str() {
            "timer-project" => task(running_details()),
            "show-archived" => UI.with_borrow(|u| render_projects(&u.state)),
            "report-from" | "report-to" => request_report(true),
            _ => {}
        }
    });
    for name in ["pointerdown", "pointermove", "pointerup", "pointercancel"] {
        listen(doc().as_ref(), name, pointer);
    }
    for name in ["pointerdown", "pointermove", "lostpointercapture"] {
        listen(el("entry-drag-handle").as_ref(), name, drag_entry_dialog);
    }
    listen(win().as_ref(), "resize", |_| {
        window_mode();
        keep_entry_dialog_on_screen();
    });
    if desktop {
        class(doc().body().unwrap().as_ref(), "desktop", true);
        window_mode();
        listen(win().as_ref(), "manual-entry-closed", |_| task(refresh()));
    } else {
        disabled("window-mode", true);
        let _ = el("window-mode").set_attribute("title", "Resize using the desktop app");
    }
    set_range("week");
    task(async {
        refresh().await?;
        open_finish_timer();
        voice::watch();
        work_queue::watch();
        if UI.with_borrow(|u| u.state.auto_tracking_supported) {
            auto_tracking::watch();
        }
        Ok(())
    });
    gloo_timers::callback::Interval::new(1000, || {
        if !doc().hidden()
            && UI.with_borrow(|u| {
                u.running.as_ref().is_some_and(|entry| {
                    entry.pending_stop_utc.is_none() && entry.paused_utc.is_none()
                })
            })
        {
            update_elapsed_timer();
        }
    })
    .forget();
    gloo_timers::callback::Interval::new(60000, update_visible_time_displays).forget();
    listen(doc().as_ref(), "visibilitychange", |_| {
        update_visible_time_displays();
    });
}

fn update_visible_time_displays() {
    if doc().hidden() {
        return;
    }
    update_week_total();
    update_elapsed_timer();
    UI.with_borrow(|u| {
        if u.page == "reports"
            && !el("export-button")
                .unchecked_ref::<HtmlButtonElement>()
                .disabled()
        {
            render_reports(&u.state, &u.report_entries);
        }
    });
}
