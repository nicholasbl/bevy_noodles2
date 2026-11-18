//! Length-prefixed TCP transport.

use std::ops::Range;

use async_channel::Sender;
use async_net::{TcpListener, TcpStream};
use futures::{AsyncReadExt, AsyncWriteExt, FutureExt};
use futures_lite::future;

use crate::utility::connection::{ConnectionLimiter, ConnectionPermit};

use super::*;

enum ListenerEvent<T> {
    Accepted(T),
    Shutdown,
}

pub(crate) async fn launch_tcp(
    control: Sender<IncomingControlMessage>,
    address: String,
    id_ranges: Range<u64>,
    connection_limit: usize,
    token: ShutdownToken,
) -> Result<()> {
    bevy::log::info!("Starting TCP interface at {address}");
    let listener = TcpListener::bind(address.clone())
        .await
        .with_context(|| format!("binding listener to address: {address}"))?;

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
            bevy::log::warn!("TCP connection limit reached; rejecting client");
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
                    .context("tcp client reader task"),
                );
            })
            .detach();

        IoTaskPool::get()
            .spawn(async move {
                log_task(
                    per_client_writer_task(this_out_rx, outgoing_socket)
                        .await
                        .context("tcp client writer task"),
                );
            })
            .detach();

        next_id += 1;
    }

    Ok(())
}

async fn per_client_reader_task(
    id: ConnectionID,
    control: Sender<IncomingControlMessage>,
    output: Sender<IncomingMessage>,
    this_out_clone: Sender<OutgoingMessage>,
    mut socket: TcpStream,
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

async fn per_client_writer_task(input: OutgoingRx, mut socket: TcpStream) -> Result<()> {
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
    source: &mut TcpStream,
    output: Sender<IncomingMessage>,
) -> Result<()> {
    loop {
        let Some(bytes) = read_inner(source).await.context("reading frame")? else {
            return Ok(());
        };

        output
            .send(IncomingMessage { id, content: bytes })
            .await
            .context("sending message from tcp socket")?;
    }
}

async fn read_inner(source: &mut TcpStream) -> Result<Option<Bytes>> {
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
