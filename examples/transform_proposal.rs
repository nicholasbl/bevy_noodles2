//! Start twice, passing `-- --join` to the client.
//! Hold the arrow keys to move the client preview and propose a transform.

#[path = "common/interaction_demo.rs"]
mod interaction_demo;
#[path = "common/proposal_authority.rs"]
mod proposal_authority;
#[path = "common/transform_proposal.rs"]
mod transform_proposal;

fn main() -> Result<(), &'static str> {
    interaction_demo::run(
        "NOODLES2 transform proposal",
        "Client: hold arrows to move the ghost. Release to withdraw.\nThe host clamps the green cube's position.",
        transform_proposal::install,
    )
}
