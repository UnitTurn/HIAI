mod agy;
mod agy_origin;
mod agy_projects;
mod capabilities;
mod cli;
mod codex_presence;
mod codex_sidebar;
mod codex_status;
mod codex_steer;
mod codex_turn;
mod codex_wake;
mod daemon;
mod delivery;
mod desktop;
mod desktop_project;
mod direct;
mod discuss;
mod events;
mod global;
mod health;
mod hook;
mod identity;
mod intent;
mod meter;
mod native_roles;
mod projects;
mod providers;
mod recovery;
mod routing;
mod setup;
mod sidebar_guard;
mod sidebar_native;
mod stats;
mod store;
mod task_io;
mod task_managed;
mod tasks;
mod team;
mod team_registry;
#[cfg(test)]
mod team_tests;
mod transport;
mod wake;
mod web;

use clap::Parser;
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = cli::Cli::parse();
    if let Err(error) = cli.check_scope() {
        error.exit()
    }
    let hook = matches!(cli.cmd, cli::Action::Hook { .. });
    let read = matches!(cli.cmd, cli::Action::Read { .. });
    match cli::run(cli) {
        Ok(v) => {
            println!("{v}");
            // A committed read is independent of the original push outcome.
            // Keep the route in JSON and preserve sender-side exit codes.
            if read && v["acknowledged"] == true && v["read_ms"].is_i64() {
                ExitCode::SUCCESS
            } else if matches!(
                v["route"].as_str(),
                Some("delivery_unknown" | "push_failed" | "team_failed")
            ) && v["state"] != "replied"
            {
                ExitCode::from(3)
            } else if matches!(v["state"].as_str(), Some("timeout" | "not_awake"))
                || (v["host_verified"] == true && v["verified"] == false)
            {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("HIAI: {e:#}");
            if hook {
                println!("{{}}");
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
