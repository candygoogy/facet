//! Core and video each own one run file. Only the tracing worker trims it.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tracing_appender::non_blocking::{ErrorCounter, WorkerGuard};
use tracing_subscriber::fmt::{format::Writer, time::FormatTime};
use windows::Win32::System::SystemInformation::GetLocalTime;

#[cfg(test)]
mod tests;

const CAP: u64 = 2 * 1024 * 1024;
const HEAD: usize = 256 * 1024;
const TAIL: usize = 1024 * 1024;
const RETRY: u64 = 64 * 1024;
const MARK: &[u8] = b"[... earlier log entries omitted ...]\n";
const KEEP: usize = 5;
static CORE_FILE: OnceLock<String> = OnceLock::new();

/// Passed only to the video child. Its value is validated before logging.
pub const PARENT: &str = "FACET_PARENT_RUN";

/// The name for linking a child to this Core, or empty when logging is unavailable.
pub fn parent() -> &'static str {
    CORE_FILE.get().map_or("", String::as_str)
}

/// The two independent retention sets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// The resident app.
    Core,
    /// The video helper.
    Helper,
}

impl Role {
    fn prefix(self) -> &'static str {
        match self {
            Self::Core => "facet-",
            Self::Helper => "facet-helper-",
        }
    }

    fn daily(self, name: &str) -> bool {
        let stamp = match self {
            Self::Core => name
                .strip_prefix("facet.")
                .or_else(|| name.strip_prefix("snip.")),
            Self::Helper => name.strip_prefix("video-helper."),
        };
        stamp.and_then(|s| s.strip_suffix(".log")).is_some_and(date)
    }

    /// Includes the previous daily format for the test and speed readers.
    pub fn matches(self, name: &str) -> bool {
        self.key(name).is_some() || self.daily(name)
    }

    /// Local stamp and numeric tie breaker, so -10 sorts after -9.
    pub fn key(self, name: &str) -> Option<(&str, u32)> {
        let stem = name.strip_prefix(self.prefix())?.strip_suffix(".log")?;
        let stamp = stem.get(..19)?;
        if !date(stamp.get(..10)?) || stamp.as_bytes()[10] != b'_' || !clock(stamp.get(11..)?) {
            return None;
        }
        let n = match &stem[19..] {
            "" => 1,
            suffix => {
                let digits = suffix.strip_prefix('-')?;
                if !digits.as_bytes().iter().all(u8::is_ascii_digit) || digits.starts_with('0') {
                    return None;
                }
                digits.parse::<u32>().ok().filter(|&n| n >= 2)?
            }
        };
        Some((stamp, n))
    }
}

/// Old daily files precede run logs. Sort same-second runs numerically.
pub fn compare_files(a: &Path, b: &Path) -> std::cmp::Ordering {
    fn key(p: &Path) -> Option<(&str, u32)> {
        let n = p.file_name()?.to_str()?;
        Role::Core.key(n).or_else(|| Role::Helper.key(n))
    }
    key(a).cmp(&key(b)).then_with(|| a.cmp(b))
}

fn date(s: &str) -> bool {
    if !pattern(s, b"0000-00-00") {
        return false;
    }
    let y = s[..4].parse::<u32>().unwrap_or(0);
    let days = match &s[5..7] {
        "02" if y.is_multiple_of(400) || (y.is_multiple_of(4) && !y.is_multiple_of(100)) => 29,
        "02" => 28,
        "04" | "06" | "09" | "11" => 30,
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        _ => return false,
    };
    y > 0 && (1..=days).contains(&s[8..].parse::<u32>().unwrap_or(0))
}

fn pattern(s: &str, shape: &[u8]) -> bool {
    s.len() == shape.len()
        && s.bytes().zip(shape).all(|(c, &p)| {
            if p == b'0' {
                c.is_ascii_digit()
            } else {
                c == p
            }
        })
}

fn clock(s: &str) -> bool {
    pattern(s, b"00-00-00") && &s[..2] < "24" && &s[3..5] < "60" && &s[6..] < "60"
}

struct Clock(Instant);

impl FormatTime for Clock {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        // SAFETY: plain call with no arguments.
        let t = unsafe { GetLocalTime() };
        let utc = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        write!(
            w,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} [{:.3}] utc_ms={}",
            t.wYear,
            t.wMonth,
            t.wDay,
            t.wHour,
            t.wMinute,
            t.wSecond,
            t.wMilliseconds,
            self.0.elapsed().as_secs_f64(),
            utc.as_millis()
        )
    }
}

