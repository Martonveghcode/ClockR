use anyhow::{bail, Context, Result};
use clockify_model::{TranscriptionProvider, VoiceJob, VoiceStatus};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::path::Path;

#[cfg(windows)]
pub(crate) mod microphone;
#[cfg(windows)]
pub(crate) mod worker;

pub(crate) fn provider(con: &Connection) -> Result<TranscriptionProvider> {
    let config: Option<String> = con
        .query_row(
            "SELECT config FROM transcription_provider WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match config {
        Some(config) => Ok(serde_json::from_str(&config)?),
        None => Ok(TranscriptionProvider::default()),
    }
}

pub(crate) fn save_provider(con: &Connection, payload: Value) -> Result<TranscriptionProvider> {
    let mut provider: TranscriptionProvider =
        serde_json::from_value(payload).context("Invalid transcription settings")?;
    for (field, name) in [
        (&mut provider.ffmpeg_path, "FFmpeg executable"),
        (&mut provider.model_path, "Whisper model"),
    ] {
        *field = field.trim().trim_matches('"').trim().to_owned();
        if !field.is_empty() {
            let path = Path::new(field);
            if !path.is_absolute() || !path.is_file() {
                bail!("Choose the full path to an existing {name} file.");
            }
        }
    }
    if !provider.ffmpeg_path.is_empty()
        && cfg!(windows)
        && !Path::new(&provider.ffmpeg_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        bail!("Choose the FFmpeg .exe file.");
    }
    con.execute(
        "INSERT INTO transcription_provider(id,config) VALUES(1,?)
         ON CONFLICT(id) DO UPDATE SET config=excluded.config",
        [serde_json::to_string(&provider)?],
    )?;
    Ok(provider)
}

pub(crate) fn auto_record(con: &Connection) -> Result<bool> {
    Ok(con
        .query_row(
            "SELECT auto_record FROM voice_settings WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(true))
}

#[cfg(windows)]
pub(crate) fn request(
    con: &Connection,
    microphone: &microphone::Microphone,
    path: &str,
    payload: &Value,
) -> Result<Value> {
    use microphone::Action;
    use serde_json::json;

    if path == "/api/voice/retry" {
        let id = payload["id"].as_i64().context("Invalid voice recording")?;
        let updated = con.execute(
            "UPDATE voice_jobs SET error=NULL WHERE id=? AND audio IS NOT NULL",
            [id],
        )?;
        if updated != 0 {
            microphone.wake_transcription();
        }
        return Ok(json!({"ok":true}));
    }
    let timer = if payload["timer"].is_null() {
        None
    } else {
        Some(payload["timer"].as_i64().context("Invalid timer")?)
    };
    let scope = scope(timer);
    if path == "/api/voice/auto-record" {
        let enabled = payload["enabled"]
            .as_bool()
            .context("Expected a recording preference")?;
        con.execute(
            "INSERT INTO voice_settings(id,auto_record) VALUES(1,?) ON CONFLICT(id) DO UPDATE SET auto_record=excluded.auto_record",
            [enabled],
        )?;
    }
    let auto_record = auto_record(con)?;
    let mut setup_message = None;
    let action = match path {
        "/api/voice/prepare" => None,
        "/api/voice/open" | "/api/voice/auto-record" if auto_record => {
            validate_draft(con, &scope)?;
            let has_draft = con.query_row(
                "SELECT EXISTS(SELECT 1 FROM voice_jobs WHERE scope=?)",
                [&scope],
                |row| row.get::<_, bool>(0),
            )?;
            if has_draft {
                None
            } else {
                match worker::model_path(&provider(con)?.model_path) {
                    Ok(_) => Some(Action::Start { automatic: true }),
                    Err(error) => {
                        setup_message = Some(error.to_string());
                        None
                    }
                }
            }
        }
        "/api/voice/open" => None,
        "/api/voice/auto-record" => Some(Action::Stop),
        "/api/voice/alive" => Some(Action::KeepAlive),
        "/api/voice/start" => {
            validate_draft(con, &scope)?;
            worker::model_path(&provider(con)?.model_path)?;
            Some(Action::Start { automatic: false })
        }
        "/api/voice/stop" => Some(Action::Stop),
        "/api/voice/discard" => Some(Action::Discard),
        _ => anyhow::bail!("Not found"),
    };
    let mode = match action {
        Some(action) => microphone.call(action, &scope)?,
        None => None,
    };
    let job = jobs(con)?
        .into_iter()
        .find(|job| job.scope.as_deref() == Some(&scope));
    Ok(
        json!({"recording":mode.is_some(),"automatic":mode.unwrap_or(false),"auto_record":auto_record,"job":job,"setup_message":setup_message}),
    )
}

#[cfg(windows)]
fn validate_draft(con: &Connection, scope: &str) -> Result<()> {
    if let Some(timer) = scope.strip_prefix("timer:") {
        let pending: bool = con.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE id=? AND pending_stop_utc IS NOT NULL)",
            [timer],
            |row| row.get(0),
        )?;
        if !pending {
            anyhow::bail!("This timer is no longer waiting to be saved");
        }
    }
    Ok(())
}

pub(crate) fn scope(timer: Option<i64>) -> String {
    timer.map_or_else(|| "manual".into(), |id| format!("timer:{id}"))
}

pub(crate) fn discard(con: &Connection, scope: &str) -> Result<()> {
    con.execute("DELETE FROM voice_jobs WHERE scope=?", [scope])?;
    Ok(())
}

