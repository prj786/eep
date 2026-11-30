//! Downloads that say how far they are and can be stopped: one file (an
//! AppImage), or several at once (the packages of an app from Arch's
//! repositories). Nix fetches its own pieces (`nix.rs`).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eep_core::http::Http;
use sha2::{Digest, Sha256};

/// How often a download says how far it is.
const OBSERVE: Duration = Duration::from_millis(100);

/// What a download or a local file turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub sha256: String,
    pub size: u64,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// sha256 and size of a file.
pub fn hash_file(file: &Path) -> Result<Fetched> {
    let mut f = std::fs::File::open(file).with_context(|| format!("reading {}", file.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok(Fetched {
        sha256: hex(&hasher.finalize()),
        size,
    })
}

/// Looks at a download's first bytes and may refuse it.
pub type Head<'a> = &'a (dyn Fn(&[u8]) -> Result<()> + Sync);

/// What a download must be to be kept.
#[derive(Clone, Copy)]
pub struct Rules<'a> {
    /// The most bytes taken.
    pub max: u64,
    /// A web page saying "not found" where a program should be is refused
    /// before any of it is kept.
    pub head: Option<Head<'a>>,
}

impl std::fmt::Debug for Rules<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rules").field("max", &self.max).finish()
    }
}

/// Download `url` into `dest`, telling `on` how many bytes of how many are
/// here (several times a second); `on` stops it by answering `false`.
/// Nothing is left at `dest` unless the whole file came.
pub fn download(
    http: &Http,
    url: &str,
    dest: &Path,
    rules: &Rules<'_>,
    on: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Fetched> {
    let (mut body, meta) = http
        .get_reader(url)?
        .with_context(|| format!("{url}: not found"))?;
    let total = meta.content_length.unwrap_or(0);
    if total > rules.max {
        bail!("{url}: {total} bytes is more than eep downloads for one app");
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out =
        std::fs::File::create(dest).with_context(|| format!("writing {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    let mut told = Instant::now() - OBSERVE;
    let result = (|| -> Result<()> {
        loop {
            let n = body
                .read(&mut buf)
                .with_context(|| format!("reading {url}"))?;
            if n == 0 {
                break;
            }
            if done == 0
                && let Some(head) = rules.head
            {
                head(&buf[..n]).with_context(|| url.to_owned())?;
            }
            out.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            done += n as u64;
            if done > rules.max {
                bail!("{url}: more than eep downloads for one app");
            }
            if told.elapsed() >= OBSERVE {
                told = Instant::now();
                if !on(done, total.max(done)) {
                    bail!("stopped");
                }
            }
        }
        if done == 0 {
            bail!("{url}: nothing came");
        }
        if total > 0 && done != total {
            bail!("{url}: the download broke off ({done} of {total} bytes)");
        }
        out.sync_all()?;
        Ok(())
    })();
    drop(out);
    if let Err(e) = result {
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    on(done, done);
    Ok(Fetched {
        sha256: hex(&hasher.finalize()),
        size: done,
    })
}

/// One file of several.
#[derive(Debug, Clone)]
pub struct Job {
    /// Where it can be had, the first that answers wins (mirrors).
    pub urls: Vec<String>,
    pub dest: PathBuf,
    /// Its size, when known (0: not): a file of another size is not it.
    pub size: u64,
}

/// Download `jobs`, `parallel` at once, telling `on` the bytes here of all
/// (the sizes the jobs name); `on` stops them all by answering `false`.
/// One file that can't be had from any of its addresses stops the others.
pub fn many(
    http: &Http,
    jobs: &[Job],
    parallel: usize,
    max: u64,
    on: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let total: u64 = jobs.iter().map(|j| j.size).sum();
    let done = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let queue: Mutex<VecDeque<&Job>> = Mutex::new(jobs.iter().collect());
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let workers = parallel.clamp(1, jobs.len());
    let stopped = std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    loop {
                        let job = queue.lock().ok().and_then(|mut q| q.pop_front());
                        let Some(job) = job else { return };
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Err(e) = one_of(http, job, max, &done, &stop) {
                            // the first failure is the one to say; the
                            // others only stopped because of it
                            if !stop.swap(true, Ordering::Relaxed)
                                && let Ok(mut f) = failed.lock()
                            {
                                *f = Some(e);
                            }
                            return;
                        }
                    }
                })
            })
            .collect();
        let mut stopped = false;
        while !handles
            .iter()
            .all(std::thread::ScopedJoinHandle::is_finished)
        {
            std::thread::sleep(OBSERVE);
            let here = done.load(Ordering::Relaxed);
            if !on(here, total.max(here)) && !stopped {
                stopped = true;
                stop.store(true, Ordering::Relaxed);
            }
        }
        stopped
    });
    if stopped {
        bail!("stopped");
    }
    if let Some(e) = failed.into_inner().ok().flatten() {
        return Err(e);
    }
    let here = done.load(Ordering::Relaxed);
    on(here, total.max(here));
    Ok(())
}

