use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub archived: i64,
    pub billable: i64,
    pub client: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Entry {
    pub id: i64,
    pub description: String,
    pub project_id: Option<i64>,
    pub start_utc: String,
    pub end_utc: Option<String>,
    #[serde(default)]
    pub pending_stop_utc: Option<String>,
    #[serde(default)]
    pub paused_utc: Option<String>,
    #[serde(default)]
    pub paused_seconds: i64,
    pub billable: i64,
    pub created_utc: String,
    pub project_name: Option<String>,
    pub project_color: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct State {
    pub projects: Vec<Project>,
    pub entries: Vec<Entry>,
    pub now: String,
    #[serde(default)]
    pub auto_tracking_groups: Vec<AutoTrackingGroup>,
    #[serde(default)]
    pub active_auto_entry: Option<i64>,
    #[serde(default)]
    pub auto_tracking_supported: bool,
    #[serde(default)]
    pub voice_supported: bool,
    #[serde(default)]
    pub voice_auto_record: bool,
    #[serde(default)]
    pub voice_jobs: Vec<VoiceJob>,
    #[serde(default)]
    pub work_queue: Vec<WorkBlock>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WorkBlock {
    pub id: i64,
    pub project_id: i64,
    pub minutes: u32,
    pub entry_id: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct TrackerState {
    pub state: State,
    pub running: Option<Entry>,
    pub has_older_entries: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct VoiceJob {
    pub id: i64,
    pub scope: Option<String>,
    pub entry_id: Option<i64>,
    pub status: VoiceStatus,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceStatus {
    Pending,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct TranscriptionProvider {
    pub ffmpeg_path: String,
    pub model_path: String,
    pub compute: WhisperCompute,
    pub language: WhisperLanguage,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WhisperCompute {
    #[default]
    Automatic,
    Gpu,
    Cpu,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WhisperLanguage {
    #[default]
    Automatic,
    English,
    Spanish,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutoTrackingGroup {
    pub id: i64,
    pub name: String,
    pub project_id: i64,
    pub executables: Vec<String>,
    #[serde(default)]
    pub website_prefixes: Vec<String>,
}

pub fn hms(seconds: i64) -> String {
    let n = seconds.max(0);
    format!("{:02}:{:02}:{:02}", n / 3600, n % 3600 / 60, n % 60)
}

pub fn hm(seconds: i64) -> String {
    let n = seconds.max(0) / 60;
    format!("{}h {:02}m", n / 60, n % 60)
}

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn csv_cell(value: &str) -> String {
    let prefix = if value
        .trim_start_matches([' ', '\t', '\r', '\n'])
        .starts_with(['=', '+', '-', '@'])
    {
        "'"
    } else {
        ""
    };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatting_and_export_escape_untrusted_text() {
        assert_eq!(hms(3661), "01:01:01");
        assert_eq!(hm(-1), "0h 00m");
        assert_eq!(escape("<a>\"&'"), "&lt;a&gt;&quot;&amp;&#39;");
        assert_eq!(csv_cell("=SUM(A1)"), "\"'=SUM(A1)\"");
        assert_eq!(csv_cell("\t+cmd"), "\"'\t+cmd\"");
        assert_eq!(csv_cell("a,\"b"), "\"a,\"\"b\"");
    }
}
