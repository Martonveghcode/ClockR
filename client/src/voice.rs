use super::{
    api, checked, class, disabled, doc, el, esc, listen, refresh, set_checked, spawn_local, task,
    text, win, Element, HtmlButtonElement, HtmlDialogElement, JsCast, JsValue, UI,
};
use clockify_model::{VoiceJob, VoiceStatus};
use gloo_timers::future::TimeoutFuture;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy)]
pub(super) enum Form {
    Entry,
    Finish,
}

#[derive(Default)]
struct Capture {
    busy: bool,
    recording: bool,
    automatic: bool,
    generation: u64,
    error: String,
}

thread_local! {
    static CAPTURE: RefCell<[Capture; 2]> = RefCell::default();
    static WATCHING_PENDING: Cell<bool> = const { Cell::new(false) };
}

impl Form {
    fn prefix(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Finish => "finish",
        }
    }

    fn timer(self) -> Option<i64> {
        match self {
            Self::Entry => None,
            Self::Finish => UI.with_borrow(|u| u.finish),
        }
    }

    fn available(self) -> bool {
        UI.with_borrow(|u| {
            u.state.voice_supported
                && match self {
                    Self::Entry => u.entry.is_none(),
                    Self::Finish => u.finish.is_some(),
                }
        })
    }

    fn scope(self) -> String {
        self.timer()
            .map_or_else(|| "manual".into(), |id| format!("timer:{id}"))
    }

    fn id(self, name: &str) -> String {
        format!("{}-{name}", self.prefix())
    }

    fn is_open(self) -> bool {
        el(&self.id("dialog"))
            .unchecked_ref::<HtmlDialogElement>()
            .open()
    }
}

fn render_form(form: Form) {
    let available = form.available();
    let scope = form.scope();
    let job = UI.with_borrow(|u| {
        u.state
            .voice_jobs
            .iter()
            .find(|job| job.scope.as_deref() == Some(&scope))
            .cloned()
    });
    let mic = el(&form.id("mic"));
    let retry = el(&form.id("voice-retry"));
    let status = el(&form.id("voice-status"));
    let discard = el(&form.id("voice-discard"));
    let saving = el(&form.id("save"))
        .unchecked_ref::<HtmlButtonElement>()
        .disabled();
    class(&mic, "hidden", !available);
    class(&el(&form.id("voice-setting")), "hidden", !available);
    set_checked(
        &form.id("voice-auto"),
        UI.with_borrow(|u| u.state.voice_auto_record),
    );
    CAPTURE.with_borrow(|captures| {
        let capture = &captures[form as usize];
        let recording = capture.recording;
        let label = if recording {
            "Stop recording"
        } else if job.is_some() {
            "Replace voice recording"
        } else {
            "Record description"
        };
        let _ = mic.set_attribute("title", label);
        let _ = mic.set_attribute("aria-label", label);
        let _ = mic.set_attribute("aria-pressed", if recording { "true" } else { "false" });
        disabled(&form.id("mic"), capture.busy || saving);
        class(&discard, "hidden", !available || job.is_none() || recording);
        disabled(&form.id("voice-discard"), capture.busy || saving);
        disabled(&form.id("voice-retry"), saving);
        super::el(&form.id("voice-auto"))
            .unchecked_ref::<super::HtmlInputElement>()
            .set_disabled(capture.busy || saving);
        class(
            &retry,
            "hidden",
            !available || recording || job.as_ref().is_none_or(|j| j.error.is_none()),
        );
        let caption = if !available {
            ""
        } else if recording {
            "Recording…"
        } else if !capture.error.is_empty() {
            &capture.error
        } else if let Some(job) = &job {
            match job.status {
                VoiceStatus::Pending => "Transcribing…",
                VoiceStatus::Ready => "Voice description ready",
                VoiceStatus::Failed => "Transcription failed",
            }
        } else {
            ""
        };
        text(&form.id("voice-status"), caption);
    });
    if let Some(job) = job {
        let _ = retry.set_attribute("data-id", &job.id.to_string());
        let _ = status.set_attribute("title", job.error.as_deref().unwrap_or_default());
    } else {
        let _ = retry.remove_attribute("data-id");
        let _ = status.remove_attribute("title");
    }
}

pub(super) fn render() {
    render_form(Form::Entry);
    render_form(Form::Finish);
    watch_pending();
}

pub(super) fn set_saving(form: Form, saving: bool) {
    disabled(&form.id("save"), saving);
    if matches!(form, Form::Finish) {
        disabled("finish-delete", saving);
        disabled("finish-delete-confirm", saving);
        disabled("finish-delete-cancel", saving);
    }
    render_form(form);
}

