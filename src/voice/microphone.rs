use crate::database;
use anyhow::{bail, Context, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
};
use rusqlite::{params, Connection};
use std::{
    path::Path,
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const MANUAL_DURATION: Duration = Duration::from_secs(10);
// A browser that disappears without closing its form cannot leave the input running.
const AUTO_LEASE: Duration = Duration::from_secs(90);

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Start { automatic: bool },
    Stop,
    KeepAlive,
    Discard,
}

pub(crate) struct Microphone {
    commands: mpsc::Sender<Request>,
    voice_wake: mpsc::SyncSender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

struct Request {
    action: Action,
    scope: Option<String>,
    reply: Option<mpsc::SyncSender<Result<Option<bool>>>>,
}

struct Recording {
    scope: String,
    until: Instant,
    automatic: bool,
}

impl Microphone {
    pub(crate) fn open(db: &Path, voice_wake: mpsc::SyncSender<()>) -> Result<Self> {
        let mut con = database::open(db)?;
        let (commands, requests) = mpsc::channel::<Request>();
        let recording_wake = voice_wake.clone();
        let thread = thread::Builder::new()
            .name("voice-microphone".into())
            .spawn(move || {
                let mut recorder = None;
                let mut recording: Option<Recording> = None;
                loop {
                    let request = if let Some(active) = &recording {
                        requests
                            .recv_timeout(active.until.saturating_duration_since(Instant::now()))
                    } else {
                        requests
                            .recv()
                            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    };
                    match request {
                        Ok(request) => {
                            let result = handle(
                                &mut con,
                                &mut recorder,
                                &mut recording,
                                &request,
                                &recording_wake,
                            );
                            if let Some(reply) = request.reply {
                                let _ = reply.send(result);
                            } else if let Err(error) = result {
                                eprintln!("Could not save voice draft: {error:#}");
                            }
                        }
                        Err(reason) => {
                            if let (Some(active), Some(recorder)) =
                                (recording.take(), recorder.take())
                            {
                                if let Err(error) =
                                    save_clip(&mut con, recorder, &active, &recording_wake)
                                {
                                    eprintln!("Could not save voice draft: {error:#}");
                                }
                            }
                            if reason == mpsc::RecvTimeoutError::Disconnected {
                                break;
                            }
                        }
                    }
                }
            })?;
        Ok(Self {
            commands,
            voice_wake,
            thread: Some(thread),
        })
    }

    pub(crate) fn wake_transcription(&self) {
        let _ = self.voice_wake.try_send(());
    }

    pub(crate) fn call(&self, action: Action, scope: &str) -> Result<Option<bool>> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands.send(Request {
            action,
            scope: Some(scope.to_owned()),
            reply: Some(reply),
        })?;
        result.recv_timeout(Duration::from_secs(3))?
    }

