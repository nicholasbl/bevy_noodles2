fn launch_parent_if_changed(world: &mut World) -> Result<()> {
    let endpoint = match world.resource::<N2SessionRole>() {
        N2SessionRole::Bookkeeper => None,
        N2SessionRole::Join { parent } => Some(parent.clone()),
    };
    if world.resource::<TransportBridge>().client_endpoint == endpoint {
        return Ok(());
    }
    let old_parent_edges: Vec<Entity> = world
        .query_filtered::<Entity, bevy::ecs::query::With<TransportEdge>>()
        .iter(world)
        .filter(|entity| {
            world
                .get::<TransportEdge>(*entity)
                .is_some_and(|edge| edge.parent)
        })
        .collect();
    for entity in old_parent_edges {
        world
            .resource_mut::<OobFetchRegistry>()
            .outstanding
            .retain(|_, (edge, _)| *edge != entity);
        world.despawn(entity);
        world
            .resource_mut::<TransportBridge>()
            .edge_by_id
            .retain(|_, mapped| *mapped != entity);
        let mut status = world.resource_mut::<N2TransportStatus>();
        status.connected_edges = status.connected_edges.saturating_sub(1);
    }
    {
        let mut bridge = world.resource_mut::<TransportBridge>();
        bridge.client_endpoint = endpoint.clone();
        bridge.parent_id = None;
        bridge.parent_task = None;
    }
    let Some(endpoint) = endpoint else {
        return Ok(());
    };
    let identity = world.resource::<N2PeerIdentity>().clone();
    let capabilities = world
        .resource::<N2ExtensionRegistry>()
        .extensions()
        .collect::<Vec<_>>();
    let timeouts = world.resource::<N2TransportTimeouts>().clone();
    let max_payload_bytes = world.resource::<N2OobSettings>().max_payload_bytes;
    let mut bridge = world.resource_mut::<TransportBridge>();
    let id = bridge.next_id.fetch_add(1, Ordering::Relaxed);
    bridge.parent_id = Some(id);
    let events = bridge.event_tx.clone();
    let handshake = ParentHandshake {
        id,
        endpoint,
        identity,
        capabilities,
        events: events.clone(),
        allow_unix: bridge.allow_unix_oob,
        timeouts,
        max_payload_bytes,
    };
    bridge.parent_task = Some(IoTaskPool::get().spawn(async move {
        if let Err(error) = run_parent(handshake).await {
            let _ = events
                .send(TransportEvent::Failed(format!("parent edge {id}: {error}")))
                .await;
        }
        let _ = events.send(TransportEvent::Closed(id)).await;
    }));
    Ok(())
}

async fn deadline<T>(
    duration: Duration,
    phase: &str,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    future::race(operation, async {
        async_io::Timer::after(duration).await;
        Err(format!("{phase} timed out").into())
    })
    .await
}

struct ParentHandshake {
    id: u64,
    endpoint: N2ParentEndpoint,
    identity: N2PeerIdentity,
    capabilities: Vec<u16>,
    events: async_channel::Sender<TransportEvent>,
    allow_unix: bool,
    timeouts: N2TransportTimeouts,
    max_payload_bytes: u64,
}

impl ParentHandshake {
    fn validate_reply(&self, value: generated::PreMessage) -> Result<generated::IntroductionReply> {
        let generated::PreMessage::IntroductionReply(reply) = value else {
            return Err("parent sent an invalid introduction reply".into());
        };
        validate_parent_reply(&reply, &self.capabilities)?;
        Ok(reply)
    }

    async fn prepare_join(
        &self,
        reply: generated::IntroductionReply,
    ) -> Result<(OobConnector, OobLink, Vec<u8>)> {
        let connector = OobConnector {
            main: self.endpoint.clone(),
            channel: reply.oob_assets,
            allow_unix: self.allow_unix,
            timeouts: self.timeouts.clone(),
            max_payload_bytes: self.max_payload_bytes,
        };
        let oob = deadline(self.timeouts.join, "initial OOB setup", connector.connect()).await?;
        let mut join = Vec::new();
        join_request(&self.identity, reply.parent_node.id, &self.capabilities)
            .jaw_write(&mut join)?;
        Ok((connector, oob, join))
    }

    async fn register(
        &self,
        oob: OobLink,
        connector: OobConnector,
    ) -> Result<(async_channel::Sender<Bytes>, async_channel::Receiver<Bytes>)> {
        let (tx, outgoing) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
        let (incoming, rx) = async_channel::bounded(EDGE_QUEUE_CAPACITY);
        self.events
            .send(TransportEvent::ParentEdge {
                id: self.id,
                tx,
                rx,
                oob,
                connector,
            })
            .await?;
        Ok((incoming, outgoing))
    }
}

async fn run_parent(parent: ParentHandshake) -> Result<()> {
    match parent.endpoint.clone() {
        N2ParentEndpoint::Tcp { address } => {
            let stream = deadline(parent.timeouts.main_connect, "TCP main connect", async {
                Ok(TcpStream::connect(address).await?)
            })
            .await?;
            run_parent_byte(stream, parent).await
        }
        N2ParentEndpoint::WebSocket { url } => run_parent_websocket(url, parent).await,
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        N2ParentEndpoint::Unix { path } => {
            let stream = deadline(parent.timeouts.main_connect, "Unix main connect", async {
                Ok(async_net::unix::UnixStream::connect(path).await?)
            })
            .await?;
            run_parent_byte(stream, parent).await
        }
    }
}

