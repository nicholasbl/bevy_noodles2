//! Length-prefixed Unix-domain socket transport.

use std::ops::Range;

use async_channel::Sender;
use async_net::unix::{UnixListener, UnixStream};
use futures::{AsyncReadExt, AsyncWriteExt, FutureExt};
use futures_lite::future;

use crate::utility::connection::{ConnectionLimiter, ConnectionPermit};

use super::*;

enum ListenerEvent<T> {
    Accepted(T),
    Shutdown,
}

pub(crate) async fn launch_unix(
    control: Sender<IncomingControlMessage>,
    path: Option<PathBuf>,
    id_ranges: Range<u64>,
    connection_limit: usize,
    token: ShutdownToken,
) -> Result<()> {
    let path = path
        .or(resolve_path().await)
        .context("determining unix socket path")?;

    info!("Starting unix-socket at {}", path.display());

    // Refuse to replace an existing filesystem entry. The caller owns cleanup
    // of stale paths supplied explicitly.
    if path.exists() {
        return Err(BevyError::error("given socket path exists"));
    }

    let listener = UnixListener::bind(&path)
        .with_context(|| format!("binding listener to address: {}", path.display()))?;

    let _guard = SocketPathGuard(path.clone());

    launch_inner(listener, control, id_ranges, connection_limit, token).await
}

struct SocketPathGuard(PathBuf);

impl Drop for SocketPathGuard {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.0)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            error!("Unable to remove Unix socket at {}: {e}", self.0.display());
        }
    }
}

async fn launch_inner(
    listener: UnixListener,
    control: Sender<IncomingControlMessage>,
    id_ranges: Range<u64>,
    connection_limit: usize,
    token: ShutdownToken,
) -> Result<(), BevyError> {
    let mut next_id = id_ranges.start;
    let limiter = ConnectionLimiter::new(connection_limit);
    loop {
        let accept_future = listener.accept().map(ListenerEvent::Accepted);
        let shutdown_future = token.recv().map(|_| ListenerEvent::Shutdown);

        let (incoming_socket, _) = match future::race(accept_future, shutdown_future).await {
            ListenerEvent::Accepted(result) => result.context("accepting incoming connections")?,
            ListenerEvent::Shutdown => break,
        };

        let Some(permit) = limiter.try_acquire() else {
            bevy::log::warn!("Unix-socket connection limit reached; rejecting client");
            continue;
        };

        let outgoing_socket = incoming_socket.clone();

        let (this_out_tx, this_out_rx) = async_channel::bounded(CLIENT_QUEUE_CAPACITY);
        let (this_in_tx, this_in_rx) = async_channel::bounded(CLIENT_QUEUE_CAPACITY);

        if !id_ranges.contains(&next_id) {
            return Err(BevyError::error("ran out of connection ids"));
        }

        let cid = ConnectionID(next_id);

        let control_clone = control.clone();
        let this_out_clone = this_out_tx.clone();

        control
            .send(IncomingControlMessage::NewClient {
                id: cid,
                sender: this_out_tx,
                recv: this_in_rx,
            })
            .await
            .context("sending new connection control message")?;

        IoTaskPool::get()
            .spawn(async move {
                log_task(
                    per_client_reader_task(
                        cid,
                        control_clone,
                        this_in_tx,
                        this_out_clone,
                        incoming_socket,
                        permit,
                    )
                    .await
                    .context("Unix client reader task"),
                );
            })
            .detach();

        IoTaskPool::get()
            .spawn(async move {
                log_task(
                    per_client_writer_task(this_out_rx, outgoing_socket)
                        .await
                        .context("Unix client writer task"),
                );
            })
            .detach();

        next_id += 1;
    }

    Ok(())
}

async fn resolve_path() -> Option<PathBuf> {
    let locations = locations().await;

    for location in locations {
        if is_directory_writable(&location).await {
            let instance = format!("__N2__{}.sock", uuid::Uuid::new_v4());

            return Some(location.join(instance));
        }
    }

    None
}

async fn is_directory_writable(dir: &std::path::Path) -> bool {
    use async_fs::{File, remove_file};
    use std::time::{SystemTime, UNIX_EPOCH};

    if !dir.is_dir() {
        return false;
    }

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    let test_file = dir.join(format!(".write_test_{}", timestamp));

    match File::create(&test_file).await {
        Ok(_) => {
            let _ = remove_file(&test_file).await;
            true
        }
        Err(_) => false,
    }
}

async fn locations() -> Vec<PathBuf> {
    let mut locations = vec![];

    let run_path = PathBuf::from("/var/run/noodles");

    if !run_path.exists() {
        if async_fs::create_dir_all(&run_path).await.is_ok() {
            locations.push(run_path);
        }
    } else {
        locations.push(run_path);
    }

    if let Ok(value) = std::env::var("XDG_RUNTIME_DIR") {
        locations.push(PathBuf::from(value));
    }

    if let Ok(value) = std::env::var("TMPDIR") {
        locations.push(PathBuf::from(value));
    }

    locations.push(std::env::temp_dir());

    locations
}

async fn per_client_reader_task(
    id: ConnectionID,
    control: Sender<IncomingControlMessage>,
    output: Sender<IncomingMessage>,
    this_out_clone: Sender<OutgoingMessage>,
    mut socket: UnixStream,
    _permit: ConnectionPermit,
) -> Result<()> {
    let result = inner(id, &mut socket, output).await;

    this_out_clone.close();
    drop(this_out_clone);

    control
        .send(IncomingControlMessage::DelClient { id })
        .await
        .context("sending client close")?;

    result
}

async fn per_client_writer_task(input: OutgoingRx, mut socket: UnixStream) -> Result<()> {
    while let Ok(msg) = input.recv().await {
        let count = outgoing_size(&msg)?;
        let count_bytes = count.to_le_bytes();
        socket
            .write_all(&count_bytes)
            .await
            .context("writing message size prefix")?;
        socket
            .write_all(&msg.content)
            .await
            .context("sending message content")?;
    }

    socket.shutdown(std::net::Shutdown::Both)?;

    Ok(())
}

async fn inner(
    id: ConnectionID,
    source: &mut UnixStream,
    output: Sender<IncomingMessage>,
) -> Result<()> {
    loop {
        let Some(bytes) = read_inner(source).await.context("reading frame")? else {
            return Ok(());
        };

        output
            .send(IncomingMessage { id, content: bytes })
            .await
            .context("sending message from Unix socket")?;
    }
}

async fn read_inner(source: &mut UnixStream) -> Result<Option<Bytes>> {
    let mut count_bytes = [0_u8; std::mem::size_of::<u32>()];

    if source
        .read(&mut count_bytes[..1])
        .await
        .context("reading first prefix byte")?
        == 0
    {
        return Ok(None);
    }

    source
        .read_exact(&mut count_bytes[1..])
        .await
        .context("reading remainder of prefix")?;

    let next_byte_count = u32::from_le_bytes(count_bytes);

    if next_byte_count as usize > MAX_MAIN_MESSAGE {
        return Err(BevyError::error("message exceeds maximum size"));
    }

    let mut next = bytes::BytesMut::zeroed(next_byte_count as usize);

    source
        .read_exact(&mut next)
        .await
        .context("reading content")?;

    Ok(Some(next.freeze()))
}
