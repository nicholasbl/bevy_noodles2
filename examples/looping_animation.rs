//! Start the host and let the clip run, then start another instance with
//! `-- --join` to see the animation at its current session phase.

#[path = "common/interaction_demo.rs"]
mod interaction_demo;
#[path = "common/looping_animation.rs"]
mod looping_animation;

fn main() -> Result<(), &'static str> {
    interaction_demo::run(
        "NOODLES2 looping animation",
        "The red sphere loops against session time. Join at any point.",
        looping_animation::install,
    )
}
