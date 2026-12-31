//! Agent chat runtime (openspec: add-listen-agent-chat, design D1).
//!
//! One Rust-native session host shared by every supported agent: adapters
//! translate their protocol frames into the normalized [`event::AgentEvent`]
//! model, the manager owns process and runtime lifetimes, and `listen.db`
//! stores the conversations.

pub mod adapters;
pub mod attachments;
pub mod availability;
pub mod catalog;
pub mod commands;
pub mod event;
pub mod handoff;
pub mod manager;
pub mod store;
pub mod validate;