/// One job from the first of its addresses that has it.
fn one_of(http: &Http, job: &Job, max: u64, done: &AtomicU64, stop: &AtomicBool) -> Result<()> {
    let mut last = None;
    for url in &job.urls {
        // what this try added to the count (taken back when it fails)
        let mut mine = 0u64;
        let rules = Rules { max, head: None };
        let got = download(http, url, &job.dest, &rules, &mut |now, _| {
            done.fetch_add(now.saturating_sub(mine), Ordering::Relaxed);
            mine = now;
            !stop.load(Ordering::Relaxed)
        });
        match got {
            Ok(f) if job.size == 0 || f.size == job.size => return Ok(()),
            Ok(f) => {
                let _ = std::fs::remove_file(&job.dest);
                last = Some(anyhow::anyhow!(
                    "{url}: {} bytes, not the {} its package list names",
                    f.size,
                    job.size
                ));
            }
            Err(e) => last = Some(e),
        }
        done.fetch_sub(mine, Ordering::Relaxed);
        if stop.load(Ordering::Relaxed) {
            break;
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("{}: no address", job.dest.display())))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A tiny web server for tests: `answer` gets the request's path and
    /// says what to send (`None`: 404). → its `http://127.0.0.1:<port>`.
    pub(crate) fn serve(
        answer: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let answer = std::sync::Arc::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let answer = answer.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut req = [0u8; 4096];
                    let n = stream.read(&mut req).unwrap_or(0);
                    let text = String::from_utf8_lossy(&req[..n]).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("/");
                    match answer(path) {
                        Some(body) => {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(&body);
                        }
                        None => {
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                    }
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eep-fetch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn several_files_at_once_with_one_count() {
        let dir = tmp("many");
        let at = serve(|path| match path {
            "/a" => Some(vec![1u8; 300_000]),
            "/b" => Some(vec![2u8; 200_000]),
            "/mirror2/c" => Some(vec![3u8; 100_000]),
            _ => None,
        });
        let job = |urls: &[&str], name: &str, size: u64| Job {
            urls: urls.iter().map(|u| format!("{at}{u}")).collect(),
            dest: dir.join(name),
            size,
        };
        let jobs = [
            job(&["/a"], "a", 300_000),
            job(&["/b"], "b", 200_000),
            // the first mirror does not have it: the next one does
            job(&["/mirror1/c", "/mirror2/c"], "c", 100_000),
        ];
        let mut seen = (0u64, 0u64);
        many(&Http::new(), &jobs, 2, 1 << 30, &mut |done, total| {
            seen = (done, total);
            true
        })
        .expect("all three");
        assert_eq!(seen, (600_000, 600_000));
        assert_eq!(hash_file(&dir.join("c")).expect("c").size, 100_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_missing_file_fails_them_all_and_a_stop_stops() {
        let dir = tmp("fail");
        let at = serve(|path| (path == "/a").then(|| vec![1u8; 50_000]));
        let jobs = [
            Job {
                urls: vec![format!("{at}/a")],
                dest: dir.join("a"),
                size: 50_000,
            },
            Job {
                urls: vec![format!("{at}/gone")],
                dest: dir.join("gone"),
                size: 10,
            },
        ];
        let http = Http::new();
        let err = many(&http, &jobs, 1, 1 << 30, &mut |_, _| true).expect_err("gone");
        assert!(format!("{err:#}").contains("not found"), "{err:#}");
        assert!(!dir.join("gone").exists());
        // a file of another size than its list names is not the file
        let wrong = [Job {
            urls: vec![format!("{at}/a")],
            dest: dir.join("wrong"),
            size: 7,
        }];
        let err = many(&http, &wrong, 1, 1 << 30, &mut |_, _| true).expect_err("size");
        assert!(format!("{err:#}").contains("not the 7"), "{err:#}");
        assert!(!dir.join("wrong").exists());
        let err = many(&http, &jobs[..1], 1, 1 << 30, &mut |_, _| false).expect_err("stopped");
        assert!(format!("{err:#}").contains("stopped"), "{err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
