//! The margarita executable: the same client as marg, under the name kept for
//! existing installations.

fn main() -> anyhow::Result<()> {
    margarita::run()
}
