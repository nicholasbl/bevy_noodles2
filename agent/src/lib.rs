//! Bevy scene tools for a local agent, with a private JSON-RPC adapter.

mod capture;
mod parameters;
mod protocol;

pub use protocol::*;

use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use bevy::{prelude::*, render::RenderApp};
use bevy_noodles2::{generated as wire, prelude::*};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::parameters::{current, entity_id, resolve};

type Reply = async_channel::Sender<AgentResult>;
type Request = (AgentRequest, Reply);

/// A thread-safe bridge to the tools. Use blocking calls from a worker thread.
#[derive(Clone)]
pub struct AgentClient {
    requests: async_channel::Sender<Request>,
}

impl AgentClient {
    pub fn request_blocking(&self, request: AgentRequest) -> AgentResult {
        let (send, receive) = async_channel::bounded(1);
        self.requests
            .send_blocking((request, send))
            .map_err(|_| AgentError::unavailable("Agent peer has stopped"))?;
        receive
            .recv_blocking()
            .map_err(|_| AgentError::unavailable("Agent peer ended the request"))?
    }
}

/// Adds the scene tools to an app that already installs `N2Plugin`.
/// Captures use a separate camera and require Bevy's rendering plugins.
pub struct AgentPlugin {
    sender: async_channel::Sender<Request>,
    receiver: async_channel::Receiver<Request>,
    directory: PathBuf,
    camera: Transform,
}

impl AgentPlugin {
    /// Creates an isolated run directory under `output`.
    pub fn new(output: impl AsRef<Path>) -> std::io::Result<Self> {
        fs::create_dir_all(&output)?;
        let directory = output
            .as_ref()
            .canonicalize()?
            .join(Uuid::new_v4().to_string());
        if directory.to_str().is_none() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Agent output directory must have a UTF-8 path",
            ));
        }
        fs::create_dir(&directory)?;
        let (sender, receiver) = async_channel::bounded(16);
        Ok(Self {
            sender,
            receiver,
            directory,
            camera: Transform::from_xyz(3.0, 2.5, 4.0).looking_at(Vec3::splat(1.0 / 3.0), Vec3::Y),
        })
    }

    pub fn client(&self) -> AgentClient {
        AgentClient {
            requests: self.sender.clone(),
        }
    }

    pub fn with_camera(mut self, camera: Transform) -> Self {
        self.camera = camera;
        self
    }
}

impl Plugin for AgentPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(AgentState {
            requests: self.receiver.clone(),
            directory: self.directory.clone(),
            camera: self.camera,
            capture: None,
            render: app.get_sub_app(RenderApp).is_some(),
            proposals: Vec::new(),
        })
        .add_systems(Update, process_requests);
    }
}

#[derive(Resource)]
struct AgentState {
    requests: async_channel::Receiver<Request>,
    directory: PathBuf,
    camera: Transform,
    capture: Option<capture::PendingCapture>,
    render: bool,
    proposals: Vec<PendingProposal>,
}

impl Drop for AgentState {
    fn drop(&mut self) {
        self.requests.close();
        while self.requests.try_recv().is_ok() {}
    }
}

struct PendingProposal {
    target: Entity,
    proposal: Entity,
    previous: ParameterValue,
    desired: wire::ParamStateComponent,
    deadline: Instant,
    reply: Reply,
}

fn process_requests(world: &mut World) {
    world.resource_scope(|world, mut state: Mut<AgentState>| {
        state
            .proposals
            .retain(|pending| !finish_proposal(world, pending));
        if state
            .capture
            .as_mut()
            .is_some_and(|capture| capture.poll(world))
        {
            state.capture = None;
        }
        for _ in 0..8 {
            let Ok((request, reply)) = state.requests.try_recv() else {
                break;
            };
            if reply.is_closed() {
                continue;
            }
            let result = match request {
                AgentRequest::ParameterPropose(input) => {
                    start_proposal(world, &mut state, input, reply.clone())
                        .err()
                        .map(Err)
                }
                AgentRequest::ViewCapture(input) => {
                    capture::start(world, &mut state, input, reply.clone())
                        .err()
                        .map(Err)
                }
                AgentRequest::SessionStatus(_) => Some(Ok(session_status(world))),
                AgentRequest::SceneFind(input) => {
                    Some(require_live(world).and_then(|()| find(world, input)))
                }
                AgentRequest::SceneInspect(input) => {
                    Some(require_live(world).and_then(|()| inspect(world, input)))
                }
                AgentRequest::RecordNote(input) => Some(record_note(&state.directory, input)),
            };
            if let Some(result) = result {
                let _ = reply.try_send(result);
            }
        }
    });
}

fn session_status(world: &World) -> Value {
    let status = world.resource::<N2SessionStatus>();
    let phase = match status.phase {
        N2SessionPhase::Disconnected => "disconnected",
        N2SessionPhase::Joining => "joining",
        N2SessionPhase::Snapshot => "snapshot",
        N2SessionPhase::Live => "live",
    };
    json!({
        "phase": phase, "peer_id": status.local_node,
        "session_time": world.resource::<N2SessionClock>().seconds(),
        "last_error": world.get_resource::<N2TransportStatus>().and_then(|status| status.last_error.as_deref()),
    })
}

fn require_live(world: &World) -> Result<(), AgentError> {
    if world.resource::<N2SessionStatus>().phase == N2SessionPhase::Live {
        return Ok(());
    }
    Err(AgentError::unavailable("Session is not live"))
}

