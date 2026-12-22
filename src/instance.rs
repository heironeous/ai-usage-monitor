use crate::poller::SharedRepaintHandle;
use crate::tray::TrayAction;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tokio::io::AsyncReadExt;

const INSTANCE_ADDR: &str = "127.0.0.1:47829";

/// Guard ensuring only one tray agent runs at a time.
/// Launching a second instance wakes and focuses the already-running overlay instead.
pub enum InstanceLock {
    Primary(TcpListener),
    SecondaryNotified,
}

pub fn acquire_single_instance() -> InstanceLock {
    match TcpListener::bind(INSTANCE_ADDR) {
        Ok(listener) => InstanceLock::Primary(listener),
        Err(_) => {
            if let Ok(mut stream) = TcpStream::connect_timeout(
                &INSTANCE_ADDR.parse().expect("valid loopback addr"),
                Duration::from_millis(400),
            ) {
                let _ = stream.write_all(b"SHOW\n");
                let _ = stream.flush();
            }
            InstanceLock::SecondaryNotified
        }
    }
}

/// Async wakeup listener running on the shared single-threaded Tokio runtime (zero extra OS thread).
pub async fn run_wakeup_listener(
    std_listener: TcpListener,
    action_tx: mpsc::Sender<TrayAction>,
    repaint: Arc<SharedRepaintHandle>,
) {
    if std_listener.set_nonblocking(true).is_err() {
        return;
    }
    let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else {
        return;
    };

    while let Ok((mut stream, _)) = listener.accept().await {
        let mut buf = [0u8; 16];
        if let Ok(Ok(n)) = tokio::time::timeout(
            Duration::from_millis(250),
            stream.read(&mut buf),
        )
        .await
        {
            if buf[..n].trim_ascii().eq_ignore_ascii_case(b"SHOW") {
                let _ = action_tx.send(TrayAction::ShowOverlay);
                repaint.request_repaint();
            }
        }
    }
}
