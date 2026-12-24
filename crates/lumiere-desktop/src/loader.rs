//! Background decode pipeline: a small worker pool plus a reply channel that the
//! UI drains once per frame. Nothing ever blocks the UI thread.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::imaging::{self, DecodeError, Decoded};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    /// Grid thumbnail.
    Thumb,
    /// Right-hand preview pane.
    Preview,
    /// Full size image for the viewer.
    Full,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub kind: Kind,
    pub path: PathBuf,
    pub size: u32,
    /// Bumped whenever the visible set changes, so queued work can be dropped.
    pub generation: u64,
}

pub struct Reply {
    pub request: Request,
    pub result: Result<Decoded, DecodeError>,
}

type Queue = Arc<(Mutex<VecDeque<Request>>, Condvar)>;
pub type Wakeup = Arc<dyn Fn() + Send + Sync>;

/// Memory-budget gate for `Kind::Full` decodes: allows multiple screen-sized
/// decodes to run in parallel across CPU cores while still preventing several
/// huge full-resolution buffers from coexisting and spiking RSS.
struct DecodeBudget {
    in_flight: Mutex<usize>,
    cvar: Condvar,
    limit: usize,
}

struct BudgetGuard<'a> {
    budget: &'a DecodeBudget,
    bytes: usize,
}

impl Drop for BudgetGuard<'_> {
    fn drop(&mut self) {
        let mut used = self
            .budget
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *used = used.saturating_sub(self.bytes);
        self.budget.cvar.notify_all();
    }
}

impl DecodeBudget {
    fn new(limit: usize) -> Self {
        Self {
            in_flight: Mutex::new(0),
            cvar: Condvar::new(),
            limit,
        }
    }

    /// Wait for room for `bytes`, returning `None` if `stale` becomes true
    /// while waiting so a superseded request never holds a budget slot
    /// behind the picture the user actually moved to.
    fn acquire(&self, bytes: usize, stale: impl Fn() -> bool) -> Option<BudgetGuard<'_>> {
        let mut used = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        // Always let a single decode run even if its estimate exceeds `limit`,
        // so oversized images can never deadlock.
        while *used > 0 && used.saturating_add(bytes) > self.limit {
            if stale() {
                return None;
            }
            used = self
                .cvar
                .wait_timeout(used, std::time::Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *used = used.saturating_add(bytes);
        Some(BudgetGuard {
            budget: self,
            bytes,
        })
    }
}

fn estimated_full_bytes(size: u32) -> usize {
    let side = if size == 0 {
        imaging::MAX_FULL_SIDE
    } else {
        size.min(imaging::MAX_FULL_SIDE)
    } as usize;
    // Assume ~4:3 aspect ratio in RGBA8.
    side.saturating_mul((side * 3) / 4).saturating_mul(4)
}

pub struct Loader {
    queue: Queue,
    rx: Receiver<Reply>,
    generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
}

impl Loader {
    pub fn new(workers: usize) -> Self {
        Self::with_wakeup(workers, None)
    }

