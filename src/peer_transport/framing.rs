async fn tcp_reader(
    mut stream: impl futures::AsyncRead + Unpin,
    incoming: async_channel::Sender<Bytes>,
) -> Result<()> {
    while let Some(bytes) = read_tcp_frame(&mut stream).await? {
        incoming.send(bytes).await?;
    }
    Ok(())
}
async fn tcp_writer(
    mut stream: impl futures::AsyncWrite + Unpin,
    outgoing: async_channel::Receiver<Bytes>,
) -> Result<()> {
    while let Ok(bytes) = outgoing.recv().await {
        write_tcp_frame(&mut stream, &bytes).await?;
    }
    Ok(())
}
async fn read_tcp_frame(stream: &mut (impl futures::AsyncRead + Unpin)) -> Result<Option<Bytes>> {
    read_limited_frame(stream, MAX_MAIN_MESSAGE).await
}

async fn read_limited_frame(
    stream: &mut (impl futures::AsyncRead + Unpin),
    limit: usize,
) -> Result<Option<Bytes>> {
    let mut prefix = [0u8; 4];
    if stream.read(&mut prefix[..1]).await? == 0 {
        return Ok(None);
    }
    stream.read_exact(&mut prefix[1..]).await?;
    let len = u32::from_le_bytes(prefix) as usize;
    if len == 0 || len > limit {
        return Err("invalid record length".into());
    }
    let mut bytes = BytesMut::zeroed(len);
    stream.read_exact(&mut bytes).await?;
    Ok(Some(bytes.freeze()))
}
async fn write_tcp_frame(
    stream: &mut (impl futures::AsyncWrite + Unpin),
    bytes: &[u8],
) -> Result<()> {
    let len = u32::try_from(bytes.len())?;
    if len == 0 || bytes.len() > MAX_MAIN_MESSAGE {
        return Err("invalid main record length".into());
    }
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(bytes).await?;
    Ok(())
}
async fn read_tcp_value<T: JawRead>(
    stream: &mut (impl futures::AsyncRead + Unpin),
) -> Result<Option<T>> {
    let bytes = read_tcp_frame(stream).await?;
    decode_record(bytes)
}

async fn read_oob_value(
    stream: &mut (impl futures::AsyncRead + Unpin),
) -> Result<Option<generated::OOBMessage>> {
    let bytes = read_limited_frame(stream, MAX_OOB_CONTROL).await?;
    decode_record(bytes)
}

fn decode_record<T: JawRead>(bytes: Option<Bytes>) -> Result<Option<T>> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let mut cursor = Cursor::new(bytes.as_ref());
    let value = T::jaw_read(&mut cursor)?;
    if cursor.position() != bytes.len() as u64 {
        return Err("trailing record bytes".into());
    }
    Ok(Some(value))
}
async fn write_tcp_value<T: JawWrite>(
    stream: &mut (impl futures::AsyncWrite + Unpin),
    value: &T,
) -> Result<()> {
    let mut bytes = Vec::new();
    value.jaw_write(&mut bytes)?;
    write_tcp_frame(stream, &bytes).await
}
fn random_token() -> [u8; 32] {
    let mut token = [0; 32];
    token[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    token[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    token
}
