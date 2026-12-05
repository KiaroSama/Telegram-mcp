use super::{ShutdownSignal, shutdown_on_signal};
use std::time::Duration;
use tokio::{sync::oneshot, time};
use tokio_util::sync::CancellationToken;

#[tokio::test(start_paused = true)]
async fn http_shutdown_allows_finite_work_and_forces_expiry() {
    for finite in [true, false] {
        let sessions = CancellationToken::new();
        let (stop, signal) = oneshot::channel();
        let (begin, draining) = oneshot::channel();
        let (force, mut forced) = oneshot::channel();
        let task = tokio::spawn(shutdown_on_signal(
            async { signal.await.unwrap() },
            sessions.clone(),
            move || begin.send(()).unwrap(),
            move || force.send(()).unwrap(),
        ));
        let scope = ShutdownSignal::new(task, axum_server::Handle::new(), sessions.clone());

        let mut work = Box::pin(async move {
            if finite {
                time::sleep(Duration::from_secs(1)).await;
            } else {
                std::future::pending::<()>().await;
            }
        });
        assert!(futures_util::poll!(&mut work).is_pending());
        assert!(!sessions.is_cancelled());
        let started = time::Instant::now();
        stop.send(()).unwrap();
        draining.await.unwrap();
        assert!(sessions.is_cancelled());

        let drained = tokio::select! {
            () = &mut work => true,
            result = &mut forced => {
                result.expect("Deadline must force shutdown");
                assert!(started.elapsed() >= Duration::from_secs(15));
                false
            }
            () = time::sleep(Duration::from_secs(16)) => panic!("Shutdown missed its drain deadline"),
        };
        assert_eq!(drained, finite);
        drop(scope);
        if drained {
            assert!(
                forced.await.is_err(),
                "Finite work should not trigger forced shutdown"
            );
        }
    }
}
