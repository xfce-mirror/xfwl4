// xfwl4 -- Wayland compositor for the Xfce Desktop Environment
//
// Copyright (C) 2026 Brian Tarricone <brian@tarricone.org>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

use std::{
    collections::VecDeque,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// A pool of threads that work can be spawned onto
pub struct ThreadPool {
    name: String,
    max_size: usize,
    state: Arc<SharedState>,
}

/// A handle that exposes the state of the underlying thread pool
#[derive(Clone)]
pub struct ThreadPoolState(Arc<SharedState>);

struct SharedState {
    running: AtomicBool,
    queue: (Mutex<VecDeque<Job>>, Condvar),
    thread_counts: Mutex<ThreadCounts>,
    keepalive_time: Duration,
}

struct ThreadCounts {
    core_size: usize,
    total: usize,
    busy: usize,
    next_thread_id: usize,
}

struct Job {
    func: Box<dyn FnOnce() + Send>,
}

impl ThreadPool {
    /// Creates a new thread pool
    ///
    /// # Arguments
    ///
    /// * `name`: a descriptive name for the pool
    /// * `core_size`: the minimum number of threads that will always be active
    /// * `max_size`: the maximum number of active threads
    /// * `keepalive_time`: how long to wait before shutting down a thread when there is no work
    ///   for it
    pub fn new(name: &str, mut core_size: usize, mut max_size: usize, keepalive_time: Duration) -> Self {
        debug_assert!(core_size <= max_size);
        debug_assert!(max_size > 0);

        max_size = max_size.max(1);
        core_size = core_size.min(max_size);

        let state = Arc::new(SharedState {
            running: AtomicBool::new(true),
            queue: (Mutex::new(VecDeque::new()), Condvar::new()),
            thread_counts: Mutex::new(ThreadCounts {
                core_size,
                total: 0,
                busy: 0,
                next_thread_id: 0,
            }),
            keepalive_time,
        });

        let pool = Self {
            name: name.to_owned(),
            max_size,
            state,
        };

        let mut thread_counts = pool.state.thread_counts.lock().unwrap();
        for _ in 0..core_size {
            pool.spawn_worker(&mut thread_counts);
        }
        drop(thread_counts);

        pool
    }

    /// Returns a state tracker for this thread pool
    ///
    /// The returned handle can be used to determine if the thread pool is still running.  This is
    /// useful, for example, if your thread pool jobs need to be told when the thread pool has
    /// shut down.
    pub fn state(&self) -> ThreadPoolState {
        ThreadPoolState(Arc::clone(&self.state))
    }

    /// Pushes new work onto the thread pool
    ///
    /// If a thread is available (or if spawning a new one will not raise the thread count above
    /// `max_size`, `f` will run on a worker thread on the next context switch to it.  If there are
    /// no idle threads, `f` is pushed onto a queue that is drained in FIFO order by the worker
    /// threads.
    ///
    /// If `f` panics, the process will be aborted.
    ///
    /// It is an error to call this after calling [`ThreadPool::shutdown_now()`].
    pub fn spawn<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if self.state.running.load(Ordering::Acquire) {
            let mut queue = self.state.queue.0.lock().unwrap();
            queue.push_back(Job { func: Box::new(f) });

            let mut thread_counts = self.state.thread_counts.lock().unwrap();
            let threads_available = thread_counts.total - thread_counts.busy;
            if queue.len() > threads_available && thread_counts.total < self.max_size {
                self.spawn_worker(&mut thread_counts);
            }

            drop(thread_counts);
            drop(queue);
            self.state.queue.1.notify_one();
        } else {
            tracing::warn!("Attempted to spawn work on thread pool \"{}\", which has been shut down", self.name);
        }
    }

    /// Stops processing jobs
    ///
    /// Jobs in progress will run to completion, but any queued jobs will (most likely) not run.
    pub fn shutdown_now(&self) {
        let _queue = self.state.queue.0.lock().unwrap();
        self.state.running.store(false, Ordering::Release);
        self.state.queue.1.notify_all();
    }

    fn spawn_worker(&self, thread_counts: &mut MutexGuard<'_, ThreadCounts>) {
        debug_assert!(thread_counts.total < self.max_size);

        let thread_id = thread_counts.next_thread_id;
        thread_counts.next_thread_id += 1;

        let state = Arc::clone(&self.state);
        if let Err(err) = thread::Builder::new()
            .name(format!("{}-worker-{thread_id}", self.name))
            .spawn(move || thread_func(state))
        {
            tracing::warn!("Failed to spawn new thread on pool \"{}\": {err}", self.name);
        } else {
            thread_counts.total += 1;
        }
    }
}

impl Drop for ThreadPool {
    fn drop(&mut self) {
        self.shutdown_now();
    }
}

impl ThreadPoolState {
    /// Returns if the underlying thread pool has not yet been shut down.
    pub fn is_running(&self) -> bool {
        self.0.running.load(Ordering::Acquire)
    }
}

fn thread_func(state: Arc<SharedState>) {
    let mut last_work = Instant::now();

    let (queue_lock, cvar) = &state.queue;
    let mut queue = queue_lock.lock().unwrap();

    loop {
        state.thread_counts.lock().unwrap().busy += 1;
        if let Some(job) = queue.pop_front() {
            drop(queue);

            if std::panic::catch_unwind(AssertUnwindSafe(move || (job.func)())).is_err() {
                tracing::error!("Job on thread pool panicked; aborting");
                std::process::abort();
            }

            state.thread_counts.lock().unwrap().busy -= 1;
            last_work = Instant::now();

            queue = queue_lock.lock().unwrap();
        } else {
            let mut thread_counts = state.thread_counts.lock().unwrap();
            thread_counts.busy -= 1;

            let idle_time = last_work.elapsed();
            let have_excess_threads = thread_counts.total > thread_counts.core_size;
            if !state.running.load(Ordering::Acquire) || (have_excess_threads && idle_time >= state.keepalive_time) {
                thread_counts.total -= 1;
                break;
            } else {
                drop(thread_counts);

                queue = if have_excess_threads {
                    cvar.wait_timeout(queue, state.keepalive_time - idle_time).unwrap().0
                } else {
                    cvar.wait(queue).unwrap()
                };
            }
        }

        if !state.running.load(Ordering::Acquire) {
            state.thread_counts.lock().unwrap().total -= 1;
            break;
        }
    }
}
