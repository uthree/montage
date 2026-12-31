//! Local VOICEVOX-compatible Engine lifecycle supervisor (modeled after Auris Studio).
//!
//! Safety boundaries:
//! - Only an Engine started by Montage is stopped or restarted by Montage. One started externally
//!   (for example by the VOICEVOX editor) is reported as running and never killed.
//! - Automatic local start is restricted to numeric loopback HTTP URLs (`127.0.0.1` / `[::1]`).

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use url::Url;

/// Probe timeout for `/version`.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum time to wait for a newly launched Engine to answer `/version`.
pub const START_TIMEOUT: Duration = Duration::from_secs(90);

/// Maximum time to wait for a stopped Engine to release its port before restarting.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(8);

const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Live state of a VOICEVOX-compatible HTTP endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoicevoxEngineState {
    /// Engine answered `/version`. `pid` is `Some` only when Montage started it.
    Running {
        /// Reported engine version string.
        version: String,
        /// Process ID if Montage owns this process.
        pid: Option<u32>,
    },
    /// Montage launched the process and it is still booting/loading models.
    Starting {
        /// Child process ID.
        pid: u32,
    },
    /// Nothing answered on the endpoint.
    Stopped,
}

/// Snapshot combining the live engine state and the executable path that Start would launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoicevoxEngineStatus {
    /// Live state at the configured endpoint URL.
    pub state: VoicevoxEngineState,
    /// Executable that would be started, or `None` if neither configured nor auto-detected.
    pub executable: Option<PathBuf>,
}

/// Errors returned while managing a local VOICEVOX-compatible Engine.
#[derive(Debug, thiserror::Error)]
pub enum VoicevoxEngineError {
    /// Endpoint URL is invalid or not a numeric loopback HTTP address.
    #[error(
        "local engine management requires a numeric loopback HTTP URL (e.g. http://127.0.0.1:50021): {0}"
    )]
    UnsupportedUrl(String),
    /// No executable was configured or found in standard locations.
    #[error("VOICEVOX Engine executable not found; select `run.exe` / `run` in Settings")]
    NotFound,
    /// Spawning the engine process failed.
    #[error("failed to start engine ({path}): {source}")]
    Spawn {
        /// Executable path attempted.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Engine exited before answering `/version`.
    #[error("engine exited before becoming ready (status: {0})")]
    ExitedEarly(String),
    /// Engine did not answer `/version` within the timeout.
    #[error("engine did not become ready within {} seconds", .0.as_secs())]
    TimedOut(Duration),
    /// Stop/restart was requested for an engine Montage did not start.
    #[error("engine is managed externally and cannot be stopped from Montage")]
    NotManaged,
}

struct ManagedChild {
    url: String,
    pid: u32,
    child: Child,
}

/// Process-wide supervisor owning at most one locally started VOICEVOX Engine.
pub struct VoicevoxSupervisor {
    managed: Mutex<Option<ManagedChild>>,
}

static SUPERVISOR: OnceLock<VoicevoxSupervisor> = OnceLock::new();

