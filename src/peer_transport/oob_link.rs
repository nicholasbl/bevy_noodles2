fn start_tcp_oob_link(stream: impl ByteStream, max_payload_bytes: u64) -> OobLink {
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let closed = incoming.clone();
    IoTaskPool::get()
        .spawn(async move {
            let (read, write) = stream.split();
            let reader = tcp_oob_reader(read, incoming, max_payload_bytes);
            let writer = tcp_oob_writer(write, outgoing);
            let result = future::race(reader, writer).await;
            let reason = result
                .err()
                .map(|error| error.to_string())
                .unwrap_or_else(|| "OOB TCP link closed".into());
            let _ = closed.send(OobIncoming::Closed(reason)).await;
        })
        .detach();
    OobLink { tx, rx }
}

async fn tcp_oob_reader(
    mut stream: impl futures::AsyncRead + Unpin,
    incoming: async_channel::Sender<OobIncoming>,
    max_payload_bytes: u64,
) -> Result<()> {
    while let Some(message) = read_oob_value(&mut stream).await? {
        match message {
            generated::OOBMessage::FetchRequest(request) => {
                incoming.send(OobIncoming::Request(request)).await?;
            }
            generated::OOBMessage::FetchSuccess(success) => {
                let mut length = [0u8; 8];
                stream.read_exact(&mut length).await?;
                let length = u64::from_le_bytes(length);
                if length > max_payload_bytes {
                    return Err("OOB payload exceeds the configured size limit".into());
                }
                if length != success.content.byte_size {
                    return Err("OOB TCP raw payload length does not match success control".into());
                }
                let mut bytes = BytesMut::zeroed(usize::try_from(length)?);
                stream.read_exact(&mut bytes).await?;
                incoming
                    .send(OobIncoming::Fetched(success, bytes.freeze()))
                    .await?;
            }
            generated::OOBMessage::FetchFailure(failure) => {
                incoming.send(OobIncoming::Failed(failure)).await?;
            }
            generated::OOBMessage::LinkIntroduction(_) => {
                return Err("duplicate OOB link introduction".into());
            }
        }
    }
    Ok(())
}

async fn tcp_oob_writer(
    mut stream: impl futures::AsyncWrite + Unpin,
    outgoing: async_channel::Receiver<OobOutgoing>,
) -> Result<()> {
    while let Ok(message) = outgoing.recv().await {
        match message {
            OobOutgoing::Control(control) => write_tcp_value(&mut stream, &control).await?,
            OobOutgoing::Success(success, bytes) => {
                write_tcp_value(&mut stream, &generated::OOBMessage::FetchSuccess(success)).await?;
                stream
                    .write_all(&u64::try_from(bytes.len())?.to_le_bytes())
                    .await?;
                stream.write_all(&bytes).await?;
            }
        }
    }
    Ok(())
}

fn start_ws_oob_link<S>(
    ws: async_tungstenite::WebSocketStream<S>,
    max_payload_bytes: u64,
) -> OobLink
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin + Send + 'static,
{
    let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
    let closed = incoming.clone();
    IoTaskPool::get()
        .spawn(async move {
            let result = run_ws_oob_link(ws, outgoing, incoming, max_payload_bytes).await;
            let reason = result
                .err()
                .map(|error| error.to_string())
                .unwrap_or_else(|| "OOB WebSocket link closed".into());
            let _ = closed.send(OobIncoming::Closed(reason)).await;
        })
        .detach();
    OobLink { tx, rx }
}

async fn run_ws_oob_link<S>(
    mut ws: async_tungstenite::WebSocketStream<S>,
    outgoing: async_channel::Receiver<OobOutgoing>,
    incoming: async_channel::Sender<OobIncoming>,
    max_payload_bytes: u64,
) -> Result<()>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    loop {
        futures::select! {
            socket = ws.next().fuse() => {
                let Some(message) = socket else { return Ok(()); };
                let message = message?;
                let tungstenite::Message::Binary(bytes) = message else {
                    match message {
                        tungstenite::Message::Close(_) => {
                            let _ = futures::SinkExt::flush(&mut ws).await;
                            return Ok(());
                        }
                        tungstenite::Message::Ping(_) => futures::SinkExt::flush(&mut ws).await?,
                        _ => {}
                    }
                    continue;
                };
                if bytes.len() > MAX_OOB_CONTROL { return Err("OOB control exceeds the size limit".into()); }
                let mut cursor = Cursor::new(bytes.as_ref());
                let control = generated::OOBMessage::jaw_read(&mut cursor)?;
                if cursor.position() != bytes.len() as u64 { return Err("trailing OOB WebSocket control bytes".into()); }
                match control {
                    generated::OOBMessage::FetchRequest(request) => {
                        incoming.send(OobIncoming::Request(request)).await?;
                    }
                    generated::OOBMessage::FetchSuccess(success) => {
                        if success.content.byte_size > max_payload_bytes {
                            return Err("OOB payload exceeds the configured size limit".into());
                        }
                        let payload = next_ws_binary(&mut ws).await?;
                        if payload.len() as u64 != success.content.byte_size {
                            return Err("OOB WebSocket payload length does not match success control".into());
                        }
                        incoming.send(OobIncoming::Fetched(success, payload)).await?;
                    }
                    generated::OOBMessage::FetchFailure(failure) => incoming.send(OobIncoming::Failed(failure)).await?,
                    generated::OOBMessage::LinkIntroduction(_) => return Err("duplicate OOB link introduction".into()),
                }
            },
            message = outgoing.recv().fuse() => {
                let Ok(message) = message else {
                    let _ = deadline(Duration::from_millis(250), "WebSocket OOB close", async {
                        Ok(ws.close(None).await?)
                    }).await;
                    return Ok(());
                };
                write_ws_oob(&mut ws, message).await?;
            }
        }
    }
}

async fn write_ws_oob<S>(
    ws: &mut async_tungstenite::WebSocketStream<S>,
    outgoing: OobOutgoing,
) -> Result<()>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    let (control, payload) = match outgoing {
        OobOutgoing::Control(control) => (control, None),
        OobOutgoing::Success(success, bytes) => {
            (generated::OOBMessage::FetchSuccess(success), Some(bytes))
        }
    };
    let mut bytes = Vec::new();
    control.jaw_write(&mut bytes)?;
    ws.send(tungstenite::Message::Binary(bytes.into())).await?;
    if let Some(payload) = payload {
        ws.send(tungstenite::Message::Binary(payload)).await?;
    }
    Ok(())
}

async fn next_ws_binary<S>(ws: &mut async_tungstenite::WebSocketStream<S>) -> Result<Bytes>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    loop {
        match ws.next().await.context("WebSocket closed")?? {
            tungstenite::Message::Binary(bytes) => return Ok(bytes),
            tungstenite::Message::Close(_) => return Err("WebSocket closed".into()),
            tungstenite::Message::Ping(_) => futures::SinkExt::flush(&mut *ws).await?,
            _ => {}
        }
    }
}