    pub fn with_wakeup(workers: usize, wakeup: Option<Wakeup>) -> Self {
        let queue: Queue = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        // Backpressure prevents decoded pixel buffers accumulating without
        // bound while the main thread is busy, while staying wide enough that
        // parallel thumbnail/prefetch workers do not block waiting on a frame.
        let (tx, rx) = sync_channel(32);
        let shutdown = Arc::new(AtomicBool::new(false));
        // Allow up to ~256 MB of concurrent full-size decode buffers so
        // screen-sized (~20 MB) prefetches decode in parallel across cores,
        // while huge 6000 px decodes automatically serialize.
        let budget = Arc::new(DecodeBudget::new(256 * 1024 * 1024));

        let generation = Arc::new(AtomicU64::new(1));
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let tx = tx.clone();
            let shutdown = Arc::clone(&shutdown);
            let budget = Arc::clone(&budget);
            let generation = Arc::clone(&generation);
            let wakeup = wakeup.clone();
            let _ = thread::Builder::new()
                .name("lumiere-decode".into())
                .spawn(move || {
                    let (lock, cvar) = &*queue;
                    loop {
                        let mut pending = lock.lock().unwrap();
                        let request = loop {
                            if let Some(request) = pending.pop_front() {
                                break request;
                            }
                            if shutdown.load(Ordering::Relaxed) {
                                return;
                            }
                            pending = cvar.wait(pending).unwrap();
                        };
                        drop(pending);

                        // A request superseded while queued or waiting for
                        // the budget gate is dropped instead of decoding:
                        // its reply would be discarded anyway, and the
                        // decode itself can hold the gate for seconds on a
                        // 48 MP photo.
                        if request.generation < generation.load(Ordering::Relaxed) {
                            continue;
                        }

                        let result = {
                            let _guard = if request.kind == Kind::Full {
                                match budget.acquire(estimated_full_bytes(request.size), || {
                                    request.generation < generation.load(Ordering::Relaxed)
                                }) {
                                    Some(guard) => Some(guard),
                                    None => continue,
                                }
                            } else {
                                None
                            };
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                produce(&request)
                            }))
                            .unwrap_or_else(|panic| {
                                let msg = panic
                                    .downcast_ref::<String>()
                                    .cloned()
                                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                                    .unwrap_or_else(|| "panic".to_string());
                                Err(DecodeError::Panic(format!("decoder panicked: {msg}")))
                            })
                        };
                        if tx.send(Reply { request, result }).is_ok() {
                            if let Some(wake) = &wakeup {
                                wake();
                            }
                        }
                    }
                });
        }

        Self {
            queue,
            rx,
            generation,
            shutdown,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    pub fn bump_generation(&self) -> (u64, Vec<Request>) {
        let value = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        (value, self.purge_stale())
    }

    /// Drop queued work that belongs to an older visible set. The dropped
    /// requests never produce a reply, so callers must release their pending
    /// markers or those paths would never be decoded again.
    fn purge_stale(&self) -> Vec<Request> {
        let generation = self.generation();
        let (lock, _) = &*self.queue;
        let mut pending = lock.lock().unwrap();
        let mut dropped = Vec::new();
        pending.retain(|request| {
            if request.generation >= generation {
                true
            } else {
                dropped.push(request.clone());
                false
            }
        });
        dropped
    }

    /// Drop queued thumbnail work, used when the grid is not visible so the
    /// viewer's full-size requests are not stuck behind a wall of thumbnails.
    pub fn purge_thumbs(&self) -> Vec<Request> {
        let (lock, _) = &*self.queue;
        let mut pending = lock.lock().unwrap();
        let mut dropped = Vec::new();
        pending.retain(|request| {
            if request.kind != Kind::Thumb {
                true
            } else {
                dropped.push(request.clone());
                false
            }
        });
        dropped
    }

    /// How many requests are still waiting for a worker. Test-only seam: the
    /// queue is otherwise opaque and timing-dependent.
    #[cfg(any(test, feature = "test-support"))]
    pub fn queued(&self) -> usize {
        let (lock, _) = &*self.queue;
        lock.lock().unwrap().len()
    }

    pub fn submit(&self, kind: Kind, path: PathBuf, size: u32) {
        let front = matches!(kind, Kind::Full | Kind::Preview);
        self.enqueue(kind, path, size, front);
    }

    /// Queue work at the back even when it would normally cut the line, so
    /// prefetching never puts an image behind the one actually on screen.
    pub fn submit_prefetch(&self, kind: Kind, path: PathBuf, size: u32) {
        self.enqueue(kind, path, size, false);
    }

    fn enqueue(&self, kind: Kind, path: PathBuf, size: u32, front: bool) {
        let request = Request {
            kind,
            path,
            size,
            generation: self.generation(),
        };
        let (lock, cvar) = &*self.queue;
        let mut pending = lock.lock().unwrap();
        if front {
            pending.push_front(request);
        } else {
            pending.push_back(request);
        }
        cvar.notify_one();
    }

    /// Collect finished work without blocking.
    pub fn drain(&self, limit: usize) -> Vec<Reply> {
        let mut out = Vec::new();
        while out.len() < limit {
            match self.rx.try_recv() {
                Ok(reply) => out.push(reply),
                Err(_) => break,
            }
        }
        out
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let (_, cvar) = &*self.queue;
        cvar.notify_all();
    }
}

fn produce(request: &Request) -> Result<Decoded, DecodeError> {
    if imaging::extension(&request.path) == "svg" {
        let size = match request.kind {
            Kind::Full if request.size == 0 => 1024,
            _ => request.size,
        };
        return imaging::decode_svg_at_size(&request.path, size)
            .map(Decoded::into_premultiplied)
            .map_err(DecodeError::from_message);
    }
    match request.kind {
        // A thumbnail or preview is displayed at `size`, so decode straight
        // at that size and premultiply on the worker thread so the UI thread
        // only uploads ready-to-bind pixels.
        Kind::Thumb => {
            if let Some(cached) = imaging::cached_thumbnail(&request.path, request.size) {
                if let Some(decoded) = imaging::read_cached_thumbnail(&cached) {
                    return Ok(decoded.into_premultiplied());
                }
            }
            let thumb = imaging::decode_at(&request.path, request.size)?.into_premultiplied();
            imaging::store_thumbnail(&request.path, request.size, &thumb);
            Ok(thumb)
        }
        Kind::Preview => Ok(imaging::decode_at(&request.path, request.size)?.into_premultiplied()),
        // `request.size` carries the viewer's LOD target (screen resolution on
        // initial display, or higher when zoomed in; 0 = default full cap).
        // Downscaling and premultiplication happen right here on the worker so
        // the UI thread never blocks on pixel work.
        Kind::Full => {
            let cap = if request.size == 0 {
                imaging::MAX_FULL_SIDE
            } else {
                request.size.min(imaging::MAX_FULL_SIDE)
            };
            Ok(imaging::decode_at(&request.path, cap)?.into_premultiplied())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_requests_render_at_requested_size() {
        let path =
            std::env::temp_dir().join(format!("lumiere-svg-loader-{}.svg", std::process::id()));
        std::fs::write(&path, "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"12\"><rect width=\"24\" height=\"12\" fill=\"red\"/></svg>").unwrap();
        for (kind, size) in [(Kind::Thumb, 200), (Kind::Preview, 800), (Kind::Full, 2048)] {
            let request = Request {
                kind,
                path: path.clone(),
                size,
                generation: 0,
            };
            let decoded = produce(&request).unwrap();
            assert_eq!((decoded.width, decoded.height), (size, size / 2));
            assert_eq!(decoded.original_size, Some((24, 12)));
        }
        std::fs::remove_file(path).unwrap();
    }
}
