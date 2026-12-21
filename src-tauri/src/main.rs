#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod model;
mod providers;
mod runtime;
mod minibar;
mod updates;
mod usage;
mod presence;
mod startup;
#[cfg(windows)]
mod update_cleanup;

fn main() { runtime::run(); }
