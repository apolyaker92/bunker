//! Runs the call server, LiveKit, for people who don't want to do that themselves. They only put its program next
//! to this one. The keys, its settings file and starting it are done here.

use crate::{chat::Chat, settings::Settings};
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{net::TcpStream, sync::Notify, time::timeout};

const AGAIN: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });
const PROGRAM: &str = if cfg!(windows) {
    "livekit-server.exe"
} else {
    "livekit-server"
};

#[derive(Default)]
pub struct Calls {
    pub changed: Notify,
    pub check: Notify,
}

pub fn program(chat: &Chat) -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_owned()));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders = beside
        .into_iter()
        .chain(chat.data_dir.clone())
        .chain(std::env::split_paths(&path).filter(|p| p.is_absolute()));
    folders.map(|f| f.join(PROGRAM)).find(|p| p.is_file())
}

/// LiveKit's settings file. JSON is YAML too, so nothing in it needs care with quotes.
fn config(s: &Settings) -> Option<String> {
    let v = s.voice.as_ref()?;
    // The two ports after LiveKit's own, so that another LiveKit on this computer is no problem
    let (tcp, udp) = (v.livekit_port + 1, v.livekit_port + 2);
    let mut all = serde_json::json!({
        "port": v.livekit_port,
        // On the internet people have to be told the address the outside sees
        "rtc": { "tcp_port": if s.other_computers() || v.public_url.is_some() { tcp } else { 0 }, "udp_port": udp, "use_external_ip": v.public_url.is_some() },
        "keys": { &v.api_key: &v.api_secret },
    });
    if !s.other_computers() || v.public_url.as_ref().is_some_and(|url| url.starts_with("wss:")) {
        all["bind_addresses"] = serde_json::json!(["127.0.0.1"]);
    }
    serde_json::to_string_pretty(&all).ok()
}

pub async fn answers(s: &Settings) -> bool {
    let Some(v) = &s.voice else { return false };
    let url = v
        .public_url
        .as_deref()
        .filter(|_| !s.run_livekit)
        .and_then(|u| reqwest::Url::parse(u).ok());
    let (host, port) = match &url {
        Some(u) => (
            u.host_str().unwrap_or_default().to_owned(),
            u.port().unwrap_or(if u.scheme() == "wss" { 443 } else { 80 }),
        ),
        None => ("127.0.0.1".into(), v.livekit_port),
    };
    timeout(Duration::from_secs(2), TcpStream::connect((host, port)))
        .await
        .is_ok_and(|c| c.is_ok())
}

pub async fn keep(chat: Arc<Chat>) {
    loop {
        let settings = chat.settings();
        let ready = settings
            .run_livekit
            .then(|| program(&chat))
            .flatten()
            .zip(config(&settings))
            .zip(chat.data_dir.clone());
        let mut child = match ready {
            Some(((program, config), dir)) => match start(program, config, dir).await {
                Ok(child) => Some(child),
                Err(e) => {
                    eprintln!("could not start the call server: {e}");
                    None
                }
            },
            None => None,
        };
        let same = |new: &Settings| config(new) == config(&settings) && new.run_livekit == settings.run_livekit;
        let ended = async {
            match &mut child {
                Some(c) => {
                    let end = c.wait().await;
                    eprintln!(
                        "the call server stopped ({}). See livekit.log in the data folder.",
                        end.map_or_else(|e| e.to_string(), |s| s.to_string())
                    );
                    tokio::time::sleep(AGAIN).await;
                }
                // The program may be put there any time
                None if settings.run_livekit => tokio::time::sleep(AGAIN).await,
                None => std::future::pending().await,
            }
        };
        {
            tokio::pin!(ended);
            loop {
                tokio::select! {
                    () = &mut ended => break,
                    // Most settings are nothing to LiveKit
                    () = chat.calls.changed.notified() => if !same(&chat.settings()) { break },
                }
            }
        }
        if let Some(mut c) = child {
            let _ = c.kill().await;
        }
    }
}

async fn start(program: PathBuf, config: String, dir: PathBuf) -> std::io::Result<tokio::process::Child> {
    let dir = std::path::absolute(dir)?;
    let path = dir.join("livekit.yaml");
    write_private(&path, config).await?;
    let log = open_log(&dir)?;
    println!("calls: starting {}", program.display());
    let child = tokio::process::Command::new(program)
        .arg("--config")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .kill_on_drop(true)
        .spawn()?;
    #[cfg(windows)]
    if let Some(handle) = child.raw_handle() {
        end_with_us(handle as isize);
    }
    Ok(child)
}