fn current(form: Form, token: u64) -> bool {
    CAPTURE.with_borrow(|c| c[form as usize].generation == token)
}

fn update(form: Form, data: &Value) -> Result<Option<i64>, String> {
    let scope = form.scope();
    let job: Option<VoiceJob> =
        serde_json::from_value(data["job"].clone()).map_err(|e| e.to_string())?;
    let id = job.as_ref().map(|job| job.id);
    UI.with_borrow_mut(|u| {
        if let Some(enabled) = data["auto_record"].as_bool() {
            u.state.voice_auto_record = enabled;
        }
        u.state
            .voice_jobs
            .retain(|job| job.scope.as_deref() != Some(&scope));
        u.state.voice_jobs.extend(job);
        u.state.voice_jobs.sort_by_key(|job| job.id);
    });
    CAPTURE.with_borrow_mut(|c| {
        c[form as usize].recording = data["recording"] == true;
        c[form as usize].automatic = data["automatic"] == true;
        if let Some(message) = data["setup_message"].as_str() {
            c[form as usize].error = message.to_owned();
        }
    });
    render_form(form);
    watch_pending();
    Ok(id)
}

pub(super) fn prepare(form: Form) {
    CAPTURE.with_borrow_mut(|c| {
        let capture = &mut c[form as usize];
        capture.generation += 1;
        capture.recording = false;
        capture.automatic = false;
        capture.busy = false;
        capture.error.clear();
    });
    render_form(form);
    perform(form, "open", None);
}

fn perform(form: Form, action: &'static str, enabled: Option<bool>) {
    if !form.available() {
        return;
    }
    let Some(token) = CAPTURE.with_borrow_mut(|c| {
        let capture = &mut c[form as usize];
        if capture.busy {
            return None;
        }
        capture.busy = true;
        capture.error.clear();
        capture.generation += 1;
        Some(capture.generation)
    }) else {
        return;
    };
    let timer = form.timer();
    if let Some(enabled) = enabled {
        UI.with_borrow_mut(|u| u.state.voice_auto_record = enabled);
    }
    render_form(form);
    spawn_local(async move {
        let result = api(
            &format!("/api/voice/{action}"),
            "POST",
            Some(json!({"timer": timer, "enabled": enabled})),
        )
        .await;
        if !current(form, token) {
            return;
        }
        CAPTURE.with_borrow_mut(|c| c[form as usize].busy = false);
        match result {
            Ok(data) => {
                let _ = update(form, &data);
                stop_at_limit(form, token, &data).await;
            }
            Err(error) => {
                CAPTURE.with_borrow_mut(|c| {
                    let capture = &mut c[form as usize];
                    capture.recording = false;
                    capture.error = error;
                });
                render_form(form);
            }
        }
    });
}

async fn stop_at_limit(form: Form, token: u64, data: &Value) {
    if data["recording"] == true && data["automatic"] != true {
        TimeoutFuture::new(10_000).await;
        if current(form, token) {
            perform(form, "stop", None);
        }
    }
}

pub(super) fn toggle(form: Form) {
    let recording = CAPTURE.with_borrow(|c| c[form as usize].recording);
    perform(form, if recording { "stop" } else { "start" }, None);
}

pub(super) fn discard(form: Form) {
    perform(form, "discard", None);
}

async fn wait_for_capture(form: Form) -> bool {
    if !form.available() {
        return false;
    }
    while CAPTURE.with_borrow(|c| c[form as usize].busy) {
        TimeoutFuture::new(15).await;
    }
    true
}

pub(super) async fn cancel_entry() -> Result<(), String> {
    if wait_for_capture(Form::Entry).await {
        let data = api("/api/voice/discard", "POST", Some(json!({}))).await?;
        update(Form::Entry, &data)?;
    }
    Ok(())
}

pub(super) async fn discard_finish() -> Result<(), String> {
    let form = Form::Finish;
    if wait_for_capture(form).await {
        let data = api(
            "/api/voice/discard",
            "POST",
            Some(json!({"timer": form.timer()})),
        )
        .await?;
        update(form, &data)?;
    }
    Ok(())
}

pub(super) async fn clip_for_save(form: Form) -> Result<Option<i64>, String> {
    if !wait_for_capture(form).await {
        return Ok(None);
    }
    let timer = form.timer();
    let data = api("/api/voice/stop", "POST", Some(json!({"timer": timer}))).await?;
    update(form, &data)
}

