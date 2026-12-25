use crate::{database, desktop};
use anyhow::{bail, Context, Result};
use clockify_model::{TranscriptionProvider, WhisperCompute, WhisperLanguage};
use rusqlite::{Connection, OptionalExtension};
use std::{
    env,
    ffi::OsStr,
    io::{self, Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

pub(crate) fn start(
    db: PathBuf,
    stop: Arc<AtomicBool>,
    events: mpsc::Receiver<()>,
) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("voice-transcription".into())
        .spawn(move || {
            if let Err(error) = run(&db, &stop, &events) {
                eprintln!("Voice transcription worker stopped: {error:#}");
            }
        })
}

fn run(db: &Path, stop: &AtomicBool, events: &mpsc::Receiver<()>) -> Result<()> {
    let mut lock_path = db.as_os_str().to_owned();
    lock_path.push(".voice.lock");
    let Some(_lock) = desktop::file_lock(Path::new(&lock_path))? else {
        return Ok(());
    };
    let mut con = database::open(db)?;
    while !stop.load(Ordering::Relaxed) {
        match process_next(&mut con, stop) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => eprintln!("Voice queue error: {error:#}"),
        }
        // A separate server using the same database cannot send this process a wakeup.
        if events.recv_timeout(Duration::from_secs(30)) == Err(mpsc::RecvTimeoutError::Disconnected)
        {
            break;
        }
    }
    Ok(())
}

fn process_next(con: &mut Connection, stop: &AtomicBool) -> Result<bool> {
    let job = con
        .query_row(
            "SELECT id,audio FROM voice_jobs WHERE audio IS NOT NULL AND error IS NULL ORDER BY id LIMIT 1",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((id, audio)) = job else {
        return Ok(false);
    };
    let result = super::provider(con).and_then(|provider| transcribe(&provider, &audio, stop));
    if stop.load(Ordering::Relaxed) {
        return Ok(false);
    }
    match result {
        Ok(transcript) => super::complete(con, id, &transcript)?,
        Err(error) => {
            let message: String = format!("{error:#}").chars().take(500).collect();
            con.execute("UPDATE voice_jobs SET error=? WHERE id=?", (message, id))?;
        }
    }
    Ok(true)
}

pub(super) fn model_path(configured: &str) -> Result<PathBuf> {
    if !configured.is_empty() {
        let path = PathBuf::from(configured);
        if !path.is_file() {
            bail!("The model file selected in Settings is unavailable.");
        }
        return Ok(path);
    }
    if let Some(model) = env::var_os("CLOCKIFY_WHISPER_MODEL") {
        let path = PathBuf::from(model);
        if !path.is_file() {
            bail!("CLOCKIFY_WHISPER_MODEL does not point to a local Whisper model");
        }
        return Ok(std::path::absolute(path)?);
    }
    bail!("Choose a local Whisper model in Settings to enable dictation.")
}

fn escape_filter(text: &str, special: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if special.contains(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn read_pipe(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    pipe.read_to_end(&mut output)?;
    Ok(output)
}

fn transcribe(provider: &TranscriptionProvider, audio: &[u8], stop: &AtomicBool) -> Result<String> {
    let model = model_path(&provider.model_path)?;
    // FFmpeg parses the option value and the enclosing filter graph separately.
    let name = model.file_name().context("Invalid Whisper model path")?;
    let name = escape_filter(&escape_filter(&name.to_string_lossy(), "\\':"), "\\'[],;");
    let gpu = match provider.compute {
        WhisperCompute::Automatic => env::var_os("CLOCKIFY_WHISPER_CPU").is_none(),
        WhisperCompute::Gpu => true,
        WhisperCompute::Cpu => false,
    };
    let language = match provider.language {
        WhisperLanguage::Automatic => "auto",
        WhisperLanguage::English => "en",
        WhisperLanguage::Spanish => "es",
    };
    let filter = format!(
        "whisper=model=./{name}:language={language}:queue=10:use_gpu={gpu}:destination=-:format=text"
    );
    let executable = if provider.ffmpeg_path.is_empty() {
        env::var_os("CLOCKIFY_FFMPEG").unwrap_or_else(|| "ffmpeg.exe".into())
    } else {
        provider.ffmpeg_path.clone().into()
    };
    let directory = model.parent().context("Invalid Whisper model directory")?;
    let decode = |filter: &str| run_filter(&executable, directory, filter, audio, stop);
    let mut transcript = decode(&filter)?;
    if transcript.is_none() && language == "auto" && short_audible_clip(audio) {
        // A short clip can decode differently with a little room before its first sample.
        transcript = decode(&format!("adelay=350:all=1,{filter}"))?;
    }
    transcript.context("Whisper could not detect speech. Record again or type the description.")
}

fn short_audible_clip(wav: &[u8]) -> bool {
    // The recorder writes mono 16-bit PCM with a 44-byte WAV header.
    let Some(header) = wav.get(..44) else {
        return false;
    };
    if &header[8..24] != b"WAVEfmt \x10\0\0\0\x01\0\x01\0" || &header[32..40] != b"\x02\0\x10\0data"
    {
        return false;
    }
    let sample_rate = u32::from_le_bytes(header[24..28].try_into().unwrap()) as usize;
    let samples = wav[44..].chunks_exact(2);
    let count = samples.len();
    if count == 0 || count > sample_rate.saturating_mul(3) {
        return false;
    }
    let energy: i64 = samples
        .map(|pair| i64::from(i16::from_le_bytes([pair[0], pair[1]])).pow(2))
        .sum();
    // Avoid a second decode of near-silence. 32 counts RMS is about -60 dBFS.
    energy >= 32 * 32 * count as i64
}

fn run_filter(
    executable: &OsStr,
    directory: &Path,
    filter: &str,
    audio: &[u8],
    stop: &AtomicBool,
) -> Result<Option<String>> {
    let mut child = Command::new(executable)
        .current_dir(directory)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-filter_threads",
            "2",
            "-f",
            "wav",
            "-i",
            "pipe:0",
            "-af",
            filter,
            "-f",
            "null",
            "-",
        ])
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start FFmpeg. Check the executable in Settings.")?;
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let output = thread::scope(|threads| -> Result<Vec<u8>> {
        let writer = threads.spawn(move || input.write_all(audio));
        let output = threads.spawn(move || read_pipe(stdout));
        let errors = threads.spawn(move || read_pipe(stderr));
        let deadline = Instant::now() + Duration::from_secs(180);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if !stop.load(Ordering::Relaxed) && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(80));
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    result?;
                    bail!("Whisper transcription was interrupted or timed out");
                }
            }
        };
        let errors = errors.join().unwrap()?;
        if !status.success() {
            let errors = String::from_utf8_lossy(&errors);
            bail!("Whisper failed. {}", errors.trim());
        }
        writer.join().unwrap()?;
        Ok(output.join().unwrap()?)
    })?;
    let transcript = String::from_utf8(output)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if transcript.is_empty() || transcript.starts_with('[') && transcript.ends_with(']') {
        Ok(None)
    } else {
        Ok(Some(transcript))
    }
}
