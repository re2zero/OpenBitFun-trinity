//! Host-neutral command projections shared by desktop and the GPUI web host
//! (r7 T9).
//!
//! Each module owns one core command domain: the request DTOs the product
//! frontends send and the service/runtime calls behind them. Hosts keep their
//! transport wrappers (Tauri macro commands, the GPUI IPC table) and any
//! host-only side effects (window/reload notifications, desktop control
//! channel events, ACP cancellation); the behavior below is the shared part.

pub mod agents;
pub mod ai_models;
pub mod appearance;
pub mod config;
pub mod cron;
pub mod dispatch;
pub mod files;
pub mod git;
pub mod i18n;
pub mod insights;
pub mod mcp;
pub mod miniapp;
pub mod permissions;
pub mod remote_workspace;
pub mod session;
pub mod settings;
pub mod skills;
pub mod terminal;
pub mod tools;
pub mod workspace;
pub mod worktree;
