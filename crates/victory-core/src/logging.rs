//! One tracing setup for every binary.
//!
//! Filter with `VICTORY_LOG` (falls back to `RUST_LOG`), e.g.
//! `VICTORY_LOG=victory_loader=trace,info`. Debug and trace output exist
//! only in builds with the `diagnostics` feature; a plain release build
//! logs info and above whatever the filter asks for.
//!
//! Set `VICTORY_LOG_FILE=/path/to/run.log` to mirror all log lines to a file
//! in addition to stderr (ANSI escapes disabled so the saved log is plain text).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// Lines written by a thread of their own (`victory-log`), so no thread of
/// the layer waits for the console or the disk: with the launcher's console
/// window, threads that logged stood 70-150 ms on the shared writer while
/// the console drew (timeline 2026-11-30, `victory_core::logging` waits on
/// the heap-sync, list and records threads). Warnings and errors still wait
/// until they (and every line before them) are written, so none is lost
/// when the process ends right after one.
struct Sink {
    state: Mutex<Pending>,
    work: Condvar,
    done: Condvar,
}

#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    /// Bytes handed in since the start, and bytes written of them.
    queued: u64,
    written: u64,
}

/// Lines held at most before a writer waits for them to be written.
const MOST_PENDING: usize = 32 << 20;

impl Sink {
    fn start(file: Option<File>) -> Arc<Sink> {
        let sink = Arc::new(Sink {
            state: Mutex::new(Pending::default()),
            work: Condvar::new(),
            done: Condvar::new(),
        });
        let worker = Arc::clone(&sink);
        let spawned = std::thread::Builder::new()
            .name("victory-log".into())
            .spawn(move || worker.run(file));
        if spawned.is_err() {
            // No thread: nothing would ever be written.
            panic!("victory-core: could not start the log writer thread");
        }
        sink
    }

    fn run(&self, mut file: Option<File>) {
        let mut stderr = io::stderr();
        let mut chunk = Vec::new();
        loop {
            let upto = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                while st.bytes.is_empty() {
                    st = self.work.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                std::mem::swap(&mut chunk, &mut st.bytes);
                st.queued
            };
            let _ = stderr.write_all(&chunk);
            if let Some(f) = file.as_mut() {
                let _ = f.write_all(&chunk);
            }
            chunk.clear();
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.written = upto;
            self.done.notify_all();
        }
    }

    /// Hands `buf` in; waits until it is written if `wait`, or while too
    /// much is pending.
    fn push(&self, buf: &[u8], wait: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while st.bytes.len() > MOST_PENDING {
            st = self.done.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        st.bytes.extend_from_slice(buf);
        st.queued += buf.len() as u64;
        let ticket = st.queued;
        self.work.notify_one();
        if wait {
            while st.written < ticket {
                st = self.done.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// Waits until everything handed in so far is written.
    fn flush(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let ticket = st.queued;
        while st.written < ticket {
            st = self.done.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Whether a formatted line is a warning or an error: its level is the
/// first word after the timestamp.
fn urgent(buf: &[u8]) -> bool {
    let Some(space) = buf.iter().position(|&b| b == b' ') else {
        return false;
    };
    let rest = &buf[space..];
    let start = rest.iter().position(|&b| b != b' ').unwrap_or(rest.len());
    let level = &rest[start..];
    level.starts_with(b"WARN") || level.starts_with(b"ERROR")
}

#[derive(Clone)]
struct TeeMakeWriter {
    sink: Arc<Sink>,
}

struct TeeWriter {
    sink: Arc<Sink>,
}

impl<'a> MakeWriter<'a> for TeeMakeWriter {
    type Writer = TeeWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeWriter {
            sink: Arc::clone(&self.sink),
        }
    }
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sink.push(buf, urgent(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush();
        Ok(())
    }
}

fn open_log_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
}

pub fn init(default_level: &str) {
    let filter = std::env::var("VICTORY_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(default_level));

    let log_file = std::env::var_os("VICTORY_LOG_FILE")
        .filter(|v| !v.is_empty())
        .and_then(|p| open_log_file(Path::new(&p)).ok());

    let tee = TeeMakeWriter {
        sink: Sink::start(log_file),
    };
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_ansi(false)
                .with_writer(tee),
        )
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_log_file_creates_parent_dirs_and_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("logs").join("run.log");

        {
            let mut f = open_log_file(&path).unwrap();
            f.write_all(b"first run\n").unwrap();
        }
        {
            let mut f = open_log_file(&path).unwrap();
            f.write_all(b"second run\n").unwrap();
        }

        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "second run\n");
    }

    #[test]
    fn tee_writer_mirrors_output_to_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tee.log");
        let file = open_log_file(&path).unwrap();
        let make = TeeMakeWriter {
            sink: Sink::start(Some(file)),
        };

        let mut writer = make.make_writer();
        writer.write_all(b"hello log
").unwrap();
        writer.flush().unwrap();
        let mut writer = make.make_writer();
        writer.write_all(b"2026-11-30T00:00:00.000000Z ERROR x: written at once
").unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "hello log
2026-11-30T00:00:00.000000Z ERROR x: written at once
");
    }

    #[test]
    fn warnings_and_errors_are_urgent() {
        assert!(urgent(b"2026-11-30T07:30:36.190211Z  WARN victory_gpu: x"));
        assert!(urgent(b"2026-11-30T07:30:36.190211Z ERROR victory_gpu: x"));
        assert!(!urgent(b"2026-11-30T07:30:36.190211Z  INFO victory_gpu: a WARN later"));
        assert!(!urgent(b"hello log"));
    }
}
