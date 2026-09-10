use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

use crate::portable::AppError;

const RUNNING: u8 = 0;
const CANCELLED: u8 = 1;
const COMMITTING: u8 = 2;

#[derive(Default)]
struct Control {
    status: AtomicU8,
    deadline: Mutex<Option<Instant>>,
}

static OPERATIONS: LazyLock<Mutex<HashMap<String, Arc<Control>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    // Each installation runs synchronously on one spawn_blocking worker.
    // Other workers (dashboard/health) must never inherit its cancellation.
    static CURRENT: RefCell<Option<Arc<Control>>> = const { RefCell::new(None) };
}

pub struct Operation {
    id: Option<String>,
    control: Arc<Control>,
}

impl Operation {
    pub fn register(id: Option<String>) -> Result<Self, AppError> {
        let control = Arc::new(Control::default());
        if let Some(id) = &id {
            if id.is_empty() || id.len() > 128 {
                return Err(AppError::Message("Invalid operation ID".into()));
            }
            let mut operations = OPERATIONS.lock().unwrap_or_else(|p| p.into_inner());
            if operations.contains_key(id) {
                return Err(AppError::Message("Operation is already running".into()));
            }
            operations.insert(id.clone(), Arc::clone(&control));
        }
        Ok(Self { id, control })
    }

    pub fn run<T>(self, work: impl FnOnce() -> T) -> T {
        let _scope = Scope::enter(Some(Arc::clone(&self.control)));
        work()
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            OPERATIONS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(id);
        }
    }
}

struct Scope(Option<Arc<Control>>);

impl Scope {
    fn enter(control: Option<Arc<Control>>) -> Self {
        Self(CURRENT.with(|current| current.replace(control)))
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.with(|current| current.replace(self.0.take()));
    }
}

pub fn cancel(id: &str) -> bool {
    OPERATIONS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(id)
        .is_some_and(|control| {
            control
                .status
                .compare_exchange(RUNNING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
                || control.status.load(Ordering::SeqCst) == CANCELLED
        })
}

pub fn set_timeout(timeout: Duration) {
    CURRENT.with(|current| {
        if let Some(control) = current.borrow().as_ref() {
            *control.deadline.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(Instant::now() + timeout);
        }
    });
}

pub fn check() -> Result<(), AppError> {
    CURRENT.with(|current| {
        if let Some(control) = current.borrow().as_ref() {
            match control.status.load(Ordering::SeqCst) {
                CANCELLED => return Err(AppError::Message("安装已取消".into())),
                COMMITTING => return Ok(()),
                _ => {}
            }
            if control
                .deadline
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(AppError::Message("安装超时".into()));
            }
        }
        Ok(())
    })
}

pub fn begin_commit() -> Result<(), AppError> {
    check()?;
    CURRENT.with(|current| {
        if let Some(control) = current.borrow().as_ref() {
            control
                .status
                .compare_exchange(RUNNING, COMMITTING, Ordering::SeqCst, Ordering::SeqCst)
                .map_err(|_| AppError::Message("安装已取消".into()))?;
        }
        Ok(())
    })
}

pub fn without_cancellation<T>(work: impl FnOnce() -> T) -> T {
    let _scope = Scope::enter(None);
    work()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_is_scoped_and_cleanup_can_finish() {
        let operation = Operation::register(Some("scope-test".into())).unwrap();
        operation.run(|| {
            assert!(cancel("scope-test"));
            assert!(check().is_err());
            without_cancellation(|| assert!(check().is_ok()));
            assert!(check().is_err());
            assert!(std::thread::spawn(|| check().is_ok()).join().unwrap());
        });
        assert!(!cancel("scope-test"));
        assert!(check().is_ok());
    }

    #[test]
    fn deadline_blocks_commit_but_not_cleanup() {
        Operation::register(None).unwrap().run(|| {
            set_timeout(Duration::ZERO);
            assert!(begin_commit().is_err());
            without_cancellation(|| assert!(check().is_ok()));
        });
    }

    #[test]
    fn committed_operations_cannot_be_cancelled() {
        Operation::register(Some("commit-test".into()))
            .unwrap()
            .run(|| {
                begin_commit().unwrap();
                assert!(!cancel("commit-test"));
                assert!(check().is_ok());
            });
    }
}