/// Starts the asynchronous writer. Keep its guard until normal shutdown.
pub fn init(dir: &Path, role: Role) -> Option<WorkerGuard> {
    let start = Instant::now();
    // SAFETY: plain call with no arguments.
    let t = unsafe { GetLocalTime() };
    let stamp = format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    let file = Run::create(dir, role, &stamp).ok()?;
    let name = file.path.file_name()?.to_str()?.to_owned();
    let counters = file.drops.clone();
    let (writer, guard) = tracing_appender::non_blocking(file);
    let _ = counters.set(writer.error_counter());
    tracing_subscriber::fmt()
        .with_timer(Clock(start))
        .with_writer(writer)
        .with_ansi(false)
        .with_target(false)
        .with_max_level(tracing::Level::INFO)
        .try_init()
        .ok()?;
    if role == Role::Core {
        let _ = CORE_FILE.set(name);
        tracing::info!(version = env!("CARGO_PKG_VERSION"), "Core started");
    } else {
        let source = std::env::var(PARENT)
            .ok()
            .filter(|s| Role::Core.key(s).is_some());
        tracing::info!(
            parent = source.as_deref().unwrap_or("unknown"),
            version = env!("CARGO_PKG_VERSION"),
            "video helper started"
        );
    }
    Some(guard)
}

// The data handle must close for atomic replacement. Keep a separate
// exclusive lease across that gap, including a failed reopen. Windows
// removes it on process exit even if the tracing worker never shuts down.
fn lease(path: &Path) -> io::Result<File> {
    use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(path.with_extension("log.active"))
}

struct Run {
    _lease: File,
    path: PathBuf,
    file: Option<File>,
    size: u64,
    retry: u64,
    day: String,
    drops: std::sync::Arc<OnceLock<ErrorCounter>>,
    last_drops: usize,
    errors: usize,
}

