use std::{future::poll_fn, os::unix::io::RawFd, sync::Arc, time::Duration};

use dbus::{
    channel::Channel,
    nonblock::{Process, SyncConnection},
};
use tokio::{
    io::{unix::AsyncFd, Interest},
    sync::Notify,
};

fn has_readable_byte(fd: RawFd) -> bool {
    let mut byte = 0u8;
    // SAFETY: valid open socket fd, 1-byte stack buffer, non-blocking peek.
    let n = unsafe {
        libc::recv(
            fd,
            (&mut byte as *mut u8).cast::<libc::c_void>(),
            1,
            libc::MSG_DONTWAIT | libc::MSG_PEEK,
        )
    };
    n == 1
}

pub(crate) async fn drive_dbus(
    conn: Arc<SyncConnection>,
    notify: Arc<Notify>,
) -> Result<(), String> {
    let watch_fd = AsRef::<Channel>::as_ref(&*conn).watch().fd;
    // Register WRITABLE upfront: dbus-tokio 0.7.6 only sets WRITABLE when
    // watch.write is true at connect time, which leaves large replies (> socket
    // buffer) stuck in poll_write_ready.
    let fd = AsyncFd::with_interest(watch_fd, Interest::READABLE | Interest::WRITABLE)
        .map_err(|e| format!("Failed to register session bus fd: {e}"))?;
    let mut write_pending = false;
    let mut do_io = true;

    loop {
        if !do_io {
            tokio::select! {
                res = fd.readable() => {
                    let mut guard = res.map_err(|e| format!("Session bus read poll failed: {e}"))?;
                    guard.clear_ready();
                }
                res = fd.writable(), if write_pending => {
                    let mut guard = res.map_err(|e| format!("Session bus write poll failed: {e}"))?;
                    guard.clear_ready();
                }
                _ = notify.notified() => {}
            }
        }
        do_io = false;

        let channel: &Channel = AsRef::<Channel>::as_ref(&*conn);
        let mut cleared_write_this_pass = false;
        loop {
            channel
                .read_write(Some(Duration::ZERO))
                .map_err(|_| "Read/write failed".to_string())?;
            conn.process_all();

            let more_out = channel.has_messages_to_send();
            if more_out {
                write_pending = true;
                if !cleared_write_this_pass {
                    // Clear writable readiness once, then retry read_write(0)
                    // so EAGAIN is guaranteed to happen after clear_ready().
                    if let std::task::Poll::Ready(Ok(mut wg)) = poll_fn(|cx| {
                        let p = fd.poll_write_ready(cx);
                        std::task::Poll::Ready(p)
                    })
                    .await
                    {
                        wg.clear_ready();
                    }
                    cleared_write_this_pass = true;
                    continue;
                }
            } else {
                write_pending = false;
                cleared_write_this_pass = false;
            }

            if has_readable_byte(watch_fd) {
                continue;
            }
            break;
        }
    }
}
