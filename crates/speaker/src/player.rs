//! Plays PCM16 24 kHz mono through aplay and reports when playback starts and ends.
//!
//! Audio is queued and fed to aplay by its own thread, so the socket reader never blocks
//! and a "stop" lands at once, even mid-reply: it clears the queue and kills aplay.

use std::collections::VecDeque;
use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

const RATE: u64 = 24_000;

#[derive(Default)]
struct State {
    queue: VecDeque<Vec<u8>>,
    aplay: Option<(Child, ChildStdin)>,
    ends: Option<Instant>, // when everything queued so far will have played
    epoch: u64,            // bumped by stop(), so a write in flight doesn't restart a dead aplay
}

#[derive(Clone)]
pub struct Player {
    state: Arc<(Mutex<State>, Condvar)>,
    events: mpsc::UnboundedSender<bool>,
}

impl Player {
    /// `events` receives true when playback starts and false when it ends or is stopped.
    pub fn new(events: mpsc::UnboundedSender<bool>) -> Self {
        let p = Player { state: Arc::default(), events };
        let feeder = p.clone();
        thread::spawn(move || feeder.feed());
        let watcher = p.clone();
        thread::spawn(move || watcher.watch());
        p
    }

    pub fn play(&self, pcm: Vec<u8>) {
        let (lock, cv) = &*self.state;
        let mut s = lock.lock().unwrap();
        let now = Instant::now();
        let from = s.ends.filter(|e| *e > now).unwrap_or(now);
        if s.ends.is_none() {
            let _ = self.events.send(true);
        }
        s.ends = Some(from + Duration::from_micros(pcm.len() as u64 / 2 * 1_000_000 / RATE));
        s.queue.push_back(pcm);
        cv.notify_all();
    }

    pub fn stop(&self) {
        let (lock, _) = &*self.state;
        let mut s = lock.lock().unwrap();
        s.queue.clear();
        s.epoch += 1;
        if let Some((mut child, stdin)) = s.aplay.take() {
            let _ = child.kill();
            drop(stdin);
            thread::spawn(move || child.wait());
        }
        if s.ends.take().is_some() {
            let _ = self.events.send(false);
        }
    }

    fn feed(&self) {
        let (lock, cv) = &*self.state;
        let mut s = lock.lock().unwrap();
        loop {
            while s.queue.is_empty() {
                s = cv.wait(s).unwrap();
            }
            let pcm = s.queue.pop_front().unwrap();
            if s.aplay.is_none() {
                match start_aplay() {
                    Ok(a) => s.aplay = Some(a),
                    Err(e) => {
                        log::warn!("aplay: {e}");
                        continue;
                    }
                }
            }
            let epoch = s.epoch;
            let mut stdin = s.aplay.as_mut().unwrap().1.try_clone_fd();
            drop(s);
            let ok = stdin.write_all(&pcm).is_ok(); // blocks while aplay's buffer is full
            s = lock.lock().unwrap();
            if !ok && s.epoch == epoch {
                s.aplay = None; // aplay died on its own: start a new one next time
            }
        }
    }

    /// Ends playback once the queued audio has had time to play, and closes aplay.
    fn watch(&self) {
        loop {
            thread::sleep(Duration::from_millis(100));
            let (lock, _) = &*self.state;
            let mut s = lock.lock().unwrap();
            let done = s.queue.is_empty() && s.ends.is_some_and(|e| Instant::now() > e + Duration::from_millis(250));
            if done {
                s.ends = None;
                if let Some((mut child, stdin)) = s.aplay.take() {
                    drop(stdin); // lets aplay drain and exit
                    thread::spawn(move || child.wait());
                }
                let _ = self.events.send(false);
            }
        }
    }
}

fn start_aplay() -> std::io::Result<(Child, ChildStdin)> {
    let mut child = Command::new("aplay")
        .args(["-q", "-t", "raw", "-f", "S16_LE", "-r", "24000", "-c", "1", "-D", "default", "--buffer-time=200000"])
        .stdin(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take().expect("piped");
    Ok((child, stdin))
}

trait TryCloneFd {
    fn try_clone_fd(&self) -> std::fs::File;
}

impl TryCloneFd for ChildStdin {
    /// A second handle to aplay's stdin, so the write can happen without holding the lock.
    fn try_clone_fd(&self) -> std::fs::File {
        use std::os::fd::{AsFd, OwnedFd};
        let fd: OwnedFd = self.as_fd().try_clone_to_owned().expect("dup");
        std::fs::File::from(fd)
    }
}
