async fn serve_ws_main(
    stream: TcpStream,
    endpoints: generated::OOBEndpoints,
    services: ListenerServices,
) -> Result<()> {
    let (ws, id, token, incoming, outgoing) = deadline(
        services.timeouts.introduction,
        "WebSocket introduction",
        async {
            let mut ws =
                async_tungstenite::accept_async_with_config(stream, Some(ws_config())).await?;
            let generated::PreMessage::Introduction(introduction) = read_ws_value(&mut ws).await?
            else {
                return Err("first main record is not Introduction".into());
            };
            let (id, token, reply, incoming, outgoing) =
                services.introduce(introduction, endpoints).await?;
            write_ws_value(&mut ws, &generated::PreMessage::IntroductionReply(reply)).await?;
            Ok((ws, id, token, incoming, outgoing))
        },
    )
    .await?;
    let result = ws_loop(ws, incoming, outgoing).await;
    services.closed(id, token).await;
    result
}

async fn serve_ws_oob(stream: TcpStream, path: String, services: ListenerServices) -> Result<()> {
    let (ws, id) = deadline(
        services.timeouts.oob_authentication,
        "WebSocket OOB authentication",
        async {
            use tungstenite::handshake::server::{Request, Response};
            let mut ws = async_tungstenite::accept_hdr_async_with_config(
                stream,
                move |request: &Request, response: Response| {
                    if request.uri().path() == path {
                        Ok(response)
                    } else {
                        Err(tungstenite::http::Response::builder()
                            .status(404)
                            .body(None)
                            .unwrap())
                    }
                },
                Some(oob_ws_config(services.max_payload_bytes)),
            )
            .await?;
            let bytes = next_ws_binary(&mut ws).await?;
            if bytes.len() > MAX_OOB_CONTROL {
                return Err("OOB introduction exceeds the size limit".into());
            }
            let message = decode_record(Some(bytes))?.context("empty OOB introduction")?;
            let id = services.authenticate(message)?;
            Ok((ws, id))
        },
    )
    .await?;
    services
        .events
        .send(TransportEvent::OobReady(
            id,
            start_ws_oob_link(ws, services.max_payload_bytes),
        ))
        .await?;
    Ok(())
}

async fn run_parent_websocket(url: String, parent: ParentHandshake) -> Result<()> {
    let (mut ws, _) = deadline(
        parent.timeouts.main_connect,
        "WebSocket main connect",
        async {
            Ok(async_tungstenite::smol::connect_async_with_config(&url, Some(ws_config())).await?)
        },
    )
    .await?;
    let reply = deadline(
        parent.timeouts.introduction,
        "WebSocket introduction",
        async {
            write_ws_value(
                &mut ws,
                &introduction(&parent.identity.name, &parent.capabilities),
            )
            .await?;
            parent.validate_reply(read_ws_value(&mut ws).await?)
        },
    )
    .await?;
    let (connector, oob, join) = parent.prepare_join(reply).await?;
    deadline(
        parent.timeouts.introduction,
        "sending join request",
        async { Ok(ws.send(tungstenite::Message::Binary(join.into())).await?) },
    )
    .await?;
    let (incoming, outgoing) = parent.register(oob, connector).await?;
    ws_loop(ws, incoming, outgoing).await
}

fn ws_config() -> WebSocketConfig {
    WebSocketConfig::default().max_message_size(Some(MAX_MAIN_MESSAGE))
}

fn oob_ws_config(limit: u64) -> WebSocketConfig {
    let limit = usize::try_from(limit)
        .unwrap_or(usize::MAX)
        .max(MAX_OOB_CONTROL);
    WebSocketConfig::default()
        .max_message_size(Some(limit))
        .max_frame_size(Some(limit))
}

async fn read_ws_value<T: JawRead>(
    ws: &mut async_tungstenite::WebSocketStream<impl ByteStream>,
) -> Result<T> {
    let bytes = next_ws_binary(ws).await?;
    let mut cursor = Cursor::new(bytes.as_ref());
    let value = T::jaw_read(&mut cursor)?;
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing WebSocket record bytes".into());
    }
    Ok(value)
}

async fn write_ws_value(
    ws: &mut async_tungstenite::WebSocketStream<impl ByteStream>,
    value: &impl JawWrite,
) -> Result<()> {
    let mut bytes = Vec::new();
    value.jaw_write(&mut bytes)?;
    Ok(ws.send(tungstenite::Message::Binary(bytes.into())).await?)
}

async fn ws_loop(
    mut ws: async_tungstenite::WebSocketStream<impl ByteStream>,
    incoming: async_channel::Sender<Bytes>,
    outgoing: async_channel::Receiver<Bytes>,
) -> Result<()> {
    loop {
        futures::select! {
            message = ws.next().fuse() => match message {
                Some(Ok(tungstenite::Message::Binary(bytes))) => incoming.send(bytes).await?,
                Some(Ok(tungstenite::Message::Close(_))) => {
                    let _ = futures::SinkExt::flush(&mut ws).await;
                    return Ok(());
                }
                None => return Ok(()),
                Some(Ok(tungstenite::Message::Ping(_))) => futures::SinkExt::flush(&mut ws).await?,
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error.into()),
            },
            bytes = outgoing.recv().fuse() => match bytes {
                Ok(bytes) => ws.send(tungstenite::Message::Binary(bytes)).await?,
                Err(_) => {
                    let _ = deadline(Duration::from_millis(250), "WebSocket close", async {
                        Ok(ws.close(None).await?)
                    }).await;
                    return Ok(());
                }
            },
        }
    }
}
