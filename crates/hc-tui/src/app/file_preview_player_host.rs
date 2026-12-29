//! Non-blocking host audio playback worker (Linux/Unix WAV-over-stdin backends
//! and macOS `afplay`). All blocking filesystem slicing, process spawning,
//! stderr draining, and child reaping execute on one dedicated background OS
//! thread with latest-generation seek coalescing, keeping the UI loop
//! completely non-blocking. Always compiled so clippy and cross-platform builds
//! verify it, while app tests inject a silent stub spawner.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use super::file_preview_player::{
    AudioPlayerHandle, FinishedHandle, PlaybackPoll, PlaybackRequest, build_wav_header,
    pcm_slice_range,
};

/// Polling cadence while an audio child is running so natural EOF surfaces
/// promptly without spinning. Idle workers park on the condvar with zero wakes.
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(30);
/// Maximum bytes retained from child stderr for diagnostic reporting; excess
/// stderr is still drained to EOF so the child never blocks on a full pipe.
const MAX_STDERR_CAPTURE_BYTES: usize = 4096;
/// Bounded wait for the stderr drainer after a child has already exited.
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(50);

#[cfg_attr(test, allow(dead_code))]
static HOST_AUDIO_WORKER: OnceLock<HostAudioWorker> = OnceLock::new();

#[cfg_attr(test, allow(dead_code))]
pub(super) fn spawn_host_audio_player(
    req: PlaybackRequest,
) -> Result<Box<dyn AudioPlayerHandle>, String> {
    let (_, remaining) = pcm_slice_range(&req);
    if remaining == 0 {
        return Ok(Box::new(FinishedHandle));
    }
    let worker = HOST_AUDIO_WORKER.get_or_init(|| HostAudioWorker::new(spawn_platform_backend));
    Ok(worker.submit(req))
}

struct SpawnedBackend {
    player_name: &'static str,
    child: Child,
    stderr_rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    #[cfg(target_os = "macos")]
    _temp_wav: Option<super::file_preview_audio::TempAudioFile>,
}

type BackendStarter = Box<
    dyn Fn(&PlaybackRequest, u64, u64, &Arc<AtomicBool>) -> Result<SpawnedBackend, String>
        + Send
        + 'static,
>;

struct PendingStart {
    generation: u64,
    req: PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: Arc<AtomicBool>,
    kill_gate: Arc<Mutex<Option<i32>>>,
    status: Arc<Mutex<PlaybackPoll>>,
}

struct WorkerState {
    next_generation: u64,
    stop_up_to: u64,
    pending: Option<PendingStart>,
    shutdown: bool,
}

struct WorkerShared {
    state: Mutex<WorkerState>,
    wake: Condvar,
}

struct HostAudioWorker {
    shared: Arc<WorkerShared>,
    thread: Option<JoinHandle<()>>,
}

