//! Data shared by the OX desktop workbench and its native services.
#[path = "../../../src/claude_models.rs"]
pub mod claude_models;
#[path = "../../../src/claude_worker_contract.rs"]
pub mod claude_worker_contract;
#[path = "../../../src/settings_protocol/reasoning_levels.rs"]
pub mod reasoning_levels;
#[path = "../../../src/settings_protocol.rs"]
pub mod settings_protocol;
#[path = "../../../src/worker_checkout.rs"]
pub mod worker_checkout;

pub mod actions;
pub mod asks;
pub mod changed;
pub mod claude;
pub mod codex;
pub mod conversation_drafts;
pub mod desktop_behavior;
pub mod error_report;
#[cfg(test)]
#[path = "../../../tests/common/executable.rs"]
mod executable;
pub mod file_links;
pub mod host_policy;
pub mod host_protocol;
pub mod inbox;
pub mod links;
pub mod live_catalog;
pub mod memory;
pub mod mission_control;
pub mod perf;
pub mod planner;
pub mod portable_task;
pub mod ports;
pub mod pr_watch;
pub mod projects;
pub mod quota_resume;
pub mod read_link;
pub mod session_message;
pub mod slash;
pub mod store;
pub mod surface;
pub mod transcript;
pub mod transcript_search;

pub mod keys;

pub mod handoff;
pub mod mentions;
pub mod modes;
pub mod native_catalog;
pub mod origin;
pub mod overview;
pub mod usage;
pub mod worker_roster;

pub mod evidence;
pub mod fleet;
pub mod review_guide;
pub mod runtime;
pub mod side_chat;

pub mod titles;
pub mod unconfirmed_sends;

pub mod activity;
pub mod cartridge;
pub mod home_scene;
pub mod output_rate;
pub mod pocket_arcade;
pub mod sky_clock;

pub mod start_models;
pub mod state_file;

pub mod helper_identity;
pub mod stock_options;
pub mod syntax;

pub mod routines;
