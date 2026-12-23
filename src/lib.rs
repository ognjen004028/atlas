//! Everything behind `atlas` (the command line, the web server and the MCP server) and `atlas-app` (the same server in
//! a window of its own).

pub mod app;
pub mod config;
pub mod db;
pub mod deployed;
pub mod discover;
pub mod enrich;
pub mod git;
pub mod index;
pub mod mcp;
pub mod query;
pub mod remote;
pub mod settings;
pub mod setup;
pub mod update;
pub mod web;
pub mod workitems;

#[cfg(test)]
mod tests;
