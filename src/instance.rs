use crate::poller::SharedRepaintHandle;
use crate::tray::{self, TrayAction};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tokio::io::AsyncReadExt;

const INSTANCE_ADDR: &str = "127.0.0.1:47829";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcCommand {
    Show,
    Toggle,
    Refresh,
}

impl IpcCommand {
    fn as_wire(self) -> &'static [u8] {
        match self {
            IpcCommand::Show => b"SHOW\n",
            IpcCommand::Toggle => b"TOGGLE\n",
            IpcCommand::Refresh => b"REFRESH\n",
        }
    }
}

/// Guard ensuring only one tray agent runs at a time.
/// Launching a second instance delivers an IPC command (`SHOW`, `TOGGLE`, or `REFRESH`)
/// to the already-running instance instead.
pub enum InstanceLock {
    Primary(TcpListener),
    SecondaryNotified,
    /// The port is unusable but no other instance answers (e.g. reserved by the OS).
    Unavailable,
}

pub fn acquire_or_notify(cmd: IpcCommand) -> InstanceLock {
    match TcpListener::bind(INSTANCE_ADDR) {
        Ok(listener) => InstanceLock::Primary(listener),
        Err(err) => match TcpStream::connect_timeout(
            &INSTANCE_ADDR.parse().expect("valid loopback addr"),
            Duration::from_millis(400),
        ) {
            Ok(mut stream) => {
                let _ = stream.write_all(cmd.as_wire());
                let _ = stream.flush();
                InstanceLock::SecondaryNotified
            }
            Err(_) => {
                tracing::warn!("Single-instance port {INSTANCE_ADDR} unavailable: {err}");
                InstanceLock::Unavailable
            }
        },
    }
}

/// Async wakeup & remote-control listener running on the shared single-threaded Tokio runtime.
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

    loop {
        // One failed accept (e.g. a client that reset early) must not end remote control for good.
        let Ok((mut stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };
        let mut buf = [0u8; 24];
        if let Ok(Ok(n)) = tokio::time::timeout(
            Duration::from_millis(250),
            stream.read(&mut buf),
        )
        .await
        {
            let msg = buf[..n].trim_ascii();
            if msg.eq_ignore_ascii_case(b"SHOW") {
                let _ = action_tx.send(TrayAction::SetVisible(true));
                repaint.wake_and_show_window();
            } else if msg.eq_ignore_ascii_case(b"TOGGLE") {
                let want_show = !repaint.is_visible();
                let _ = action_tx.send(TrayAction::SetVisible(want_show));
                if want_show {
                    repaint.wake_and_show_window();
                } else {
                    repaint.request_repaint();
                }
            } else if msg.eq_ignore_ascii_case(b"REFRESH") {
                tray::trigger_poller_refresh();
                let _ = action_tx.send(TrayAction::ForceRefresh);
            }
        }
    }
}