impl HostAudioWorker {
    fn new<F>(starter: F) -> Self
    where
        F: Fn(&PlaybackRequest, u64, u64, &Arc<AtomicBool>) -> Result<SpawnedBackend, String>
            + Send
            + 'static,
    {
        let shared = Arc::new(WorkerShared {
            state: Mutex::new(WorkerState {
                next_generation: 0,
                stop_up_to: 0,
                pending: None,
                shutdown: false,
            }),
            wake: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let starter: BackendStarter = Box::new(starter);
        let thread = std::thread::Builder::new()
            .name("hc-audio-worker".into())
            .spawn(move || worker_loop(worker_shared, starter))
            .ok();
        Self { shared, thread }
    }

    fn submit(&self, req: PlaybackRequest) -> Box<dyn AudioPlayerHandle> {
        let (offset, remaining) = pcm_slice_range(&req);
        if remaining == 0 {
            return Box::new(FinishedHandle);
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let kill_gate = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(PlaybackPoll::Running));

        let generation = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state.next_generation = state.next_generation.saturating_add(1);
            let generation = state.next_generation;
            // Supersede any older running or queued playback so rapid seeks
            // coalesce cleanly onto the latest request.
            state.stop_up_to = state.stop_up_to.max(generation.saturating_sub(1));
            if let Some(superseded) = state.pending.replace(PendingStart {
                generation,
                req,
                offset,
                remaining,
                cancelled: Arc::clone(&cancelled),
                kill_gate: Arc::clone(&kill_gate),
                status: Arc::clone(&status),
            }) {
                superseded.cancelled.store(true, Ordering::Release);
                *superseded
                    .status
                    .lock()
                    .unwrap_or_else(|err| err.into_inner()) = PlaybackPoll::Finished;
            }
            generation
        };
        self.shared.wake.notify_all();

        Box::new(HostWorkerHandle {
            generation,
            shared: Arc::clone(&self.shared),
            cancelled,
            kill_gate,
            status,
        })
    }
}

impl Drop for HostAudioWorker {
    fn drop(&mut self) {
        {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state.shutdown = true;
            state.stop_up_to = u64::MAX;
            if let Some(pending) = state.pending.take() {
                pending.cancelled.store(true, Ordering::Release);
            }
        }
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct HostWorkerHandle {
    generation: u64,
    shared: Arc<WorkerShared>,
    cancelled: Arc<AtomicBool>,
    kill_gate: Arc<Mutex<Option<i32>>>,
    status: Arc<Mutex<PlaybackPoll>>,
}

impl AudioPlayerHandle for HostWorkerHandle {
    fn poll_status(&mut self) -> PlaybackPoll {
        self.status
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    fn stop(&mut self) {
        // Mark cancelled before touching `kill_gate` so a concurrently
        // finishing spawn cannot publish a PID after we checked.
        self.cancelled.store(true, Ordering::Release);
        let pid = {
            let mut gate = self.kill_gate.lock().unwrap_or_else(|err| err.into_inner());
            gate.take()
        };
        if let Some(pid) = pid {
            // Non-blocking immediate audio cutoff; child reaping and temp WAV
            // cleanup happen asynchronously on the background worker thread.
            send_sigkill(pid);
        }
        {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.generation == self.generation)
            {
                state.pending = None;
            }
            state.stop_up_to = state.stop_up_to.max(self.generation);
        }
        self.shared.wake.notify_all();
    }
}

impl Drop for HostWorkerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct RunningPlayback {
    generation: u64,
    player_name: &'static str,
    child: Child,
    kill_gate: Arc<Mutex<Option<i32>>>,
    stderr_rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    cancelled: Arc<AtomicBool>,
    status: Arc<Mutex<PlaybackPoll>>,
    #[cfg(target_os = "macos")]
    _temp_wav: Option<super::file_preview_audio::TempAudioFile>,
}

impl RunningPlayback {
    fn terminate_and_reap(mut self) {
        self.cancelled.store(true, Ordering::Release);
        let pid = {
            let mut gate = self.kill_gate.lock().unwrap_or_else(|err| err.into_inner());
            gate.take()
        };
        if let Some(pid) = pid {
            send_sigkill(pid);
        }
        let _ = self.child.wait();
        // `_temp_wav` drops here, strictly after `afplay` has been reaped.
    }
}

fn worker_loop(shared: Arc<WorkerShared>, starter: BackendStarter) {
    let mut active: Option<RunningPlayback> = None;

    loop {
        if let Some(running) = active.as_ref() {
            let should_stop = {
                let state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
                state.shutdown
                    || state.pending.is_some()
                    || running.generation <= state.stop_up_to
                    || running.cancelled.load(Ordering::Acquire)
            };
            if should_stop {
                if let Some(running) = active.take() {
                    running.terminate_and_reap();
                }
                continue;
            }

            let wait_result = {
                let running = active.as_mut().expect("active playback checked above");
                let mut gate = running
                    .kill_gate
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                let res = running.child.try_wait();
                if !matches!(res, Ok(None)) {
                    *gate = None;
                }
                res
            };

            match wait_result {
                Ok(None) => {
                    let state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
                    if state.shutdown
                        || state.pending.is_some()
                        || active
                            .as_ref()
                            .is_some_and(|r| r.generation <= state.stop_up_to)
                    {
                        continue;
                    }
                    let _ = shared.wake.wait_timeout(state, ACTIVE_POLL_INTERVAL);
                }
                Ok(Some(exit_status)) => {
                    let running = active.take().expect("active playback present");
                    let poll = if exit_status.success() || running.cancelled.load(Ordering::Acquire)
                    {
                        PlaybackPoll::Finished
                    } else {
                        let detail = running
                            .stderr_rx
                            .and_then(|rx| rx.recv_timeout(STDERR_DRAIN_WAIT).ok().flatten())
                            .unwrap_or_else(|| format!("exited with {exit_status}"));
                        PlaybackPoll::Failed(format!("{}: {detail}", running.player_name))
                    };
                    *running.status.lock().unwrap_or_else(|err| err.into_inner()) = poll;
                }
                Err(err) => {
                    let running = active.take().expect("active playback present");
                    let poll = if running.cancelled.load(Ordering::Acquire) {
                        PlaybackPoll::Finished
                    } else {
                        PlaybackPoll::Failed(format!("{}: {err}", running.player_name))
                    };
                    *running.status.lock().unwrap_or_else(|err| err.into_inner()) = poll;
                }
            }
            continue;
        }

        let pending = {
            let mut state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
            loop {
                if let Some(pending) = state.pending.take() {
                    if state.shutdown
                        || pending.generation <= state.stop_up_to
                        || pending.cancelled.load(Ordering::Acquire)
                    {
                        continue;
                    }
                    break Some(pending);
                }
                if state.shutdown {
                    break None;
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(|err| err.into_inner());
            }
        };

        let Some(pending) = pending else {
            break;
        };

        match starter(
            &pending.req,
            pending.offset,
            pending.remaining,
            &pending.cancelled,
        ) {
            Ok(mut spawned) => {
                let raw_pid = i32::try_from(spawned.child.id()).ok();
                let aborted = {
                    let mut gate = pending
                        .kill_gate
                        .lock()
                        .unwrap_or_else(|err| err.into_inner());
                    if pending.cancelled.load(Ordering::Acquire) {
                        true
                    } else {
                        *gate = raw_pid;
                        false
                    }
                };
                let superseded = aborted || {
                    let state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
                    state.shutdown
                        || state.pending.is_some()
                        || pending.generation <= state.stop_up_to
                };
                if superseded {
                    let pid = {
                        let mut gate = pending
                            .kill_gate
                            .lock()
                            .unwrap_or_else(|err| err.into_inner());
                        gate.take()
                    };
                    if let Some(pid) = pid {
                        send_sigkill(pid);
                    } else {
                        let _ = spawned.child.kill();
                    }
                    let _ = spawned.child.wait();
                } else {
                    active = Some(RunningPlayback {
                        generation: pending.generation,
                        player_name: spawned.player_name,
                        child: spawned.child,
                        kill_gate: pending.kill_gate,
                        stderr_rx: spawned.stderr_rx,
                        cancelled: pending.cancelled,
                        status: pending.status,
                        #[cfg(target_os = "macos")]
                        _temp_wav: spawned._temp_wav,
                    });
                }
            }
            Err(err) => {
                if !pending.cancelled.load(Ordering::Acquire) {
                    *pending.status.lock().unwrap_or_else(|err| err.into_inner()) =
                        PlaybackPoll::Failed(err);
                }
            }
        }
    }
}

#[cfg(unix)]
fn send_sigkill(pid: i32) {
    if pid > 0 {
        // SAFETY: `pid` is taken while holding `kill_gate`, which is cleared
        // before `child.try_wait()` or `child.wait()` reaps the process, so the
        // PID cannot have been recycled by the OS.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn send_sigkill(_pid: i32) {}

fn spawn_stderr_drain(
    stderr: Option<ChildStderr>,
) -> Option<std::sync::mpsc::Receiver<Option<String>>> {
    let mut stderr = stderr?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name("hc-audio-stderr".into())
        .spawn(move || {
            let mut captured = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if captured.len() < MAX_STDERR_CAPTURE_BYTES {
                            let take = (MAX_STDERR_CAPTURE_BYTES - captured.len()).min(n);
                            captured.extend_from_slice(&buf[..take]);
                        }
                    }
                }
            }
            let _ = tx.send(first_nonempty_line(&captured));
        });
    Some(rx)
}

fn first_nonempty_line(buf: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(buf);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

#[cfg_attr(test, allow(dead_code))]
fn spawn_platform_backend(
    req: &PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: &Arc<AtomicBool>,
) -> Result<SpawnedBackend, String> {
    #[cfg(target_os = "macos")]
    {
        spawn_macos_afplay(req, offset, remaining, cancelled)
    }
    #[cfg(not(target_os = "macos"))]
    {
        spawn_stdin_wav_player(req, offset, remaining, cancelled)
    }
}

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn spawn_macos_afplay(
    req: &PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: &Arc<AtomicBool>,
) -> Result<SpawnedBackend, String> {
    let program = find_in_path("afplay")
        .or_else(|| {
            let sys = PathBuf::from("/usr/bin/afplay");
            sys.is_file().then_some(sys)
        })
        .ok_or_else(|| "No host audio player found (afplay missing)".to_owned())?;
    let (temp_wav, mut out) = super::file_preview_audio::create_private_temp_file("wav")?;
    let data_bytes = remaining.min(u64::from(u32::MAX - 36)) as u32;
    let header = build_wav_header(req.sample_rate, req.channels, data_bytes);
    out.write_all(&header)
        .map_err(|err| format!("Failed to prepare WAV playback buffer: {err}"))?;
    let mut src = std::fs::File::open(&req.pcm_path)
        .map_err(|err| format!("Failed to read decoded audio buffer: {err}"))?;
    src.seek(SeekFrom::Start(offset))
        .map_err(|err| format!("Failed to seek decoded audio buffer: {err}"))?;
    let mut left = usize::try_from(data_bytes).unwrap_or(0);
    let mut buf = [0u8; 64 * 1024];
    while left > 0 {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        let want = buf.len().min(left);
        let n = src
            .read(&mut buf[..want])
            .map_err(|err| format!("Failed to read decoded audio buffer: {err}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|err| format!("Failed to write WAV playback slice: {err}"))?;
        left -= n;
    }
    out.flush()
        .map_err(|err| format!("Failed to flush WAV playback slice: {err}"))?;
    drop(out);
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }

    let mut child = Command::new(program)
        .arg(temp_wav.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("afplay: {err}"))?;
    let stderr_rx = spawn_stderr_drain(child.stderr.take());
    Ok(SpawnedBackend {
        player_name: "afplay",
        child,
        stderr_rx,
        _temp_wav: Some(temp_wav),
    })
}

#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
fn spawn_stdin_wav_player(
    req: &PlaybackRequest,
    offset: u64,
    remaining: u64,
    cancelled: &Arc<AtomicBool>,
) -> Result<SpawnedBackend, String> {
    let Some((name, program, args)) = detect_stdin_wav_player() else {
        return Err(
            "No host audio player found (install pipewire, pulseaudio, ffmpeg, sox, or alsa-utils)"
                .into(),
        );
    };
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("{name}: {err}"))?;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{name}: failed to open audio input pipe"));
    };
    let stderr_rx = spawn_stderr_drain(child.stderr.take());
    let cancel_thread = Arc::clone(cancelled);
    let pcm_path = req.pcm_path.clone();
    let sample_rate = req.sample_rate;
    let channels = req.channels;
    let data_bytes = remaining.min(u64::from(u32::MAX - 36)) as u32;

    let _ = std::thread::Builder::new()
        .name("hc-audio-feed".into())
        .spawn(move || {
            let Ok(mut src) = std::fs::File::open(pcm_path) else {
                return;
            };
            if src.seek(SeekFrom::Start(offset)).is_err() {
                return;
            }
            let header = build_wav_header(sample_rate, channels, data_bytes);
            if stdin.write_all(&header).is_err() {
                return;
            }
            let mut left = usize::try_from(data_bytes).unwrap_or(0);
            let mut buf = [0u8; 16 * 1024];
            while left > 0 && !cancel_thread.load(Ordering::Relaxed) {
                let want = buf.len().min(left);
                match src.read(&mut buf[..want]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdin.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        left -= n;
                    }
                }
            }
            let _ = stdin.flush();
        });

    Ok(SpawnedBackend {
        player_name: name,
        child,
        stderr_rx,
    })
}

#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
fn detect_stdin_wav_player() -> Option<(&'static str, PathBuf, &'static [&'static str])> {
    if pipewire_socket_present()
        && let Some(path) = find_in_path("pw-play")
    {
        return Some(("pw-play", path, &["-"]));
    }
    const CANDIDATES: &[(&str, &[&str])] = &[
        ("paplay", &[]),
        ("pw-play", &["-"]),
        (
            "ffplay",
            &["-nodisp", "-autoexit", "-loglevel", "error", "-i", "pipe:0"],
        ),
        ("play", &["-q", "-t", "wav", "-"]),
        ("aplay", &["-q", "-t", "wav", "-"]),
    ];
    for &(name, args) in CANDIDATES {
        if let Some(path) = find_in_path(name) {
            return Some((name, path, args));
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
#[cfg_attr(test, allow(dead_code))]
fn pipewire_socket_present() -> bool {
    if std::env::var_os("PIPEWIRE_REMOTE").is_some() {
        return true;
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .is_some_and(|dir| dir.join("pipewire-0").exists())
}

#[cfg_attr(test, allow(dead_code))]
fn find_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
#[cfg_attr(test, allow(dead_code))]
fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
#[cfg_attr(test, allow(dead_code))]
fn is_executable_file(path: &std::path::Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn sample_req(start_ms: u64) -> PlaybackRequest {
        PlaybackRequest {
            pcm_path: PathBuf::from("/dev/null"),
            sample_rate: 8000,
            channels: 1,
            pcm_bytes: 160_000,
            start_ms,
        }
    }

    #[test]
    fn rapid_seeks_coalesce_to_latest_generation_off_loop() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let started = Arc::new(Mutex::new(Vec::<u64>::new()));
        let started_clone = Arc::clone(&started);

        let worker = HostAudioWorker::new(move |req, _offset, _remaining, _cancelled| {
            let mut log = started_clone.lock().unwrap();
            log.push(req.start_ms);
            let first = log.len() == 1;
            drop(log);
            if first {
                let _ = entered_tx.send(());
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2));
            }
            let mut child = Command::new("sh")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            let stderr_rx = spawn_stderr_drain(child.stderr.take());
            Ok(SpawnedBackend {
                player_name: "stub",
                child,
                stderr_rx,
                #[cfg(target_os = "macos")]
                _temp_wav: None,
            })
        });

        let mut h1 = worker.submit(sample_req(0));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker enters first start");

        // Rapidly queue four seeks while the first start is still executing.
        let mut h2 = worker.submit(sample_req(1000));
        let mut h3 = worker.submit(sample_req(2000));
        let mut h4 = worker.submit(sample_req(3000));
        let mut h5 = worker.submit(sample_req(4000));
        assert_eq!(h2.poll_status(), PlaybackPoll::Finished);
        assert_eq!(h3.poll_status(), PlaybackPoll::Finished);
        assert_eq!(h4.poll_status(), PlaybackPoll::Finished);

        let _ = release_tx.send(());

        let deadline = Instant::now() + Duration::from_secs(2);
        while h5.poll_status() == PlaybackPoll::Running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(h5.poll_status(), PlaybackPoll::Finished);
        h1.stop();

        let log = started.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![0, 4000],
            "intermediate seeks must be coalesced away"
        );
    }

    #[test]
    fn stop_returns_immediately_without_blocking_on_child_wait() {
        let (spawned_tx, spawned_rx) = mpsc::channel();
        let worker = HostAudioWorker::new(move |_req, _offset, _remaining, _cancelled| {
            let mut child = Command::new("sh")
                .args(["-c", "sleep 30"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            let stderr_rx = spawn_stderr_drain(child.stderr.take());
            let _ = spawned_tx.send(());
            Ok(SpawnedBackend {
                player_name: "stub",
                child,
                stderr_rx,
                #[cfg(target_os = "macos")]
                _temp_wav: None,
            })
        });

        let mut handle = worker.submit(sample_req(0));
        spawned_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("child spawned");

        let start = Instant::now();
        handle.stop();
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "stop() must stay non-blocking on the UI thread"
        );
    }

    #[test]
    fn verbose_stderr_on_failure_drains_without_deadlock_and_surfaces_first_line() {
        let worker = HostAudioWorker::new(move |_req, _offset, _remaining, _cancelled| {
            // Emit >128 KiB to stderr (larger than Linux pipe buffer) before failing.
            let mut child = Command::new("sh")
                .args([
                    "-c",
                    "printf 'audio device busy\\n' >&2; head -c 140000 /dev/zero | tr '\\0' 'x' >&2; exit 2",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            let stderr_rx = spawn_stderr_drain(child.stderr.take());
            Ok(SpawnedBackend {
                player_name: "stub-audio",
                child,
                stderr_rx,
                #[cfg(target_os = "macos")]
                _temp_wav: None,
            })
        });

        let mut handle = worker.submit(sample_req(0));
        let deadline = Instant::now() + Duration::from_secs(3);
        let status = loop {
            let poll = handle.poll_status();
            if poll != PlaybackPoll::Running || Instant::now() >= deadline {
                break poll;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            status,
            PlaybackPoll::Failed("stub-audio: audio device busy".into())
        );
    }
}
