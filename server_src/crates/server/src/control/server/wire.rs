use tokio::io::AsyncReadExt;

/// What reading a line can hit. `TooLong` is answered and then closed — the
/// connection that showed it cannot follow the framing has earned nothing
/// more than the refusal.
#[derive(Debug)]
pub(super) enum LineError {
    Io,
    TooLong,
}

/// Reads one newline-terminated line, bounded by `max_line_bytes`. There is
/// no unbounded read anywhere in this module: a read that outgrows the cap is
/// an error, never a growing buffer.
///
/// `pending` is the connection's leftover from the previous call. One TCP
/// read can carry several pipelined lines (`hello` and a command written in
/// one `write`, or a batch from `ctl`), and a reader that keeps only the
/// first line's bytes silently loses the rest of the chunk: the connection
/// then waits forever for lines the kernel already delivered. The buffer
/// lives as long as the connection, so every byte is served exactly once.
pub(super) async fn read_line_capped(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    max_line_bytes: usize,
    pending: &mut Vec<u8>,
) -> Result<Option<String>, LineError> {
    let mut chunk = [0u8; 4096];
    loop {
        // A complete line left over from the last read is served without
        // touching the socket again.
        if let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=newline).collect();
            let line = &line[..line.len() - 1];
            if line.len() > max_line_bytes {
                return Err(LineError::TooLong);
            }
            return Ok(Some(String::from_utf8_lossy(line).into_owned()));
        }
        if pending.len() > max_line_bytes {
            return Err(LineError::TooLong);
        }
        let read = reader.read(&mut chunk).await.map_err(|_| LineError::Io)?;
        if read == 0 {
            // EOF: a clean close is None; anything accumulated arrives as an
            // unterminated line and is parsed downstream (a malformed remnant
            // then answers bad_arguments — the "обрыв посреди строки" case).
            return Ok(if pending.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&std::mem::take(pending)).into_owned())
            });
        }
        pending.extend_from_slice(&chunk[..read]);
    }
}
