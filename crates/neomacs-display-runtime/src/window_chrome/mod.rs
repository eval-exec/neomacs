//! Native top-level appearance. Editor bars and popup ownership stay elsewhere.
mod controller;
pub(crate) mod fullscreen;
mod platform;
pub(crate) use controller::WindowChromeController;

#[cfg(test)]
#[path = "tests/controller_test.rs"]
mod controller_test;