/// If this program is ended by force it can't stop LiveKit any more, so Windows is asked to do that. Elsewhere
/// systemd and Docker do.
#[cfg(windows)]
fn end_with_us(program: isize) {
    static JOB: std::sync::LazyLock<Option<win32job::Job>> = std::sync::LazyLock::new(|| {
        let mut limits = win32job::ExtendedLimitInfo::new();
        limits.limit_kill_on_job_close();
        win32job::Job::create_with_limit_info(&limits).ok()
    });
    if let Some(job) = &*JOB {
        let _ = job.assign_process(program);
    }
}

/// Goes on in the same file, because why it stopped the last time is in there. A big one makes room for a new one.
fn open_log(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    let path = dir.join("livekit.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 5 << 20) {
        let _ = std::fs::rename(&path, dir.join("livekit.old.log"));
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path)
}

/// The file has the secret, so other accounts on the computer should not read it.
async fn write_private(path: &std::path::Path, text: String) -> std::io::Result<()> {
    let mut how = tokio::fs::OpenOptions::new();
    how.write(true).create(true).truncate(true);
    #[cfg(unix)]
    how.mode(0o600);
    let mut file = how.open(path).await?;
    tokio::io::AsyncWriteExt::write_all(&mut file, text.as_bytes()).await?;
    tokio::io::AsyncWriteExt::flush(&mut file).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn another_setting_does_not_stop_the_looking_after() {
        let mut chat = Chat::new(crate::db::open_memory().await.unwrap(), "invite-code-for-tests".into()).having(|s| {
            s.voice = Some(crate::voice::VoiceConfig {
                api_key: "k".into(),
                api_secret: "s".into(),
                public_url: None,
                livekit_port: 7880,
            });
            s.run_livekit = true;
        });
        if program(&chat).is_some() {
            return; // LiveKit is installed here, and a test must not start it
        }
        let dir = chat.media_dir.clone();
        std::fs::create_dir_all(&dir).unwrap();
        chat.data_dir = Some(dir.clone());
        let chat = Arc::new(chat);
        let task = tokio::spawn(keep(chat.clone()));
        tokio::time::sleep(AGAIN / 2).await;
        chat.calls.changed.notify_one();
        tokio::time::sleep(AGAIN).await;
        std::fs::write(dir.join(PROGRAM), "").unwrap();
        let tried = async {
            while !dir.join("livekit.yaml").exists() {
                tokio::time::sleep(AGAIN).await;
            }
        };
        timeout(Duration::from_secs(5), tried)
            .await
            .expect("nobody looks for the program any more");
        task.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_call_server_is_as_open_as_this_one() {
        let with = |addr: &str, url: Option<&str>, port: u16| {
            let mut s = Settings::plain("x".into());
            assert!(config(&s).is_none(), "no keys, no calls");
            s.addr = addr.parse().unwrap();
            s.voice = Some(crate::voice::VoiceConfig {
                api_key: "k".into(),
                api_secret: "s: \"quoted\"".into(),
                public_url: url.map(Into::into),
                livekit_port: port,
            });
            let all: serde_json::Value = serde_json::from_str(&config(&s).unwrap()).unwrap();
            assert_eq!(all["keys"]["k"], "s: \"quoted\"");
            assert_eq!(
                (&all["port"], &all["rtc"]["udp_port"]),
                (&port.into(), &(port + 2).into())
            );
            (
                all["bind_addresses"].is_array(),
                all["rtc"]["tcp_port"].as_i64().unwrap(),
                all["rtc"]["use_external_ip"].as_bool().unwrap(),
            )
        };
        assert_eq!(with("127.0.0.1:1", None, 7880), (true, 0, false));
        assert_eq!(with("0.0.0.0:1", None, 17880), (false, 17881, false));
        assert_eq!(
            with("127.0.0.1:1", Some("wss://calls.example.com"), 7880),
            (true, 7881, true)
        );
        assert_eq!(
            with("0.0.0.0:1", Some("ws://calls.example.com"), 7880),
            (false, 7881, true)
        );
    }
}
