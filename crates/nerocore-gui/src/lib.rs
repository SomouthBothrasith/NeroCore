//! Entry points shared by the dashboard and the windowless desktop agent.
//! Separate entry points let the linker discard unused code in each binary.
mod desktop;

pub use desktop::{agent, main};
