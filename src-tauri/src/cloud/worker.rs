//! Maintenance never holds CLOUD_SYNC_LOCK. Each type of work has its own
//! thread per location, with at most one newer version waiting behind it.
use super::Location;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(super) trait Task: Send + Sized + 'static {
    const NAME: &'static str;
    fn merge(&mut self, next: Self) {
        *self = next;
    }
    async fn run(self, dir: &Path, target: &Location) -> Result<(), String>;
}

type Key = (PathBuf, String);
pub(super) struct Queue<T>(Mutex<HashMap<Key, Option<(Location, T)>>>);

impl<T: Task> Queue<T> {
    pub(super) fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    pub(super) fn enqueue(&'static self, dir: PathBuf, item: &Location, task: T) {
        let key = (dir, item.id.clone());
        let mut workers = self.0.lock().unwrap();
        if let Some(pending) = workers.get_mut(&key) {
            if let Some((previous, work)) = pending {
                if item.same_target(previous) {
                    work.merge(task);
                    return;
                }
            }
            *pending = Some((item.clone(), task));
            return;
        }
        workers.insert(key.clone(), None);
        let worker_key = key.clone();
        let mut current = (item.clone(), task);
        let result = std::thread::Builder::new()
            .name(T::NAME.into())
            .spawn(move || loop {
                let (item, work) = current;
                let dir = &worker_key.0;
                if let Ok(target) = item.writable_target(dir) {
                    if let Err(error) = tauri::async_runtime::block_on(work.run(dir, &target)) {
                        eprintln!("{}: {error}", T::NAME);
                    }
                }
                let mut workers = self.0.lock().unwrap();
                match workers.get_mut(&worker_key).and_then(Option::take) {
                    Some(next) => current = next,
                    None => {
                        workers.remove(&worker_key);
                        return;
                    }
                }
            });
        if let Err(error) = result {
            workers.remove(&key);
            eprintln!("{}: {error}", T::NAME);
        }
    }
}
