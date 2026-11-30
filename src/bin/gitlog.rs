//! gitlog : le graphe interactif des commits.

use std::process::ExitCode;

use gitt_tui::{Tool, launch};

fn main() -> ExitCode {
    launch(Tool::Log)
}
