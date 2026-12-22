// SPDX-License-Identifier: LGPL-3.0-or-later
// 2026-12-15: Rust worker lifecycle for libde265 threads.cc.
use crate::{Error, Result};
use std::{
    collections::VecDeque,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
};

pub(super) const MAX_THREADS: usize = 32;
type Job = Box<dyn FnOnce() + Send>;

// Workers sleep independently. Holding a receiver lock across a blocking
// recv would serialize wakeups at the start of every wavefront and filter.
#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    closed: bool,
}

impl Queue {
    fn push(&self, job: Job) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .push_back(job);
        self.ready.notify_one();
    }

    fn pop(&self) -> Option<Job> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.ready
            .wait_while(state, |q| q.jobs.is_empty() && !q.closed)
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .pop_front()
    }

    fn close(&self) {
        // Change the predicate under the same lock used to enter the wait.
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.ready.notify_all();
    }
}

/// All jobs own their inputs. Only the caller commits completed work, invokes
/// allocation callbacks and mutates the DPB. A batch ends before push returns.
#[derive(Default)]
pub(super) struct Pool {
    pub kernels: de265_simd::Kernels,
    pub workspaces: Mutex<super::parallel::WorkspaceCache>,
    jobs: Option<Arc<Queue>>,
    threads: Vec<JoinHandle<()>>,
}

impl Pool {
    pub fn len(&self) -> usize {
        self.threads.len()
    }

    pub fn set(&mut self, count: usize) -> Result<()> {
        let count = count.min(MAX_THREADS);
        if count == self.len() {
            return Ok(());
        }
        let mut next = Self::default();
        next.kernels = self.kernels;
        if count > 0 {
            let queue = Arc::new(Queue::default());
            next.jobs = Some(Arc::clone(&queue));
            for i in 0..count {
                let queue = Arc::clone(&queue);
                let worker = thread::Builder::new()
                    .name(format!("de265-{i}"))
                    .spawn(move || {
                        while let Some(job) = queue.pop() {
                            job();
                        }
                    })
                    .map_err(|_| Error::ThreadStart)?;
                next.threads.push(worker);
            }
        }
        // A failed replacement drops just the partially started new pool.
        *self = next;
        Ok(())
    }

    /// Submit in dependency order and bound the number of live workspaces.
    /// Always drain outstanding replies, including on an error or panic.
    pub fn run<I: Send + 'static, T: Send + 'static>(
        &self,
        prefetch: bool,
        inputs: impl IntoIterator<Item = I>,
        work: fn(I, &AtomicBool) -> Result<T>,
        mut commit: impl FnMut(T),
    ) -> Result<()> {
        let queue = self.jobs.as_ref().ok_or(Error::WorkerFailed)?;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let mut pending = 0;
        let mut items = inputs.into_iter();
        let mut error = None;
        // One queued row lets the next worker start while the caller
        // merges and filters a finished row, even with a single worker.
        // Never prefetch whole tiles or planes.
        let limit = self.len() + usize::from(prefetch);
        loop {
            while pending < limit && !stop.load(Ordering::Acquire) {
                let Some(item) = items.next() else { break };
                let reply = tx.clone();
                let cancel = Arc::clone(&stop);
                let job = Box::new(move || {
                    let result = catch_unwind(AssertUnwindSafe(|| work(item, &cancel)))
                        .unwrap_or(Err(Error::WorkerFailed));
                    if result.is_err() {
                        cancel.store(true, Ordering::Release);
                    }
                    let _ = reply.send(result);
                });
                queue.push(job);
                pending += 1;
            }
            if pending == 0 {
                break;
            }
            pending -= 1;
            match rx.recv().map_err(|_| Error::WorkerFailed)? {
                Ok(output) if error.is_none() => commit(output),
                Ok(_) => (),
                // A lost WPP neighbour can report cancellation before the
                // original error. Preserve the bitstream diagnostic.
                Err(e) if error.is_none() || error == Some(Error::WorkerFailed) => error = Some(e),
                Err(_) => (),
            }
        }
        error.map_or(Ok(()), Err)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        if let Some(queue) = &self.jobs {
            queue.close();
        }
        for worker in self.threads.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, sync::Barrier};

    #[test]
    fn workers_overlap_and_survive_failed_batches() {
        let mut pool = Pool::default();
        pool.set(2).unwrap();
        let ids = || {
            let gate = Arc::new(Barrier::new(2));
            let mut ids = HashSet::new();
            pool.run(
                false,
                [gate.clone(), gate],
                |gate, _| {
                    gate.wait();
                    Ok(thread::current().id())
                },
                |id| {
                    ids.insert(id);
                },
            )
            .unwrap();
            assert_eq!(ids.len(), 2);
            assert!(!ids.contains(&thread::current().id()));
            ids
        };
        let first = ids();
        assert_eq!(
            pool.run(false, [()], |(), _| panic!("injected failure"), |(): ()| {}),
            Err(Error::WorkerFailed)
        );
        assert_eq!(ids(), first);
        pool.set(0).unwrap();
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn worker_count_is_capped_and_reconfiguration_joins_the_pool() {
        let mut pool = Pool::default();
        for requested in [usize::MAX, 2, 1, 1, 0] {
            pool.set(requested).unwrap();
            assert_eq!(pool.len(), requested.min(32));
        }
    }
}
