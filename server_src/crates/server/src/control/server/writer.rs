use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// Runs the writer to its end and joins it. Every early-exit path in
/// `handle_connection` funnels here, so a connection can neither leak a
/// writer task nor double-shutdown the stream.
pub(super) async fn finish(
    writer_task: tokio::task::JoinHandle<()>,
    line_tx: mpsc::Sender<String>,
) {
    drop(line_tx);
    let _ = writer_task.await;
}

/// The write half's own loop: one line, one write, flushed per line — the
/// panel reads line by line and an unflushed queue would look like a hang.
///
/// Every socket await is bounded: a peer that stopped reading fills the TCP
/// window and `write_all` would wait forever, keeping the connection (and its
/// permit) alive. `activity` is bumped per written line so the read loop can
/// tell a watch feed from silence.
pub(super) async fn writer_loop(
    mut writer: tokio::net::tcp::OwnedWriteHalf,
    mut line_rx: mpsc::Receiver<String>,
    write_timeout: Duration,
    activity: Arc<std::sync::atomic::AtomicU64>,
) {
    while let Some(line) = line_rx.recv().await {
        let written = tokio::time::timeout(write_timeout, writer.write_all(line.as_bytes())).await;
        if !matches!(written, Ok(Ok(()))) {
            break;
        }
        let _ = tokio::time::timeout(write_timeout, writer.flush()).await;
        activity.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let _ = tokio::time::timeout(write_timeout, writer.shutdown()).await;
}

/// Queue one line for the writer, but never wait for it forever: a peer that
/// stopped reading fills the TCP window, then the writer channel, and an
/// unbounded send would park this connection (and its permit) for good.
/// `false` means the line will never be written.
pub(super) async fn send_line(
    line_tx: &mpsc::Sender<String>,
    line: String,
    limit: Duration,
) -> bool {
    matches!(
        tokio::time::timeout(limit, line_tx.send(line)).await,
        Ok(Ok(()))
    )
}

/// Drop abort handles whose feed already ended, so `max_watchers_per_conn`
/// caps LIVE feeds, not every feed the connection ever opened.
pub(super) fn prune_finished_watchers(watchers: &mut Vec<tokio::task::AbortHandle>) {
    watchers.retain(|watcher| !watcher.is_finished());
}