    pub(crate) fn finish(&self, scope: Option<&str>) {
        let _ = self.commands.send(Request {
            action: Action::Stop,
            scope: scope.map(str::to_owned),
            reply: None,
        });
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        let (unused, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.commands, unused));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle(
    con: &mut Connection,
    recorder: &mut Option<Recorder>,
    recording: &mut Option<Recording>,
    request: &Request,
    voice_wake: &mpsc::SyncSender<()>,
) -> Result<Option<bool>> {
    let scope = request.scope.as_deref();
    let idle = recording.is_none();
    let same = recording
        .as_mut()
        .filter(|active| scope.is_none_or(|scope| active.scope == scope));
    match request.action {
        Action::Start { automatic } if same.is_none() => {
            if !idle {
                bail!("Finish the other voice recording first");
            }
            let mut input = Recorder::open()?;
            input.start()?;
            let duration = if automatic {
                AUTO_LEASE
            } else {
                MANUAL_DURATION
            };
            *recording = Some(Recording {
                scope: scope.context("Missing voice form")?.to_owned(),
                until: Instant::now() + duration,
                automatic,
            });
            *recorder = Some(input);
            return Ok(Some(automatic));
        }
        Action::KeepAlive => {
            if let Some(active) = same.filter(|active| active.automatic) {
                active.until = Instant::now() + AUTO_LEASE;
                return Ok(Some(true));
            }
        }
        Action::Stop if same.is_some() => {
            let active = recording.take().unwrap();
            save_clip(con, recorder.take().unwrap(), &active, voice_wake)?;
        }
        Action::Discard => {
            if same.is_some() {
                *recording = None;
                // Dropping the stream stops the mic even if it was disconnected.
                *recorder = None;
            }
            super::discard(con, scope.context("Missing voice form")?)?;
        }
        _ => return Ok(same.map(|active| active.automatic)),
    }
    Ok(None)
}

fn save_clip(
    con: &mut Connection,
    mut recorder: Recorder,
    active: &Recording,
    voice_wake: &mpsc::SyncSender<()>,
) -> Result<()> {
    let Some(audio) = recorder.stop(active.automatic)? else {
        return Ok(());
    };
    drop(recorder);
    let scope = &active.scope;
    let tx = con.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    super::validate_draft(&tx, scope)?;
    // Assign a new id so inference already underway cannot update a replacement clip.
    super::discard(&tx, scope)?;
    tx.execute(
        "INSERT INTO voice_jobs(scope,audio) VALUES(?,?)",
        params![scope, audio],
    )?;
    tx.commit()?;
    let _ = voice_wake.try_send(());
    Ok(())
}

struct Recorder {
    stream: Stream,
    samples: Arc<Mutex<Capture>>,
    sample_rate: u32,
}

#[derive(Default)]
struct Capture {
    samples: Option<Vec<i16>>,
    error: Option<String>,
}

impl Recorder {
    fn open() -> Result<Self> {
        let device = cpal::default_host()
            .default_input_device()
            .context("Windows has no default microphone")?;
        let supported = device.default_input_config()?;
        let config = supported.config();
        let samples = Arc::new(Mutex::new(Capture::default()));
        let stream = match supported.sample_format() {
            SampleFormat::F32 => input::<f32>(&device, &config, &samples),
            SampleFormat::I16 => input::<i16>(&device, &config, &samples),
            SampleFormat::I32 => input::<i32>(&device, &config, &samples),
            SampleFormat::U16 => input::<u16>(&device, &config, &samples),
            _ => bail!("The default microphone uses an unsupported sample format"),
        }
        .context("Could not open the Windows default microphone")?;
        Ok(Self {
            stream,
            samples,
            sample_rate: config.sample_rate.0,
        })
    }

    fn start(&mut self) -> Result<()> {
        {
            let mut capture = self.samples.lock().unwrap();
            capture.error = None;
            capture.samples = Some(Vec::with_capacity(
                self.sample_rate as usize * MANUAL_DURATION.as_secs() as usize,
            ));
        }
        self.stream.play().context("Could not start the microphone")
    }

    fn stop(&mut self, automatic: bool) -> Result<Option<Vec<u8>>> {
        let pause = self.stream.pause();
        let mut capture = self.samples.lock().unwrap();
        let samples = capture.samples.take().unwrap_or_default();
        if samples.is_empty() {
            if automatic {
                return Ok(None);
            }
            if let Some(error) = capture.error.take() {
                bail!("{error}");
            }
            pause?;
            bail!("No audio was captured. Check the default microphone and try again.");
        }
        Ok(Some(wav(self.sample_rate, &samples)))
    }
}

fn input<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    capture: &Arc<Mutex<Capture>>,
) -> Result<Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
    i16: FromSample<f32>,
{
    let audio = Arc::clone(capture);
    let errors = Arc::clone(capture);
    let channels = usize::from(config.channels);
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            if let Some(samples) = &mut audio.lock().unwrap().samples {
                samples.extend(data.chunks_exact(channels).map(|frame| {
                    let mono =
                        frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
                    mono.clamp(-1.0, 1.0).to_sample::<i16>()
                }));
            }
        },
        move |error| errors.lock().unwrap().error = Some(error.to_string()),
        None,
    )
}

fn wav(sample_rate: u32, samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(b"\x02\0\x10\0data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
    bytes
}
