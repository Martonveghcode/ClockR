use super::*;
use clockify_model::WorkBlock;

const QUEUE: &str = "/api/work-queue";

pub(super) fn active(state: &State) -> Option<&WorkBlock> {
    state
        .work_queue
        .first()
        .filter(|block| block.entry_id.is_some())
}

pub(super) fn render(state: &State, running: Option<&Entry>) {
    let panel = el("work-queue");
    let queued = !state.work_queue.is_empty();
    let active = active(state).is_some();
    class(&panel, "hidden", !queued);
    class(&el("timer-description"), "hidden", queued);
    class(&el("timer-controls"), "hidden", queued && running.is_none());
    class(&el("timer-project"), "queue-project-hidden", active);
    if !queued {
        return;
    }

    let blocked = running.is_some_and(|entry| Some(entry.id) != state.active_auto_entry);
    let start = el("start-work-queue");
    class(&start, "hidden", active);
    disabled("start-work-queue", blocked);
    class(&el("work-queue-waiting"), "hidden", active || !blocked);
    let mut rows = String::new();
    for block in &state.work_queue {
        let name = project(state, Some(block.project_id))
            .map_or("Project", |project| project.name.as_str());
        let status = if block.entry_id.is_some() {
            let paused = running.is_some_and(|entry| entry.paused_utc.is_some());
            if paused {
                "<span>Paused</span>"
            } else {
                "<span>In progress</span>"
            }
            .to_owned()
        } else {
            format!(
                r#"<button type="button" class="icon-button" data-action="remove-work-block" data-id="{}" aria-label="Remove {} from queue" title="Remove from queue">×</button>"#,
                block.id,
                esc(name),
            )
        };
        let _ = write!(
            rows,
            r#"<li><strong>{}</strong><span>{} min</span>{status}</li>"#,
            esc(name),
            block.minutes,
        );
    }
    let list = el("work-queue-items");
    if list.get_attribute("data-rendered").as_deref() != Some(&rows) {
        list.set_inner_html(&rows);
        let _ = list.set_attribute("data-rendered", &rows);
    }
}

pub(super) fn open() {
    UI.with_borrow(|u| {
        let selected = val("work-block-project").parse().ok().or_else(|| {
            let projects = u
                .state
                .projects
                .iter()
                .filter(|project| project.archived == 0);
            let mut ids = projects.map(|project| project.id);
            ids.next().filter(|_| ids.next().is_none())
        });
        let selected = selected
            .filter(|id| project(&u.state, Some(*id)).is_some_and(|project| project.archived == 0));
        set_project_options(
            "work-block-project",
            &u.state,
            selected,
            "Choose a project",
            true,
        );
    });
    text("work-block-error", "");
    dialog("work-block-dialog", true);
}

pub(super) fn add() {
    let payload = json!({
        "minutes": val("work-block-minutes").parse::<u32>().ok(),
        "project_id": pid("work-block-project"),
    });
    disabled("add-work-block", true);
    spawn_local(async move {
        let result = api(QUEUE, "POST", Some(payload)).await;
        disabled("add-work-block", false);
        match result {
            Ok(_) => {
                dialog("work-block-dialog", false);
                task(refresh());
            }
            Err(error) => text("work-block-error", &error),
        }
    });
}

pub(super) fn start() {
    let id = UI.with_borrow(|u| u.state.work_queue.first().map(|block| block.id));
    if let Some(id) = id {
        disabled("start-work-queue", true);
        task(async move {
            let result = api("/api/work-queue/start", "POST", Some(json!({ "id": id }))).await;
            disabled("start-work-queue", false);
            refresh().await?;
            result.map(|_| ())
        });
    }
}

pub(super) fn remove(id: i64) {
    task(save(QUEUE, "DELETE", json!({ "id": id })));
}

pub(super) fn watch() {
    spawn_local(async {
        loop {
            let delay = UI.with_borrow(|u| {
                if u.state.work_queue.is_empty() {
                    5000
                } else {
                    1000
                }
            });
            gloo_timers::future::TimeoutFuture::new(delay).await;
            if doc().hidden() {
                continue;
            }
            if let Ok(value) = api(QUEUE, "GET", None).await {
                if let Ok(blocks) = serde_json::from_value::<Vec<WorkBlock>>(value) {
                    if UI.with_borrow(|u| u.state.work_queue != blocks) {
                        let _ = refresh().await;
                    }
                }
            }
        }
    });
}