impl Run {
    fn create(dir: &Path, role: Role, stamp: &str) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        // Pruning may have removed the unsuffixed file while later runs
        // in that same second remain. Do not reuse its lower number.
        let previous = fs::read_dir(dir)?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let (time, n) = role.key(name.to_str()?)?;
                (time == stamp).then_some(n)
            })
            .max()
            .unwrap_or(0);
        for n in previous.saturating_add(1)..=previous.saturating_add(1000) {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!("-{n}")
            };
            let name = format!("{}{stamp}{suffix}.log", role.prefix());
            let path = dir.join(&name);
            // Deny deletion while the file is active, including when another
            // helper launches during a long recording.
            let guard = match lease(&path) {
                Ok(guard) => guard,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            let file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(1)
                .open(&path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            prune(dir, role, &name);
            return Ok(Self {
                path,
                file: Some(file),
                _lease: guard,
                size: 0,
                retry: 0,
                day: stamp[..10].into(),
                drops: Default::default(),
                last_drops: 0,
                errors: 0,
            });
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn append(&mut self, data: &[u8]) -> io::Result<()> {
        if self.size + data.len() as u64 > CAP && self.size >= self.retry {
            self.file.take();
            match replace_trimmed(&self.path) {
                Ok(size) => {
                    self.size = size;
                    self.retry = 0;
                }
                Err(_) => self.retry = self.size + RETRY,
            }
        }
        if self.file.is_none() {
            let file = OpenOptions::new()
                .append(true)
                .create(true)
                .share_mode(1)
                .open(&self.path)?;
            self.size = file.metadata()?.len();
            self.file = Some(file);
        }
        if let Some(file) = &mut self.file {
            if let Err(e) = file.write_all(data) {
                self.file.take();
                return Err(e);
            }
            self.size += data.len() as u64;
        }
        Ok(())
    }

    fn record(&mut self, data: &[u8]) -> io::Result<()> {
        // One queue item per event. Indent continuation lines so they cannot
        // masquerade as a record start, even in a multi-line error.
        let mut line = Vec::new();
        let data = if data.len() > HEAD {
            b"[oversized log entry omitted]\n".as_slice()
        } else if data.strip_suffix(b"\n").unwrap_or(data).contains(&b'\n') {
            for (i, part) in data.split_inclusive(|&b| b == b'\n').enumerate() {
                if i != 0 {
                    line.push(b' ');
                }
                line.extend_from_slice(part);
            }
            &line
        } else {
            data
        };
        if !data.starts_with(self.day.as_bytes())
            && let Some(end) = data.iter().position(|&b| b == b']')
            && let Ok(prefix) = std::str::from_utf8(&data[..=end])
            && let Some(day) = prefix.get(..10)
            && day != self.day
            && date(day)
        {
            self.append(
                format!(
                    "{prefix} INFO still running version={}\n",
                    env!("CARGO_PKG_VERSION")
                )
                .as_bytes(),
            )?;
            day.clone_into(&mut self.day);
        }
        let dropped = self.drops.get().map_or(0, ErrorCounter::dropped_lines);
        if dropped != self.last_drops || self.errors != 0 {
            self.append(
                format!(
                    "WARN log health dropped={} io_errors={}\n",
                    dropped.saturating_sub(self.last_drops),
                    self.errors
                )
                .as_bytes(),
            )?;
            self.errors = 0;
            self.last_drops = dropped;
        }
        self.append(data)
    }
}

impl Write for Run {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Err(e) = self.record(buf) {
            self.errors = self.errors.saturating_add(1);
            return Err(e);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    } // File is unbuffered.
}

fn prune(dir: &Path, role: Role, current: &str) {
    let mut previous = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name == current || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if let Some((stamp, n)) = role.key(&name) {
            previous.push((stamp.to_owned(), n, entry.path()));
        } else if role.daily(&name) {
            let _ = fs::remove_file(entry.path());
        } else if let Some(base) = name.strip_suffix(".trim")
            && role.key(base).is_some()
            && let Ok(_guard) = lease(&dir.join(base))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    previous.sort_unstable();
    for (_, _, path) in previous.into_iter().rev().skip(KEEP - 1) {
        if let Ok(_guard) = lease(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

// Read only the two ends: a locked log may have grown arbitrarily past CAP.
fn replace_trimmed(path: &Path) -> io::Result<u64> {
    let mut old = File::open(path)?;
    let len = old.metadata()?.len();
    if len <= (HEAD + TAIL) as u64 {
        return Ok(len);
    }
    let mut head = vec![0; HEAD + 1];
    old.read_exact(&mut head)?;
    let end = head
        .windows(2)
        .rposition(|w| w[0] == b'\n' && w[1] != b' ')
        .map_or(0, |i| i + 1);
    head.truncate(end);
    // A previous trim can leave the marker straddling HEAD. The
    // partial marker is already excluded by the record boundary above.
    if let Some(mark) = head
        .windows(MARK.len())
        .enumerate()
        .find_map(|(i, w)| (w == MARK && (i == 0 || head[i - 1] == b'\n')).then_some(i))
    {
        head.truncate(mark);
    }
    old.seek(SeekFrom::End(-(TAIL as i64) - 1))?;
    let mut tail = vec![0; TAIL + 1];
    old.read_exact(&mut tail)?;
    drop(old);
    let start = tail
        .windows(2)
        .position(|w| w[0] == b'\n' && w[1] != b' ')
        .map_or(tail.len(), |i| i + 1);
    let tmp = path.with_extension("log.trim");
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&tmp)?;
    let result = (|| {
        out.write_all(&head)?;
        out.write_all(MARK)?;
        out.write_all(&tail[start..])?;
        out.sync_all()?;
        drop(out);
        fs::rename(&tmp, path)?;
        Ok((head.len() + MARK.len() + tail.len() - start) as u64)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Run a single-threaded scenario with its own in-memory event sink.
///
/// Another test's thread, which listens to nothing, may be the first to reach a message of
/// `f`. With a single listener in the program, tracing asks only that thread whether anybody
/// wants the message, and remembers its "no" for all threads. So two listeners that hear
/// nothing are kept for good: tracing then asks every listener there is.
#[cfg(any(test, feature = "test-support"))]
pub fn events(f: impl FnOnce()) -> String {
    static KEPT: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
    KEPT.get_or_init(|| {
        [(); 2].map(|()| {
            tracing::Dispatch::new(
                tracing_subscriber::fmt()
                    .with_writer(std::io::sink)
                    .finish(),
            )
        })
    });
    #[derive(Default)]
    struct Sink(std::sync::Mutex<Vec<u8>>);
    impl std::io::Write for &Sink {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .write(data)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sink = std::sync::Arc::new(Sink::default());
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .with_writer(sink.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = sink
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    String::from_utf8_lossy(&bytes).into_owned()
}
