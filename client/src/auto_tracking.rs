use super::*;
use std::fmt::Write;
use web_sys::HtmlTextAreaElement;

const GROUPS: &str = "/api/auto-tracking/groups";

pub(super) fn render(state: &State) {
    disabled("new-auto-group", !state.auto_tracking_supported);
    if !state.auto_tracking_supported {
        text(
            "auto-tracking-help",
            "Auto tracking for apps and Opera GX websites requires Windows.",
        );
        return;
    }
    let mut rows = String::new();
    for group in &state.auto_tracking_groups {
        let project_name = project(state, Some(group.project_id))
            .map(|p| {
                if p.archived != 0 {
                    format!("{} (archived)", p.name)
                } else {
                    p.name.clone()
                }
            })
            .unwrap_or_default();
        let _ = write!(
            rows,
            "<div class=\"auto-group-row\"><div><strong>{}</strong><p>{}</p>",
            esc(&group.name),
            esc(&project_name),
        );
        for (label, rules) in [
            ("Apps", &group.executables),
            ("Opera GX", &group.website_prefixes),
        ] {
            if !rules.is_empty() {
                let _ = write!(rows, "<p>{}: {}</p>", label, esc(&rules.join(", ")));
            }
        }
        let _ = write!(rows,
            "</div><button type=\"button\" class=\"secondary\" data-action=\"edit-auto-group\" data-id=\"{}\" aria-label=\"Edit {}\">Edit</button></div>",
            group.id, esc(&group.name),
        );
    }
    html(
        "auto-groups",
        if rows.is_empty() {
            "<div class=\"empty\">Add a group to track apps or Opera GX websites under a project.</div>"
        } else {
            &rows
        },
    );
}

pub(super) fn open_group(id: Option<i64>) {
    UI.with_borrow_mut(|ui| {
        ui.auto_group = id;
        let group = ui
            .state
            .auto_tracking_groups
            .iter()
            .find(|group| Some(group.id) == id);
        text(
            "auto-group-title",
            if group.is_some() {
                "Edit group"
            } else {
                "Add group"
            },
        );
        set_val(
            "auto-group-name",
            group.map(|g| g.name.as_str()).unwrap_or_default(),
        );
        set_project_options(
            "auto-group-project",
            &ui.state,
            group.map(|g| g.project_id),
            "Choose a project",
            true,
        );
        el("auto-group-executables")
            .unchecked_ref::<HtmlTextAreaElement>()
            .set_value(&group.map(|g| g.executables.join("\n")).unwrap_or_default());
        el("auto-group-websites")
            .unchecked_ref::<HtmlTextAreaElement>()
            .set_value(
                &group
                    .map(|g| g.website_prefixes.join("\n"))
                    .unwrap_or_default(),
            );
        class(&el("delete-auto-group"), "hidden", group.is_none());
        text("auto-group-error", "");
        dialog("auto-group-dialog", true);
    });
}

fn change_group(path: String, method: &'static str, payload: Value) {
    if el("save-auto-group")
        .unchecked_ref::<HtmlButtonElement>()
        .disabled()
    {
        return;
    }
    disabled("save-auto-group", true);
    disabled("delete-auto-group", true);
    text("auto-group-error", "");
    spawn_local(async move {
        let result = save(&path, method, payload).await;
        disabled("save-auto-group", false);
        disabled("delete-auto-group", false);
        match result {
            Ok(()) => dialog("auto-group-dialog", false),
            Err(error) => text("auto-group-error", &error),
        }
    });
}

pub(super) fn submit_group() {
    let editing = UI.with_borrow(|ui| ui.auto_group);
    let names = el("auto-group-executables")
        .unchecked_ref::<HtmlTextAreaElement>()
        .value();
    let executables = names
        .split(['\n', ','])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    let websites = el("auto-group-websites")
        .unchecked_ref::<HtmlTextAreaElement>()
        .value();
    let website_prefixes = websites
        .lines()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .collect::<Vec<_>>();
    let payload = json!({
        "name": val("auto-group-name"), "project_id": pid("auto-group-project"),
        "executables": executables, "website_prefixes": website_prefixes,
    });
    if let Some(id) = editing {
        change_group(format!("{GROUPS}/{id}"), "PUT", payload);
    } else {
        change_group(GROUPS.to_owned(), "POST", payload);
    }
}

pub(super) fn delete_group() {
    if let Some(id) = UI.with_borrow(|ui| ui.auto_group) {
        if win()
            .confirm_with_message("Delete this auto-tracking group?")
            .unwrap_or(false)
        {
            change_group(format!("{GROUPS}/{id}"), "DELETE", json!({}));
        }
    }
}

pub(super) fn watch() {
    spawn_local(async {
        loop {
            let delay = UI.with_borrow(|u| {
                if u.state.auto_tracking_groups.is_empty() {
                    10_000
                } else {
                    3_000
                }
            });
            gloo_timers::future::TimeoutFuture::new(delay).await;
            if let Ok(active) = api("/api/auto-tracking/active", "GET", None).await {
                if active != json!(UI.with_borrow(|u| u.state.active_auto_entry)) {
                    let _ = refresh().await;
                }
            }
        }
    });
}