impl VoicevoxSupervisor {
    /// Returns the process-wide singleton supervisor.
    pub fn global() -> &'static Self {
        SUPERVISOR.get_or_init(|| Self {
            managed: Mutex::new(None),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Option<ManagedChild>> {
        self.managed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Probes `url` and reconciles it with any Montage-owned child process.
    pub fn status(&self, url: &str, executable_override: Option<&Path>) -> VoicevoxEngineStatus {
        let normalized = normalize_url(url);
        let executable = executable_override
            .map(PathBuf::from)
            .or_else(|| find_voicevox_engines().into_iter().next());

        let managed_pid = {
            let mut slot = self.lock();
            if let Some(proc) = slot.as_mut() {
                match proc.child.try_wait() {
                    Ok(Some(_)) => {
                        *slot = None;
                        None
                    }
                    Ok(None) if proc.url == normalized => Some(proc.pid),
                    _ => None,
                }
            } else {
                None
            }
        };

        let state = match probe_version(&normalized) {
            Some(version) => VoicevoxEngineState::Running {
                version,
                pid: managed_pid,
            },
            None => match managed_pid {
                Some(pid) => VoicevoxEngineState::Starting { pid },
                None => VoicevoxEngineState::Stopped,
            },
        };

        VoicevoxEngineStatus { state, executable }
    }

    /// Starts the local engine bound to `url` if nothing is already answering there.
    pub fn start(
        &self,
        url: &str,
        executable_override: Option<&Path>,
    ) -> Result<Option<u32>, VoicevoxEngineError> {
        let normalized = normalize_url(url);
        let (host, port) = parse_loopback_http(&normalized)?;

        if probe_version(&normalized).is_some() {
            return Ok(None);
        }

        let mut slot = self.lock();
        if let Some(proc) = slot.as_mut() {
            if proc.child.try_wait().ok().flatten().is_none() && proc.url == normalized {
                return Ok(Some(proc.pid));
            }
            let _ = proc.child.kill();
            let _ = proc.child.wait();
            *slot = None;
        }

        let executable = executable_override
            .map(PathBuf::from)
            .or_else(|| find_voicevox_engines().into_iter().next())
            .ok_or(VoicevoxEngineError::NotFound)?;

        if !executable.is_file() {
            return Err(VoicevoxEngineError::NotFound);
        }

        let mut cmd = Command::new(&executable);
        cmd.arg("--host")
            .arg(&host)
            .arg("--port")
            .arg(port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(parent) = executable.parent() {
            cmd.current_dir(parent);
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd.spawn().map_err(|source| VoicevoxEngineError::Spawn {
            path: executable,
            source,
        })?;
        let pid = child.id();
        *slot = Some(ManagedChild {
            url: normalized,
            pid,
            child,
        });
        Ok(Some(pid))
    }

    /// Stops the Montage-owned engine process, if running.
    pub fn stop(&self, url: &str) -> Result<(), VoicevoxEngineError> {
        let normalized = normalize_url(url);
        let mut slot = self.lock();
        let Some(mut proc) = slot.take() else {
            return Err(VoicevoxEngineError::NotManaged);
        };
        if proc.url != normalized {
            *slot = Some(proc);
            return Err(VoicevoxEngineError::NotManaged);
        }
        let _ = proc.child.kill();
        let _ = proc.child.wait();
        drop(slot);

        let deadline = Instant::now() + RELEASE_TIMEOUT;
        while Instant::now() < deadline && probe_version(&normalized).is_some() {
            std::thread::sleep(POLL_INTERVAL);
        }
        Ok(())
    }

    /// Restarts the Montage-owned engine process.
    pub fn restart(
        &self,
        url: &str,
        executable_override: Option<&Path>,
    ) -> Result<Option<u32>, VoicevoxEngineError> {
        self.stop(url)?;
        self.start(url, executable_override)
    }

    /// Waits until `/version` answers or the managed process exits / times out.
    pub fn wait_until_ready(
        &self,
        url: &str,
        timeout: Duration,
    ) -> Result<String, VoicevoxEngineError> {
        let normalized = normalize_url(url);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(version) = probe_version(&normalized) {
                return Ok(version);
            }
            {
                let mut slot = self.lock();
                if let Some(proc) = slot.as_mut()
                    && proc.url == normalized
                    && let Ok(Some(status)) = proc.child.try_wait()
                {
                    *slot = None;
                    return Err(VoicevoxEngineError::ExitedEarly(status.to_string()));
                }
            }
            if Instant::now() >= deadline {
                return Err(VoicevoxEngineError::TimedOut(timeout));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Stops any Montage-owned engine process on application shutdown.
    pub fn shutdown(&self) {
        let mut slot = self.lock();
        if let Some(mut proc) = slot.take() {
            let _ = proc.child.kill();
            let _ = proc.child.wait();
        }
    }
}

/// Normalizes a base URL by trimming whitespace and trailing slashes.
fn normalize_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

/// Verifies `url` is a numeric loopback HTTP address and returns `(host, port)`.
pub fn parse_loopback_http(url: &str) -> Result<(String, u16), VoicevoxEngineError> {
    let parsed = Url::parse(url).map_err(|_| VoicevoxEngineError::UnsupportedUrl(url.into()))?;
    if parsed.scheme() != "http" {
        return Err(VoicevoxEngineError::UnsupportedUrl(url.into()));
    }
    let host_str = parsed
        .host_str()
        .ok_or_else(|| VoicevoxEngineError::UnsupportedUrl(url.into()))?;
    let trimmed_host = host_str.trim_start_matches('[').trim_end_matches(']');
    let ip: IpAddr = trimmed_host
        .parse()
        .map_err(|_| VoicevoxEngineError::UnsupportedUrl(url.into()))?;
    if !ip.is_loopback() {
        return Err(VoicevoxEngineError::UnsupportedUrl(url.into()));
    }
    let port = parsed.port_or_known_default().unwrap_or(50021);
    Ok((trimmed_host.to_string(), port))
}

/// Queries `GET /version` with a short timeout.
pub fn probe_version(base_url: &str) -> Option<String> {
    let url = format!("{}/version", base_url.trim_end_matches('/'));
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(PROBE_TIMEOUT))
        .build();
    let agent: ureq::Agent = config.into();
    let mut resp = agent.get(&url).call().ok()?;
    let text = resp.body_mut().read_to_string().ok()?;
    let version = text.trim().trim_matches('"').to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

/// Searches standard OS install locations for a local VOICEVOX Engine executable.
pub fn find_voicevox_engines() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    #[cfg(windows)]
    {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data);
            candidates.push(
                base.join("Programs")
                    .join("VOICEVOX")
                    .join("vv-engine")
                    .join("run.exe"),
            );
            candidates.push(base.join("VOICEVOX").join("vv-engine").join("run.exe"));
            candidates.push(
                base.join("Programs")
                    .join("AivisSpeech")
                    .join("AivisSpeech-Engine")
                    .join("run.exe"),
            );
        }
        if let Ok(program_files) = std::env::var("ProgramFiles") {
            let base = PathBuf::from(program_files);
            candidates.push(base.join("VOICEVOX").join("vv-engine").join("run.exe"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(
            "/Applications/VOICEVOX.app/Contents/MacOS/vv-engine/run",
        ));
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join("Applications/VOICEVOX.app/Contents/MacOS/vv-engine/run"));
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".local/share/voicevox-engine/run"));
            candidates.push(home.join("VOICEVOX/vv-engine/run"));
        }
        candidates.push(PathBuf::from("/opt/voicevox/vv-engine/run"));
    }

    let mut found = Vec::new();
    for path in candidates {
        if path.is_file() && !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_check_accepts_ipv4_and_ipv6_and_rejects_remote_or_hostname() {
        assert_eq!(
            parse_loopback_http("http://127.0.0.1:50021").unwrap(),
            ("127.0.0.1".into(), 50021)
        );
        assert_eq!(
            parse_loopback_http("http://[::1]:10101").unwrap(),
            ("::1".into(), 10101)
        );
        assert!(parse_loopback_http("http://localhost:50021").is_err());
        assert!(parse_loopback_http("http://192.168.1.5:50021").is_err());
        assert!(parse_loopback_http("https://127.0.0.1:50021").is_err());
    }
}