fn find(world: &mut World, input: Find) -> AgentResult {
    let limit = input.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(AgentError::invalid("limit must be in 1..=100"));
    }
    let needle = input
        .query
        .as_deref()
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_lowercase);
    let mut query = world.query::<(Entity, Option<&Name>, Has<N2ParameterRoot>, Has<N2Global>)>();
    let mut entries = query
        .iter(world)
        .filter_map(|(entity, name, root, global)| {
            let id = entity_id(world, entity)?;
            let name = name.map(Name::as_str);
            if input.cursor.is_some_and(|cursor| id <= cursor)
                || (input.parameter_roots_only && !root)
                || needle.as_ref().is_some_and(|needle| {
                    !name.is_some_and(|name| name.to_lowercase().contains(needle))
                })
            {
                return None;
            }
            Some((id, name, root, global))
        })
        .collect::<Vec<_>>();
    entries.sort_unstable_by_key(|entry| entry.0);
    let next_cursor = (entries.len() > limit).then(|| entries[limit - 1].0);
    let entities: Vec<_> = entries.into_iter().take(limit)
        .map(|(id, name, root, global)| json!({"id":id,"name":name,"parameter_root":root,"global":global}))
        .collect();
    Ok(json!({"entities":entities,"next_cursor":next_cursor}))
}

fn inspect(world: &World, input: Inspect) -> AgentResult {
    let entity = resolve(world, input.entity_id)?;
    let parent = world
        .get::<ChildOf>(entity)
        .and_then(|parent| entity_id(world, parent.parent()));
    let children: Vec<_> = world
        .get::<Children>(entity)
        .into_iter()
        .flatten()
        .filter_map(|&child| entity_id(world, child))
        .collect();
    let parameters = (world.get::<N2ParameterRoot>(entity).is_some()
        || world.get::<N2Parameter>(entity).is_some())
    .then(|| parameters::describe_tree(world, entity));
    let transform = world.get::<Transform>(entity).map(transform_json);
    Ok(json!({
        "id":input.entity_id, "name":world.get::<Name>(entity).map(Name::as_str),
        "parent_id":parent, "child_ids":children, "local_transform":transform,
        "parameter_tree":parameters,
    }))
}

fn transform_json(transform: &Transform) -> Value {
    json!({
        "translation": transform.translation.to_array(),
        "rotation_xyzw": transform.rotation.to_array(),
        "scale": transform.scale.to_array(),
    })
}

fn start_proposal(
    world: &mut World,
    state: &mut AgentState,
    input: Propose,
    reply: Reply,
) -> Result<(), AgentError> {
    require_live(world)?;
    let target = resolve(world, input.parameter_id)?;
    if !parameters::editable(world, target) {
        return Err(AgentError::invalid(
            "Parameter is outside an enabled parameter graph",
        ));
    }
    if state.proposals.len() >= 16
        || state
            .proposals
            .iter()
            .any(|proposal| proposal.target == target)
    {
        return Err(AgentError::unavailable("Another proposal is in progress"));
    }
    let desired = parameters::desired(world, target, input.value)?;
    let previous = current(world, target)
        .ok_or_else(|| AgentError::invalid("Parameter has no current value"))?;
    if world
        .get::<N2ParamState>(target)
        .is_some_and(|state| state.0 == desired)
    {
        let _ = reply.try_send(Ok(
            json!({"outcome":"already_current","previous":previous,"last_observed":previous}),
        ));
        return Ok(());
    }
    let proposal = world
        .spawn((
            N2ProposalTarget(target),
            N2ParameterValueProposal(desired.clone()),
        ))
        .id();
    state.proposals.push(PendingProposal {
        target,
        proposal,
        previous,
        desired,
        deadline: Instant::now() + Duration::from_secs(2),
        reply,
    });
    Ok(())
}

fn finish_proposal(world: &mut World, pending: &PendingProposal) -> bool {
    let live = require_live(world).is_ok() && entity_id(world, pending.target).is_some();
    let observed = live
        && world
            .get::<N2ParamState>(pending.target)
            .is_some_and(|state| state.0 == pending.desired);
    if live && !observed && Instant::now() < pending.deadline && !pending.reply.is_closed() {
        return false;
    }
    world.despawn(pending.proposal);
    let _ = pending.reply.try_send(Ok(json!({
        "outcome": if observed { "observed" } else { "not_confirmed" },
        "previous": pending.previous,
        "last_observed": if live { current(world, pending.target) } else { None },
    })));
    true
}

fn record_note(directory: &Path, input: Note) -> AgentResult {
    if input.text.trim().is_empty()
        || input.text.len() > 16_384
        || input.entity_ids.len() > 256
        || input.capture_ids.len() > 32
    {
        return Err(AgentError::invalid(
            "Note text or references are outside the allowed size",
        ));
    }
    for id in &input.capture_ids {
        let uuid = Uuid::parse_str(id).map_err(AgentError::invalid)?;
        if !directory.join(format!("{uuid}.png")).is_file() {
            return Err(AgentError::invalid(format!("Unknown capture {id}")));
        }
    }
    let id = Uuid::new_v4();
    let path = directory.join(format!("{id}.json"));
    let mut file = File::create_new(&path).map_err(AgentError::internal)?;
    serde_json::to_writer_pretty(&mut file, &input).map_err(AgentError::internal)?;
    file.write_all(b"\n").map_err(AgentError::internal)?;
    Ok(json!({"id":id.to_string(),"path":path}))
}
