#![cfg_attr(windows, windows_subsystem = "windows")]
use anyhow::{bail, Context, Result};
use clap::Parser;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    time::Duration,
};

#[derive(Parser)]
#[command(version, about = "Offline Rust time tracker and local dashboard")]
struct Args {
    #[arg(long, conflicts_with = "no_browser")]
    web_only: bool,
    #[arg(long)]
    no_browser: bool,
    #[arg(long, default_value_t = 8765)]
    port: u16,
    /// Override the database path (use an isolated path for testing).
    #[arg(long)]
    db: Option<PathBuf>,
}
fn activate(port: u16) -> Result<bool> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(stream,"POST /api/activate HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Clockify-Local: 1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}")?;
    let mut reply = String::new();
    stream.take(10000).read_to_string(&mut reply)?;
    Ok(reply.starts_with("HTTP/1.1 200") && reply.contains("\"ok\":true"))
}
fn run() -> Result<()> {
    let args = Args::parse();
    let data = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
        .context("No application data directory")?
        .join("ClockifyLocal");
    let db = args
        .db
        .unwrap_or_else(|| data.join("clockify-local.sqlite3"));
    let exe = std::env::current_exe()?;
    let install = exe.parent().context("No executable directory")?;
    let source = std::fs::read_to_string(install.join("install.json"))
        .ok()
        .and_then(|s| {
            serde_json::from_str::<serde_json::Value>(s.trim_start_matches('\u{feff}')).ok()
        })
        .and_then(|v| v["source_dir"].as_str().map(PathBuf::from))
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(|| {
            install
                .ancestors()
                .take(4)
                .find(|dir| dir.join("version.json").is_file())
                .unwrap_or(install)
                .to_path_buf()
        });
    let _lock = if !args.web_only && !args.no_browser {
        if args.port == 0 {
            bail!("Desktop mode requires a fixed port");
        }
        // Also activate the pre-port Python app if it already owns this address.
        if activate(args.port).unwrap_or(false) {
            return Ok(());
        }
        let lock =
            clockify_local::desktop::instance_lock(db.parent().context("Invalid database path")?)?;
        if lock.is_none() {
            for _ in 0..30 {
                if activate(args.port).unwrap_or(false) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            bail!("The existing desktop instance did not respond");
        }
        lock
    } else {
        None
    };
    #[cfg(windows)]
    if !args.web_only && !args.no_browser {
        return clockify_local::desktop::run(format!("http://127.0.0.1:{}", args.port), db, source)
            .context("Could not open the ClockR desktop window");
    }
    let server = clockify_local::server::start(args.port, &db, None, source)?;
    let url = format!("http://127.0.0.1:{}", server.port);
    println!("ClockR: {url}");
    if !args.no_browser {
        webbrowser::open(&url)?;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })?;
    let _ = rx.recv();
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("ClockR: {e:#}");
        std::process::exit(1);
    }
}
