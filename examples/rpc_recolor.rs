//! Start this example twice, passing `-- --join` to the client.
//! Press R in the client to call the host's recolor endpoint.

#[path = "common/interaction_demo.rs"]
mod interaction_demo;
#[path = "common/rpc_recolor.rs"]
mod rpc_recolor;

fn main() -> Result<(), &'static str> {
    interaction_demo::run(
        "NOODLES2 RPC recolor",
        "Client: R calls the host to recolor the sphere",
        rpc_recolor::install,
    )
}