pub(crate) fn jobs(con: &Connection) -> Result<Vec<VoiceJob>> {
    let mut stmt = con.prepare(
        "SELECT id,scope,entry_id,transcript IS NOT NULL,error FROM voice_jobs ORDER BY id",
    )?;
    let jobs = stmt
        .query_map([], |row| {
            let error: Option<String> = row.get(4)?;
            let status = if error.is_some() {
                VoiceStatus::Failed
            } else if row.get(3)? {
                VoiceStatus::Ready
            } else {
                VoiceStatus::Pending
            };
            Ok(VoiceJob {
                id: row.get(0)?,
                scope: row.get(1)?,
                entry_id: row.get(2)?,
                status,
                error,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(jobs)
}

fn apply_transcript(con: &Connection, entry: i64, transcript: &str) -> Result<()> {
    con.execute(
        "UPDATE entries SET description=substr(
            CASE WHEN description='' THEN ?1 ELSE description || ' ' || ?1 END, 1, 500)
         WHERE id=?2",
        params![transcript, entry],
    )?;
    Ok(())
}

pub(crate) fn attach(con: &Connection, payload: &Value, scope: &str, entry: i64) -> Result<()> {
    let Some(clip) = payload.get("voice_id").filter(|id| !id.is_null()) else {
        return Ok(());
    };
    let id = clip.as_i64().context("Invalid voice recording")?;
    let transcript: Option<String> = con
        .query_row(
            "SELECT transcript FROM voice_jobs WHERE id=? AND scope=?",
            params![id, scope],
            |row| row.get(0),
        )
        .optional()?
        .context("The voice recording changed. Check the description and save again.")?;
    if let Some(transcript) = transcript {
        apply_transcript(con, entry, &transcript)?;
        con.execute("DELETE FROM voice_jobs WHERE id=?", [id])?;
    } else {
        con.execute(
            "UPDATE voice_jobs SET scope=NULL,entry_id=? WHERE id=?",
            params![entry, id],
        )?;
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn complete(con: &mut Connection, id: i64, transcript: &str) -> Result<()> {
    let tx = con.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let entry = tx
        .query_row("SELECT entry_id FROM voice_jobs WHERE id=?", [id], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .optional()?;
    // The activity or draft may have been deleted or re-recorded during inference.
    match entry {
        Some(Some(entry)) => {
            apply_transcript(&tx, entry, transcript)?;
            tx.execute("DELETE FROM voice_jobs WHERE id=?", [id])?;
        }
        Some(None) => {
            tx.execute(
                "UPDATE voice_jobs SET transcript=?,audio=NULL WHERE id=?",
                params![transcript, id],
            )?;
        }
        None => {}
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{mutate, open, state};
    use serde_json::json;

    fn add_clip(con: &Connection, scope: &str) -> i64 {
        con.execute(
            "INSERT INTO voice_jobs(scope,audio) VALUES(?,X'00')",
            [scope],
        )
        .unwrap();
        con.last_insert_rowid()
    }

    #[test]
    fn manual_entry_saves_while_voice_is_pending_and_recovers_after_restart() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("clockify.sqlite3");
        let mut con = open(&path).unwrap();
        let clip = add_clip(&con, "manual");
        let entry = mutate(
            &mut con,
            "POST",
            "/api/entries",
            &json!({
                "description":"Report:", "voice_id":clip,
                "start":"2026-11-27T13:00:00Z", "end":"2026-11-27T13:05:00Z"
            }),
        )
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        assert_eq!(state(&con).unwrap().entries[0].description, "Report:");
        drop(con);

        let mut con = open(&path).unwrap();
        let recovered = jobs(&con).unwrap().remove(0);
        assert_eq!(recovered.entry_id, Some(entry));
        assert_eq!(recovered.status, VoiceStatus::Pending);
        mutate(
            &mut con,
            "PUT",
            &format!("/api/entries/{entry}"),
            &json!({"description":"Revised:"}),
        )
        .unwrap();
        complete(&mut con, clip, "Revisé el chart.").unwrap();
        assert_eq!(
            state(&con).unwrap().entries[0].description,
            "Revised: Revisé el chart."
        );
        assert!(jobs(&con).unwrap().is_empty());
    }

    #[test]
    fn timer_keeps_completed_draft_until_valid_save_and_ignores_superseded_clip() {
        let scratch = tempfile::tempdir().unwrap();
        let mut con = open(&scratch.path().join("clockify.sqlite3")).unwrap();
        let timer = mutate(&mut con, "POST", "/api/timer/start", &json!({})).unwrap()["id"]
            .as_i64()
            .unwrap();
        mutate(
            &mut con,
            "POST",
            "/api/timer/prepare-stop",
            &json!({"id":timer}),
        )
        .unwrap();
        let scope = scope(Some(timer));
        let old_clip = add_clip(&con, &scope);
        discard(&con, &scope).unwrap();
        let clip = add_clip(&con, &scope);
        complete(&mut con, old_clip, "Superseded description").unwrap();
        complete(&mut con, clip, "Actualicé los apuntes.").unwrap();

        let pending = state(&con).unwrap();
        assert_eq!(pending.voice_jobs[0].status, VoiceStatus::Ready);
        assert!(pending.entries[0].description.is_empty());
        let invalid = json!({"id":timer, "voice_id":clip});
        assert!(mutate(&mut con, "POST", "/api/timer/stop", &invalid).is_err());
        let valid = json!({"id":timer, "voice_id":clip, "project_id":pending.projects[0].id});
        mutate(&mut con, "POST", "/api/timer/stop", &valid).unwrap();
        let saved = state(&con).unwrap();
        assert_eq!(saved.entries[0].description, "Actualicé los apuntes.");
        assert_eq!(
            saved.entries[0].end_utc,
            pending.entries[0].pending_stop_utc
        );
        assert!(saved.voice_jobs.is_empty());
    }
}
