//! Forge drivers, issue trackers, pull-request watch and rate-limit buckets
//! Forge submodules never import each other; never imports another L2 crate

pub mod azure;
pub mod bitbucket;
pub mod core;
pub mod cursor_origin;
pub mod forgejo;
pub mod gitcafe;
pub mod github;
pub mod gitlab;
mod http;
pub mod linear;
pub mod watch_review;

pub use crate::core::*;