pub(super) fn leave(form: Form) {
    let token = CAPTURE.with_borrow(|c| c[form as usize].generation);
    task(async move {
        if wait_for_capture(form).await && current(form, token) {
            perform(form, "stop", None);
        }
        Ok(())
    });
}

pub(super) fn bind() {
    listen(doc().as_ref(), "change", |event| {
        let id = event
            .target()
            .and_then(|target| target.dyn_into::<Element>().ok())
            .map(|element| element.id())
            .unwrap_or_default();
        let form = match id.as_str() {
            "entry-voice-auto" => Form::Entry,
            "finish-voice-auto" => Form::Finish,
            _ => return,
        };
        perform(form, "auto-record", Some(checked(&id)));
    });
    listen(win().as_ref(), "pagehide", |_| {
        for form in [Form::Entry, Form::Finish] {
            let active = CAPTURE.with_borrow(|c| {
                let capture = &c[form as usize];
                capture.recording || capture.busy
            });
            if active {
                send_stop_on_unload(form);
            }
        }
    });
}

fn send_stop_on_unload(form: Form) {
    let Ok(headers) = web_sys::Headers::new() else {
        return;
    };
    let _ = headers.set("Content-Type", "application/json");
    let _ = headers.set("X-Clockify-Local", "1");
    let request = web_sys::RequestInit::new();
    request.set_method("POST");
    request.set_headers(headers.as_ref());
    request.set_body(&JsValue::from_str(
        &json!({"timer": form.timer()}).to_string(),
    ));
    let _ = js_sys::Reflect::set(
        request.as_ref(),
        &JsValue::from_str("keepalive"),
        &JsValue::TRUE,
    );
    let _ = win().fetch_with_str_and_init("/api/voice/stop", &request);
}

async fn keep_alive(form: Form) -> Result<(), String> {
    let token = CAPTURE.with_borrow(|c| {
        let capture = &c[form as usize];
        (capture.recording && capture.automatic && !capture.busy).then_some(capture.generation)
    });
    if let Some(token) = token.filter(|_| form.is_open()) {
        let data = api(
            "/api/voice/alive",
            "POST",
            Some(json!({"timer": form.timer()})),
        )
        .await?;
        if current(form, token) && data["recording"] != true {
            update(form, &data)?;
        }
    }
    Ok(())
}

pub(super) fn retry(id: i64) {
    task(async move {
        api("/api/voice/retry", "POST", Some(json!({"id": id}))).await?;
        poll().await?;
        watch_pending();
        Ok(())
    });
}

pub(super) fn entry_status(job: &VoiceJob) -> String {
    if let Some(error) = &job.error {
        format!(
            "<span class=\"entry-voice-status\" title=\"{}\">Transcription failed <button type=\"button\" class=\"voice-retry\" data-action=\"retry-voice\" data-id=\"{}\">Retry</button></span>",
            esc(error), job.id
        )
    } else {
        "<span class=\"entry-voice-status\">Transcribing…</span>".to_owned()
    }
}

async fn poll() -> Result<(), String> {
    let jobs: Vec<VoiceJob> = serde_json::from_value(api("/api/voice/jobs", "GET", None).await?)
        .map_err(|e| e.to_string())?;
    if UI.with_borrow(|u| u.state.voice_jobs != jobs) {
        if UI.with_borrow(|u| u.manual_entry_window) {
            UI.with_borrow_mut(|u| u.state.voice_jobs = jobs);
            render_form(Form::Entry);
        } else {
            refresh().await?;
        }
    }
    Ok(())
}

fn has_pending_jobs() -> bool {
    UI.with_borrow(|u| {
        u.state
            .voice_jobs
            .iter()
            .any(|job| job.status == VoiceStatus::Pending)
    })
}

fn watch_pending() {
    if has_pending_jobs() && !WATCHING_PENDING.replace(true) {
        spawn_local(async {
            while has_pending_jobs() {
                TimeoutFuture::new(850).await;
                if has_pending_jobs() {
                    let _ = poll().await;
                }
            }
            WATCHING_PENDING.set(false);
        });
    }
}

pub(super) fn watch() {
    if UI.with_borrow(|u| u.state.voice_supported) {
        watch_pending();
        spawn_local(async {
            loop {
                TimeoutFuture::new(10_000).await;
                // Discover jobs queued by another window or a recording lease expiring.
                if !WATCHING_PENDING.get() {
                    let _ = poll().await;
                    watch_pending();
                }
            }
        });
        spawn_local(async {
            loop {
                TimeoutFuture::new(5000).await;
                for form in [Form::Entry, Form::Finish] {
                    let _ = keep_alive(form).await;
                }
            }
        });
    }
}
