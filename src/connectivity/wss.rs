//! Binary WebSocket transport.

use async_channel::Sender;
use async_io::Timer;
use async_net::{TcpListener, TcpStream};
use async_tungstenite::{WebSocketReceiver, WebSocketSender};
use futures::{FutureExt, StreamExt};
use futures_lite::future;

use std::{ops::Range, time::Duration};
use tungstenite::protocol::WebSocketConfig;

use super::*;

use crate::utility::connection::{ConnectionLimiter, ConnectionPermit};

enum ListenerEvent<T> {
    Accepted(T),
    Shutdown,
}

pub(crate) async fn launch_wss(
    control: Sender<IncomingControlMessage>,
    address: String,
    id_ranges: Range<u64>,
    connection_limit: usize,
    token: ShutdownToken,
) -> Result<()> {
    bevy::log::info!("Starting WebSocket interface at {address}");

    let listener = TcpListener::bind(address.clone())
        .await
        .with_context(|| format!("binding listener to address: {address}"))?;

    let mut next_id = id_ranges.start;
    let limiter = ConnectionLimiter::new(connection_limit);
    loop {
        let accept_future = listener.accept().map(ListenerEvent::Accepted);
        let shutdown_future = token.recv().map(|_| ListenerEvent::Shutdown);

        let (incoming, _address) = match future::race(accept_future, shutdown_future).await {
            ListenerEvent::Accepted(result) => result.context("accepting incoming connections")?,
            ListenerEvent::Shutdown => break,
        };

        let Some(permit) = limiter.try_acquire() else {
            bevy::log::warn!("WebSocket connection limit reached; rejecting client");
            continue;
        };

        if !id_ranges.contains(&next_id) {
            return Err(BevyError::error("ran out of connection ids"));
        }

        let cid = ConnectionID(next_id);

        let this_control = control.clone();

        IoTaskPool::get()
            .spawn(async move {
                log_task(
                    per_client_reader_task(cid, this_control, incoming, permit)
                        .await
                        .context("websocket reader task"),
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
    socket: TcpStream,
    _permit: ConnectionPermit,
) -> Result<()> {
    let opts = WebSocketConfig::default().max_message_size(Some(MAX_MAIN_MESSAGE));

    let socket = future::FutureExt::or(
        async_tungstenite::accept_async_with_config(socket, Some(opts)),
        async {
            Timer::after(Duration::from_secs(10)).await;
            Err(tungstenite::Error::Io(std::io::Error::from(
                std::io::ErrorKind::TimedOut,
            )))
        },
    )
    .await
    .context("accepting incoming websocket handshake")?;

    let (socket_tx, socket_rx) = socket.split();

    // messages from host to client
    let (this_out_tx, this_out_rx) = async_channel::bounded(CLIENT_QUEUE_CAPACITY);

    // messages from client to host
    let (this_in_tx, this_in_rx) = async_channel::bounded(CLIENT_QUEUE_CAPACITY);

    let this_out_reader_clone = this_out_tx.clone();

    IoTaskPool::get()
        .spawn(async move {
            log_task(
                per_client_writer_task(this_out_rx, socket_tx)
                    .await
                    .context("websocket client writer task"),
            );
        })
        .detach();

    control
        .send(IncomingControlMessage::NewClient {
            id,
            sender: this_out_tx,
            recv: this_in_rx,
        })
        .await?;

    let result = inner(id, &this_in_tx, socket_rx)
        .await
        .context("running websocket loop");

    this_out_reader_clone.close();
    drop(this_out_reader_clone);

    control
        .send(IncomingControlMessage::DelClient { id })
        .await
        .context("sending client close control message")?;

    result
}

async fn per_client_writer_task(
    outgoing_recv: OutgoingRx,
    mut socket: WebSocketSender<TcpStream>,
) -> Result<()> {
    while let Ok(msg) = outgoing_recv.recv().await {
        outgoing_size(&msg)?;
        socket
            .send(tungstenite::Message::Binary(msg.content))
            .await
            .context("sending binary WebSocket message")?;
    }

    socket.close(None).await?;

    Ok(())
}

async fn inner(
    id: ConnectionID,
    incoming_sender: &IncomingTx,
    mut socket: WebSocketReceiver<TcpStream>,
) -> Result<()> {
    loop {
        let Some(message) = socket.next().await else {
            return Ok(());
        };

        let msg = match message {
            Ok(msg) => msg,
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };

        use tungstenite::Message;

        match msg {
            Message::Binary(bytes) => {
                incoming_sender
                    .send(IncomingMessage { id, content: bytes })
                    .await
                    .context("sending incoming websocket message to ingestion queue")?;
            }
            Message::Close(_) => return Ok(()),
            Message::Text(_) => {
                return Err(BevyError::error(
                    "text WebSocket messages are not supported",
                ));
            }
            Message::Ping(_) => {
                // Tungstenite queues the Pong response automatically.
            }
            Message::Pong(_) => {
                // Unsolicited Pong messages are valid and require no response.
            }

            Message::Frame(_) => {}
        };
    }
}
