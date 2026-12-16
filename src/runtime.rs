use std::future::Future;
use std::sync::OnceLock;
use tokio::runtime::{Handle, Runtime};
use tokio::task::JoinHandle;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        let tray_only = std::env::args().any(|a| a == "--tray");
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(if tray_only { 1 } else { 2 })
            .max_blocking_threads(if tray_only { 2 } else { 4 })
            .thread_stack_size(if tray_only { 512 * 1024 } else { 1024 * 1024 })
            .thread_name("kiro-worker")
            .enable_all()
            .build()
            .expect("failed to build tokio runtime")
    })
}

pub fn handle() -> Handle {
    runtime().handle().clone()
}

pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    if let Ok(h) = Handle::try_current() {
        h.spawn(future)
    } else {
        runtime().spawn(future)
    }
}

pub fn spawn_blocking<F, R>(f: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    if let Ok(h) = Handle::try_current() {
        h.spawn_blocking(f)
    } else {
        runtime().spawn_blocking(f)
    }
}

pub fn block_on<F: Future>(future: F) -> F::Output {
    runtime().block_on(future)
}
