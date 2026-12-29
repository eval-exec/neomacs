mod config;
pub mod pure;
pub mod w32bell;
pub mod w32console;

#[cfg(test)]
#[path = "tests/terminal_test.rs"]
mod tests;
