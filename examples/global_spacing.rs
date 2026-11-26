//! Start twice, passing `-- --join` to the client.
//! Up and down arrows propose a new global scene-spacing value.

#[path = "common/global_spacing.rs"]
mod global_spacing;
#[path = "common/interaction_demo.rs"]
mod interaction_demo;
#[path = "common/proposal_authority.rs"]
mod proposal_authority;

fn main() -> Result<(), &'static str> {
    interaction_demo::run(
        "NOODLES2 global spacing",
        "Client: Up / Down changes scene spacing",
        global_spacing::install,
    )
}