impl OobConnector {
    async fn connect(&self) -> Result<OobLink> {
        let mut last_error = None;
        for endpoint in &self.channel.endpoints.0 {
            if matches!(endpoint, generated::OOBEndpoint::UnixStream(_)) && !self.allow_unix {
                continue;
            }
            match self.connect_endpoint(endpoint).await {
                Ok(link) => return Ok(link),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| "parent advertised no supported OOB endpoint".into()))
    }

    fn host_and_scheme(&self) -> Result<(String, &'static str)> {
        match &self.main {
            N2ParentEndpoint::Tcp { address } => {
                let (host, _) = address
                    .rsplit_once(':')
                    .context("TCP parent address has no port")?;
                Ok((host.to_owned(), "ws"))
            }
            N2ParentEndpoint::WebSocket { url } => {
                let url = url::Url::parse(url)?;
                let host = url.host_str().context("parent URL has no host")?;
                Ok((
                    host.to_owned(),
                    if url.scheme() == "wss" { "wss" } else { "ws" },
                ))
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            N2ParentEndpoint::Unix { .. } => Ok(("127.0.0.1".into(), "ws")),
        }
    }

    async fn connect_endpoint(&self, endpoint: &generated::OOBEndpoint) -> Result<OobLink> {
        let intro = generated::OOBMessage::LinkIntroduction(generated::OOBLinkIntroduction {
            token: self.channel.token.clone(),
        });
        match endpoint {
            generated::OOBEndpoint::TCP(endpoint) => {
                let (host, _) = self.host_and_scheme()?;
                let address = format!("{host}:{}", { endpoint.port });
                let stream = deadline(self.timeouts.oob_connect, "TCP OOB connect", async {
                    Ok(TcpStream::connect(address).await?)
                })
                .await?;
                self.authenticate_byte(stream, &intro).await
            }
            generated::OOBEndpoint::WebSocket(endpoint) => {
                let (host, scheme) = self.host_and_scheme()?;
                let mut url = url::Url::parse(&format!("{scheme}://{host}:{}", { endpoint.port }))?;
                url.set_path(std::str::from_utf8(&endpoint.path.0)?);
                let (mut ws, _) =
                    deadline(self.timeouts.oob_connect, "WebSocket OOB connect", async {
                        Ok(async_tungstenite::smol::connect_async_with_config(
                            url.as_str(),
                            Some(oob_ws_config(self.max_payload_bytes)),
                        )
                        .await?)
                    })
                    .await?;
                deadline(
                    self.timeouts.oob_authentication,
                    "WebSocket OOB authentication",
                    write_ws_value(&mut ws, &intro),
                )
                .await?;
                Ok(start_ws_oob_link(ws, self.max_payload_bytes))
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            generated::OOBEndpoint::UnixStream(endpoint) => {
                use std::os::unix::ffi::OsStrExt;
                let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&endpoint.path.0));
                if !path.is_absolute() {
                    return Err("advertised Unix OOB path must be absolute".into());
                }
                let stream = deadline(self.timeouts.oob_connect, "Unix OOB connect", async {
                    Ok(async_net::unix::UnixStream::connect(path).await?)
                })
                .await?;
                self.authenticate_byte(stream, &intro).await
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            generated::OOBEndpoint::UnixStream(_) => {
                Err("Unix OOB is unavailable on this platform".into())
            }
        }
    }

    async fn authenticate_byte(
        &self,
        mut stream: impl ByteStream,
        intro: &generated::OOBMessage,
    ) -> Result<OobLink> {
        deadline(
            self.timeouts.oob_authentication,
            "OOB authentication",
            write_tcp_value(&mut stream, intro),
        )
        .await?;
        Ok(start_tcp_oob_link(stream, self.max_payload_bytes))
    }
}

fn introduction(name: &str, capabilities: &[u16]) -> generated::PreMessage {
    generated::PreMessage::Introduction(generated::Introduction {
        header: generated::IntroductionHeader {
            protocol_version: generated::PROTOCOL_VERSION,
            name: generated::PreambleName(name.as_bytes().to_vec()),
            capabilities: generated::PreambleCaps(
                capabilities
                    .iter()
                    .map(|id| generated::ExtensionID { id: *id })
                    .collect(),
            ),
        },
    })
}

fn join_request(
    identity: &N2PeerIdentity,
    parent: u32,
    capabilities: &[u16],
) -> generated::MainSequenceMessage {
    let bytes = identity.uuid;
    generated::MainSequenceMessage::JoinRequest(generated::JoinRequest {
        uuid: generated::UUID {
            a: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            b: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            c: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            d: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
        },
        parent_node: generated::NodeID { id: parent },
        name: generated::PeerName(identity.name.as_bytes().to_vec()),
        capabilities: generated::SessionExtensionList(
            capabilities
                .iter()
                .map(|id| generated::ExtensionID { id: *id })
                .collect(),
        ),
    })
}

fn validate_parent_reply(reply: &generated::IntroductionReply, supported: &[u16]) -> Result<()> {
    if reply.header.protocol_version != generated::PROTOCOL_VERSION {
        return Err("parent protocol version does not match".into());
    }
    if reply.oob_assets.endpoints.0.is_empty() {
        return Err("parent advertised no mandatory OOB endpoint".into());
    }
    for required in &reply.session_capabilities.0 {
        let required = required.id;
        if !supported.contains(&required) {
            return Err("peer does not support the complete session extension set".into());
        }
    }
    Ok(())
}
