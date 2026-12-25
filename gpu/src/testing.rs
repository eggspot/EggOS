//! A program for tests to be in: threads and time of the standard library, no devices, and files
//! in memory.

use crate::system::{File, NOT_THERE, System, SystemError};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(crate) struct TestSystem {
    start: Instant,
    pub files: Mutex<HashMap<String, Vec<u8>>>,
    waiters: Mutex<()>,
    changed: Condvar,
}

impl TestSystem {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            files: Mutex::new(HashMap::new()),
            waiters: Mutex::new(()),
            changed: Condvar::new(),
        })
    }
}

impl System for TestSystem {
    fn open(&self, _path: &str) -> Result<File, SystemError> {
        Err(NOT_THERE)
    }

    fn close(&self, _file: File) {}

    unsafe fn control(
        &self,
        _file: File,
        _call: u32,
        _argument: *mut u8,
    ) -> Result<(), SystemError> {
        Err(NOT_THERE)
    }

    fn map(&self, _file: File, _offset: u64, _bytes: usize) -> Result<*mut u8, SystemError> {
        Err(NOT_THERE)
    }

    unsafe fn unmap(&self, _start: *mut u8, _bytes: usize) {}

    fn names(&self, directory: &str) -> Vec<String> {
        let start = format!("{directory}/");
        let files = self.files.lock().unwrap();
        files
            .keys()
            .filter_map(|path| path.strip_prefix(&start))
            .map(String::from)
            .collect()
    }

    fn read_file(&self, path: &str) -> Result<Vec<u8>, SystemError> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or(NOT_THERE)
    }

    fn write_file(&self, path: &str, bytes: &[u8]) -> Result<(), SystemError> {
        let mut files = self.files.lock().unwrap();
        files.insert(path.into(), bytes.into());
        Ok(())
    }

    fn remove_file(&self, path: &str) {
        self.files.lock().unwrap().remove(path);
    }

    fn cache_directory(&self) -> Option<String> {
        Some("/cache".into())
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    fn wait(&self, word: &AtomicU32, expected: u32, deadline: Option<u64>) {
        const LOOK_AGAIN: Duration = Duration::from_millis(50);
        let guard = self.waiters.lock().unwrap();
        if word.load(Ordering::SeqCst) != expected {
            return;
        }
        let left = deadline.map(|end| Duration::from_nanos(end.saturating_sub(self.now())));
        let time = left.unwrap_or(LOOK_AGAIN).min(LOOK_AGAIN);
        drop(self.changed.wait_timeout(guard, time).unwrap());
    }

    fn wake(&self, _word: &AtomicU32) {
        drop(self.waiters.lock().unwrap());
        self.changed.notify_all();
    }

    fn start_thread(&self, work: Box<dyn FnOnce() + Send>) -> Result<(), SystemError> {
        std::thread::spawn(work);
        Ok(())
    }

    fn processors(&self) -> usize {
        4
    }
}
