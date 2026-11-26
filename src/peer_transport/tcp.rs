trait ByteStream: futures::AsyncRead + futures::AsyncWrite + Unpin + Send + 'static {}
impl<T: futures::AsyncRead + futures::AsyncWrite + Unpin + Send + 'static> ByteStream for T {}

async fn run_byte_main(
    stream: impl ByteStream,
    incoming: async_channel::Sender<Bytes>,
    outgoing: async_channel::Receiver<Bytes>,
) -> Result<()> {
    let (reader, writer) = stream.split();
    future::race(tcp_reader(reader, incoming), tcp_writer(writer, outgoing)).await
}

async fn serve_byte_main(
    mut stream: impl ByteStream,
    endpoints: generated::OOBEndpoints,
    services: ListenerServices,
) -> Result<()> {
    let (id, token, result) =
        deadline(services.timeouts.introduction, "main introduction", async {
            let pre: generated::PreMessage = read_tcp_value(&mut stream)
                .await?
                .context("peer closed before introduction")?;
            let generated::PreMessage::Introduction(introduction) = pre else {
                return Err("first main record is not Introduction".into());
            };
            let (id, token, reply, incoming, outgoing) =
                services.introduce(introduction, endpoints).await?;
            let result = write_tcp_value(
                &mut stream,
                &generated::PreMessage::IntroductionReply(reply),
            )
            .await
            .map(|_| (incoming, outgoing));
            Ok((id, token, result))
        })
        .await?;
    let result = match result {
        Ok((incoming, outgoing)) => run_byte_main(stream, incoming, outgoing).await,
        Err(error) => Err(error),
    };
    services.closed(id, token).await;
    result
}

async fn serve_byte_oob(mut stream: impl ByteStream, services: ListenerServices) -> Result<()> {
    let id = deadline(
        services.timeouts.oob_authentication,
        "OOB authentication",
        async {
            let message = read_oob_value(&mut stream)
                .await?
                .context("OOB link closed before authentication")?;
            services.authenticate(message)
        },
    )
    .await?;
    services
        .events
        .send(TransportEvent::OobReady(
            id,
            start_tcp_oob_link(stream, services.max_payload_bytes),
        ))
        .await?;
    Ok(())
}

async fn run_parent_byte(mut stream: impl ByteStream, parent: ParentHandshake) -> Result<()> {
    let reply = deadline(parent.timeouts.introduction, "main introduction", async {
        write_tcp_value(
            &mut stream,
            &introduction(&parent.identity.name, &parent.capabilities),
        )
        .await?;
        let value = read_tcp_value(&mut stream)
            .await?
            .context("parent closed before introduction reply")?;
        parent.validate_reply(value)
    })
    .await?;
    let (connector, oob, join) = parent.prepare_join(reply).await?;
    deadline(
        parent.timeouts.introduction,
        "sending join request",
        write_tcp_frame(&mut stream, &join),
    )
    .await?;
    let (incoming, outgoing) = parent.register(oob, connector).await?;
    run_byte_main(stream, incoming, outgoing).await
}
